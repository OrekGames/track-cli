//! Model conversions from Jira types to tracker-core types

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde_json::Value;
use tracker_core::{
    Comment, CommentAuthor, CreateIssue, CustomField, CustomFieldUpdate, Issue, IssueHistoryEvent,
    IssueLink, IssueLinkType, LinkedIssue, Project, ProjectCustomField, ProjectRef, StateValueInfo,
    Tag, UpdateIssue, User, canonical_field_name, unicode_eq_ignore_case,
};

use crate::markdown::adf::{
    adf_to_text as adf_document_to_text, markdown_to_adf as markdown_to_adf_document,
};
use crate::models::*;

/// Convert a Jira issue to a tracker-core Issue.
///
/// When `jira_fields` metadata is provided, custom field names and types are
/// resolved from the metadata. Without it, field IDs are used as names and
/// types are inferred from the JSON value shape.
pub fn jira_issue_to_core(j: JiraIssue, jira_fields: &[JiraField]) -> Issue {
    let description = j
        .fields
        .description
        .as_ref()
        .map(adf_document_to_text)
        .filter(|s| !s.is_empty());

    let is_resolved = j
        .fields
        .status
        .status_category
        .as_ref()
        .map(|c| c.key == "done")
        .unwrap_or(false);

    let mut custom_fields = Vec::new();

    // Map status as a State custom field
    custom_fields.push(CustomField::State {
        name: "Status".to_string(),
        value: Some(j.fields.status.name.clone()),
        is_resolved,
    });

    // Map priority as a SingleEnum custom field
    if let Some(ref priority) = j.fields.priority {
        custom_fields.push(CustomField::SingleEnum {
            name: "Priority".to_string(),
            value: Some(priority.name.clone()),
        });
    }

    // Map assignee as a SingleUser custom field
    custom_fields.push(CustomField::SingleUser {
        name: "Assignee".to_string(),
        login: j
            .fields
            .assignee
            .as_ref()
            .and_then(|u| u.account_id.clone()),
        display_name: j
            .fields
            .assignee
            .as_ref()
            .and_then(|u| u.display_name.clone()),
    });

    // Map reporter as a SingleUser custom field. Unlike the extra/custom
    // fields, `reporter` is a strongly-typed field that never reaches `extra`,
    // so it is surfaced here in parallel with assignee.
    if let Some(ref reporter) = j.fields.reporter {
        custom_fields.push(CustomField::SingleUser {
            name: "Reporter".to_string(),
            login: reporter.account_id.clone(),
            display_name: reporter.display_name.clone(),
        });
    }

    // Map issue type
    custom_fields.push(CustomField::SingleEnum {
        name: "Type".to_string(),
        value: Some(j.fields.issuetype.name.clone()),
    });

    // Map components (Jira's standard subsystem/area field) as a multi-value
    // custom field, mirroring how the other standard fields above are surfaced.
    if !j.fields.components.is_empty() {
        custom_fields.push(CustomField::MultiEnum {
            name: "Components".to_string(),
            values: j.fields.components.iter().map(|c| c.name.clone()).collect(),
        });
    }

    // Map extra custom fields from the flattened HashMap
    let id_to_name: HashMap<&str, &str> = jira_fields
        .iter()
        .map(|f| (f.id.as_str(), f.name.as_str()))
        .collect();
    let id_to_schema: HashMap<&str, &JiraFieldSchema> = jira_fields
        .iter()
        .filter_map(|f| f.schema.as_ref().map(|s| (f.id.as_str(), s)))
        .collect();

    // Tracks the estimate display names already emitted, so the scalar
    // `timeoriginalestimate`/`timeestimate` keys never re-emit an estimate the
    // `timetracking` object already produced (Jira can populate both). A scalar
    // that the timetracking object did NOT cover still emits once. The
    // `timetracking` object is the authoritative source, so process it before
    // the scalar keys regardless of the (unordered) HashMap iteration order.
    let mut emitted_estimates: HashSet<&str> = HashSet::new();
    if let Some(value) = j.fields.extra.get("timetracking")
        && let Some(obj) = value.as_object()
    {
        if let Some(orig) = obj.get("originalEstimate")
            && let Some(cf) =
                json_value_to_custom_field("Original Estimate".to_string(), orig, None)
        {
            emitted_estimates.insert("Original Estimate");
            custom_fields.push(cf);
        }
        if let Some(rem) = obj.get("remainingEstimate")
            && let Some(cf) =
                json_value_to_custom_field("Remaining Estimate".to_string(), rem, None)
        {
            emitted_estimates.insert("Remaining Estimate");
            custom_fields.push(cf);
        }
    }

    for (key, value) in &j.fields.extra {
        // Skip absent values and the enumerated noise denylist; surface
        // everything else (system fields and custom fields alike) so the
        // projection stays lossless.
        if value.is_null() {
            continue;
        }
        if JIRA_NOISE_FIELDS
            .iter()
            .any(|n| n.eq_ignore_ascii_case(key))
        {
            continue;
        }
        let name = id_to_name
            .get(key.as_str())
            .map(|n| n.to_string())
            .unwrap_or_else(|| key.clone());
        let schema = id_to_schema.get(key.as_str()).copied();

        if key == "timetracking" {
            // Already emitted above (authoritative estimate source); skip here
            // so the object is never double-counted.
            continue;
        } else if key == "timeoriginalestimate" {
            if !emitted_estimates.contains("Original Estimate")
                && let Some(cf) =
                    json_value_to_custom_field("Original Estimate".to_string(), value, None)
            {
                emitted_estimates.insert("Original Estimate");
                custom_fields.push(cf);
            }
        } else if key == "timeestimate" {
            if !emitted_estimates.contains("Remaining Estimate")
                && let Some(cf) =
                    json_value_to_custom_field("Remaining Estimate".to_string(), value, None)
            {
                emitted_estimates.insert("Remaining Estimate");
                custom_fields.push(cf);
            }
        } else if let Some(cf) = json_value_to_custom_field(name, value, schema) {
            custom_fields.push(cf);
        }
    }

    Issue {
        id: j.id,
        id_readable: j.key,
        summary: j.fields.summary,
        description,
        project: j.fields.project.into(),
        custom_fields,
        tags: j
            .fields
            .labels
            .into_iter()
            .map(|label| Tag {
                id: label.clone(),
                name: label,
            })
            .collect(),
        created: parse_jira_datetime(&j.fields.created).unwrap_or_else(Utc::now),
        updated: parse_jira_datetime(&j.fields.updated).unwrap_or_else(Utc::now),
        resolved: parse_jira_datetime(&j.fields.resolution_date),
    }
}

/// Convert a Jira JSON custom field value to a core CustomField.
///
/// Uses schema type when available, falls back to value-shape heuristics.
fn json_value_to_custom_field(
    name: String,
    value: &Value,
    schema: Option<&JiraFieldSchema>,
) -> Option<CustomField> {
    // ADF rich-text documents ({"type":"doc","version":1,"content":[…]}) are
    // gated before the schema match: rich-text custom fields report schema type
    // "string" yet return an object value, so neither the (Some("string"), …)
    // arm nor the schemaless heuristics would render them. Flatten to plain text
    // the same way descriptions and comments already do; when the document
    // flattens to nothing, preserve it raw rather than dropping it.
    if let Value::Object(obj) = value
        && obj.get("type").and_then(|t| t.as_str()) == Some("doc")
    {
        let txt = adf_document_to_text(value);
        return if txt.is_empty() {
            Some(CustomField::Unknown {
                name,
                value: Some(value.clone()),
            })
        } else {
            Some(CustomField::Text {
                name,
                value: Some(txt),
            })
        };
    }
    match (schema.map(|s| s.field_type.as_str()), value) {
        (_, Value::Null) => None,

        // Schema-driven mapping
        (Some("number"), Value::Number(n)) => Some(CustomField::Text {
            name,
            value: Some(format_number(n)),
        }),
        (Some("string"), Value::String(s)) => Some(CustomField::Text {
            name,
            value: Some(s.clone()),
        }),
        (Some("option"), Value::Object(obj)) => {
            let val = obj.get("value").and_then(|v| v.as_str()).map(String::from);
            Some(CustomField::SingleEnum { name, value: val })
        }
        (Some("user"), Value::Object(obj)) => {
            let login = obj
                .get("accountId")
                .and_then(|v| v.as_str())
                .map(String::from);
            let display_name = obj
                .get("displayName")
                .and_then(|v| v.as_str())
                .map(String::from);
            Some(CustomField::SingleUser {
                name,
                login,
                display_name,
            })
        }
        (Some("array"), Value::Array(arr)) => convert_array_field(name, arr),

        // Heuristic fallbacks when no schema is available
        (None, Value::Number(n)) => Some(CustomField::Text {
            name,
            value: Some(format_number(n)),
        }),
        (None, Value::String(s)) => Some(CustomField::Text {
            name,
            value: Some(s.clone()),
        }),
        (None, Value::Bool(b)) => Some(CustomField::Text {
            name,
            value: Some(b.to_string()),
        }),
        (None, Value::Object(obj)) => {
            if let Some(v) = obj.get("value").and_then(|v| v.as_str()) {
                Some(CustomField::SingleEnum {
                    name,
                    value: Some(v.to_string()),
                })
            } else if let Some(dn) = obj.get("displayName").and_then(|v| v.as_str()) {
                let login = obj
                    .get("accountId")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                Some(CustomField::SingleUser {
                    name,
                    login,
                    display_name: Some(dn.to_string()),
                })
            } else if let Some(n) = obj.get("name").and_then(|v| v.as_str()) {
                Some(CustomField::SingleEnum {
                    name,
                    value: Some(n.to_string()),
                })
            } else {
                Some(CustomField::Unknown {
                    name,
                    value: Some(value.clone()),
                })
            }
        }
        (None, Value::Array(arr)) => convert_array_field(name, arr),

        _ => Some(CustomField::Unknown {
            name,
            value: Some(value.clone()),
        }),
    }
}

