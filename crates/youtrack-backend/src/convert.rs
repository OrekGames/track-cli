//! Conversion functions between YouTrack API models and tracker-core models

use crate::models as yt;
use tracker_core::canonical_field_name;
use tracker_core::models as core;

/// Render one added/removed activity value to a human-readable string.
///
/// Field types surface their value under different labels (enum/state under
/// `name`, text under `text`, users under `login`, anything else under
/// `presentation`), so the first non-empty label wins.
fn activity_value_to_string(value: &yt::ActivityValue) -> Option<String> {
    [
        value.name.as_deref(),
        value.text.as_deref(),
        value.login.as_deref(),
        value.presentation.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|s| !s.is_empty())
    .map(str::to_string)
}

/// Join a list of added/removed values into a single presentable string,
/// returning `None` when nothing presentable remains (so an empty side of a
/// transition maps to `None` rather than an empty string).
fn activity_values_to_string(values: &[yt::ActivityValue]) -> Option<String> {
    let parts: Vec<String> = values.iter().filter_map(activity_value_to_string).collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

/// Convert YouTrack custom-field activities into core history events,
/// newest-first.
///
/// Each activity becomes one [`core::IssueHistoryEvent`]: `from` is the joined
/// `removed` values, `to` the joined `added` values. Activities whose timestamp
/// cannot be interpreted, or which carry no identifiable field name, are
/// skipped rather than fabricated. Field names are canonicalized so YouTrack's
/// "State" folds onto the portable "status" token.
pub fn youtrack_activities_to_history_events(
    activities: Vec<yt::YouTrackActivity>,
) -> Vec<core::IssueHistoryEvent> {
    let mut events = Vec::new();
    for activity in activities {
        let Some(ts) = activity.timestamp else {
            continue;
        };
        let Some(at) = chrono::DateTime::from_timestamp_millis(ts) else {
            continue;
        };
        // A field with no resolvable name can't be reported portably; skip it.
        let Some(raw_field) = activity.field.as_ref().and_then(|f| {
            f.name
                .as_deref()
                .or(f.presentation.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        }) else {
            continue;
        };
        let author = activity.author.map(|a| core::CommentAuthor {
            login: a.login,
            name: a.name,
        });
        events.push(core::IssueHistoryEvent {
            at,
            author,
            field: canonical_field_name(raw_field),
            from: activity_values_to_string(&activity.removed),
            to: activity_values_to_string(&activity.added),
        });
    }
    // YouTrack returns activities oldest-first; expose newest-first. `sort_by`
    // is stable, so activities sharing a timestamp keep their original order.
    events.sort_by(|a, b| b.at.cmp(&a.at));
    events
}

/// Convert YouTrack Issue to tracker-core Issue
impl From<yt::Issue> for core::Issue {
    fn from(issue: yt::Issue) -> Self {
        Self {
            id: issue.id,
            id_readable: issue.id_readable,
            summary: issue.summary,
            description: issue.description,
            project: core::ProjectRef {
                id: issue.project.id,
                name: issue.project.name,
                short_name: issue.project.short_name,
            },
            custom_fields: issue.custom_fields.into_iter().map(Into::into).collect(),
            tags: issue.tags.into_iter().map(Into::into).collect(),
            created: issue.created,
            updated: issue.updated,
            resolved: issue.resolved,
        }
    }
}

/// Convert YouTrack CustomField to tracker-core CustomField
impl From<yt::CustomField> for core::CustomField {
    fn from(field: yt::CustomField) -> Self {
        match field {
            yt::CustomField::SingleEnum { name, value } => core::CustomField::SingleEnum {
                name,
                value: value.map(|v| v.name),
            },
            yt::CustomField::State { name, value } => core::CustomField::State {
                name,
                value: value.as_ref().map(|v| v.name.clone()),
                is_resolved: value.map(|v| v.is_resolved).unwrap_or(false),
            },
            yt::CustomField::SingleUser { name, value } => core::CustomField::SingleUser {
                name,
                login: value.as_ref().map(|v| v.login.clone()),
                display_name: value.and_then(|v| v.name),
            },
            yt::CustomField::Text { name, value } => core::CustomField::Text {
                name,
                value: value.map(|v| v.text),
            },
            yt::CustomField::MultiEnum { name, value } => core::CustomField::MultiEnum {
                name,
                values: value.into_iter().map(|v| v.name).collect(),
            },
            yt::CustomField::Unknown { name, value } => core::CustomField::Unknown { name, value },
        }
    }
}

/// Convert YouTrack Tag to tracker-core Tag
impl From<yt::Tag> for core::Tag {
    fn from(tag: yt::Tag) -> Self {
        Self {
            id: tag.id,
            name: tag.name,
        }
    }
}

/// Convert YouTrack Project to tracker-core Project
impl From<yt::Project> for core::Project {
    fn from(project: yt::Project) -> Self {
        Self {
            id: project.id,
            name: project.name,
            short_name: project.short_name,
            description: project.description,
        }
    }
}

/// Build a core ProjectCustomField from the parts shared by the project-fields
/// listing and the attach-field response.
///
/// `bundle_values` yields `(name, is_resolved, ordinal)` for each bundle value.
/// Every value contributes its name; state fields additionally keep each
/// value's resolved flag and ordinal for workflow hints.
fn project_custom_field_to_core(
    id: String,
    name: String,
    field_type: String,
    can_be_empty: bool,
    bundle_values: impl Iterator<Item = (String, Option<bool>, Option<i32>)>,
) -> core::ProjectCustomField {
    let is_state_field = field_type.starts_with("state");
    let mut values = Vec::new();
    let mut state_values = Vec::new();
    for (value_name, is_resolved, ordinal) in bundle_values {
        if is_state_field {
            state_values.push(core::StateValueInfo {
                name: value_name.clone(),
                is_resolved: is_resolved.unwrap_or(false),
                ordinal: ordinal.unwrap_or(0),
            });
        }
        values.push(value_name);
    }

    core::ProjectCustomField {
        id,
        name,
        field_type,
        required: !can_be_empty,
        // A bundle is the whole set; fields without one (text, user, date)
        // list nothing and cannot be judged.
        values_complete: !values.is_empty(),
        values,
        state_values,
    }
}

/// Convert YouTrack ProjectCustomFieldExt to tracker-core ProjectCustomField (with values)
impl From<yt::ProjectCustomFieldExt> for core::ProjectCustomField {
    fn from(field: yt::ProjectCustomFieldExt) -> Self {
        let field_type = field
            .field
            .field_type
            .and_then(|ft| ft.presentation)
            .unwrap_or_else(|| "unknown".to_string());

        project_custom_field_to_core(
            field.id,
            field.field.name,
            field_type,
            field.can_be_empty,
            field
                .bundle
                .into_iter()
                .flat_map(|bundle| bundle.values)
                .map(|v| (v.name, v.is_resolved, v.ordinal)),
        )
    }
}

/// Convert YouTrack User to tracker-core User
impl From<yt::User> for core::User {
    fn from(user: yt::User) -> Self {
        Self {
            id: user.id,
            login: Some(user.login),
            display_name: user.full_name.unwrap_or_else(|| "Unknown".to_string()),
        }
    }
}

/// Convert YouTrack IssueLinkType to tracker-core IssueLinkType
impl From<yt::IssueLinkType> for core::IssueLinkType {
    fn from(lt: yt::IssueLinkType) -> Self {
        Self {
            id: lt.id,
            name: lt.name,
            source_to_target: lt.source_to_target,
            target_to_source: lt.target_to_source,
            directed: lt.directed,
        }
    }
}

/// Convert YouTrack IssueTag to tracker-core IssueTag
impl From<yt::IssueTag> for core::IssueTag {
    fn from(tag: yt::IssueTag) -> Self {
        Self {
            id: tag.id,
            name: tag.name,
            color: tag.color.map(|c| core::TagColor {
                id: c.id,
                background: c.background,
                foreground: c.foreground,
            }),
            issues_count: tag.issues_count,
        }
    }
}

/// Flatten a YouTrack IssueLink into one core::IssueLink per target issue.
///
/// YouTrack's link ID is a *bucket* ID shared by all targets of the same
/// link-type + direction.  We produce a composite ID `"bucket/TARGET"` so
/// each pair is individually addressable for unlinking.
pub fn flatten_youtrack_link(link: yt::IssueLink) -> Vec<core::IssueLink> {
    let link_type = core::IssueLinkType::from(link.link_type);
    link.issues
        .into_iter()
        .map(|issue| {
            let target_id = issue.id_readable.as_deref().unwrap_or(&issue.id);
            core::IssueLink {
                id: format!("{}/{}", link.id, target_id),
                direction: link.direction.clone(),
                link_type: link_type.clone(),
                issues: vec![issue.into()],
            }
        })
        .collect()
}

/// Convert YouTrack LinkedIssue to tracker-core LinkedIssue
impl From<yt::LinkedIssue> for core::LinkedIssue {
    fn from(issue: yt::LinkedIssue) -> Self {
        Self {
            id: issue.id,
            id_readable: issue.id_readable,
            summary: issue.summary,
        }
    }
}

/// Convert YouTrack IssueComment to tracker-core Comment
impl From<yt::IssueComment> for core::Comment {
    fn from(comment: yt::IssueComment) -> Self {
        Self {
            id: comment.id,
            text: comment.text,
            author: comment.author.map(|a| core::CommentAuthor {
                login: a.login,
                name: a.name,
            }),
            created: comment.created,
        }
    }
}

/// Convert YouTrack IssueAttachment to tracker-core IssueAttachment
impl From<yt::IssueAttachment> for core::IssueAttachment {
    fn from(attachment: yt::IssueAttachment) -> Self {
        Self {
            id: attachment.id,
            name: attachment.name,
            size: attachment.size,
            mime_type: attachment.mime_type,
            url: attachment.url,
            created: attachment.created,
            author: attachment.author.map(|a| core::CommentAuthor {
                login: a.login,
                name: a.name,
            }),
            comment_id: attachment.comment.map(|comment| comment.id),
            markdown: None,
        }
    }
}

/// Convert tracker-core CreateIssue to YouTrack CreateIssue
impl From<&core::CreateIssue> for yt::CreateIssue {
    fn from(create: &core::CreateIssue) -> Self {
        Self {
            project: yt::ProjectIdentifier {
                id: create.project_id.clone(),
            },
            summary: create.summary.clone(),
            description: create.description.clone(),
            custom_fields: create.custom_fields.iter().map(Into::into).collect(),
            tags: create
                .tags
                .iter()
                .map(|name| yt::TagIdentifier::from_name(name.clone()))
                .collect(),
        }
    }
}

/// Convert tracker-core UpdateIssue to YouTrack UpdateIssue
impl From<&core::UpdateIssue> for yt::UpdateIssue {
    fn from(update: &core::UpdateIssue) -> Self {
        Self {
            summary: update.summary.clone(),
            description: update.description.clone(),
            custom_fields: update.custom_fields.iter().map(Into::into).collect(),
            tags: update
                .tags
                .iter()
                .map(|name| yt::TagIdentifier::from_name(name.clone()))
                .collect(),
        }
    }
}

/// Convert tracker-core CustomFieldUpdate to YouTrack CustomFieldUpdate
impl From<&core::CustomFieldUpdate> for yt::CustomFieldUpdate {
    fn from(update: &core::CustomFieldUpdate) -> Self {
        match update {
            core::CustomFieldUpdate::SingleEnum { name, value } => {
                yt::CustomFieldUpdate::SingleEnum {
                    name: name.clone(),
                    value: Some(yt::EnumValueInput {
                        name: value.clone(),
                    }),
                }
            }
            core::CustomFieldUpdate::MultiEnum { name, values } => {
                yt::CustomFieldUpdate::MultiEnum {
                    name: name.clone(),
                    value: values
                        .iter()
                        .map(|v| yt::EnumValueInput { name: v.clone() })
                        .collect(),
                }
            }
            core::CustomFieldUpdate::State { name, value } => yt::CustomFieldUpdate::State {
                name: name.clone(),
                value: Some(yt::StateValueInput {
                    name: value.clone(),
                }),
            },
            core::CustomFieldUpdate::SingleUser { name, login } => {
                yt::CustomFieldUpdate::SingleUser {
                    name: name.clone(),
                    value: Some(yt::UserValueInput {
                        login: login.clone(),
                    }),
                }
            }
        }
    }
}

// ============================================================================
// Article Conversions
// ============================================================================

/// Convert YouTrack Article to tracker-core Article
impl From<yt::Article> for core::Article {
    fn from(article: yt::Article) -> Self {
        Self {
            id: article.id,
            id_readable: article.id_readable.unwrap_or_default(),
            summary: article.summary,
            content: article.content,
            project: article
                .project
                .map(|p| core::ProjectRef {
                    id: p.id,
                    name: p.name,
                    short_name: p.short_name,
                })
                .unwrap_or_else(|| core::ProjectRef {
                    id: String::new(),
                    name: None,
                    short_name: None,
                }),
            parent_article: article.parent_article.map(|p| core::ArticleRef {
                id: p.id,
                id_readable: p.id_readable,
                summary: p.summary,
            }),
            has_children: article.has_children.unwrap_or(false),
            tags: article.tags.into_iter().map(Into::into).collect(),
            created: article.created.unwrap_or_else(chrono::Utc::now),
            updated: article.updated.unwrap_or_else(chrono::Utc::now),
            reporter: article.reporter.map(|r| core::CommentAuthor {
                login: r.login,
                name: r.name,
            }),
        }
    }
}

/// Convert YouTrack ArticleAttachment to tracker-core ArticleAttachment
impl From<yt::ArticleAttachment> for core::ArticleAttachment {
    fn from(attachment: yt::ArticleAttachment) -> Self {
        Self {
            id: attachment.id,
            name: attachment.name,
            size: attachment.size,
            mime_type: attachment.mime_type,
            url: attachment.url,
            created: attachment.created,
        }
    }
}

/// Convert YouTrack ArticleComment to tracker-core Comment
impl From<yt::ArticleComment> for core::Comment {
    fn from(comment: yt::ArticleComment) -> Self {
        Self {
            id: comment.id,
            text: comment.text,
            author: comment.author.map(|a| core::CommentAuthor {
                login: a.login,
                name: a.name,
            }),
            created: comment.created,
        }
    }
}

/// Convert tracker-core CreateArticle to YouTrack CreateArticle
impl From<&core::CreateArticle> for yt::CreateArticle {
    fn from(create: &core::CreateArticle) -> Self {
        Self {
            project: yt::ProjectIdentifier {
                id: create.project_id.clone(),
            },
            summary: create.summary.clone(),
            content: create.content.clone(),
            parent_article: create
                .parent_article_id
                .as_ref()
                .map(|id| yt::ArticleIdentifier { id: id.clone() }),
            tags: create
                .tags
                .iter()
                .map(|name| yt::TagIdentifier::from_name(name.clone()))
                .collect(),
        }
    }
}

/// Convert tracker-core UpdateArticle to YouTrack UpdateArticle
impl From<&core::UpdateArticle> for yt::UpdateArticle {
    fn from(update: &core::UpdateArticle) -> Self {
        Self {
            summary: update.summary.clone(),
            content: update.content.clone(),
            tags: update
                .tags
                .iter()
                .map(|name| yt::TagIdentifier::from_name(name.clone()))
                .collect(),
        }
    }
}

// ============================================================================
// Custom Field Admin Conversions
// ============================================================================

/// Convert YouTrack CustomFieldResponse to tracker-core CustomFieldDefinition
pub fn custom_field_response_to_core(
    field: yt::CustomFieldResponse,
) -> core::CustomFieldDefinition {
    core::CustomFieldDefinition {
        id: field.id,
        name: field.name,
        field_type: field.field_type.id,
        instances_count: field.instances,
    }
}

/// YouTrack wire names per bundle type: (type, API path segment, `$type` name).
/// The path segment doubles as the core `BundleDefinition::bundle_type` string.
const BUNDLE_TYPES: &[(core::BundleType, &str, &str)] = &[
    (core::BundleType::Enum, "enum", "EnumBundle"),
    (core::BundleType::State, "state", "StateBundle"),
    (
        core::BundleType::OwnedField,
        "ownedField",
        "OwnedFieldBundle",
    ),
    (core::BundleType::Version, "version", "VersionBundle"),
    (core::BundleType::Build, "build", "BuildBundle"),
];

/// YouTrack (API path segment, `$type` name) for a bundle type
pub fn bundle_wire_names(bundle_type: core::BundleType) -> (&'static str, &'static str) {
    BUNDLE_TYPES
        .iter()
        .find(|(t, ..)| *t == bundle_type)
        .map(|&(_, path, type_name)| (path, type_name))
        .expect("every BundleType is listed in BUNDLE_TYPES")
}

/// YouTrack (field type id, project custom field `$type` name) for a field type
pub fn field_type_wire_names(field_type: core::CustomFieldType) -> (&'static str, &'static str) {
    use core::CustomFieldType::*;
    match field_type {
        SingleEnum => ("enum[1]", "EnumProjectCustomField"),
        MultiEnum => ("enum[*]", "EnumProjectCustomField"),
        State => ("state[1]", "StateProjectCustomField"),
        Text => ("text[1]", "TextProjectCustomField"),
        Date => ("date", "DateProjectCustomField"),
        Integer => ("integer", "SimpleProjectCustomField"),
        Float => ("float", "SimpleProjectCustomField"),
        Period => ("period", "PeriodProjectCustomField"),
    }
}

/// Convert YouTrack BundleResponse to tracker-core BundleDefinition
pub fn bundle_response_to_core(bundle: yt::BundleResponse) -> core::BundleDefinition {
    // Map the $type back to its path segment (e.g., "EnumBundle" -> "enum")
    let bundle_type = BUNDLE_TYPES
        .iter()
        .find(|(.., type_name)| *type_name == bundle.bundle_type)
        .map_or(bundle.bundle_type.clone(), |(_, path, _)| path.to_string());

    core::BundleDefinition {
        id: bundle.id,
        name: bundle.name,
        bundle_type,
        values: bundle
            .values
            .into_iter()
            .map(bundle_value_response_to_core)
            .collect(),
    }
}

/// Convert YouTrack BundleValueResponse to tracker-core BundleValueDefinition
pub fn bundle_value_response_to_core(
    value: yt::BundleValueResponse,
) -> core::BundleValueDefinition {
    core::BundleValueDefinition {
        id: value.id,
        name: value.name,
        description: value.description,
        is_resolved: value.is_resolved,
        ordinal: value.ordinal,
    }
}

/// Convert YouTrack ProjectCustomFieldResponse to tracker-core ProjectCustomField
pub fn project_custom_field_response_to_core(
    field: yt::ProjectCustomFieldResponse,
) -> core::ProjectCustomField {
    let field_type = field
        .field
        .field_type
        .map(|ft| ft.id)
        .unwrap_or_else(|| "unknown".to_string());

    project_custom_field_to_core(
        field.id,
        field.field.name,
        field_type,
        field.can_be_empty,
        field
            .bundle
            .into_iter()
            .flat_map(|bundle| bundle.values)
            .map(|v| (v.name, v.is_resolved, v.ordinal)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activities_from_json(value: serde_json::Value) -> Vec<yt::YouTrackActivity> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn youtrack_activities_map_state_change_to_status() {
        // A State change: field name "State" must fold onto canonical "status",
        // with from/to drawn from removed/added.
        let activities = activities_from_json(serde_json::json!([
            {
                "id": "1",
                "timestamp": 1640000000000i64,
                "author": { "login": "alice", "name": "Alice" },
                "field": { "name": "State", "presentation": "State" },
                "removed": [{ "name": "Open" }],
                "added": [{ "name": "In Progress" }]
            }
        ]));

        let events = youtrack_activities_to_history_events(activities);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field, "status");
        assert_eq!(events[0].from.as_deref(), Some("Open"));
        assert_eq!(events[0].to.as_deref(), Some("In Progress"));
        assert_eq!(
            events[0].author.as_ref().map(|a| a.login.as_str()),
            Some("alice")
        );
        assert_eq!(
            events[0].author.as_ref().and_then(|a| a.name.as_deref()),
            Some("Alice")
        );
    }

    #[test]
    fn youtrack_activities_join_multi_value_field() {
        // A multi-value field reports several added values; they join with ", ".
        // `added`/`removed` may also arrive as a single object (not a list).
        let activities = activities_from_json(serde_json::json!([
            {
                "timestamp": 1640000000000i64,
                "author": { "login": "bob", "name": "Bob" },
                "field": { "name": "Platforms" },
                "removed": { "name": "Windows" },
                "added": [{ "name": "macOS" }, { "name": "Linux" }]
            }
        ]));

        let events = youtrack_activities_to_history_events(activities);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field, "Platforms");
        assert_eq!(events[0].from.as_deref(), Some("Windows"));
        assert_eq!(events[0].to.as_deref(), Some("macOS, Linux"));
    }

    #[test]
    fn youtrack_activities_handle_null_author_and_empty_sides() {
        // A system activity may have no author; an "added only" change has an
        // empty `removed` side, which must map to None (not an empty string).
        let activities = activities_from_json(serde_json::json!([
            {
                "timestamp": 1640000000000i64,
                "author": null,
                "field": { "name": "Assignee" },
                "removed": [],
                "added": [{ "login": "carol", "name": "Carol" }]
            }
        ]));

        let events = youtrack_activities_to_history_events(activities);

        assert_eq!(events.len(), 1);
        assert!(events[0].author.is_none());
        assert_eq!(events[0].field, "Assignee");
        assert_eq!(events[0].from, None);
        // A user value carries a display `name`, which wins over `login`.
        assert_eq!(events[0].to.as_deref(), Some("Carol"));
    }

    #[test]
    fn youtrack_activities_sort_newest_first() {
        // Two activities arrive oldest-first; output must be newest-first.
        let activities = activities_from_json(serde_json::json!([
            {
                "timestamp": 1640000000000i64,
                "field": { "name": "State" },
                "removed": [{ "name": "Open" }],
                "added": [{ "name": "In Progress" }]
            },
            {
                "timestamp": 1640100000000i64,
                "field": { "name": "State" },
                "removed": [{ "name": "In Progress" }],
                "added": [{ "name": "Done" }]
            }
        ]));

        let events = youtrack_activities_to_history_events(activities);

        assert_eq!(events.len(), 2);
        // Newest (Done) first.
        assert_eq!(events[0].to.as_deref(), Some("Done"));
        assert_eq!(events[1].to.as_deref(), Some("In Progress"));
    }

    #[test]
    fn youtrack_activities_skip_missing_timestamp_or_field() {
        let activities = activities_from_json(serde_json::json!([
            {
                // No timestamp -> skipped rather than fabricated.
                "field": { "name": "State" },
                "added": [{ "name": "Done" }]
            },
            {
                "timestamp": 1640000000000i64,
                // No field name or presentation -> not portably reportable.
                "field": {},
                "added": [{ "name": "Done" }]
            },
            {
                "timestamp": 1640100000000i64,
                "field": { "name": "State" },
                "added": [{ "name": "Done" }]
            }
        ]));

        let events = youtrack_activities_to_history_events(activities);

        // Only the well-formed third activity survives.
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field, "status");
        assert_eq!(events[0].to.as_deref(), Some("Done"));
    }

    #[test]
    fn custom_field_unknown_passthrough_preserves_name_and_value() {
        // yt Unknown { name, value } -> core Unknown { name, value } verbatim:
        // the raw payload must survive the conversion untouched.
        let raw = serde_json::json!({
            "$type": "DateIssueCustomField",
            "name": "Due Date",
            "value": 1700000000000i64
        });
        let yt_field = yt::CustomField::Unknown {
            name: "Due Date".to_string(),
            value: Some(raw.clone()),
        };

        let core_field: core::CustomField = yt_field.into();
        match core_field {
            core::CustomField::Unknown { name, value } => {
                assert_eq!(name, "Due Date");
                assert_eq!(value, Some(raw));
            }
            other => panic!("expected core Unknown, got {other:?}"),
        }
    }
}
