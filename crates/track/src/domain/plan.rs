//! Declarative v3.0 execution plan (`track apply`), resume journal, and batch contracts.

use super::graph::RelationKind;
use super::mutation::{
    AttributeInput, BodyPatch, CreateWorkItem, LabelPatch, Patch, TransitionRequest,
    TransitionTarget, WorkItemPatch,
};
use super::query::FilterSpec;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Current schema version for [`DeclarativePlan`].
pub const PLAN_VERSION: u32 = 3;

/// Declarative multi-operation plan accepted by `track apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclarativePlan {
    pub version: u32,
    #[serde(default)]
    pub defaults: PlanDefaults,
    pub operations: Vec<PlanOp>,
}

/// Default settings applied to operations in a [`DeclarativePlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<bool>,
}

/// Deduplication query accepting either a backend-native query string or a
/// non-empty portable [`FilterSpec`].
///
/// Rejects empty filter objects (`{}`) and unknown filter fields so typos
/// cannot silently degrade into match-everything queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DedupeQuery {
    Native(String),
    Filter(Box<FilterSpec>),
}

impl Serialize for DedupeQuery {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Native(q) => s.serialize_str(q),
            Self::Filter(spec) => spec.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for DedupeQuery {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct DedupeQueryVisitor;

        impl<'de> Visitor<'de> for DedupeQueryVisitor {
            type Value = DedupeQuery;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a native query string or a non-empty FilterSpec object")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(DedupeQuery::Native(v.to_string()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(DedupeQuery::Native(v))
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                let spec = FilterSpec::deserialize(de::value::MapAccessDeserializer::new(map))?;
                if spec.is_empty() {
                    return Err(de::Error::custom(
                        "dedupe filter must specify at least one predicate",
                    ));
                }
                Ok(DedupeQuery::Filter(Box::new(spec)))
            }
        }

        d.deserialize_any(DedupeQueryVisitor)
    }
}

/// Action taken when a `dedupe` query matches an existing item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupeAction {
    Reuse,
}

/// Deduplication specification on `PlanOp::CreateItem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DedupeSpec {
    pub query: DedupeQuery,
    pub on_match: DedupeAction,
}

/// Single operation inside a v3.0 [`DeclarativePlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanOp {
    CreateItem {
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        ref_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milestone: Option<String>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<TransitionTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        assignees: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_key: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        attributes: BTreeMap<String, AttributeInput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dedupe: Option<DedupeSpec>,
    },
    PatchItem {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
        body: Patch<BodyPatch>,
        #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
        kind: Patch<String>,
        #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
        milestone: Patch<String>,
        #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
        priority: Patch<String>,
        #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
        assignees: Patch<Vec<String>>,
        #[serde(default, skip_serializing_if = "LabelPatch::is_unchanged")]
        labels: LabelPatch,
        #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
        parent_key: Patch<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        attributes: BTreeMap<String, Option<AttributeInput>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_version: Option<String>,
    },
    TransitionItem {
        item: String,
        target: TransitionTarget,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        transition_attributes: BTreeMap<String, AttributeInput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_version: Option<String>,
    },
    Comment {
        item: String,
        body: String,
    },
    Link {
        from: String,
        #[serde(default)]
        kind: RelationKind,
        to: String,
    },
    Unlink {
        from: String,
        relation_id: String,
    },
    DeleteItem {
        item: String,
    },
}

impl PlanOp {
    pub const fn op_name(&self) -> &'static str {
        match self {
            Self::CreateItem { .. } => "create_item",
            Self::PatchItem { .. } => "patch_item",
            Self::TransitionItem { .. } => "transition_item",
            Self::Comment { .. } => "comment",
            Self::Link { .. } => "link",
            Self::Unlink { .. } => "unlink",
            Self::DeleteItem { .. } => "delete_item",
        }
    }

    pub fn defined_ref(&self) -> Option<&str> {
        match self {
            Self::CreateItem {
                ref_name: Some(ref_name),
                ..
            } => Some(ref_name),
            _ => None,
        }
    }

    pub fn referenced_values(&self) -> Vec<&str> {
        match self {
            Self::CreateItem { parent_key, .. } => parent_key.iter().map(String::as_str).collect(),
            Self::PatchItem {
                item, parent_key, ..
            } => {
                let mut refs = vec![item.as_str()];
                if let Patch::Set(parent) = parent_key {
                    refs.push(parent.as_str());
                }
                refs
            }
            Self::TransitionItem { item, .. }
            | Self::Comment { item, .. }
            | Self::DeleteItem { item } => vec![item.as_str()],
            Self::Link { from, to, .. } => vec![from.as_str(), to.as_str()],
            Self::Unlink { from, .. } => vec![from.as_str()],
        }
    }
}

