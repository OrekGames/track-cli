//! Declarative v3.0 execution plan (`track apply`), resume journal, and batch contracts.

use super::error::ErrorCode;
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

impl DeclarativePlan {
    /// The public plan and RelationKind deserializers canonicalize aliases.
    /// For graphs with their own aliases, project just the original spellings
    /// from the same bytes *after* strict typed parsing has checked every field.
    /// Never round-trip a JSON object map, which would hide duplicate keys.
    pub(crate) fn resolve_link_inputs(
        &mut self,
        raw_bytes: &[u8],
        aliases: &[(&str, RelationKind)],
    ) -> Result<(), (usize, String)> {
        if aliases.is_empty() {
            return Ok(());
        }
        let Some(first) = self
            .operations
            .iter()
            .position(|op| matches!(op, PlanOp::Link { .. }))
        else {
            return Ok(());
        };

        #[derive(Deserialize)]
        struct Inputs {
            operations: Vec<Operation>,
        }

        #[derive(Deserialize)]
        #[serde(tag = "op", rename_all = "snake_case")]
        enum Operation {
            Link {
                kind: Option<String>,
            },
            #[serde(other)]
            Other,
        }

        let inputs: Inputs =
            serde_json::from_slice(raw_bytes).map_err(|err| (first, err.to_string()))?;
        for (idx, (op, input)) in self
            .operations
            .iter_mut()
            .zip(inputs.operations)
            .enumerate()
        {
            if let (PlanOp::Link { kind, .. }, Operation::Link { kind: Some(raw) }) = (op, input) {
                *kind = RelationKind::resolve(&raw, aliases).map_err(|err| (idx, err))?;
            }
        }
        Ok(())
    }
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

    /// Return all `$ident` tokens embedded inside free-text fields (`title`, `body`, `comment`).
    pub fn text_refs(&self) -> Vec<&str> {
        let mut refs = Vec::new();
        match self {
            Self::CreateItem { title, body, .. } => {
                refs.extend(extract_text_refs(title));
                if let Some(body) = body {
                    refs.extend(extract_text_refs(body));
                }
            }
            Self::PatchItem { title, body, .. } => {
                if let Some(title) = title {
                    refs.extend(extract_text_refs(title));
                }
                if let Patch::Set(BodyPatch::Replace(md) | BodyPatch::Append(md)) = body {
                    refs.extend(extract_text_refs(md));
                }
            }
            Self::TransitionItem {
                comment: Some(comment),
                ..
            } => {
                refs.extend(extract_text_refs(comment));
            }
            Self::Comment { body, .. } => {
                refs.extend(extract_text_refs(body));
            }
            _ => {}
        }
        refs
    }

    /// Convert a `CreateItem` variant into an untyped [`CreateWorkItem<AttributeInput>`].
    pub fn into_create_draft(self, project_key: String) -> Option<CreateWorkItem<AttributeInput>> {
        match self {
            Self::CreateItem {
                kind,
                milestone,
                title,
                body,
                status,
                priority,
                assignees,
                labels,
                parent_key,
                attributes,
                ..
            } => Some(CreateWorkItem {
                project_key,
                kind,
                milestone,
                title,
                body,
                initial_status: status,
                priority,
                assignees,
                labels,
                parent_key,
                attributes,
            }),
            _ => None,
        }
    }

    /// Convert a `PatchItem` variant into an untyped [`WorkItemPatch<AttributeInput>`].
    pub fn into_patch_draft(self) -> Option<WorkItemPatch<AttributeInput>> {
        match self {
            Self::PatchItem {
                title,
                body,
                kind,
                milestone,
                priority,
                assignees,
                labels,
                parent_key,
                attributes,
                expected_version,
                ..
            } => Some(WorkItemPatch {
                title,
                body,
                kind,
                milestone,
                priority,
                assignees,
                labels,
                parent_key,
                attributes,
                expected_version,
            }),
            _ => None,
        }
    }

