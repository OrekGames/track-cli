//! Manifest parsing, capability overrides, and request matching for [`super::MockBackend`].

use crate::domain::RelationKind;
use crate::ports::{Capabilities, FilterCaps};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A mock scenario manifest loaded from `<mock_dir>/manifest.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    /// Optional capability overrides; omitted table defaults to full tracker support.
    #[serde(default)]
    pub capabilities: MockCapabilitiesConfig,

    /// Ordered request-to-response rules (first match wins).
    #[serde(default)]
    pub responses: Vec<MockRule>,
}

/// Optional `[capabilities]` table in `manifest.toml`.
///
/// Defaults to full tracker support when omitted: all tracker ports enabled
/// (`deletable_items`, full `relation_kinds`, `unlink`, `knowledge_*`, `history`,
/// `*_attachments`, `label_write`, `schema_ddl`), while `atomic_batch`,
/// `ready_dag`, and `optimistic_locking` default to `false` to mirror standard
/// SaaS trackers unless a test opts in explicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockCapabilitiesConfig {
    #[serde(default = "default_backend_kind")]
    pub backend_kind: String,
    #[serde(default)]
    pub filter: MockFilterCapsConfig,
    #[serde(default = "default_true")]
    pub deletable_items: bool,
    #[serde(default = "default_relation_kinds")]
    pub relation_kinds: BTreeSet<RelationKind>,
    #[serde(default = "default_true")]
    pub unlink: bool,
    #[serde(default = "default_true")]
    pub knowledge_base: bool,
    #[serde(default = "default_true")]
    pub knowledge_hierarchy: bool,
    #[serde(default = "default_true")]
    pub knowledge_comments: bool,
    #[serde(default = "default_true")]
    pub history: bool,
    #[serde(default = "default_true")]
    pub item_attachments: bool,
    #[serde(default = "default_true")]
    pub comment_attachments: bool,
    #[serde(default = "default_true")]
    pub doc_attachments: bool,
    #[serde(default)]
    pub atomic_batch: bool,
    #[serde(default = "default_true")]
    pub label_write: bool,
    #[serde(default = "default_true")]
    pub schema_ddl: bool,
    #[serde(default)]
    pub optimistic_locking: bool,
}

impl Default for MockCapabilitiesConfig {
    fn default() -> Self {
        Self {
            backend_kind: default_backend_kind(),
            filter: MockFilterCapsConfig::default(),
            deletable_items: true,
            relation_kinds: default_relation_kinds(),
            unlink: true,
            knowledge_base: true,
            knowledge_hierarchy: true,
            knowledge_comments: true,
            history: true,
            item_attachments: true,
            comment_attachments: true,
            doc_attachments: true,
            atomic_batch: false,
            label_write: true,
            schema_ddl: true,
            optimistic_locking: false,
        }
    }
}

impl MockCapabilitiesConfig {
    /// Convert this manifest configuration into a runtime [`Capabilities`] descriptor.
    pub fn into_capabilities(self) -> Capabilities {
        Capabilities {
            backend_kind: Cow::Owned(self.backend_kind),
            filter: self.filter.into(),
            deletable_items: self.deletable_items,
            relation_kinds: self.relation_kinds,
            unlink: self.unlink,
            knowledge_base: self.knowledge_base,
            knowledge_hierarchy: self.knowledge_hierarchy,
            knowledge_comments: self.knowledge_comments,
            history: self.history,
            item_attachments: self.item_attachments,
            comment_attachments: self.comment_attachments,
            doc_attachments: self.doc_attachments,
            atomic_batch: self.atomic_batch,
            label_write: self.label_write,
            schema_ddl: self.schema_ddl,
            optimistic_locking: self.optimistic_locking,
        }
    }
}

/// Optional `[capabilities.filter]` table inside `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockFilterCapsConfig {
    #[serde(default = "default_true")]
    pub stages: bool,
    #[serde(default = "default_true")]
    pub statuses: bool,
    #[serde(default = "default_true")]
    pub priorities: bool,
    #[serde(default = "default_true")]
    pub priority_sort: bool,
    #[serde(default = "default_true")]
    pub kinds: bool,
    #[serde(default = "default_true")]
    pub assignee: bool,
    #[serde(default = "default_true")]
    pub labels: bool,
    #[serde(default = "default_true")]
    pub milestone: bool,
    #[serde(default = "default_true")]
    pub parent_key: bool,
    #[serde(default = "default_true")]
    pub text: bool,
    #[serde(default = "default_true")]
    pub updated_since: bool,
    #[serde(default)]
    pub ready_dag: bool,
}

