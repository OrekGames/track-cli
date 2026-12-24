//! Portable structured query filters, native query wrappers, and cursor pagination.

use super::item::{PriorityLevel, StageCategory};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Assignee predicate for [`FilterSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssigneeFilter {
    Me,
    Unassigned,
    User(String),
}

/// Sort order for work item searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    UpdatedDesc,
    CreatedDesc,
    PriorityDesc,
}

/// Portable structured filter compiled natively by each backend adapter.
///
/// Uses `#[serde(deny_unknown_fields)]` so typos in workflow packs or
/// declarative plan dedupe filters fail loudly instead of silently turning
/// into match-everything queries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages_in: Vec<StageCategory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages_not_in: Vec<StageCategory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses_in: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub priorities_in: Vec<PriorityLevel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds_in: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<AssigneeFilter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels_all: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels_any: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_since: Option<DateTime<Utc>>,
    /// True = unblocked in dependency DAG (requires `FilterCaps::ready_dag`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_ready: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SortOrder>,
}

impl FilterSpec {
    /// Returns `true` when no predicate or sort field is populated.
    pub fn is_empty(&self) -> bool {
        self.project.is_none()
            && self.stages_in.is_empty()
            && self.stages_not_in.is_empty()
            && self.statuses_in.is_empty()
            && self.priorities_in.is_empty()
            && self.kinds_in.is_empty()
            && self.assignee.is_none()
            && self.labels_all.is_empty()
            && self.labels_any.is_empty()
            && self.milestone.is_none()
            && self.parent_key.is_none()
            && self.text.is_none()
            && self.updated_since.is_none()
            && self.is_ready.is_none()
            && self.sort.is_none()
    }
}

/// Query passed to [`crate::ports::CorePort::search_items`] and `count_items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum QueryInput {
    /// Portable structured filter compiled natively by each adapter.
    Filter(Box<FilterSpec>),
    /// Backend-native query string passed verbatim (JQL, YouTrack query, GitHub search, etc.).
    Native {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
}

/// Named query template advertised by a server schema or workflow pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowQueryDef {
    pub name: String,
    pub description: String,
    pub query: QueryInput,
}

/// Cursor-based page request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageReq {
    pub limit: usize,
    pub cursor: Option<String>,
}

impl PageReq {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            cursor: None,
        }
    }

    pub fn with_cursor(mut self, cursor: Option<String>) -> Self {
        self.cursor = cursor;
        self
    }
}

/// Single page returned from a paginated port call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

impl<T> Page<T> {
    pub fn from_items(items: Vec<T>) -> Self {
        Self {
            items,
            next_cursor: None,
            total: None,
        }
    }

    pub fn with_total(items: Vec<T>, total: u64) -> Self {
        Self {
            items,
            next_cursor: None,
            total: Some(total),
        }
    }

    pub fn has_more(&self) -> bool {
        self.next_cursor.is_some()
    }
}

/// Result of a capped `--all` fetch, indicating whether the cap was hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capped<T> {
    pub items: Vec<T>,
    pub capped: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_spec_denies_unknown_fields() {
        let valid =
            r#"{"project":"PROJ","stages_not_in":["done","canceled"],"sort":"updated_desc"}"#;
        let parsed: FilterSpec = serde_json::from_str(valid).unwrap();
        assert!(!parsed.is_empty());
        assert_eq!(parsed.project.as_deref(), Some("PROJ"));
        assert_eq!(
            parsed.stages_not_in,
            vec![StageCategory::Done, StageCategory::Canceled]
        );
        assert_eq!(parsed.sort, Some(SortOrder::UpdatedDesc));

        // Typo must fail loudly
        let typo = r#"{"project":"PROJ","stage_not_in":["done"]}"#;
        assert!(serde_json::from_str::<FilterSpec>(typo).is_err());

        // Empty filter reports is_empty() == true
        let empty: FilterSpec = serde_json::from_str("{}").unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn query_input_filter_round_trip_and_unknown_field_rejection() {
        let q = QueryInput::Filter(Box::new(FilterSpec {
            project: Some("PROJ".into()),
            assignee: Some(AssigneeFilter::Me),
            ..Default::default()
        }));
        let json = serde_json::to_string(&q).unwrap();
        assert!(json.contains(r#""mode":"filter""#));
        let back: QueryInput = serde_json::from_str(&json).unwrap();
        assert_eq!(back, q);

        // Unknown field inside internally-tagged QueryInput::Filter still rejected
        let bad = r#"{"mode":"filter","project":"PROJ","stage_not_in":["done"]}"#;
        assert!(serde_json::from_str::<QueryInput>(bad).is_err());
    }
}
