//! Work item comments and history activity timeline models.

use super::item::ActorRef;
use super::strings::unicode_eq_ignore_case;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Canonical name for the workflow status field in history events.
pub const FIELD_STATUS: &str = "status";

/// Normalize a backend's raw history field name to a canonical token.
///
/// Folds known status synonyms (`status`, `state`) onto [`FIELD_STATUS`] so
/// history filtering works portably across backends.
pub fn canonical_field_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if ["status", "state"]
        .iter()
        .any(|synonym| unicode_eq_ignore_case(trimmed, synonym))
    {
        FIELD_STATUS.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Comment on a work item or knowledge base document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<ActorRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

/// Single field change in a work item's history/changelog timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEvent {
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<ActorRef>,
    pub field: String,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_field_name_folds_status_synonyms() {
        assert_eq!(canonical_field_name("State"), "status");
        assert_eq!(canonical_field_name(" STATUS "), "status");
        assert_eq!(canonical_field_name("Priority"), "Priority");
    }
}