/// Convert a JSON array field value to a core CustomField.
fn convert_array_field(name: String, arr: &[Value]) -> Option<CustomField> {
    if arr.is_empty() {
        return None;
    }

    // HEURISTIC: an array whose items are objects carrying sub-fields beyond a
    // single display key (e.g. Sprint objects with id/state/goal/board) would
    // lose data if collapsed to one display string per item. Preserve the whole
    // array verbatim as Unknown in that case. Plain-string arrays and arrays of
    // single-display-key option objects stay MultiEnum.
    const DISPLAY_KEYS: &[&str] = &["value", "name", "displayName", "id", "self"];
    let has_rich_object = arr.iter().any(|item| match item {
        Value::Object(obj) => {
            obj.len() > 1 || obj.keys().any(|k| !DISPLAY_KEYS.contains(&k.as_str()))
        }
        _ => false,
    });
    if has_rich_object {
        return Some(CustomField::Unknown {
            name,
            value: Some(Value::Array(arr.to_vec())),
        });
    }

    let values: Vec<String> = arr
        .iter()
        .filter_map(|item| match item {
            Value::String(s) => Some(s.clone()),
            Value::Object(obj) => obj
                .get("value")
                .and_then(|v| v.as_str())
                .or_else(|| obj.get("name").and_then(|v| v.as_str()))
                .or_else(|| obj.get("displayName").and_then(|v| v.as_str()))
                .map(String::from),
            Value::Number(n) => Some(format_number(n)),
            _ => None,
        })
        .collect();

    if values.is_empty() {
        None
    } else {
        Some(CustomField::MultiEnum { name, values })
    }
}

/// Format a JSON number, stripping `.0` from integers.
fn format_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(f) = n.as_f64() {
        if f.fract() == 0.0 {
            (f as i64).to_string()
        } else {
            f.to_string()
        }
    } else {
        n.to_string()
    }
}

impl From<JiraProjectRef> for ProjectRef {
    fn from(p: JiraProjectRef) -> Self {
        Self {
            id: p.id,
            name: p.name,
            short_name: Some(p.key),
        }
    }
}

impl From<JiraProject> for Project {
    fn from(p: JiraProject) -> Self {
        Self {
            id: p.id,
            name: p.name,
            short_name: p.key,
            description: p.description,
        }
    }
}

impl From<JiraComment> for Comment {
    fn from(c: JiraComment) -> Self {
        Self {
            id: c.id,
            text: adf_document_to_text(&c.body),
            author: c.author.map(|u| CommentAuthor {
                login: u.account_id.unwrap_or_default(),
                name: u.display_name,
            }),
            created: parse_jira_datetime(&c.created),
        }
    }
}

/// Convert Jira changelog entries into core history events, newest-first.
///
/// Each changelog entry may carry multiple field changes (`items`); every item
/// becomes one [`IssueHistoryEvent`], sharing the entry's author and timestamp.
/// `from_string`/`to_string` (human-readable) are used for the values. Entries
/// whose timestamp cannot be parsed are skipped rather than fabricated, and
/// field names are canonicalized so `status` is portable across backends.
pub fn jira_changelog_to_history_events(
    entries: Vec<JiraChangelogEntry>,
) -> Vec<IssueHistoryEvent> {
    let mut events = Vec::new();
    for entry in entries {
        let Some(at) = parse_jira_datetime(&entry.created) else {
            continue;
        };
        let author = entry.author.map(|u| CommentAuthor {
            login: u.account_id.unwrap_or_default(),
            name: u.display_name,
        });
        for item in entry.items {
            events.push(IssueHistoryEvent {
                at,
                author: author.clone(),
                field: canonical_field_name(&item.field),
                from: item.from_string,
                to: item.to_string,
            });
        }
    }
    // Jira returns oldest-first; expose newest-first to match reporting needs.
    // `sort_by` is a stable sort, so multiple items from one changelog entry
    // (which share a timestamp) keep their original within-entry order.
    events.sort_by(|a, b| b.at.cmp(&a.at));
    events
}

/// Convert JiraIssueLinkType to tracker-core IssueLinkType
impl From<JiraIssueLinkType> for IssueLinkType {
    fn from(lt: JiraIssueLinkType) -> Self {
        Self {
            id: lt.id.unwrap_or_default(),
            name: lt.name,
            source_to_target: lt.outward,
            target_to_source: lt.inward,
            directed: true, // Jira links are typically directional
        }
    }
}

/// Convert JiraUser to tracker-core User
impl From<JiraUser> for User {
    fn from(u: JiraUser) -> Self {
        Self {
            id: u.account_id.clone().unwrap_or_default(),
            login: u.account_id,
            display_name: u.display_name.unwrap_or_else(|| "Unknown".to_string()),
        }
    }
}

impl From<JiraIssueLink> for IssueLink {
    fn from(l: JiraIssueLink) -> Self {
        let mut issues = Vec::new();

        if let Some(ref outward) = l.outward_issue {
            issues.push(LinkedIssue {
                id: outward.id.clone(),
                id_readable: Some(outward.key.clone()),
                summary: outward.fields.as_ref().and_then(|f| f.summary.clone()),
            });
        }

        if let Some(ref inward) = l.inward_issue {
            issues.push(LinkedIssue {
                id: inward.id.clone(),
                id_readable: Some(inward.key.clone()),
                summary: inward.fields.as_ref().and_then(|f| f.summary.clone()),
            });
        }

        // Upper case, as the other backends report it: the CLI matches these
        // values to choose the link type's outward or inward description.
        let direction = if l.outward_issue.is_some() && l.inward_issue.is_none() {
            Some("OUTWARD".to_string())
        } else if l.inward_issue.is_some() && l.outward_issue.is_none() {
            Some("INWARD".to_string())
        } else {
            Some("BOTH".to_string())
        };

        Self {
            id: l.id.unwrap_or_default(),
            direction,
            link_type: IssueLinkType {
                id: l.link_type.id.unwrap_or_default(),
                name: l.link_type.name,
                source_to_target: l.link_type.outward,
                target_to_source: l.link_type.inward,
                directed: true,
            },
            issues,
        }
    }
}

/// Convert CreateIssue to Jira format.
/// When `jira_fields` is provided, custom field updates are resolved to Jira field IDs
/// and included in the request. Without it, only standard fields (priority, type, labels) are sent.
pub fn create_issue_to_jira(
    issue: &CreateIssue,
    jira_fields: &[JiraField],
) -> tracker_core::Result<CreateJiraIssue> {
    let description = issue
        .description
        .as_ref()
        .map(|d| markdown_to_adf_document(d));

    // Extract priority and issue type from custom fields in a single pass
    let mut priority = None;
    let mut issue_type_opt = None;

    for cf in &issue.custom_fields {
        if let CustomFieldUpdate::SingleEnum { name, value } = cf {
            if priority.is_none() && name.eq_ignore_ascii_case("priority") {
                priority = Some(PriorityId {
                    id: None,
                    name: Some(value.clone()),
                });
            } else if issue_type_opt.is_none()
                && (name.eq_ignore_ascii_case("type") || name.eq_ignore_ascii_case("issuetype"))
            {
                issue_type_opt = Some(value.clone());
            }
        }
    }

    let issue_type = issue_type_opt.unwrap_or_else(|| "Task".to_string());

    let extra = resolve_extra_fields(&issue.custom_fields, jira_fields, CREATE_HANDLED_FIELDS)?;

    Ok(CreateJiraIssue {
        fields: CreateJiraIssueFields {
            project: ProjectId {
                id: None,
                key: Some(issue.project_id.clone()),
            },
            summary: issue.summary.clone(),
            description,
            issuetype: IssueTypeId {
                id: None,
                name: Some(issue_type),
            },
            priority,
            labels: if issue.tags.is_empty() {
                None
            } else {
                Some(issue.tags.clone())
            },
            parent: issue.parent.as_ref().map(|key| ParentId {
                id: None,
                key: Some(key.clone()),
            }),
            extra,
        },
    })
}

/// Convert UpdateIssue to Jira format.
/// When `jira_fields` is provided, custom field updates are resolved to Jira field IDs
/// and included in the request. Without it, only standard fields (priority, labels) are sent.
pub fn update_issue_to_jira(
    update: &UpdateIssue,
    jira_fields: &[JiraField],
) -> tracker_core::Result<UpdateJiraIssue> {
    let description = update
        .description
        .as_ref()
        .map(|d| markdown_to_adf_document(d));

    let priority = update.custom_fields.iter().find_map(|cf| match cf {
        CustomFieldUpdate::SingleEnum { name, value } if name.eq_ignore_ascii_case("priority") => {
            Some(PriorityId {
                id: None,
                name: Some(value.clone()),
            })
        }
        _ => None,
    });

    let assignee = update.custom_fields.iter().find_map(|cf| match cf {
        CustomFieldUpdate::SingleUser { name, login } if name.eq_ignore_ascii_case("assignee") => {
            Some(AssigneeId {
                account_id: Some(login.clone()),
            })
        }
        _ => None,
    });

    let extra = resolve_extra_fields(&update.custom_fields, jira_fields, UPDATE_HANDLED_FIELDS)?;

    Ok(UpdateJiraIssue {
        fields: UpdateJiraIssueFields {
            summary: update.summary.clone(),
            description,
            priority,
            labels: if update.tags.is_empty() {
                None
            } else {
                Some(update.tags.clone())
            },
            parent: update.parent.as_ref().map(|key| ParentId {
                id: None,
                key: Some(key.clone()),
            }),
            assignee,
            extra,
        },
    })
}

