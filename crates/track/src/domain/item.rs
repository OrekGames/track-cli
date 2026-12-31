//! Canonical work item model and core value objects.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// Minimal reference to a project attached to a work item or document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRef {
    pub id: String,
    /// Human/CLI project key (e.g. `"PROJ"`, `"owner/repo"`, `"group/project"`).
    pub key: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// Canonical workflow stage category normalized across all tracker backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageCategory {
    Triage,
    Todo,
    InProgress,
    Blocked,
    Review,
    Done,
    Canceled,
}

impl StageCategory {
    pub const ALL: [Self; 7] = [
        Self::Triage,
        Self::Todo,
        Self::InProgress,
        Self::Blocked,
        Self::Review,
        Self::Done,
        Self::Canceled,
    ];

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Canceled)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Review => "review",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }
}

impl fmt::Display for StageCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StageCategory {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "triage" => Ok(Self::Triage),
            "todo" => Ok(Self::Todo),
            "in_progress" => Ok(Self::InProgress),
            "blocked" => Ok(Self::Blocked),
            "review" => Ok(Self::Review),
            "done" => Ok(Self::Done),
            "canceled" => Ok(Self::Canceled),
            other => Err(format!(
                "unknown stage '{other}'; expected one of: triage, todo, in_progress, blocked, review, done, canceled"
            )),
        }
    }
}

/// Concrete backend workflow status paired with its canonical [`StageCategory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStatus {
    pub name: String,
    pub stage: StageCategory,
}

/// Canonical priority tier normalized across tracker backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorityLevel {
    Urgent,
    High,
    Normal,
    Low,
    None,
}

impl PriorityLevel {
    pub const ALL: [Self; 5] = [
        Self::Urgent,
        Self::High,
        Self::Normal,
        Self::Low,
        Self::None,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
            Self::None => "none",
        }
    }

    /// Infer a canonical [`PriorityLevel`] from a backend priority display name.
    pub fn infer_from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "highest" | "blocker" | "critical" | "urgent" | "p0" | "show-stopper" => {
                Some(Self::Urgent)
            }
            "high" | "major" | "p1" => Some(Self::High),
            "medium" | "normal" | "p2" => Some(Self::Normal),
            "low" | "minor" | "p3" => Some(Self::Low),
            "lowest" | "trivial" | "none" | "p4" => Some(Self::None),
            _ => Option::None,
        }
    }
}

impl fmt::Display for PriorityLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PriorityLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "urgent" => Ok(Self::Urgent),
            "high" => Ok(Self::High),
            "normal" => Ok(Self::Normal),
            "low" => Ok(Self::Low),
            "none" => Ok(Self::None),
            other => Err(format!(
                "unknown priority level '{other}'; expected one of: urgent, high, normal, low, none"
            )),
        }
    }
}

/// Backend-named priority paired with its canonical [`PriorityLevel`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Priority {
    pub name: String,
    pub level: PriorityLevel,
}

/// Unified user/agent representation across assignees, authors, and custom fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Unified label/tag representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Input payload for creating or updating a label via [`crate::ports::LabelWritePort`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertLabel {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Typed custom/extension attribute value on a [`WorkItem`].
///
/// Adjacent `{ "kind": "...", "value": ... }` tagging guarantees every
/// attribute has a `.value` child for `--select attributes.<Name>.value`, and
/// `Number(serde_json::Number)` preserves exact integer vs float representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum AttributeValue {
    Text(String),
    Number(serde_json::Number),
    Bool(bool),
    Date(NaiveDate),
    Period(String),
    Enum(String),
    MultiEnum(Vec<String>),
    User(ActorRef),
    /// Lossless fallback for untyped/complex backend fields.
    Json(serde_json::Value),
}

impl AttributeValue {
    /// Construct an exact integer `AttributeValue::Number`.
    pub fn int(n: i64) -> Self {
        Self::Number(serde_json::Number::from(n))
    }

    /// Construct a finite floating-point `AttributeValue::Number`.
    pub fn float(f: f64) -> Option<Self> {
        serde_json::Number::from_f64(f).map(Self::Number)
    }