impl Default for MockFilterCapsConfig {
    fn default() -> Self {
        Self {
            stages: true,
            statuses: true,
            priorities: true,
            priority_sort: true,
            kinds: true,
            assignee: true,
            labels: true,
            milestone: true,
            parent_key: true,
            text: true,
            updated_since: true,
            ready_dag: false,
        }
    }
}

impl From<MockFilterCapsConfig> for FilterCaps {
    fn from(cfg: MockFilterCapsConfig) -> Self {
        Self {
            stages: cfg.stages,
            statuses: cfg.statuses,
            priorities: cfg.priorities,
            priority_sort: cfg.priority_sort,
            kinds: cfg.kinds,
            assignee: cfg.assignee,
            labels: cfg.labels,
            milestone: cfg.milestone,
            parent_key: cfg.parent_key,
            text: cfg.text,
            updated_since: cfg.updated_since,
            ready_dag: cfg.ready_dag,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_backend_kind() -> String {
    "mock".to_string()
}

fn default_relation_kinds() -> BTreeSet<RelationKind> {
    BTreeSet::from([
        RelationKind::Blocks,
        RelationKind::BlockedBy,
        RelationKind::ParentOf,
        RelationKind::ChildOf,
        RelationKind::RelatesTo,
        RelationKind::Duplicates,
        RelationKind::DuplicatedBy,
    ])
}

/// Maps a v3.0 port method call to a fixture file (or sequence of files).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MockRule {
    /// Canonical v3.0 port method name (e.g. `"get_item"`, `"search_items"`).
    pub method: String,

    /// Argument matchers (exact string or `"*"` wildcard).
    #[serde(default)]
    pub args: BTreeMap<String, ArgMatcher>,

    /// Response fixture path relative to `<mock_dir>/responses/`.
    #[serde(default)]
    pub file: Option<String>,

    /// Ordered sequence of response fixture files (repeats last once exhausted).
    #[serde(default)]
    pub sequence: Option<Vec<String>>,

    /// Simulated HTTP status code (default: `200`; `>= 400` returns [`crate::domain::DomainError::Api`]).
    #[serde(default = "default_status")]
    pub status: u16,

    /// Conditional matching against request body text or JSON.
    #[serde(default)]
    pub when: Option<ConditionMatcher>,

    /// Simulated latency in milliseconds before returning the response.
    #[serde(default)]
    pub delay_ms: u64,
}

fn default_status() -> u16 {
    200
}

/// Argument matcher supporting exact string equality or `"*"` wildcard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgMatcher {
    /// Exact string match (`"*"` matches any present value).
    Exact(String),
    /// Matches any present value.
    Wildcard,
}

impl ArgMatcher {
    /// Check whether this matcher accepts `value`.
    pub fn matches(&self, value: &str) -> bool {
        match self {
            ArgMatcher::Exact(expected) => expected == "*" || expected == value,
            ArgMatcher::Wildcard => true,
        }
    }
}

/// Conditional matcher evaluated against a call's serialized body/query text.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConditionMatcher {
    /// Request body must contain this substring.
    #[serde(default)]
    pub body_contains: Option<String>,

    /// Request body must parse as JSON matching this structure (subset match for objects).
    #[serde(default)]
    pub body_json: Option<serde_json::Value>,
}

impl ConditionMatcher {
    fn matches(&self, body: Option<&str>) -> bool {
        if let Some(needle) = self.body_contains.as_deref()
            && !body.is_some_and(|b| b.contains(needle))
        {
            return false;
        }

        if let Some(expected) = &self.body_json {
            let Some(actual) = body.and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok())
            else {
                return false;
            };
            if !json_subset_matches(expected, &actual) {
                return false;
            }
        }