/// Fully schema-resolved operation passed to [`crate::ports::BatchPort::apply_atomic`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ResolvedPlanOp {
    CreateItem {
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        ref_name: Option<String>,
        command: CreateWorkItem,
    },
    PatchItem {
        key: String,
        patch: WorkItemPatch,
    },
    TransitionItem {
        key: String,
        request: TransitionRequest,
    },
    Comment {
        key: String,
        body: String,
    },
    Link {
        from: String,
        kind: RelationKind,
        to: String,
    },
    Unlink {
        from: String,
        relation_id: String,
    },
    DeleteItem {
        key: String,
    },
}

/// Execution outcome for a single operation in a declarative plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOpOutcome {
    pub index: usize,
    pub op: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "ref")]
    pub ref_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Aggregate counts for a [`PlanOutput`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSummary {
    pub total: usize,
    pub by_status: BTreeMap<String, usize>,
    pub by_op: BTreeMap<String, usize>,
}

/// Structured result emitted by `track apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOutput {
    pub success: bool,
    pub dry_run: bool,
    pub resumed: bool,
    pub summary: PlanSummary,
    pub refs: BTreeMap<String, String>,
    pub results: Vec<PlanOpOutcome>,
}

/// Persistent resume journal stored with `0600` permissions during sequential plan apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeJournal {
    pub version: u32,
    pub plan_checksum: String,
    #[serde(default)]
    pub completed: BTreeSet<usize>,
    #[serde(default)]
    pub refs: BTreeMap<String, String>,
    #[serde(default)]
    pub results: Vec<PlanOpOutcome>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::item::StageCategory;

    #[test]
    fn declarative_plan_v3_round_trip() {
        let json = r#"{
            "version": 3,
            "defaults": { "project": "PROJ", "validate": true },
            "operations": [
                {
                    "ref": "epic",
                    "op": "create_item",
                    "kind": "Epic",
                    "title": "Hexagonal v3 Refactor",
                    "priority": "High",
                    "labels": ["architecture"],
                    "attributes": { "Components": ["Core", "CLI"], "Points": 5 },
                    "dedupe": {
                        "query": {
                            "project": "PROJ",
                            "stages_not_in": ["done", "canceled"],
                            "text": "Hexagonal v3 Refactor"
                        },
                        "on_match": "reuse"
                    }
                },
                {
                    "ref": "task1",
                    "op": "create_item",
                    "title": "Define canonical WorkItem",
                    "parent_key": "$epic",
                    "status": { "stage": "in_progress" }
                },
                {
                    "op": "patch_item",
                    "item": "$epic",
                    "body": { "append": "\nTracked by $task1." },
                    "labels": { "add": ["v3"] },
                    "attributes": { "Components": null }
                },
                {
                    "op": "transition_item",
                    "item": "$task1",
                    "target": { "stage": "done" }
                },
                {
                    "op": "link",
                    "from": "$epic",
                    "to": "$task1"
                },
                {
                    "op": "unlink",
                    "from": "$epic",
                    "relation_id": "rel-1"
                }
            ]
        }"#;

        let plan: DeclarativePlan = serde_json::from_str(json).unwrap();
        assert_eq!(plan.version, PLAN_VERSION);
        assert_eq!(plan.operations.len(), 6);

        // Verify Link defaults kind to RelatesTo
        let PlanOp::Link { kind, .. } = &plan.operations[4] else {
            panic!("expected Link");
        };
        assert_eq!(*kind, RelationKind::RelatesTo);

        // Verify transition_item target
        let PlanOp::TransitionItem { target, .. } = &plan.operations[3] else {
            panic!("expected TransitionItem");
        };
        assert_eq!(
            *target,
            TransitionTarget::Stage {
                stage: StageCategory::Done
            }
        );

        // Round-trip serialization
        let serialized = serde_json::to_string(&plan).unwrap();
        let reparsed: DeclarativePlan = serde_json::from_str(&serialized).unwrap();
        assert_eq!(reparsed, plan);
    }

    #[test]
    fn dedupe_query_rejects_empty_filter_and_unknown_filter_keys() {
        // Empty filter object must fail
        let empty = r#"{"query": {}, "on_match": "reuse"}"#;
        assert!(serde_json::from_str::<DedupeSpec>(empty).is_err());

        // Typo in filter key must fail loudly and surface the unknown key
        let typo =
            r#"{"query": {"project": "PROJ", "stage_not_in": ["done"]}, "on_match": "reuse"}"#;
        let err = serde_json::from_str::<DedupeSpec>(typo).unwrap_err();
        assert!(
            err.to_string().contains("stage_not_in"),
            "expected typo field name in error, got: {err}"
        );

        // Native string works
        let native = r#"{"query": "project: PROJ #Unresolved", "on_match": "reuse"}"#;
        let spec: DedupeSpec = serde_json::from_str(native).unwrap();
        assert_eq!(
            spec.query,
            DedupeQuery::Native("project: PROJ #Unresolved".into())
        );
    }
}