/// Parse an Atlassian (Jira/Confluence) datetime string to chrono DateTime
///
/// Jira Cloud emits offsets without a colon (`2024-01-15T10:00:00.000+0000`),
/// which strict RFC 3339 parsing rejects, so fall back to a `%z`-based format.
pub(crate) fn parse_jira_datetime(dt: &Option<String>) -> Option<DateTime<Utc>> {
    dt.as_ref().and_then(|s| {
        chrono::DateTime::parse_from_rfc3339(s)
            .or_else(|_| chrono::DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z"))
            .ok()
            .map(|d| d.with_timezone(&Utc))
    })
}

/// Get standard Jira custom fields for a project
pub fn get_standard_custom_fields() -> Vec<ProjectCustomField> {
    vec![
        ProjectCustomField {
            id: "priority".to_string(),
            name: "Priority".to_string(),
            field_type: "enum[1]".to_string(),
            required: false,
            values: vec![
                "Highest".to_string(),
                "High".to_string(),
                "Medium".to_string(),
                "Low".to_string(),
                "Lowest".to_string(),
            ],
            state_values: vec![],
            values_complete: false,
        },
        ProjectCustomField {
            id: "assignee".to_string(),
            name: "Assignee".to_string(),
            field_type: "user[1]".to_string(),
            required: false,
            values: vec![], // Users are fetched separately
            state_values: vec![],
            values_complete: false,
        },
        ProjectCustomField {
            id: "components".to_string(),
            name: "Components".to_string(),
            field_type: "enum[*]".to_string(),
            required: false,
            values: vec![], // Per-project components are spliced in by the caller
            state_values: vec![],
            values_complete: false,
        },
        ProjectCustomField {
            id: "status".to_string(),
            name: "Status".to_string(),
            field_type: "state[1]".to_string(),
            required: true,
            values: vec![
                "To Do".to_string(),
                "In Progress".to_string(),
                "Done".to_string(),
            ],
            state_values: vec![
                StateValueInfo {
                    name: "To Do".to_string(),
                    is_resolved: false,
                    ordinal: 0,
                },
                StateValueInfo {
                    name: "In Progress".to_string(),
                    is_resolved: false,
                    ordinal: 1,
                },
                StateValueInfo {
                    name: "Done".to_string(),
                    is_resolved: true,
                    ordinal: 2,
                },
            ],
            values_complete: false,
        },
        ProjectCustomField {
            id: "issuetype".to_string(),
            name: "Type".to_string(),
            field_type: "enum[1]".to_string(),
            required: true,
            values: vec![
                "Task".to_string(),
                "Bug".to_string(),
                "Story".to_string(),
                "Epic".to_string(),
                "Subtask".to_string(),
            ],
            state_values: vec![],
            values_complete: false,
        },
        ProjectCustomField {
            id: "labels".to_string(),
            name: "Labels".to_string(),
            field_type: "enum[*]".to_string(),
            required: false,
            values: vec![], // Labels are created dynamically
            state_values: vec![],
            values_complete: false,
        },
    ]
}

/// Convert a JiraField to a tracker-core ProjectCustomField.
/// Maps Jira schema types to the internal type conventions used by the CLI.
pub fn jira_field_to_project_custom_field(field: &JiraField) -> ProjectCustomField {
    let field_type = match &field.schema {
        Some(schema) => match schema.field_type.as_str() {
            "number" => "number".to_string(),
            "string" => "string".to_string(),
            "user" => "user[1]".to_string(),
            "array" => match schema.items.as_deref() {
                Some("string") => "enum[*]".to_string(),
                Some("option") => "enum[*]".to_string(),
                Some("user") => "user[*]".to_string(),
                _ => "enum[*]".to_string(),
            },
            "option" => "enum[1]".to_string(),
            _ => schema.field_type.clone(),
        },
        None => "string".to_string(),
    };

    ProjectCustomField {
        id: field.id.clone(),
        name: field.name.clone(),
        field_type,
        required: false,
        values: vec![],
        state_values: vec![],
        values_complete: false,
    }
}

/// Merge standard (hardcoded) fields with instance-level fields from the API.
/// Standard fields take precedence since they include enum values.
pub fn merge_fields(
    standard: Vec<ProjectCustomField>,
    instance: Vec<ProjectCustomField>,
) -> Vec<ProjectCustomField> {
    let mut result = standard;
    for field in instance {
        if !result
            .iter()
            .any(|f| f.name.eq_ignore_ascii_case(&field.name))
        {
            result.push(field);
        }
    }
    result
}

/// Flatten per-issue-type statuses into a single ordered, deduplicated list
/// for the project's Status custom field.
pub fn flatten_project_statuses(
    per_issue_type: &[ProjectIssueTypeStatuses],
) -> (Vec<String>, Vec<StateValueInfo>) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut ordered: Vec<&ProjectStatus> = Vec::new();

    for group in per_issue_type {
        for st in &group.statuses {
            if seen.insert(st.id.clone()) {
                ordered.push(st);
            }
        }
    }

    let values = ordered.iter().map(|s| s.name.clone()).collect();
    let state_values = ordered
        .iter()
        .enumerate()
        .map(|(i, s)| StateValueInfo {
            name: s.name.clone(),
            is_resolved: s
                .status_category
                .as_ref()
                .map(|c| c.key == "done")
                .unwrap_or(false),
            ordinal: i as i32,
        })
        .collect();

    (values, state_values)
}

/// Find a field ID and schema by its name directly from the list of fields.
fn resolve_field_info<'a>(
    fields: &'a [JiraField],
    name: &str,
) -> Option<(&'a str, Option<&'a JiraFieldSchema>)> {
    // Standard field name aliases map to specific field IDs.
    let target_id = if name.eq_ignore_ascii_case("priority") {
        Some("priority")
    } else if name.eq_ignore_ascii_case("assignee") {
        Some("assignee")
    } else if name.eq_ignore_ascii_case("status") {
        Some("status")
    } else if name.eq_ignore_ascii_case("type") {
        Some("issuetype")
    } else if name.eq_ignore_ascii_case("labels") {
        Some("labels")
    } else {
        None
    };

    if let Some(id) = target_id {
        // Find by mapped ID to retrieve the schema if present.
        let schema = fields
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| f.schema.as_ref());
        return Some((id, schema));
    }

    // Custom field names can be localized, so compare with Unicode case folding.
    fields
        .iter()
        .find(|f| unicode_eq_ignore_case(&f.name, name))
        .map(|field| (field.id.as_str(), field.schema.as_ref()))
}

/// Convert a custom field value to the appropriate JSON representation
/// based on the field's Jira schema type.
fn custom_field_to_json(
    field_id: &str,
    value: &str,
    schema: Option<&JiraFieldSchema>,
) -> serde_json::Value {
    let text = || serde_json::Value::String(value.to_string());
    match schema.map(|s| s.field_type.as_str()) {
        Some("number") => json_number(value).unwrap_or_else(text),
        Some("option") => serde_json::json!({ "value": value }),
        // User pickers take Jira Cloud account IDs wrapped in an object.
        Some("user") => serde_json::json!({ "accountId": value }),
        Some("array") => {
            let items_type = schema.and_then(|s| s.items.as_deref());
            let items = value.split(',').map(str::trim).map(|v| match items_type {
                Some("option") => serde_json::json!({ "value": v }),
                // Multi-group pickers, components, and versions must be written
                // as an array of objects keyed by `name`. Jira rejects bare
                // strings with: "Operation value must be an array of ... objects".
                Some("group") | Some("component") | Some("version") => {
                    serde_json::json!({ "name": v })
                }
                Some("user") => serde_json::json!({ "accountId": v }),
                _ => serde_json::Value::String(v.to_string()),
            });
            serde_json::Value::Array(items.collect())
        }
        // Without a schema, guess from the value: numeric-looking values on
        // custom fields are most likely numbers (e.g. story points). A known
        // non-number type (string, date, ...) must never be coerced.
        None if field_id.starts_with("customfield_") => json_number(value).unwrap_or_else(text),
        _ => text(),
    }
}

/// Parse `value` as a JSON number. `None` when it is not a number, or is one
/// JSON cannot represent (NaN, infinity).
fn json_number(value: &str) -> Option<serde_json::Value> {
    let n = value.parse::<f64>().ok()?;
    serde_json::Number::from_f64(n).map(serde_json::Value::Number)
}

/// Field names that are handled by the strongly-typed JiraFields struct
/// (priority, assignee, labels, issuetype) OR by the /transitions endpoint
/// (status/state). They must never be forwarded as "extra" custom fields,
/// even if a Jira project defines a custom field with the same display name.
const RESERVED_FIELD_NAMES: &[&str] = &[
    "priority",
    "assignee",
    "status",
    "state", // alias used by CustomFieldUpdate::State
    "type",
    "issuetype",
    "labels",
];

/// System fields that arrive in the flattened `extra` map but carry no
/// user-meaningful value worth surfacing as a custom field (progress rollups,
/// worklog/vote/watch aggregates, internal bookkeeping). These are the only
/// fields the read projection is allowed to silently drop; everything else the
/// API returns is surfaced (typed when possible, `Unknown` otherwise).
const JIRA_NOISE_FIELDS: &[&str] = &[
    "aggregateprogress",
    "progress",
    "worklog",
    "votes",
    "watches",
    "workratio",
    "statuscategorychangedate",
    "lastViewed",
    "timespent",
    "aggregatetimespent",
    "aggregatetimeestimate",
    "aggregatetimeoriginalestimate",
    "statusCategory",
    "issuerestriction",
    "watchers",
];

fn is_reserved_field(name: &str) -> bool {
    RESERVED_FIELD_NAMES
        .iter()
        .any(|&r| r.eq_ignore_ascii_case(name))
}

/// How Jira's write path reads custom-field names. Validation uses these
/// rules, and [`is_status_update`] resolves names through the same aliases,
/// so a name validation places on Status reaches the /transitions endpoint.
// System fields are writable but not all listed, so names are only checked
// for a warning. Status is left to the API: it takes transition names as
// well as status names.
pub const FIELD_RULES: tracker_core::ValidationRules = tracker_core::ValidationRules {
    names_exhaustive: false,
    name_aliases: &[
        ("State", "Status"),
        ("Stage", "Status"),
        ("issuetype", "Type"),
    ],
    read_only_fields: &[],
};