        true
    }
}

fn json_subset_matches(expected: &serde_json::Value, actual: &serde_json::Value) -> bool {
    match (expected, actual) {
        (serde_json::Value::Object(exp), serde_json::Value::Object(act)) => exp
            .iter()
            .all(|(k, v)| act.get(k).is_some_and(|av| json_subset_matches(v, av))),
        _ => expected == actual,
    }
}

impl Manifest {
    /// Load a manifest from a TOML file.
    pub fn load(path: &Path) -> Result<Self, ManifestError> {
        let content =
            std::fs::read_to_string(path).map_err(|e| ManifestError::Io(path.to_path_buf(), e))?;
        toml::from_str(&content).map_err(|e| ManifestError::Parse(path.to_path_buf(), e))
    }

    /// Find the first rule matching `(method, args, body)`.
    ///
    /// For a `sequence` rule, `call_counts` (keyed by rule index) selects
    /// the fixture index, repeating the last file once exhausted.
    pub fn find_response(
        &self,
        method: &str,
        args: &BTreeMap<String, String>,
        body: Option<&str>,
        call_counts: &BTreeMap<usize, usize>,
    ) -> Option<(usize, &MockRule, String)> {
        for (rule_idx, rule) in self.responses.iter().enumerate() {
            if rule.method != method {
                continue;
            }

            let args_match = rule
                .args
                .iter()
                .all(|(key, matcher)| args.get(key).is_some_and(|v| matcher.matches(v)));
            if !args_match {
                continue;
            }

            if let Some(when) = &rule.when
                && !when.matches(body)
            {
                continue;
            }

            let file = if let Some(seq) = &rule.sequence {
                let count = call_counts.get(&rule_idx).copied().unwrap_or(0);
                let index = count.min(seq.len().saturating_sub(1));
                seq.get(index).cloned()
            } else {
                rule.file.clone()
            };

            if let Some(file) = file {
                return Some((rule_idx, rule, file));
            }
        }

        None
    }

    /// Generate a deterministic request key from `method` and sorted `args`.
    pub fn request_key(method: &str, args: &BTreeMap<String, String>) -> String {
        if args.is_empty() {
            return method.to_string();
        }
        let joined = args
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",");
        format!("{method}:{joined}")
    }
}

