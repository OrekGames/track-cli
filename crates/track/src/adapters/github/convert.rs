//! Private GitHub REST wire models and pure conversions into canonical v3.0 domain types.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{
    ActorRef, AssigneeFilter, AttributeValue, Comment, CreateWorkItem, DomainError, DomainResult,
    FIELD_STATUS, FieldSchemaDef, FieldValueType, FilterSpec, HistoryEvent, LabelRef, Project,
    ProjectRef, ProjectSchema, QueryInput, SortOrder, StageCategory, StatusSchemaDef,
    TransitionTarget, WorkItem, WorkflowStatus,
};

// ============================================================================
// Private Wire Models
// ============================================================================

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct GitHubUser {
    pub login: String,
    pub id: u64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct GitHubLabel {
    pub id: u64,
    pub name: String,
    /// Hex color without `#` prefix (e.g. `"fc2929"`).
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct CreateGitHubLabel {
    pub name: String,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct UpdateGitHubLabel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct GitHubMilestone {
    pub id: u64,
    pub number: u64,
    pub title: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct GitHubIssueType {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct GitHubPullRequest {
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct GitHubIssue {
    pub id: u64,
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    pub state: String,
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub parent_issue_url: Option<String>,
    #[serde(default, rename = "type")]
    pub issue_type: Option<GitHubIssueType>,
    #[serde(default)]
    pub labels: Vec<GitHubLabel>,
    #[serde(default)]
    pub assignee: Option<GitHubUser>,
    #[serde(default)]
    pub assignees: Vec<GitHubUser>,
    #[serde(default)]
    pub milestone: Option<GitHubMilestone>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub closed_at: Option<String>,
    #[serde(default)]
    pub user: Option<GitHubUser>,
    #[serde(default)]
    pub pull_request: Option<GitHubPullRequest>,
    /// Unmatched GitHub fields surfaced into `WorkItem.attributes` minus noise URLs.
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

impl GitHubIssue {
    pub fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GitHubSubIssue {
    pub id: u64,
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub repository_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GitHubSearchResult {
    pub total_count: u64,
    pub items: Vec<GitHubIssue>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct CreateGitHubIssue {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct UpdateGitHubIssue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<String>>,
    /// `None` = omit; `Some(None)` = send explicit `null` to clear; `Some(Some(n))` = set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<Option<u64>>,
}

impl UpdateGitHubIssue {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.body.is_none()
            && self.state.is_none()
            && self.state_reason.is_none()
            && self.labels.is_none()
            && self.assignees.is_none()
            && self.milestone.is_none()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GitHubComment {
    pub id: u64,
    pub body: String,
    #[serde(default)]
    pub user: Option<GitHubUser>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct CreateGitHubComment {
    pub body: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GitHubRepo {
    pub id: u64,
    pub name: String,
    pub full_name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) enum GitHubTimelineEvent {
    Closed {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
    },
    Reopened {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
    },
    Assigned {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
        assignee: Option<GitHubUser>,
    },
    Unassigned {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
        assignee: Option<GitHubUser>,
    },
    Labeled {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
        label: Option<TimelineLabel>,
    },
    Unlabeled {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
        label: Option<TimelineLabel>,
    },
    Renamed {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
        rename: Option<GitHubRename>,
    },
    Milestoned {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
        milestone: Option<TimelineMilestone>,
    },
    Demilestoned {
        created_at: Option<String>,
        actor: Option<GitHubUser>,
        milestone: Option<TimelineMilestone>,
    },
    Other,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GitHubRename {
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct TimelineLabel {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct TimelineMilestone {
    pub title: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RawTimelineEvent {
    event: Option<String>,
    created_at: Option<String>,
    actor: Option<GitHubUser>,
    assignee: Option<GitHubUser>,
    label: Option<TimelineLabel>,
    rename: Option<GitHubRename>,
    milestone: Option<TimelineMilestone>,
}

impl GitHubTimelineEvent {
    pub fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        let raw: RawTimelineEvent = serde_json::from_value(value)?;
        Ok(match raw.event.as_deref() {
            Some("closed") => Self::Closed {
                created_at: raw.created_at,
                actor: raw.actor,
            },
            Some("reopened") => Self::Reopened {
                created_at: raw.created_at,
                actor: raw.actor,
            },
            Some("assigned") => Self::Assigned {
                created_at: raw.created_at,
                actor: raw.actor,
                assignee: raw.assignee,
            },
            Some("unassigned") => Self::Unassigned {
                created_at: raw.created_at,
                actor: raw.actor,
                assignee: raw.assignee,
            },
            Some("labeled") => Self::Labeled {
                created_at: raw.created_at,
                actor: raw.actor,
                label: raw.label,
            },
            Some("unlabeled") => Self::Unlabeled {
                created_at: raw.created_at,
                actor: raw.actor,
                label: raw.label,
            },
            Some("renamed") => Self::Renamed {
                created_at: raw.created_at,
                actor: raw.actor,
                rename: raw.rename,
            },
            Some("milestoned") => Self::Milestoned {
                created_at: raw.created_at,
                actor: raw.actor,
                milestone: raw.milestone,
            },
            Some("demilestoned") => Self::Demilestoned {
                created_at: raw.created_at,
                actor: raw.actor,
                milestone: raw.milestone,
            },
            _ => Self::Other,
        })
    }
}

// ============================================================================
// Domain Conversions
// ============================================================================

pub(super) fn github_user_to_actor(user: GitHubUser) -> ActorRef {
    let name = user
        .name
        .or_else(|| {
            user.extra
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .filter(|n| !n.is_empty());
    ActorRef {
        id: Some(user.id.to_string()),
        handle: user.login,
        name,
    }
}

pub(super) fn github_label_to_ref(label: GitHubLabel) -> LabelRef {
    let color = if label.color.is_empty() {
        None
    } else {
        Some(format!("#{}", label.color.trim_start_matches('#')))
    };
    LabelRef {
        issues_count: None,
        id: Some(label.id.to_string()),
        name: label.name,
        color,
        description: label.description.filter(|d| !d.is_empty()),
    }
}

pub(super) fn github_comment_to_domain(comment: GitHubComment) -> Comment {
    Comment {
        id: comment.id.to_string(),
        body: comment.body,
        author: comment.user.map(github_user_to_actor),
        created_at: parse_github_datetime(&comment.created_at),
    }
}

pub(super) fn github_repo_to_project(repo: GitHubRepo) -> Project {
    Project {
        id: repo.id.to_string(),
        key: repo.full_name,
        name: repo.name,
        description: repo.description,
    }
}

/// Extract `owner/repo` from a GitHub API repository URL such as
/// `https://api.github.com/repos/owner/repo` or `https://ghe.example/api/v3/repos/owner/repo`.
pub(super) fn parse_repo_from_api_url(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("/repos/")?;
    let mut parts = rest.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    let len = owner.len() + 1 + repo.len();
    Some(&rest[..len])
}

/// Extract `owner/repo#N` from a GitHub `parent_issue_url` such as
/// `https://api.github.com/repos/owner/repo/issues/10`.
pub(super) fn parse_issue_key_from_api_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/repos/")?;
    let (repo_path, num_str) = rest.split_once("/issues/")?;
    let number: u64 = num_str.split(['/', '?', '#']).next()?.parse().ok()?;
    if repo_path.contains('/') {
        Some(format!("{repo_path}#{number}"))
    } else {
        None
    }
}

/// Map GitHub `state` + `state_reason` to canonical [`WorkflowStatus`].
pub(super) fn map_github_status(state: &str, state_reason: Option<&str>) -> WorkflowStatus {
    if state.eq_ignore_ascii_case("closed") {
        let stage = match state_reason {
            Some(reason) if reason.eq_ignore_ascii_case("not_planned") => StageCategory::Canceled,
            _ => StageCategory::Done,
        };
        WorkflowStatus {
            name: "closed".to_string(),
            stage,
        }
    } else {
        WorkflowStatus {
            name: if state.is_empty() {
                "open".to_string()
            } else {
                state.to_string()
            },
            stage: StageCategory::Todo,
        }
    }
}

/// Project a GitHub REST issue directly into a canonical v3.0 [`WorkItem`].
pub(super) fn github_issue_to_work_item(
    issue: GitHubIssue,
    owner: &str,
    repo: &str,
    etag: Option<String>,
) -> WorkItem {
    let project_key = format!("{owner}/{repo}");
    let key = format!("{project_key}#{}", issue.number);

    let status = map_github_status(&issue.state, issue.state_reason.as_deref());

    // Map ALL assignees (falling back to single `assignee` when `assignees` is absent/empty).
    let assignees: Vec<ActorRef> = if !issue.assignees.is_empty() {
        issue
            .assignees
            .into_iter()
            .map(github_user_to_actor)
            .collect()
    } else {
        issue
            .assignee
            .into_iter()
            .map(github_user_to_actor)
            .collect()
    };

    let labels: Vec<LabelRef> = issue.labels.into_iter().map(github_label_to_ref).collect();
    let milestone = issue.milestone.map(|m| m.title);
    let kind = issue.issue_type.map(|t| t.name).filter(|s| !s.is_empty());
    let parent_key = issue
        .parent_issue_url
        .as_deref()
        .and_then(parse_issue_key_from_api_url);

    let mut attributes = BTreeMap::new();

    if let Some(reason) = issue.state_reason.filter(|r| !r.is_empty()) {
        attributes.insert("state_reason".to_string(), AttributeValue::Text(reason));
    }

    if let Some(user) = issue.user {
        attributes.insert(
            "user".to_string(),
            AttributeValue::User(github_user_to_actor(user)),
        );
    }

    for (k, v) in issue.extra {
        if v.is_null() || is_github_noise(&k) {
            continue;
        }
        if let Some(attr) = github_json_to_attribute(&v) {
            attributes.insert(k, attr);
        }
    }

    let created_at = parse_github_datetime(&issue.created_at).unwrap_or_else(Utc::now);
    let updated_at = parse_github_datetime(&issue.updated_at).unwrap_or_else(Utc::now);
    let resolved_at = issue.closed_at.as_deref().and_then(parse_github_datetime);
    let version = etag.or(Some(issue.updated_at));

    WorkItem {
        id: issue.id.to_string(),
        key,
        project: ProjectRef {
            id: project_key.clone(),
            key: project_key,
            name: Some(repo.to_string()),
        },
        kind,
        milestone,
        title: issue.title,
        body: issue.body.filter(|s| !s.is_empty()),
        body_lossy: false,
        status,
        priority: None,
        assignees,
        labels,
        parent_key,
        attributes,
        url: issue.html_url,
        version,
        created_at,
        updated_at,
        resolved_at,
    }
}

/// Keys that carry only hypermedia links or internal API plumbing and are dropped
/// from `WorkItem.attributes`. Meaningful GitHub metadata (`locked`, `state_reason`,
/// `reactions`, `draft`, `active_lock_reason`, `author_association`, `comments`,
/// `closed_by`, `sub_issues_summary`, etc.) is preserved.
fn is_github_noise(key: &str) -> bool {
    key == "url"
        || key.ends_with("_url")
        || matches!(
            key,
            "node_id" | "performed_via_github_app" | "score" | "repository"
        )
}

const GITHUB_ARRAY_DISPLAY_KEYS: [&str; 5] = ["name", "title", "value", "login", "display_name"];

fn github_json_to_attribute(value: &Value) -> Option<AttributeValue> {
    match value {
        Value::String(s) => Some(AttributeValue::Text(s.clone())),
        Value::Number(n) => Some(AttributeValue::Number(n.clone())),
        Value::Bool(b) => Some(AttributeValue::Bool(*b)),
        Value::Object(map) => {
            if let Some(login) = map.get("login").and_then(|v| v.as_str()) {
                let id = map
                    .get("id")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.to_string());
                let name = map
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                Some(AttributeValue::User(ActorRef {
                    id,
                    handle: login.to_string(),
                    name,
                }))
            } else if map.len() <= 2
                && let Some(label) = map
                    .get("name")
                    .and_then(|v| v.as_str())
                    .or_else(|| map.get("title").and_then(|v| v.as_str()))
            {
                Some(AttributeValue::Enum(label.to_string()))
            } else {
                Some(AttributeValue::Json(value.clone()))
            }
        }
        Value::Array(arr) => github_json_array_to_attribute(arr, value),
        Value::Null => None,
    }
}

fn github_json_array_to_attribute(arr: &[Value], whole: &Value) -> Option<AttributeValue> {
    if arr.is_empty() {
        return None;
    }

    let has_rich_item = arr.iter().any(|item| match item {
        Value::Array(_) => true,
        Value::Object(map) => {
            map.len() > 1
                || map
                    .keys()
                    .any(|k| !GITHUB_ARRAY_DISPLAY_KEYS.contains(&k.as_str()))
        }
        _ => false,
    });
    if has_rich_item {
        return Some(AttributeValue::Json(whole.clone()));
    }

    let values: Vec<String> = arr
        .iter()
        .filter_map(|item| match item {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Object(map) => GITHUB_ARRAY_DISPLAY_KEYS
                .iter()
                .find_map(|k| map.get(*k).and_then(|v| v.as_str()))
                .map(str::to_string),
            _ => None,
        })
        .collect();

    if values.is_empty() {
        Some(AttributeValue::Json(whole.clone()))
    } else {
        Some(AttributeValue::MultiEnum(values))
    }
}

/// Static project schema shared by all GitHub repositories.
pub(super) fn github_project_schema(project_key: &str) -> ProjectSchema {
    ProjectSchema {
        project_key: project_key.to_string(),
        is_project_independent: true,
        exhaustive_fields: true,
        status_field_name: "Status".to_string(),
        states: vec![
            StatusSchemaDef {
                name: "open".to_string(),
                aliases: vec![
                    "reopen".to_string(),
                    "reopened".to_string(),
                    "in progress".to_string(),
                    "develop".into(),
                    "todo".into(),
                    "triage".into(),
                ],
                stage: StageCategory::Todo,
                ordinal: 0,
                is_default_for_stage: true,
                allowed_from: None,
                required_attributes: vec![],
            },
            StatusSchemaDef {
                name: "closed".to_string(),
                aliases: vec![
                    "close".to_string(),
                    "done".to_string(),
                    "completed".to_string(),
                    "resolved".to_string(),
                ],
                stage: StageCategory::Done,
                ordinal: 1,
                is_default_for_stage: true,
                allowed_from: None,
                required_attributes: vec![],
            },
            StatusSchemaDef {
                name: "not_planned".to_string(),
                aliases: vec![
                    "canceled".to_string(),
                    "cancelled".to_string(),
                    "wontfix".to_string(),
                    "not planned".into(),
                ],
                stage: StageCategory::Canceled,
                ordinal: 2,
                is_default_for_stage: true,
                allowed_from: None,
                required_attributes: vec![],
            },
        ],
        priorities: vec![],
        kinds: vec![],
        fields: [
            ("Assignee", FieldValueType::User, "Use --assignee <login>."),
            (
                "Labels",
                FieldValueType::MultiEnum,
                "Use --tag <label> (repeatable).",
            ),
            (
                "Milestone",
                FieldValueType::SingleEnum,
                "Use --milestone <name or number>.",
            ),
        ]
        .into_iter()
        .map(|(name, value_type, hint)| FieldSchemaDef {
            id: name.to_ascii_lowercase(),
            name: name.into(),
            aliases: vec![],
            value_type,
            required_on_create: false,
            read_only_hint: Some(hint.into()),
            allowed_values: vec![],
            values_exhaustive: false,
        })
        .collect(),
        assignable_users: vec![],
        server_templates: vec![],
    }
}

/// Map a CLI/user status name to GitHub's `(state, state_reason)` pair.
pub(super) fn resolve_status_name(name: &str) -> Option<(&'static str, Option<&'static str>)> {
    match name.trim().to_ascii_lowercase().as_str() {
        "open" | "in progress" | "develop" | "reopen" | "reopened" | "todo" | "triage" => {
            Some(("open", None))
        }
        "closed" | "close" | "done" | "resolved" | "completed" => {
            Some(("closed", Some("completed")))
        }
        "not_planned" | "not planned" | "canceled" | "cancelled" | "wontfix" => {
            Some(("closed", Some("not_planned")))
        }
        _ => None,
    }
}

/// Map a [`TransitionTarget`] to GitHub's `(state, state_reason)`.
pub(super) fn resolve_transition_target(
    target: &TransitionTarget,
) -> DomainResult<(&'static str, Option<&'static str>)> {
    match target {
        TransitionTarget::Stage { stage } => Ok(match stage {
            StageCategory::Done => ("closed", Some("completed")),
            StageCategory::Canceled => ("closed", Some("not_planned")),
            StageCategory::Triage
            | StageCategory::Todo
            | StageCategory::InProgress
            | StageCategory::Blocked
            | StageCategory::Review => ("open", None),
        }),
        TransitionTarget::StatusName(name) => resolve_status_name(name).ok_or_else(|| {
            DomainError::Validation(crate::domain::ValidationReport {
                errors: vec![crate::domain::FieldProblem::invalid_state(
                    name,
                    vec![
                        "open".to_string(),
                        "closed".to_string(),
                        "not_planned".to_string(),
                    ],
                )],
                warnings: vec![],
            })
        }),
    }
}

pub(super) fn create_issue_payload(
    cmd: &CreateWorkItem,
    milestone: Option<u64>,
) -> CreateGitHubIssue {
    CreateGitHubIssue {
        title: cmd.title.clone(),
        body: cmd.body.clone(),
        labels: (!cmd.labels.is_empty()).then(|| cmd.labels.clone()),
        assignees: (!cmd.assignees.is_empty()).then(|| cmd.assignees.clone()),
        milestone,
    }
}

/// Compiled GitHub search request parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CompiledGitHubSearch {
    /// Full `q` query string (including `repo:` and `is:issue`), or `None` when
    /// the filter predicates are contradictory and guaranteed to match zero items.
    pub q: Option<String>,
    pub sort: Option<&'static str>,
    pub order: Option<&'static str>,
}

fn native_terms(query: &str) -> Vec<String> {
    let mut remaining = query.trim();
    // The v2 project prefix is a placeholder for the configured repository.
    // Keep GitHub's own project:owner/number qualifier intact.
    if let Some(rest) = remaining.strip_prefix("project:") {
        let (value, tail) = rest
            .trim_start()
            .split_once(char::is_whitespace)
            .unwrap_or((rest.trim(), ""));
        if value
            .rsplit_once('/')
            .is_none_or(|(_, n)| n.parse::<u64>().is_err())
        {
            remaining = tail;
        }
    }
    let mut terms = Vec::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    for (i, ch) in remaining
        .char_indices()
        .chain(std::iter::once((remaining.len(), ' ')))
    {
        if ch == '"' && !escaped {
            quoted = !quoted;
        }
        escaped = ch == '\\' && !escaped;
        if i == remaining.len() || (ch.is_whitespace() && !quoted) {
            let term = &remaining[start..i];
            start = i + ch.len_utf8();
            if term.is_empty() {
                continue;
            }
            terms.push(match term.strip_prefix('#') {
                Some(s)
                    if s.eq_ignore_ascii_case("open") || s.eq_ignore_ascii_case("unresolved") =>
                {
                    "is:open".into()
                }
                Some(s)
                    if s.eq_ignore_ascii_case("closed") || s.eq_ignore_ascii_case("resolved") =>
                {
                    "is:closed".into()
                }
                Some(s) if !s.is_empty() && !s.bytes().all(|c| c.is_ascii_digit()) => {
                    format!("label:{s}")
                }
                _ => term.to_owned(),
            });
        }
    }
    terms
}

/// Compile a [`QueryInput`] to GitHub `/search/issues` parameters.
///
/// - `QueryInput::Filter` is compiled natively to GitHub search qualifiers,
///   failing fast with [`DomainError::UnsupportedFilter`] for predicates
///   GitHub Issues does not natively support.
/// - `QueryInput::Native` translates v2 shortcuts and defaults to the
///   repository (when no `repo:`/`org:`/`user:` qualifier is already present)
///   and restricted to `is:issue` (when no `is:issue`/`is:pr`/`type:` qualifier
///   is already present).
pub(super) fn compile_query(
    query: &QueryInput,
    default_owner: &str,
    default_repo: &str,
) -> DomainResult<CompiledGitHubSearch> {
    match query {
        QueryInput::Filter(spec) => compile_filter_spec(spec, default_owner, default_repo),
        QueryInput::Native { query, project } => {
            let repo_scope = resolve_repo_scope(project.as_deref(), default_owner, default_repo);
            let terms = native_terms(query);
            let mut parts = Vec::new();
            let has_scope = terms.iter().any(|tok| {
                let lower = tok.to_ascii_lowercase();
                lower.starts_with("repo:")
                    || lower.starts_with("org:")
                    || lower.starts_with("user:")
            });
            if !has_scope {
                parts.push(format!("repo:{repo_scope}"));
            }
            let has_kind = terms.iter().any(|tok| {
                tok.eq_ignore_ascii_case("is:issue")
                    || tok.eq_ignore_ascii_case("is:pr")
                    || tok.eq_ignore_ascii_case("type:issue")
                    || tok.eq_ignore_ascii_case("type:pr")
            });
            parts.extend(terms);
            if !has_kind {
                parts.push("is:issue".to_string());
            }
            Ok(CompiledGitHubSearch {
                q: Some(parts.join(" ")),
                sort: None,
                order: None,
            })
        }
    }
}

fn resolve_repo_scope(project: Option<&str>, default_owner: &str, default_repo: &str) -> String {
    match project.map(str::trim).filter(|s| !s.is_empty()) {
        Some(proj) if proj.contains('/') => proj.to_string(),
        Some(repo_name) => format!("{default_owner}/{repo_name}"),
        None => format!("{default_owner}/{default_repo}"),
    }
}

pub(super) fn quote_github_term(value: &str) -> String {
    if value.is_empty()
        || value.starts_with('-')
        || value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | ','))
    {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        value.to_string()
    }
}

fn neutralize_github_text(text: &str) -> String {
    let needs_quoting = text.contains([':', '"', '\\', '(', ')'])
        || text
            .split_whitespace()
            .any(|tok| tok.starts_with('-') || matches!(tok, "OR" | "AND" | "NOT"));
    if needs_quoting {
        let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        text.to_string()
    }
}

fn compile_filter_spec(
    filter: &FilterSpec,
    default_owner: &str,
    default_repo: &str,
) -> DomainResult<CompiledGitHubSearch> {
    if filter.is_ready.is_some() {
        return Err(DomainError::UnsupportedFilter(
            "GitHub does not support dependency-DAG readiness filtering (is_ready)".to_string(),
        ));
    }
    if !filter.priorities_in.is_empty() {
        return Err(DomainError::UnsupportedFilter(
            "GitHub Issues does not support priority filtering".to_string(),
        ));
    }
    if !filter.kinds_in.is_empty() {
        return Err(DomainError::UnsupportedFilter(
            "GitHub Issues does not support kind filtering".to_string(),
        ));
    }
    if filter.parent_key.is_some() {
        return Err(DomainError::UnsupportedFilter(
            "GitHub search does not support parent_key filtering".to_string(),
        ));
    }

    let (sort, order) = match filter.sort {
        Some(SortOrder::UpdatedDesc) => (Some("updated"), Some("desc")),
        Some(SortOrder::CreatedDesc) => (Some("created"), Some("desc")),
        Some(SortOrder::PriorityDesc) => {
            return Err(DomainError::UnsupportedFilter(
                "GitHub does not support priority sorting".into(),
            ));
        }
        None => (None, None),
    };

    let repo_scope = resolve_repo_scope(filter.project.as_deref(), default_owner, default_repo);
    let mut parts = vec![format!("repo:{repo_scope}"), "is:issue".to_string()];

    // Resolve stage & status intersection into GitHub's 3-bucket model:
    // open (non-terminal), closed-completed (Done), closed-not-planned (Canceled).
    let mut want_open = true;
    let mut want_done = true;
    let mut want_canceled = true;

    if !filter.stages_in.is_empty() {
        want_open &= filter.stages_in.iter().any(|s| !s.is_terminal());
        want_done &= filter.stages_in.contains(&StageCategory::Done);
        want_canceled &= filter.stages_in.contains(&StageCategory::Canceled);
    }

    if !filter.stages_not_in.is_empty() {
        if filter.stages_not_in.contains(&StageCategory::Todo) {
            want_open = false;
        }
        if filter.stages_not_in.contains(&StageCategory::Done) {
            want_done = false;
        }
        if filter.stages_not_in.contains(&StageCategory::Canceled) {
            want_canceled = false;
        }
    }

    if !filter.statuses_in.is_empty() {
        let mut st_open = false;
        let mut st_done = false;
        let mut st_canceled = false;
        for name in &filter.statuses_in {
            match name.trim().to_ascii_lowercase().as_str() {
                "closed" | "close" => {
                    st_done = true;
                    st_canceled = true;
                }
                _ => match resolve_status_name(name) {
                    Some(("open", _)) => st_open = true,
                    Some(("closed", Some("not_planned"))) => st_canceled = true,
                    Some(("closed", _)) => st_done = true,
                    _ => {
                        return Err(DomainError::InvalidInput(format!(
                            "Unknown GitHub issue status '{name}'; expected 'open', 'closed', or 'not_planned'"
                        )));
                    }
                },
            }
        }
        want_open &= st_open;
        want_done &= st_done;
        want_canceled &= st_canceled;
    }

    match (want_open, want_done, want_canceled) {
        (false, false, false) => {
            return Ok(CompiledGitHubSearch {
                q: None,
                sort: None,
                order: None,
            });
        }
        (true, true, true) => {}
        (true, false, false) => parts.push("is:open".to_string()),
        (false, true, true) => parts.push("is:closed".to_string()),
        (false, true, false) => {
            parts.push("is:closed".to_string());
            parts.push("-reason:\"not planned\"".to_string());
        }
        (false, false, true) => {
            parts.push("is:closed".to_string());
            parts.push("reason:\"not planned\"".to_string());
        }
        (true, true, false) => parts.push("-reason:\"not planned\"".to_string()),
        (true, false, true) => parts.push("-reason:completed".to_string()),
    }

    if let Some(assignee) = &filter.assignee {
        match assignee {
            AssigneeFilter::Me => parts.push("assignee:@me".to_string()),
            AssigneeFilter::Unassigned => parts.push("no:assignee".to_string()),
            AssigneeFilter::User(handle) => {
                parts.push(format!("assignee:{}", quote_github_term(handle)));
            }
        }
    }

    for label in &filter.labels_all {
        parts.push(format!("label:{}", quote_github_term(label)));
    }

    if !filter.labels_any.is_empty() {
        let joined: Vec<String> = filter
            .labels_any
            .iter()
            .map(|l| quote_github_term(l))
            .collect();
        parts.push(format!("label:{}", joined.join(",")));
    }

    if let Some(milestone) = &filter.milestone {
        parts.push(format!("milestone:{}", quote_github_term(milestone)));
    }

    if let Some(since) = &filter.updated_since {
        parts.push(format!("updated:>={}", since.format("%Y-%m-%dT%H:%M:%SZ")));
    }

    if let Some(text) = &filter.text {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            parts.push(neutralize_github_text(trimmed));
        }
    }

    Ok(CompiledGitHubSearch {
        q: Some(parts.join(" ")),
        sort,
        order,
    })
}

/// Parse a GitHub RFC 3339 datetime string into UTC.
pub(super) fn parse_github_datetime(dt: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(dt)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Convert a GitHub issue timeline (oldest-first) into canonical [`HistoryEvent`]s
/// (newest-first), reconstructing status `from` transitions by threading a running
/// state seeded to `"open"`.
pub(super) fn github_timeline_to_events(events: Vec<GitHubTimelineEvent>) -> Vec<HistoryEvent> {
    let mut status = "open".to_string();
    let mut out = Vec::new();

    for event in events {
        let (created_at, actor, field, from, to) = match event {
            GitHubTimelineEvent::Closed { created_at, actor } => (
                created_at,
                actor,
                FIELD_STATUS,
                Some(status.clone()),
                Some("closed".to_string()),
            ),
            GitHubTimelineEvent::Reopened { created_at, actor } => (
                created_at,
                actor,
                FIELD_STATUS,
                Some(status.clone()),
                Some("open".to_string()),
            ),
            GitHubTimelineEvent::Assigned {
                created_at,
                actor,
                assignee,
            } => (
                created_at,
                actor,
                "assignee",
                None,
                assignee.map(|u| u.login),
            ),
            GitHubTimelineEvent::Unassigned {
                created_at,
                actor,
                assignee,
            } => (
                created_at,
                actor,
                "assignee",
                assignee.map(|u| u.login),
                None,
            ),
            GitHubTimelineEvent::Labeled {
                created_at,
                actor,
                label,
            } => (created_at, actor, "labels", None, label.map(|l| l.name)),
            GitHubTimelineEvent::Unlabeled {
                created_at,
                actor,
                label,
            } => (created_at, actor, "labels", label.map(|l| l.name), None),
            GitHubTimelineEvent::Renamed {
                created_at,
                actor,
                rename,
            } => {
                let (from, to) = rename.map_or((None, None), |r| (r.from, r.to));
                (created_at, actor, "title", from, to)
            }
            GitHubTimelineEvent::Milestoned {
                created_at,
                actor,
                milestone,
            } => (
                created_at,
                actor,
                "milestone",
                None,
                milestone.map(|m| m.title),
            ),
            GitHubTimelineEvent::Demilestoned {
                created_at,
                actor,
                milestone,
            } => (
                created_at,
                actor,
                "milestone",
                milestone.map(|m| m.title),
                None,
            ),
            GitHubTimelineEvent::Other => continue,
        };

        let Some(at) = created_at.as_deref().and_then(parse_github_datetime) else {
            continue;
        };
        if field == FIELD_STATUS
            && let Some(new_status) = &to
        {
            status = new_status.clone();
        }
        out.push(HistoryEvent {
            at,
            author: actor.map(github_user_to_actor),
            field: field.to_string(),
            from,
            to,
        });
    }

    out.sort_by(|a, b| b.at.cmp(&a.at));
    out
}