/// Whether the update path sends `update` to the /transitions endpoint: a
/// state update, or one named Status or an alias of it in [`FIELD_RULES`],
/// whatever its type (`--field State=Done` arrives as a plain enum). As in
/// validation, a field's own name wins over an alias: a Jira field named
/// like a non-reserved alias (a custom "Stage") is that field. Status and
/// State are reserved and always mean the workflow status.
pub fn is_status_update(update: &CustomFieldUpdate, jira_fields: &[JiraField]) -> bool {
    if matches!(update, CustomFieldUpdate::State { .. }) {
        return true;
    }
    let name = update.name();
    let names_status = unicode_eq_ignore_case(name, "Status")
        || FIELD_RULES
            .alias_target(name)
            .is_some_and(|target| unicode_eq_ignore_case(target, "Status"));
    names_status
        && (is_reserved_field(name)
            || !jira_fields
                .iter()
                .any(|field| unicode_eq_ignore_case(&field.name, name)))
}

/// Reserved fields the create path consumes through the typed request struct;
/// dropping them from "extra" is expected and must stay silent.
const CREATE_HANDLED_FIELDS: &[&str] = &["priority", "type", "issuetype"];

/// Reserved fields the update path consumes through the typed request struct.
/// Status/state never reach `resolve_extra_fields` on this path: every
/// update [`is_status_update`] accepts, whatever its type, is partitioned
/// out upstream and routed to the /transitions endpoint.
const UPDATE_HANDLED_FIELDS: &[&str] = &["priority", "assignee"];