    /// Render the attribute's value as plain text for compact displays.
    pub fn display_text(&self) -> Option<String> {
        match self {
            Self::Text(s) | Self::Period(s) | Self::Enum(s) => (!s.is_empty()).then(|| s.clone()),
            Self::Number(n) => Some(n.to_string()),
            Self::Bool(b) => Some(b.to_string()),
            Self::Date(d) => Some(d.to_string()),
            Self::MultiEnum(v) => (!v.is_empty()).then(|| v.join(", ")),
            Self::User(u) => Some(u.handle.clone()),
            Self::Json(serde_json::Value::Null) => None,
            Self::Json(serde_json::Value::String(s)) => Some(s.clone()),
            Self::Json(other) => Some(other.to_string()),
        }
    }
}

/// Canonical work item across all tracker backends.
///
/// Core nullable fields (`kind`, `milestone`, `body`, `priority`, `parent_key`,
/// `url`, `version`, `resolved_at`) intentionally omit `skip_serializing_if` so
/// they serialize as `null` when unset and `--select` never fails with
/// `SelectNoMatch` on items lacking those optional properties.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    /// Backend-internal opaque ID (UUID, numeric ID, GraphQL node ID).
    pub id: String,
    /// Canonical human/agent addressable key (e.g. `"PROJ-123"`, `"owner/repo#42"`).
    pub key: String,
    pub project: ProjectRef,
    /// Issue type / work item kind (e.g. `"Bug"`, `"Story"`, `"Task"`, `"Epic"`).
    #[serde(default)]
    pub kind: Option<String>,
    /// Milestone (GitHub/GitLab), Cycle/Project (Linear), or Sprint/FixVersion (Jira).
    #[serde(default)]
    pub milestone: Option<String>,
    pub title: String,
    /// Markdown body.
    #[serde(default)]
    pub body: Option<String>,
    /// True when `body` was projected lossily from rich markup (e.g. Jira ADF).
    #[serde(default)]
    pub body_lossy: bool,
    pub status: WorkflowStatus,
    #[serde(default)]
    pub priority: Option<Priority>,
    #[serde(default)]
    pub assignees: Vec<ActorRef>,
    #[serde(default)]
    pub labels: Vec<LabelRef>,
    #[serde(default)]
    pub parent_key: Option<String>,
    /// Non-core custom & backend-specific fields, sorted deterministically by field name.
    #[serde(default)]
    pub attributes: BTreeMap<String, AttributeValue>,
    #[serde(default)]
    pub url: Option<String>,
    /// Optimistic concurrency token (ETag, revision counter, or RFC3339 `updated_at`).
    #[serde(default)]
    pub version: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub resolved_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_item() -> WorkItem {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        WorkItem {
            id: "10234".into(),
            key: "PROJ-123".into(),
            project: ProjectRef {
                id: "0-1".into(),
                key: "PROJ".into(),
                name: Some("Core Engine".into()),
            },
            kind: None,
            milestone: None,
            title: "Fix login timeout".into(),
            body: None,
            body_lossy: false,
            status: WorkflowStatus {
                name: "In Progress".into(),
                stage: StageCategory::InProgress,
            },
            priority: None,
            assignees: vec![],
            labels: vec![],
            parent_key: None,
            attributes: BTreeMap::new(),
            url: None,
            version: None,
            created_at: ts,
            updated_at: ts,
            resolved_at: None,
        }
    }

    #[test]
    fn work_item_nullable_fields_serialize_as_explicit_null() {
        let item = sample_item();
        let val = serde_json::to_value(&item).unwrap();
        let obj = val.as_object().unwrap();

        for key in [
            "kind",
            "milestone",
            "body",
            "priority",
            "parent_key",
            "url",
            "version",
            "resolved_at",
        ] {
            assert_eq!(
                obj.get(key),
                Some(&serde_json::Value::Null),
                "expected '{key}' to serialize as explicit null"
            );
        }

        let round_trip: WorkItem = serde_json::from_value(val).unwrap();
        assert_eq!(round_trip, item);
    }

    #[test]
    fn attribute_value_number_preserves_int_vs_float() {
        let int_attr = AttributeValue::int(3);
        let int_json = serde_json::to_string(&int_attr).unwrap();
        assert_eq!(int_json, r#"{"kind":"number","value":3}"#);
        let int_back: AttributeValue = serde_json::from_str(&int_json).unwrap();
        assert_eq!(int_back, int_attr);
        assert_eq!(int_back.display_text().as_deref(), Some("3"));

        let float_attr = AttributeValue::float(3.5).unwrap();
        let float_json = serde_json::to_string(&float_attr).unwrap();
        assert_eq!(float_json, r#"{"kind":"number","value":3.5}"#);
        let float_back: AttributeValue = serde_json::from_str(&float_json).unwrap();
        assert_eq!(float_back, float_attr);
        assert_eq!(float_back.display_text().as_deref(), Some("3.5"));
    }

    #[test]
    fn attribute_value_display_text_all_variants() {
        assert_eq!(
            AttributeValue::Text("abc".into()).display_text().as_deref(),
            Some("abc")
        );
        assert_eq!(AttributeValue::Text(String::new()).display_text(), None);
        assert_eq!(
            AttributeValue::Bool(true).display_text().as_deref(),
            Some("true")
        );
        assert_eq!(
            AttributeValue::Date(NaiveDate::from_ymd_opt(2026, 5, 1).unwrap())
                .display_text()
                .as_deref(),
            Some("2026-05-01")
        );
        assert_eq!(
            AttributeValue::Period("2h".into())
                .display_text()
                .as_deref(),
            Some("2h")
        );
        assert_eq!(
            AttributeValue::Enum("High".into())
                .display_text()
                .as_deref(),
            Some("High")
        );
        assert_eq!(
            AttributeValue::MultiEnum(vec!["TLS".into(), "Auth".into()])
                .display_text()
                .as_deref(),
            Some("TLS, Auth")
        );
        assert_eq!(AttributeValue::MultiEnum(vec![]).display_text(), None);
        assert_eq!(
            AttributeValue::User(ActorRef {
                id: None,
                handle: "jdoe".into(),
                name: Some("Jane".into()),
            })
            .display_text()
            .as_deref(),
            Some("jdoe")
        );
        assert_eq!(
            AttributeValue::Json(serde_json::Value::Null).display_text(),
            None
        );
        assert_eq!(
            AttributeValue::Json(serde_json::json!("raw"))
                .display_text()
                .as_deref(),
            Some("raw")
        );
        assert_eq!(
            AttributeValue::Json(serde_json::json!({"a": 1}))
                .display_text()
                .as_deref(),
            Some(r#"{"a":1}"#)
        );
    }

    #[test]
    fn stage_category_terminal_and_round_trip() {
        assert!(StageCategory::Done.is_terminal());
        assert!(StageCategory::Canceled.is_terminal());
        assert!(!StageCategory::InProgress.is_terminal());
        for stage in StageCategory::ALL {
            let s = stage.as_str();
            assert_eq!(StageCategory::from_str(s).unwrap(), stage);
            let json = serde_json::to_string(&stage).unwrap();
            assert_eq!(serde_json::from_str::<StageCategory>(&json).unwrap(), stage);
        }
    }

    #[test]
    fn priority_level_infer_from_name_covers_trackers() {
        assert_eq!(
            PriorityLevel::infer_from_name("Show-stopper"),
            Some(PriorityLevel::Urgent)
        );
        assert_eq!(
            PriorityLevel::infer_from_name(" P1 "),
            Some(PriorityLevel::High)
        );
        assert_eq!(
            PriorityLevel::infer_from_name("Medium"),
            Some(PriorityLevel::Normal)
        );
        assert_eq!(
            PriorityLevel::infer_from_name("Minor"),
            Some(PriorityLevel::Low)
        );
        assert_eq!(
            PriorityLevel::infer_from_name("Trivial"),
            Some(PriorityLevel::None)
        );
        assert_eq!(PriorityLevel::infer_from_name("Custom"), None);
    }
}