/// Errors produced when loading or matching a mock manifest.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("Failed to read manifest file {0}: {1}")]
    Io(PathBuf, std::io::Error),

    #[error("Failed to parse manifest {0}: {1}")]
    Parse(PathBuf, toml::de::Error),

    #[error("No matching response for method '{method}' with args {args:?}")]
    NoMatch {
        method: String,
        args: BTreeMap<String, String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_default_to_full_tracker_without_atomic_batch() {
        let manifest: Manifest = toml::from_str("").unwrap();
        let caps = manifest.capabilities.into_capabilities();
        assert_eq!(caps.backend_kind, "mock");
        assert!(caps.deletable_items);
        assert!(!caps.relation_kinds.is_empty());
        assert!(caps.unlink);
        assert!(caps.knowledge_base);
        assert!(caps.knowledge_hierarchy);
        assert!(caps.knowledge_comments);
        assert!(caps.history);
        assert!(caps.item_attachments);
        assert!(caps.comment_attachments);
        assert!(!caps.atomic_batch);
        assert!(caps.label_write);
        assert!(caps.schema_ddl);
        assert!(caps.filter.stages);
        assert!(!caps.filter.ready_dag);
    }

    #[test]
    fn capabilities_table_overrides_individual_fields() {
        let raw = r#"
[capabilities]
backend_kind = "planner-mock"
deletable_items = false
knowledge_base = false
atomic_batch = true
relation_kinds = []

[capabilities.filter]
ready_dag = true
milestone = false
"#;
        let manifest: Manifest = toml::from_str(raw).unwrap();
        let caps = manifest.capabilities.into_capabilities();
        assert_eq!(caps.backend_kind, "planner-mock");
        assert!(!caps.deletable_items);
        assert!(!caps.knowledge_base);
        assert!(caps.atomic_batch);
        assert!(caps.relation_kinds.is_empty());
        assert!(caps.schema_ddl);
        assert!(caps.filter.ready_dag);
        assert!(!caps.filter.milestone);
        assert!(caps.filter.stages);
    }

    #[test]
    fn find_response_matches_exact_wildcard_and_sequence() {
        let raw = r#"
[[responses]]
method = "get_item"
file = "demo1.json"
[responses.args]
key = "DEMO-1"

[[responses]]
method = "get_item"
sequence = ["first.json", "second.json"]
[responses.args]
key = "*"
"#;
        let manifest: Manifest = toml::from_str(raw).unwrap();
        let mut counts = BTreeMap::new();

        let args1 = BTreeMap::from([("key".to_string(), "DEMO-1".to_string())]);
        let (idx1, _, f) = manifest
            .find_response("get_item", &args1, None, &counts)
            .unwrap();
        assert_eq!(idx1, 0);
        assert_eq!(f, "demo1.json");

        let args2 = BTreeMap::from([("key".to_string(), "DEMO-2".to_string())]);
        let (idx2, _, f0) = manifest
            .find_response("get_item", &args2, None, &counts)
            .unwrap();
        assert_eq!(idx2, 1);
        assert_eq!(f0, "first.json");

        counts.insert(idx2, 1);
        let (_, _, f1) = manifest
            .find_response("get_item", &args2, None, &counts)
            .unwrap();
        assert_eq!(f1, "second.json");

        counts.insert(idx2, 5);
        let (_, _, f5) = manifest
            .find_response("get_item", &args2, None, &counts)
            .unwrap();
        assert_eq!(f5, "second.json");
    }

    #[test]
    fn sequence_counters_are_independent_per_rule_with_different_when_matchers() {
        let raw = r#"
[[responses]]
method = "search_items"
sequence = ["a1.json", "a2.json"]
[responses.when]
body_contains = "alpha"

[[responses]]
method = "search_items"
sequence = ["b1.json", "b2.json"]
[responses.when]
body_contains = "beta"
"#;
        let manifest: Manifest = toml::from_str(raw).unwrap();
        let mut counts = BTreeMap::new();
        let args = BTreeMap::from([("query".to_string(), "*".to_string())]);

        let (idx_a, _, fa1) = manifest
            .find_response("search_items", &args, Some("alpha"), &counts)
            .unwrap();
        assert_eq!(idx_a, 0);
        assert_eq!(fa1, "a1.json");
        *counts.entry(idx_a).or_insert(0) += 1;

        let (idx_b, _, fb1) = manifest
            .find_response("search_items", &args, Some("beta"), &counts)
            .unwrap();
        assert_eq!(idx_b, 1);
        assert_eq!(fb1, "b1.json");
        *counts.entry(idx_b).or_insert(0) += 1;

        let (_, _, fa2) = manifest
            .find_response("search_items", &args, Some("alpha"), &counts)
            .unwrap();
        assert_eq!(fa2, "a2.json");
    }

    #[test]
    fn condition_matcher_checks_body_contains_and_json_subset() {
        let raw = r#"
[[responses]]
method = "patch_item"
file = "priority.json"
[responses.when]
body_json = { priority = "High" }

[[responses]]
method = "patch_item"
file = "fallback.json"
[responses.when]
body_contains = "timeout"
"#;
        let manifest: Manifest = toml::from_str(raw).unwrap();
        let counts = BTreeMap::new();
        let args = BTreeMap::from([("key".to_string(), "PROJ-1".to_string())]);

        let (_, _, f1) = manifest
            .find_response(
                "patch_item",
                &args,
                Some(r#"{"title":"x","priority":"High"}"#),
                &counts,
            )
            .unwrap();
        assert_eq!(f1, "priority.json");

        let (_, _, f2) = manifest
            .find_response(
                "patch_item",
                &args,
                Some(r#"{"title":"Fix timeout"}"#),
                &counts,
            )
            .unwrap();
        assert_eq!(f2, "fallback.json");

        assert!(
            manifest
                .find_response("patch_item", &args, Some(r#"{"title":"other"}"#), &counts)
                .is_none()
        );
    }
}