/// Warning for a reserved-name field that is about to be silently dropped, or
/// None when the caller's typed struct already carries it.
fn dropped_reserved_field_warning(name: &str, silently_handled: &[&str]) -> Option<String> {
    if silently_handled
        .iter()
        .any(|h| h.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let hint = if name.eq_ignore_ascii_case("status") || name.eq_ignore_ascii_case("state") {
        " Jira changes status through workflow transitions, not field edits: \
         use `issue update --state <value>` or `issue start`/`issue complete`."
    } else {
        ""
    };
    Some(format!(
        "Field '{}' was not applied: the Jira backend does not set it through field edits.{}",
        name, hint
    ))
}

/// Insert one resolved field update into `extra`, redirecting the estimate
/// fields into Jira's `timetracking` object.
fn insert_resolved_field(
    extra: &mut HashMap<String, serde_json::Value>,
    field_id: &str,
    value: &str,
    schema: Option<&JiraFieldSchema>,
) -> tracker_core::Result<()> {
    match field_id {
        "timeoriginalestimate" => {
            let entry = extra
                .entry("timetracking".into())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(map) = entry.as_object_mut() {
                map.insert(
                    "originalEstimate".into(),
                    serde_json::Value::String(value.into()),
                );
            }
        }
        "timeestimate" => {
            let entry = extra
                .entry("timetracking".into())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(map) = entry.as_object_mut() {
                map.insert(
                    "remainingEstimate".into(),
                    serde_json::Value::String(value.into()),
                );
            }
        }
        "timespent" | "timetracking" => {
            return Err(tracker_core::TrackerError::InvalidInput(
                "Time Spent and Time Tracking are read-only via --field. Use `track issue worklog add` for logged time, or `--field 'Original Estimate' / 'Remaining Estimate'` for estimates.".to_string(),
            ));
        }
        _ => {
            extra.insert(
                field_id.to_string(),
                custom_field_to_json(field_id, value, schema),
            );
        }
    }
    Ok(())
}

/// Resolve custom field updates to Jira extra fields using field metadata.
/// Returns a map of field_id → JSON value for fields not handled by the
/// standard struct. Reserved fields are skipped, with a warning unless
/// `silently_handled` names them; fields absent from `jira_fields` are skipped.
pub fn resolve_extra_fields(
    custom_fields: &[CustomFieldUpdate],
    jira_fields: &[JiraField],
    silently_handled: &[&str],
) -> tracker_core::Result<HashMap<String, serde_json::Value>> {
    let mut extra = HashMap::new();

    for cf in custom_fields {
        let name = cf.name();
        if is_reserved_field(name) {
            if let Some(msg) = dropped_reserved_field_warning(name, silently_handled) {
                eprintln!("Warning: {}", msg);
            }
            continue;
        }
        let Some((field_id, schema)) = resolve_field_info(jira_fields, name) else {
            continue;
        };

        match cf {
            CustomFieldUpdate::SingleEnum { value, .. }
            | CustomFieldUpdate::State { value, .. }
            | CustomFieldUpdate::SingleUser { login: value, .. } => {
                insert_resolved_field(&mut extra, field_id, value, schema)?;
            }
            CustomFieldUpdate::MultiEnum { values, .. } if values.is_empty() => {
                // An empty array clears the field. Jira needs [] for an
                // array/multi field and null for a scalar; detect it here,
                // before the lossy join(",") below (which would otherwise
                // collapse [] and [""] to the same single-element value).
                let cleared = match schema.map(|s| s.field_type.as_str()) {
                    Some("array") => serde_json::Value::Array(vec![]),
                    _ => serde_json::Value::Null,
                };
                extra.insert(field_id.to_string(), cleared);
            }
            CustomFieldUpdate::MultiEnum { values, .. } => {
                insert_resolved_field(&mut extra, field_id, &values.join(","), schema)?;
            }
        }
    }

    Ok(extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracker_core::{CreateIssue, UpdateIssue};

    /// Every name validation places on Status through [`FIELD_RULES`] is a
    /// status change on the write path, whatever the update's type.
    #[test]
    fn status_aliases_in_the_rules_are_status_updates() {
        let field = |id: &str, name: &str, custom: bool| JiraField {
            id: id.to_string(),
            name: name.to_string(),
            custom,
            schema: None,
        };
        // /field lists the system Status field and a custom "State" field.
        let jira_fields = vec![
            field("status", "Status", false),
            field("customfield_1", "State", true),
        ];
        let schema = get_standard_custom_fields();
        let single = |name: &str| CustomFieldUpdate::SingleEnum {
            name: name.to_string(),
            value: "Done".to_string(),
        };

        let mut names = vec!["Status", "status"];
        names.extend(
            FIELD_RULES
                .name_aliases
                .iter()
                .filter(|(_, target)| *target == "Status")
                .map(|(alias, _)| *alias),
        );
        for &(alias, target) in tracker_core::validation::STATE_FIELD_ALIASES {
            assert!(
                FIELD_RULES.name_aliases.contains(&(alias, target)),
                "{alias}"
            );
        }
        for name in names {
            let placed = tracker_core::validation::resolve_field(&FIELD_RULES, &schema, name)
                .map(|f| f.name.as_str());
            assert_eq!(placed, Some("Status"), "{name}");
            assert!(is_status_update(&single(name), &jira_fields), "{name}");
        }
        // Any state update is one, whatever its name.
        let state = CustomFieldUpdate::State {
            name: "Workflow".to_string(),
            value: "Done".to_string(),
        };
        assert!(is_status_update(&state, &[]));
        // A custom field named like a non-reserved alias is that field.
        assert!(!is_status_update(
            &single("Stage"),
            &[field("customfield_2", "Stage", true)]
        ));
        assert!(!is_status_update(&single("Priority"), &jira_fields));
    }

    #[test]
    fn create_issue_to_jira_maps_parent() {
        let issue = CreateIssue {
            project_id: "PROJ".to_string(),
            summary: "Child task".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
            parent: Some("PROJ-100".to_string()),
        };

        let jira = create_issue_to_jira(&issue, &[]).unwrap();
        let parent = jira.fields.parent.expect("parent should be set");
        assert_eq!(parent.key.as_deref(), Some("PROJ-100"));
        assert!(parent.id.is_none());
    }

    #[test]
    fn create_issue_to_jira_omits_parent_when_none() {
        let issue = CreateIssue {
            project_id: "PROJ".to_string(),
            summary: "Regular task".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
            parent: None,
        };

        let jira = create_issue_to_jira(&issue, &[]).unwrap();
        assert!(jira.fields.parent.is_none());
    }

    #[test]
    fn update_issue_to_jira_redirects_estimate_to_timetracking() {
        let update = UpdateIssue {
            custom_fields: vec![CustomFieldUpdate::SingleEnum {
                name: "Original Estimate".to_string(),
                value: "4h".to_string(),
            }],
            ..Default::default()
        };
        let fields = vec![JiraField {
            id: "timeoriginalestimate".to_string(),
            name: "Original Estimate".to_string(),
            custom: false,
            schema: None,
        }];
        let jira = update_issue_to_jira(&update, &fields).unwrap();
        let json = serde_json::to_value(&jira).unwrap();
        assert_eq!(json["fields"]["timetracking"]["originalEstimate"], "4h");
        assert!(json["fields"].get("timeoriginalestimate").is_none());
    }

    #[test]
    fn update_issue_to_jira_maps_parent() {
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![],
            tags: vec![],
            parent: Some("PROJ-200".to_string()),
        };

        let jira = update_issue_to_jira(&update, &[]).unwrap();
        let parent = jira.fields.parent.expect("parent should be set");
        assert_eq!(parent.key.as_deref(), Some("PROJ-200"));
    }

    #[test]
    fn update_issue_to_jira_parent_serializes_correctly() {
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![],
            tags: vec![],
            parent: Some("DS-100".to_string()),
        };

        let jira = update_issue_to_jira(&update, &[]).unwrap();
        let json = serde_json::to_value(&jira).unwrap();

        // parent.key should be present, parent.id should be omitted
        let parent = &json["fields"]["parent"];
        assert_eq!(parent["key"], "DS-100");
        assert!(parent.get("id").is_none() || parent["id"].is_null());
    }

    #[test]
    fn create_issue_resolves_custom_fields_to_jira_ids() {
        let issue = CreateIssue {
            project_id: "PROJ".to_string(),
            summary: "Test".to_string(),
            description: None,
            custom_fields: vec![CustomFieldUpdate::SingleEnum {
                name: "Story Points".to_string(),
                value: "5".to_string(),
            }],
            tags: vec![],
            parent: None,
        };

        let fields = vec![JiraField {
            id: "customfield_10016".to_string(),
            name: "Story Points".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "number".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let jira = create_issue_to_jira(&issue, &fields).unwrap();
        let json = serde_json::to_value(&jira).unwrap();
        assert_eq!(json["fields"]["customfield_10016"], 5.0);
    }

    #[test]
    fn update_issue_resolves_custom_fields_to_jira_ids() {
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![CustomFieldUpdate::SingleEnum {
                name: "Story Points".to_string(),
                value: "8".to_string(),
            }],
            tags: vec![],
            parent: None,
        };

        let fields = vec![JiraField {
            id: "customfield_10016".to_string(),
            name: "Story Points".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "number".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let jira = update_issue_to_jira(&update, &fields).unwrap();
        let json = serde_json::to_value(&jira).unwrap();
        assert_eq!(json["fields"]["customfield_10016"], 8.0);
    }

    #[test]
    fn custom_field_to_json_wraps_group_items_as_name_objects() {
        let schema = JiraFieldSchema {
            field_type: "array".to_string(),
            custom: None,
            items: Some("group".to_string()),
        };
        // Single group value.
        assert_eq!(
            custom_field_to_json("customfield_12954", "Group A", Some(&schema)),
            serde_json::json!([{ "name": "Group A" }])
        );
        // Comma-separated multi-group value (trimmed).
        assert_eq!(
            custom_field_to_json("customfield_12954", "Group A, Group B", Some(&schema)),
            serde_json::json!([{ "name": "Group A" }, { "name": "Group B" }])
        );
    }

    #[test]
    fn resolve_extra_fields_serializes_components_as_name_objects() {
        let custom_fields = vec![CustomFieldUpdate::MultiEnum {
            name: "Components".to_string(),
            values: vec!["clpp".to_string()],
        }];
        let jira_fields = vec![JiraField {
            id: "components".to_string(),
            name: "Components".to_string(),
            custom: false,
            schema: Some(JiraFieldSchema {
                field_type: "array".to_string(),
                custom: None,
                items: Some("component".to_string()),
            }),
        }];

        let extra = resolve_extra_fields(&custom_fields, &jira_fields, &[]).unwrap();
        assert_eq!(
            extra.get("components"),
            Some(&serde_json::json!([{ "name": "clpp" }]))
        );
    }

    #[test]
    fn resolve_extra_fields_serializes_multi_group_picker_as_name_objects() {
        let custom_fields = vec![CustomFieldUpdate::MultiEnum {
            name: "Partner".to_string(),
            values: vec!["Group A".to_string(), "Group B".to_string()],
        }];
        let jira_fields = vec![JiraField {
            id: "customfield_12954".to_string(),
            name: "Partner".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "array".to_string(),
                custom: None,
                items: Some("group".to_string()),
            }),
        }];

        let extra = resolve_extra_fields(&custom_fields, &jira_fields, &[]).unwrap();
        assert_eq!(
            extra["customfield_12954"],
            serde_json::json!([{ "name": "Group A" }, { "name": "Group B" }])
        );
    }

    #[test]
    fn resolve_extra_fields_clears_array_field_with_empty_values() {
        // An empty MultiEnum on an array field (e.g. a multi-group picker) must
        // serialize to [] so Jira clears it — not [{"name":""}].
        let custom_fields = vec![CustomFieldUpdate::MultiEnum {
            name: "Partner".to_string(),
            values: vec![],
        }];
        let jira_fields = vec![JiraField {
            id: "customfield_12954".to_string(),
            name: "Partner".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "array".to_string(),
                custom: None,
                items: Some("group".to_string()),
            }),
        }];

        let extra = resolve_extra_fields(&custom_fields, &jira_fields, &[]).unwrap();
        assert_eq!(extra["customfield_12954"], serde_json::json!([]));
    }

    #[test]
    fn resolve_extra_fields_clears_scalar_field_with_empty_values_as_null() {
        // An empty MultiEnum on a non-array (scalar) field clears via null,
        // which is how Jira empties a scalar custom field.
        let custom_fields = vec![CustomFieldUpdate::MultiEnum {
            name: "Single Select".to_string(),
            values: vec![],
        }];
        let jira_fields = vec![JiraField {
            id: "customfield_20001".to_string(),
            name: "Single Select".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "option".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let extra = resolve_extra_fields(&custom_fields, &jira_fields, &[]).unwrap();
        assert_eq!(extra["customfield_20001"], serde_json::Value::Null);
    }

    #[test]
    fn resolve_extra_fields_redirects_timetracking() {
        let custom_fields = vec![
            CustomFieldUpdate::SingleEnum {
                name: "Original Estimate".to_string(),
                value: "4h".to_string(),
            },
            CustomFieldUpdate::SingleEnum {
                name: "Remaining Estimate".to_string(),
                value: "2h".to_string(),
            },
        ];

        let jira_fields = vec![
            JiraField {
                id: "timeoriginalestimate".to_string(),
                name: "Original Estimate".to_string(),
                custom: false,
                schema: Some(JiraFieldSchema {
                    field_type: "number".to_string(),
                    custom: None,
                    items: None,
                }),
            },
            JiraField {
                id: "timeestimate".to_string(),
                name: "Remaining Estimate".to_string(),
                custom: false,
                schema: Some(JiraFieldSchema {
                    field_type: "number".to_string(),
                    custom: None,
                    items: None,
                }),
            },
        ];

        let extra =
            resolve_extra_fields(&custom_fields, &jira_fields, UPDATE_HANDLED_FIELDS).unwrap();

        assert!(!extra.contains_key("timeoriginalestimate"));
        assert!(!extra.contains_key("timeestimate"));
        assert!(extra.contains_key("timetracking"));

        let timetracking = extra.get("timetracking").unwrap();
        assert_eq!(timetracking["originalEstimate"], serde_json::json!("4h"));
        assert_eq!(timetracking["remainingEstimate"], serde_json::json!("2h"));
    }

    #[test]
    fn resolve_extra_fields_redirects_partial_timetracking() {
        let custom_fields = vec![CustomFieldUpdate::SingleEnum {
            name: "Original Estimate".to_string(),
            value: "4h".to_string(),
        }];

        let jira_fields = vec![JiraField {
            id: "timeoriginalestimate".to_string(),
            name: "Original Estimate".to_string(),
            custom: false,
            schema: Some(JiraFieldSchema {
                field_type: "number".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let extra =
            resolve_extra_fields(&custom_fields, &jira_fields, UPDATE_HANDLED_FIELDS).unwrap();

        assert!(!extra.contains_key("timeoriginalestimate"));
        assert!(extra.contains_key("timetracking"));

        let timetracking = extra.get("timetracking").unwrap();
        assert_eq!(timetracking["originalEstimate"], serde_json::json!("4h"));
        assert_eq!(timetracking.get("remainingEstimate"), None);
    }

    #[test]
    fn resolve_extra_fields_skips_standard_fields() {
        let custom_fields = vec![
            CustomFieldUpdate::SingleEnum {
                name: "Priority".to_string(),
                value: "High".to_string(),
            },
            CustomFieldUpdate::State {
                name: "State".to_string(),
                value: "Backlog".to_string(),
            },
            CustomFieldUpdate::SingleEnum {
                name: "Story Points".to_string(),
                value: "3".to_string(),
            },
        ];

        let jira_fields = vec![
            JiraField {
                id: "customfield_10016".to_string(),
                name: "Story Points".to_string(),
                custom: true,
                schema: Some(JiraFieldSchema {
                    field_type: "number".to_string(),
                    custom: None,
                    items: None,
                }),
            },
            JiraField {
                id: "customfield_11315".to_string(),
                name: "State".to_string(),
                custom: true,
                schema: Some(JiraFieldSchema {
                    field_type: "option".to_string(),
                    custom: None,
                    items: None,
                }),
            },
        ];

        let extra =
            resolve_extra_fields(&custom_fields, &jira_fields, UPDATE_HANDLED_FIELDS).unwrap();
        // Priority and State should be skipped (handled by struct/transitions),
        // Story Points should be resolved
        assert!(!extra.contains_key("priority"));
        assert!(!extra.contains_key("customfield_11315")); // "State" custom field should be skipped
        assert_eq!(extra["customfield_10016"], serde_json::json!(3.0));
    }

    #[test]
    fn resolve_extra_fields_matches_non_ascii_field_name_case_insensitively() {
        // Localized custom field names must resolve regardless of case, even
        // when the differing characters are non-ASCII (Ö vs ö).
        let custom_fields = vec![CustomFieldUpdate::SingleEnum {
            name: "GRÖßE".to_string(),
            value: "XL".to_string(),
        }];
        let jira_fields = vec![JiraField {
            id: "customfield_30001".to_string(),
            name: "Größe".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "option".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let extra = resolve_extra_fields(&custom_fields, &jira_fields, &[]).unwrap();
        assert_eq!(
            extra["customfield_30001"],
            serde_json::json!({ "value": "XL" })
        );
    }

    #[test]
    fn dropped_status_field_warns_on_update_with_transition_hint() {
        let msg = dropped_reserved_field_warning("Status", UPDATE_HANDLED_FIELDS)
            .expect("dropping a status field edit must warn");
        assert!(msg.contains("Status"));
        assert!(msg.contains("transition"));
        // "state" alias gets the same treatment, in any case
        assert!(dropped_reserved_field_warning("STATE", UPDATE_HANDLED_FIELDS).is_some());
    }

    #[test]
    fn typed_struct_fields_drop_silently_per_call_site() {
        // priority is consumed by the typed struct on both paths
        assert!(dropped_reserved_field_warning("Priority", UPDATE_HANDLED_FIELDS).is_none());
        assert!(dropped_reserved_field_warning("priority", CREATE_HANDLED_FIELDS).is_none());
        // assignee is consumed by the typed struct on update, but not yet at create
        assert!(dropped_reserved_field_warning("Assignee", UPDATE_HANDLED_FIELDS).is_none());
        assert!(dropped_reserved_field_warning("assignee", CREATE_HANDLED_FIELDS).is_some());
        // issue type is only consumed at create; dropping it from an update is a real loss
        assert!(dropped_reserved_field_warning("Type", CREATE_HANDLED_FIELDS).is_none());
        assert!(dropped_reserved_field_warning("issuetype", CREATE_HANDLED_FIELDS).is_none());
        assert!(dropped_reserved_field_warning("Type", UPDATE_HANDLED_FIELDS).is_some());
        // status can never be set through a field edit, even at create
        assert!(dropped_reserved_field_warning("status", CREATE_HANDLED_FIELDS).is_some());
    }

    #[test]
    fn update_issue_to_jira_maps_assignee_to_account_id() {
        let update = UpdateIssue {
            summary: None,
            description: None,
            tags: vec![],
            parent: None,
            custom_fields: vec![
                // A user field with another name must not be taken as the assignee
                CustomFieldUpdate::SingleUser {
                    name: "Reporter".to_string(),
                    login: "wrong-user".to_string(),
                },
                CustomFieldUpdate::SingleUser {
                    name: "Assignee".to_string(),
                    login: "608b11992911000071b5b0bd".to_string(),
                },
            ],
        };
        let jira_update = update_issue_to_jira(&update, &[]).expect("conversion should succeed");
        let assignee = jira_update
            .fields
            .assignee
            .expect("assignee should be set on the typed struct");
        assert_eq!(
            assignee.account_id.as_deref(),
            Some("608b11992911000071b5b0bd")
        );

        let only_reporter = UpdateIssue {
            custom_fields: update.custom_fields[..1].to_vec(),
            ..Default::default()
        };
        let jira_update = update_issue_to_jira(&only_reporter, &[]).unwrap();
        assert!(jira_update.fields.assignee.is_none());
        assert!(jira_update.fields.priority.is_none());
    }

    #[test]
    fn jira_field_to_core_maps_types_correctly() {
        let number_field = JiraField {
            id: "customfield_10016".to_string(),
            name: "Story Points".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "number".to_string(),
                custom: None,
                items: None,
            }),
        };
        let core = jira_field_to_project_custom_field(&number_field);
        assert_eq!(core.id, "customfield_10016");
        assert_eq!(core.name, "Story Points");
        assert_eq!(core.field_type, "number");

        let option_field = JiraField {
            id: "customfield_10020".to_string(),
            name: "Sprint".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "array".to_string(),
                custom: None,
                items: Some("string".to_string()),
            }),
        };
        let core = jira_field_to_project_custom_field(&option_field);
        assert_eq!(core.field_type, "enum[*]");
    }

    #[test]
    fn merge_fields_deduplicates_by_name() {
        let standard = get_standard_custom_fields();
        let instance = vec![
            ProjectCustomField {
                id: "priority".to_string(),
                name: "Priority".to_string(), // duplicate
                field_type: "option".to_string(),
                required: false,
                values: vec![],
                state_values: vec![],
                values_complete: false,
            },
            ProjectCustomField {
                id: "customfield_10016".to_string(),
                name: "Story Points".to_string(), // new
                field_type: "number".to_string(),
                required: false,
                values: vec![],
                state_values: vec![],
                values_complete: false,
            },
        ];
        let merged = merge_fields(standard, instance);
        // Should have standard 5 + Story Points = 6
        let sp_count = merged.iter().filter(|f| f.name == "Story Points").count();
        assert_eq!(sp_count, 1);
        let priority_count = merged.iter().filter(|f| f.name == "Priority").count();
        assert_eq!(priority_count, 1);
        // Priority should retain the standard version (with enum values)
        let priority = merged.iter().find(|f| f.name == "Priority").unwrap();
        assert!(!priority.values.is_empty());
    }

    #[test]
    fn flatten_project_statuses_dedupes_by_id() {
        let groups = vec![
            ProjectIssueTypeStatuses {
                id: "10001".to_string(),
                name: "Task".to_string(),
                statuses: vec![
                    ProjectStatus {
                        id: "1".to_string(),
                        name: "Open".to_string(),
                        status_category: None,
                    },
                    ProjectStatus {
                        id: "3".to_string(),
                        name: "In Progress".to_string(),
                        status_category: None,
                    },
                ],
            },
            ProjectIssueTypeStatuses {
                id: "10002".to_string(),
                name: "Bug".to_string(),
                statuses: vec![
                    ProjectStatus {
                        id: "1".to_string(),
                        name: "Open".to_string(),
                        status_category: None,
                    },
                    ProjectStatus {
                        id: "10003".to_string(),
                        name: "Closed".to_string(),
                        status_category: Some(StatusCategory {
                            key: "done".to_string(),
                            name: "Done".to_string(),
                        }),
                    },
                ],
            },
        ];

        let (values, state_values) = flatten_project_statuses(&groups);
        assert_eq!(values, vec!["Open", "In Progress", "Closed"]);
        assert_eq!(state_values.len(), 3);
        assert!(state_values[2].is_resolved); // Closed should be resolved
        assert_eq!(state_values[2].name, "Closed");
    }

    // ==================== jira_issue_to_core tests ====================

    /// Helper to build a minimal JiraIssue for conversion tests
    fn mock_jira_issue_for_conversion(
        extra: std::collections::HashMap<String, serde_json::Value>,
    ) -> JiraIssue {
        JiraIssue {
            id: "10001".to_string(),
            key: "TEST-1".to_string(),
            self_url: None,
            fields: JiraIssueFields {
                summary: "Test issue".to_string(),
                description: None,
                status: JiraStatus {
                    id: Some("1".to_string()),
                    name: "Open".to_string(),
                    status_category: Some(JiraStatusCategory {
                        key: "new".to_string(),
                        name: Some("To Do".to_string()),
                    }),
                },
                priority: Some(JiraPriority {
                    id: Some("3".to_string()),
                    name: "Medium".to_string(),
                }),
                issuetype: JiraIssueType {
                    id: Some("10001".to_string()),
                    name: "Task".to_string(),
                    subtask: false,
                },
                project: JiraProjectRef {
                    id: "10000".to_string(),
                    key: "TEST".to_string(),
                    name: Some("Test".to_string()),
                    self_url: None,
                },
                assignee: None,
                reporter: None,
                labels: vec![],
                components: vec![],
                created: Some("2024-01-15T10:00:00.000+0000".to_string()),
                updated: Some("2024-01-15T12:00:00.000+0000".to_string()),
                resolution_date: None,
                subtasks: vec![],
                parent: None,
                issuelinks: vec![],
                attachment: vec![],
                comment: None,
                extra,
            },
        }
    }

    #[test]
    fn jira_issue_to_core_maps_standard_fields() {
        let issue = mock_jira_issue_for_conversion(Default::default());
        let core = jira_issue_to_core(issue, &[]);

        assert_eq!(core.id, "10001");
        assert_eq!(core.id_readable, "TEST-1");
        assert_eq!(core.summary, "Test issue");

        // Standard 4 custom fields should be present
        let status = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::State { name, .. } if name == "Status"))
            .unwrap();
        assert!(
            matches!(status, CustomField::State { value: Some(v), is_resolved: false, .. } if v == "Open")
        );

        let priority = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::SingleEnum { name, .. } if name == "Priority"))
            .unwrap();
        assert!(
            matches!(priority, CustomField::SingleEnum { value: Some(v), .. } if v == "Medium")
        );

        // Real dates from the fixture, not marshal time (regression for the
        // strict-RFC3339 bug that stamped every issue with Utc::now())
        use chrono::TimeZone;
        assert_eq!(
            core.created,
            Utc.with_ymd_and_hms(2024, 1, 15, 10, 0, 0).unwrap()
        );
        assert_eq!(
            core.updated,
            Utc.with_ymd_and_hms(2024, 1, 15, 12, 0, 0).unwrap()
        );
        assert_eq!(core.resolved, None);
    }

    #[test]
    fn jira_issue_to_core_maps_components() {
        let mut issue = mock_jira_issue_for_conversion(Default::default());
        issue.fields.components = vec![
            JiraComponent {
                id: Some("10001".to_string()),
                name: "Rendering".to_string(),
            },
            JiraComponent {
                id: Some("10002".to_string()),
                name: "Audio".to_string(),
            },
        ];

        let core = jira_issue_to_core(issue, &[]);

        let components = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::MultiEnum { name, .. } if name == "Components"))
            .expect("Components custom field should be present");
        assert!(
            matches!(components, CustomField::MultiEnum { values, .. } if values == &["Rendering".to_string(), "Audio".to_string()])
        );
    }

    #[test]
    fn jira_issue_to_core_omits_components_when_empty() {
        let issue = mock_jira_issue_for_conversion(Default::default());
        let core = jira_issue_to_core(issue, &[]);

        // No empty Components entry should be emitted when the issue has none.
        assert!(
            !core
                .custom_fields
                .iter()
                .any(|f| matches!(f, CustomField::MultiEnum { name, .. } if name == "Components"))
        );
    }

    #[test]
    fn jira_issue_to_core_maps_resolution_date() {
        use chrono::TimeZone;
        let mut issue = mock_jira_issue_for_conversion(Default::default());
        issue.fields.resolution_date = Some("2024-02-01T08:30:00.000+0000".to_string());

        let core = jira_issue_to_core(issue, &[]);
        assert_eq!(
            core.resolved,
            Some(Utc.with_ymd_and_hms(2024, 2, 1, 8, 30, 0).unwrap())
        );
    }

    #[test]
    fn parse_jira_datetime_handles_jira_cloud_offsets() {
        use chrono::TimeZone;
        // Jira Cloud emits colon-less offsets, which strict RFC 3339 rejects
        assert_eq!(
            parse_jira_datetime(&Some("2024-01-15T10:00:00.000+0000".to_string())),
            Some(Utc.with_ymd_and_hms(2024, 1, 15, 10, 0, 0).unwrap())
        );
        assert_eq!(
            parse_jira_datetime(&Some("2024-01-15T10:00:00.000-0500".to_string())),
            Some(Utc.with_ymd_and_hms(2024, 1, 15, 15, 0, 0).unwrap())
        );
    }

    #[test]
    fn parse_jira_datetime_handles_rfc3339() {
        use chrono::TimeZone;
        assert_eq!(
            parse_jira_datetime(&Some("2024-01-15T10:00:00Z".to_string())),
            Some(Utc.with_ymd_and_hms(2024, 1, 15, 10, 0, 0).unwrap())
        );
        assert_eq!(
            parse_jira_datetime(&Some("2024-01-15T10:00:00.000+00:00".to_string())),
            Some(Utc.with_ymd_and_hms(2024, 1, 15, 10, 0, 0).unwrap())
        );
    }

    #[test]
    fn parse_jira_datetime_rejects_invalid() {
        assert_eq!(parse_jira_datetime(&Some("not a date".to_string())), None);
        assert_eq!(parse_jira_datetime(&None), None);
    }

    #[test]
    fn jira_issue_to_core_maps_number_field_with_metadata() {
        let mut extra = std::collections::HashMap::new();
        extra.insert("customfield_10016".to_string(), serde_json::json!(5.0));

        let fields = vec![JiraField {
            id: "customfield_10016".to_string(),
            name: "Story Points".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "number".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &fields);

        let sp = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::Text { name, .. } if name == "Story Points"))
            .unwrap();
        assert!(matches!(sp, CustomField::Text { value: Some(v), .. } if v == "5"));
    }

    #[test]
    fn jira_issue_to_core_maps_option_field_with_metadata() {
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "customfield_11000".to_string(),
            serde_json::json!({"self": "https://...", "value": "Option A", "id": "10100"}),
        );

        let fields = vec![JiraField {
            id: "customfield_11000".to_string(),
            name: "Severity".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "option".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &fields);

        let severity = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::SingleEnum { name, .. } if name == "Severity"))
            .unwrap();
        assert!(
            matches!(severity, CustomField::SingleEnum { value: Some(v), .. } if v == "Option A")
        );
    }

    #[test]
    fn jira_issue_to_core_maps_user_field_with_metadata() {
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "customfield_12000".to_string(),
            serde_json::json!({
                "accountId": "abc123",
                "displayName": "Jane Doe"
            }),
        );

        let fields = vec![JiraField {
            id: "customfield_12000".to_string(),
            name: "Reviewer".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "user".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &fields);

        let reviewer = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::SingleUser { name, .. } if name == "Reviewer"))
            .unwrap();
        assert!(matches!(
            reviewer,
            CustomField::SingleUser {
                login: Some(l),
                display_name: Some(dn),
                ..
            } if l == "abc123" && dn == "Jane Doe"
        ));
    }

    #[test]
    fn jira_issue_to_core_maps_array_field_single_display_key() {
        // An array of single-display-key option objects collapses to a
        // MultiEnum of display strings (each item carries only one of the
        // recognized display keys, so nothing is lost).
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "customfield_10030".to_string(),
            serde_json::json!([{"value": "Red"}, {"value": "Green"}]),
        );

        let fields = vec![JiraField {
            id: "customfield_10030".to_string(),
            name: "Colors".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "array".to_string(),
                custom: None,
                items: Some("option".to_string()),
            }),
        }];

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &fields);

        let colors = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::MultiEnum { name, .. } if name == "Colors"))
            .unwrap();
        assert!(
            matches!(colors, CustomField::MultiEnum { values, .. } if values == &["Red", "Green"])
        );
    }

    #[test]
    fn jira_issue_to_core_maps_plain_string_array() {
        // Plain string arrays stay MultiEnum.
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "customfield_10031".to_string(),
            serde_json::json!(["alpha", "beta"]),
        );

        let fields = vec![JiraField {
            id: "customfield_10031".to_string(),
            name: "Tags".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "array".to_string(),
                custom: None,
                items: Some("string".to_string()),
            }),
        }];

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &fields);

        let tags = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::MultiEnum { name, .. } if name == "Tags"))
            .unwrap();
        assert!(
            matches!(tags, CustomField::MultiEnum { values, .. } if values == &["alpha", "beta"])
        );
    }

    #[test]
    fn jira_issue_to_core_skips_null_custom_fields() {
        let mut extra = std::collections::HashMap::new();
        extra.insert("customfield_10016".to_string(), serde_json::Value::Null);
        extra.insert("customfield_10017".to_string(), serde_json::json!(3.0));

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &[]);

        // Should not have a field for the null value
        assert!(
            !core.custom_fields.iter().any(
                |f| matches!(f, CustomField::Text { name, .. } if name == "customfield_10016")
            )
        );
        // Should have the non-null field
        assert!(
            core.custom_fields.iter().any(
                |f| matches!(f, CustomField::Text { name, .. } if name == "customfield_10017")
            )
        );
    }

    #[test]
    fn jira_issue_to_core_skips_empty_array_fields() {
        let mut extra = std::collections::HashMap::new();
        extra.insert("customfield_10020".to_string(), serde_json::json!([]));

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &[]);

        assert!(!core.custom_fields.iter().any(
            |f| matches!(f, CustomField::MultiEnum { name, .. } if name == "customfield_10020")
        ));
    }

    #[test]
    fn jira_issue_to_core_heuristic_fallback_without_metadata() {
        let mut extra = std::collections::HashMap::new();
        // Number without schema
        extra.insert("customfield_10016".to_string(), serde_json::json!(8.0));
        // Object with "value" key → SingleEnum
        extra.insert(
            "customfield_11000".to_string(),
            serde_json::json!({"value": "High"}),
        );
        // Object with "displayName" → SingleUser
        extra.insert(
            "customfield_12000".to_string(),
            serde_json::json!({"accountId": "usr1", "displayName": "Bob"}),
        );
        // String
        extra.insert(
            "customfield_13000".to_string(),
            serde_json::json!("free text"),
        );

        let issue = mock_jira_issue_for_conversion(extra);
        // No metadata — empty slice
        let core = jira_issue_to_core(issue, &[]);

        // Number → Text with "8"
        assert!(core.custom_fields.iter().any(
            |f| matches!(f, CustomField::Text { name, value: Some(v) } if name == "customfield_10016" && v == "8")
        ));
        // Object with "value" → SingleEnum
        assert!(core.custom_fields.iter().any(
            |f| matches!(f, CustomField::SingleEnum { name, value: Some(v) } if name == "customfield_11000" && v == "High")
        ));
        // Object with "displayName" → SingleUser
        assert!(core.custom_fields.iter().any(
            |f| matches!(f, CustomField::SingleUser { name, login: Some(l), display_name: Some(dn) } if name == "customfield_12000" && l == "usr1" && dn == "Bob")
        ));
        // String → Text
        assert!(core.custom_fields.iter().any(
            |f| matches!(f, CustomField::Text { name, value: Some(v) } if name == "customfield_13000" && v == "free text")
        ));
    }

    #[test]
    fn jira_issue_to_core_surfaces_system_extra_fields() {
        let mut extra = std::collections::HashMap::new();
        // A meaningful system field (not on the noise denylist) must now be
        // surfaced rather than silently dropped.
        extra.insert("environment".to_string(), serde_json::json!("Production"));
        // A denylisted noise field must NOT be surfaced.
        extra.insert("workratio".to_string(), serde_json::json!(42));
        extra.insert("customfield_10016".to_string(), serde_json::json!(5.0));

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &[]);

        // "environment" IS surfaced as Text "Production".
        assert!(core.custom_fields.iter().any(
            |f| matches!(f, CustomField::Text { name, value: Some(v) } if name == "environment" && v == "Production")
        ));
        // "workratio" (noise) is NOT surfaced under any variant.
        assert!(!core.custom_fields.iter().any(|f| matches!(
            f,
            CustomField::Text { name, .. }
                | CustomField::SingleEnum { name, .. }
                | CustomField::Unknown { name, .. }
            if name == "workratio"
        )));
        // customfield_ should still be present.
        assert!(
            core.custom_fields.iter().any(
                |f| matches!(f, CustomField::Text { name, .. } if name == "customfield_10016")
            )
        );
    }

    #[test]
    fn jira_issue_to_core_renders_adf_custom_field_as_text() {
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "customfield_14000".to_string(),
            serde_json::json!({
                "type": "doc",
                "version": 1,
                "content": [
                    {
                        "type": "paragraph",
                        "content": [
                            { "type": "text", "text": "Hello rich text" }
                        ]
                    }
                ]
            }),
        );

        let fields = vec![JiraField {
            id: "customfield_14000".to_string(),
            name: "Notes".to_string(),
            custom: true,
            schema: None,
        }];

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &fields);

        let notes = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::Text { name, .. } if name == "Notes"))
            .expect("ADF rich-text field should be surfaced as Text");
        assert!(
            matches!(notes, CustomField::Text { value: Some(v), .. } if v.contains("Hello rich text"))
        );
    }

    #[test]
    fn jira_issue_to_core_renders_adf_field_with_string_schema_as_text() {
        // Rich-text custom fields report schema type "string" but return an ADF
        // object value. The ADF gate must fire regardless of the declared schema
        // (regression for the schema-present path).
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "customfield_14001".to_string(),
            serde_json::json!({
                "type": "doc",
                "version": 1,
                "content": [
                    { "type": "paragraph", "content": [ { "type": "text", "text": "Repro steps here" } ] }
                ]
            }),
        );

        let fields = vec![JiraField {
            id: "customfield_14001".to_string(),
            name: "Repro Steps".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "string".to_string(),
                custom: None,
                items: None,
            }),
        }];

        let core = jira_issue_to_core(mock_jira_issue_for_conversion(extra), &fields);
        let repro = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::Text { name, .. } if name == "Repro Steps"))
            .expect("ADF field with string schema should still render as Text");
        assert!(
            matches!(repro, CustomField::Text { value: Some(v), .. } if v.contains("Repro steps here"))
        );
    }

    #[test]
    fn jira_issue_to_core_preserves_object_array_losslessly() {
        let raw = serde_json::json!([{"id": 1, "state": "active", "name": "Sprint 1"}]);
        let mut extra = std::collections::HashMap::new();
        extra.insert("customfield_10020".to_string(), raw.clone());

        let fields = vec![JiraField {
            id: "customfield_10020".to_string(),
            name: "Sprint".to_string(),
            custom: true,
            schema: Some(JiraFieldSchema {
                field_type: "array".to_string(),
                custom: None,
                items: Some("json".to_string()),
            }),
        }];

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &fields);

        // The array items carry sub-fields (state) beyond a single display key,
        // so the whole array is preserved as Unknown rather than collapsed to a
        // lossy MultiEnum of display strings.
        let sprint = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::Unknown { name, .. } if name == "Sprint"))
            .expect("object array should be preserved as Unknown");
        assert!(matches!(sprint, CustomField::Unknown { value: Some(v), .. } if v == &raw));
        // It must NOT have been collapsed to a MultiEnum.
        assert!(
            !core
                .custom_fields
                .iter()
                .any(|f| matches!(f, CustomField::MultiEnum { name, .. } if name == "Sprint"))
        );
    }

    #[test]
    fn jira_issue_to_core_surfaces_reporter() {
        let mut issue = mock_jira_issue_for_conversion(Default::default());
        issue.fields.reporter = Some(JiraUser {
            account_id: Some("rep-1".to_string()),
            display_name: Some("Rita Reporter".to_string()),
            email_address: None,
            active: true,
            self_url: None,
        });

        let core = jira_issue_to_core(issue, &[]);

        let reporter = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::SingleUser { name, .. } if name == "Reporter"))
            .expect("Reporter should be surfaced as SingleUser");
        assert!(matches!(
            reporter,
            CustomField::SingleUser {
                login: Some(l),
                display_name: Some(dn),
                ..
            } if l == "rep-1" && dn == "Rita Reporter"
        ));
    }

    #[test]
    fn jira_issue_to_core_dedupes_time_estimates() {
        // The timetracking object carries BOTH estimates, and the scalar keys
        // also populate the same names. Each estimate name must be emitted
        // exactly once, sourced from the authoritative timetracking object.
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "timetracking".to_string(),
            serde_json::json!({
                "originalEstimate": "4h",
                "remainingEstimate": "2h"
            }),
        );
        extra.insert("timeoriginalestimate".to_string(), serde_json::json!(14400));
        extra.insert("timeestimate".to_string(), serde_json::json!(7200));

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &[]);

        let original_count = core
            .custom_fields
            .iter()
            .filter(|f| matches!(f, CustomField::Text { name, .. } if name == "Original Estimate"))
            .count();
        let remaining_count = core
            .custom_fields
            .iter()
            .filter(|f| matches!(f, CustomField::Text { name, .. } if name == "Remaining Estimate"))
            .count();
        assert_eq!(original_count, 1, "Original Estimate must be emitted once");
        assert_eq!(
            remaining_count, 1,
            "Remaining Estimate must be emitted once"
        );

        // The timetracking object is authoritative, so the textual "4h"/"2h"
        // win over the raw scalar seconds.
        let original = core
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::Text { name, .. } if name == "Original Estimate"))
            .unwrap();
        assert!(matches!(original, CustomField::Text { value: Some(v), .. } if v == "4h"));
    }

    #[test]
    fn jira_issue_to_core_emits_scalar_estimate_when_timetracking_absent() {
        // A scalar estimate the timetracking object did NOT cover still emits
        // exactly once.
        let mut extra = std::collections::HashMap::new();
        extra.insert("timeoriginalestimate".to_string(), serde_json::json!("8h"));

        let issue = mock_jira_issue_for_conversion(extra);
        let core = jira_issue_to_core(issue, &[]);

        let count = core
            .custom_fields
            .iter()
            .filter(|f| matches!(f, CustomField::Text { name, .. } if name == "Original Estimate"))
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn format_number_strips_trailing_zero() {
        assert_eq!(
            format_number(&serde_json::Number::from_f64(5.0).unwrap()),
            "5"
        );
        assert_eq!(
            format_number(&serde_json::Number::from_f64(3.5).unwrap()),
            "3.5"
        );
        assert_eq!(format_number(&serde_json::Number::from(42)), "42");
    }

    #[test]
    fn jira_changelog_maps_items_newest_first() {
        let page: JiraChangelogPage = serde_json::from_value(serde_json::json!({
            "startAt": 0,
            "maxResults": 100,
            "total": 2,
            "isLast": true,
            "values": [
                {
                    "id": "1",
                    "author": { "accountId": "acc-1", "displayName": "Alice" },
                    "created": "2024-01-10T09:00:00.000+0000",
                    "items": [
                        { "field": "status", "fromString": "To Do", "toString": "In Progress" }
                    ]
                },
                {
                    "id": "2",
                    "author": { "accountId": "acc-2", "displayName": "Bob" },
                    "created": "2024-01-15T14:30:00.000+0000",
                    "items": [
                        { "field": "assignee", "fromString": null, "toString": "Alice" },
                        { "field": "priority", "fromString": "Medium", "toString": "High" }
                    ]
                }
            ]
        }))
        .unwrap();

        let events = jira_changelog_to_history_events(page.values);

        // Two entries, one with two items => three events.
        assert_eq!(events.len(), 3);

        // Newest entry (2024-01-15) sorts first; its two items preserve order.
        assert_eq!(events[0].field, "assignee");
        assert_eq!(events[0].from, None); // null fromString -> None
        assert_eq!(events[0].to.as_deref(), Some("Alice"));
        assert_eq!(
            events[0].author.as_ref().and_then(|a| a.name.as_deref()),
            Some("Bob")
        );
        assert_eq!(
            events[0].author.as_ref().map(|a| a.login.as_str()),
            Some("acc-2")
        );
        assert_eq!(events[1].field, "priority");

        // Oldest entry sorts last.
        assert_eq!(events[2].field, "status");
        assert_eq!(events[2].from.as_deref(), Some("To Do"));
        assert_eq!(events[2].to.as_deref(), Some("In Progress"));
    }

    #[test]
    fn jira_changelog_canonicalizes_state_field() {
        // A backend that names the field "State" should fold onto "status" so
        // `--field status` is portable.
        let page: JiraChangelogPage = serde_json::from_value(serde_json::json!({
            "values": [
                {
                    "created": "2024-02-01T00:00:00.000+0000",
                    "items": [{ "field": "State", "fromString": "Open", "toString": "Closed" }]
                }
            ]
        }))
        .unwrap();

        let events = jira_changelog_to_history_events(page.values);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field, "status");
    }

    #[test]
    fn jira_changelog_skips_unparseable_timestamp() {
        let page: JiraChangelogPage = serde_json::from_value(serde_json::json!({
            "values": [
                {
                    "created": null,
                    "items": [{ "field": "status", "toString": "Done" }]
                },
                {
                    "created": "2024-03-01T12:00:00.000+0000",
                    "items": [{ "field": "status", "toString": "Done" }]
                }
            ]
        }))
        .unwrap();

        let events = jira_changelog_to_history_events(page.values);
        // The entry with no timestamp is dropped rather than fabricated.
        assert_eq!(events.len(), 1);
    }

    fn schema(field_type: &str, items: Option<&str>) -> JiraFieldSchema {
        JiraFieldSchema {
            field_type: field_type.to_string(),
            custom: None,
            items: items.map(String::from),
        }
    }

    #[test]
    fn custom_field_to_json_keeps_numeric_looking_text_as_string() {
        let string_schema = schema("string", None);
        assert_eq!(
            custom_field_to_json("customfield_10100", "00123", Some(&string_schema)),
            serde_json::json!("00123")
        );
        // Without a schema the value shape is the only hint, so numbers stay numbers.
        assert_eq!(
            custom_field_to_json("customfield_10100", "5", None),
            serde_json::json!(5.0)
        );
    }

    #[test]
    fn custom_field_to_json_sends_non_finite_numbers_as_text() {
        let number_schema = schema("number", None);
        for value in ["NaN", "inf", "-infinity"] {
            assert_eq!(
                custom_field_to_json("customfield_10016", value, Some(&number_schema)),
                serde_json::json!(value)
            );
            assert_eq!(
                custom_field_to_json("customfield_10016", value, None),
                serde_json::json!(value)
            );
        }
    }

    #[test]
    fn custom_field_to_json_wraps_user_pickers_as_account_ids() {
        assert_eq!(
            custom_field_to_json("customfield_10200", "5b10ac8d", Some(&schema("user", None))),
            serde_json::json!({ "accountId": "5b10ac8d" })
        );
        assert_eq!(
            custom_field_to_json(
                "customfield_10201",
                "5b10ac8d, 6c21bd9e",
                Some(&schema("array", Some("user")))
            ),
            serde_json::json!([{ "accountId": "5b10ac8d" }, { "accountId": "6c21bd9e" }])
        );
    }

    #[test]
    fn issue_link_direction_uses_cli_casing() {
        let link = |outward: bool| -> IssueLink {
            let issue_ref = JiraIssueRef {
                id: "10002".to_string(),
                key: "PROJ-2".to_string(),
                self_url: None,
                fields: None,
            };
            JiraIssueLink {
                id: Some("1".to_string()),
                link_type: JiraIssueLinkType {
                    id: None,
                    name: "Blocks".to_string(),
                    inward: Some("is blocked by".to_string()),
                    outward: Some("blocks".to_string()),
                },
                inward_issue: (!outward).then(|| issue_ref.clone()),
                outward_issue: outward.then_some(issue_ref),
            }
            .into()
        };

        assert_eq!(link(true).direction.as_deref(), Some("OUTWARD"));
        assert_eq!(link(false).direction.as_deref(), Some("INWARD"));
    }
}

#[cfg(test)]
mod resolve_field_info_tests {
    use super::*;

    #[test]
    fn resolve_field_info_keeps_first_duplicate() {
        let fields = vec![
            JiraField {
                id: "customfield_100".to_string(),
                name: "Duplicate Field".to_string(),
                custom: true,
                schema: Some(JiraFieldSchema {
                    field_type: "string".to_string(),
                    custom: None,
                    items: None,
                }),
            },
            JiraField {
                id: "customfield_101".to_string(),
                name: "Duplicate Field".to_string(),
                custom: true,
                schema: Some(JiraFieldSchema {
                    field_type: "number".to_string(),
                    custom: None,
                    items: None,
                }),
            },
        ];

        let result = resolve_field_info(&fields, "Duplicate Field");
        let (id, _) = result.expect("Should resolve the duplicate field");
        assert_eq!(id, "customfield_100");
    }
}