    /// Convert a `TransitionItem` variant into an untyped [`TransitionRequest<AttributeInput>`].
    pub fn into_transition_draft(self) -> Option<TransitionRequest<AttributeInput>> {
        match self {
            Self::TransitionItem {
                target,
                transition_attributes,
                comment,
                expected_version,
                ..
            } => Some(TransitionRequest {
                target,
                transition_attributes,
                comment,
                expected_version,
            }),
            _ => None,
        }
    }
}

/// Extract maximal `$ident` tokens (`[A-Za-z_][A-Za-z0-9_-]*`) from `text` in a single pass.
///
/// Escaped `$$` sequences are skipped verbatim.
pub fn extract_text_refs(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                i += 2;
                continue;
            }
            if let Some(&next) = bytes.get(i + 1)
                && is_ref_start(next)
            {
                let start = i + 1;
                let mut end = start + 1;
                while end < bytes.len() && is_ref_continue(bytes[end]) {
                    end += 1;
                }
                out.push(&text[start..end]);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Expand `$ident` references in `text` in a single pass without re-scanning
/// substituted values. Escaped `$$` becomes a literal `$`. Unknown `$ident`
/// tokens are left intact.
pub fn expand_refs_in_text(text: &str, refs: &BTreeMap<String, String>) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                out.push_str(&text[last..i]);
                out.push('$');
                i += 2;
                last = i;
                continue;
            }
            if let Some(&next) = bytes.get(i + 1)
                && is_ref_start(next)
            {
                let start = i + 1;
                let mut end = start + 1;
                while end < bytes.len() && is_ref_continue(bytes[end]) {
                    end += 1;
                }
                let name = &text[start..end];
                if let Some(val) = refs.get(name) {
                    out.push_str(&text[last..i]);
                    out.push_str(val);
                    last = end;
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

const fn is_ref_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

const fn is_ref_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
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

/// Typed status for a [`PlanOpOutcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanOpStatus {
    Created,
    Reused,
    Updated,
    Transitioned,
    Commented,
    Linked,
    Unlinked,
    Deleted,
    Planned,
    Skipped,
    Failed,
}

impl PlanOpStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Reused => "reused",
            Self::Updated => "updated",
            Self::Transitioned => "transitioned",
            Self::Commented => "commented",
            Self::Linked => "linked",
            Self::Unlinked => "unlinked",
            Self::Deleted => "deleted",
            Self::Planned => "planned",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for PlanOpStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Execution outcome for a single operation in a declarative plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOpOutcome {
    pub index: usize,
    pub op: String,
    pub status: PlanOpStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "ref")]
    pub ref_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The category of the original failure, independent of the batch exit status.
    /// Omitted on success and absent in journals written by earlier versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ErrorCode>,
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
    /// A sequential plan can have at most one unfinished create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_create: Option<(usize, String)>,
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

    #[test]
    fn text_ref_scanner_handles_boundaries_escapes_and_single_pass() {
        let refs = BTreeMap::from([
            ("task1".into(), "PROJ-1".into()),
            ("task10".into(), "PROJ-10".into()),
            ("dry".into(), "<dry-run:$task1>".into()),
        ]);

        assert_eq!(
            extract_text_refs("See $task1, $task10, $task_dir, $$escaped, $100, and $."),
            vec!["task1", "task10", "task_dir"]
        );
        assert_eq!(
            expand_refs_in_text(
                "See $task1, $task10, $task_dir, $$task1, $100, $dry.",
                &refs
            ),
            "See PROJ-1, PROJ-10, $task_dir, $task1, $100, <dry-run:$task1>."
        );
    }

    #[test]
    fn plan_op_status_serde_and_display() {
        assert_eq!(PlanOpStatus::Created.as_str(), "created");
        assert_eq!(PlanOpStatus::Failed.to_string(), "failed");
        assert_eq!(
            serde_json::to_string(&PlanOpStatus::Transitioned).unwrap(),
            r#""transitioned""#
        );
        assert_eq!(
            serde_json::from_str::<PlanOpStatus>(r#""reused""#).unwrap(),
            PlanOpStatus::Reused
        );
    }
}
