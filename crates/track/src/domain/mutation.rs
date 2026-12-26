//! Mutation payloads for creating, patching, and transitioning work items.

use super::error::{DomainError, DomainResult};
use super::item::{AttributeValue, StageCategory};
use super::strings::unicode_eq_ignore_case;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;

/// Tri-state field patch separating omitted (`Unchanged`), explicit `null` (`Clear`),
/// and a new value (`Set(T)`).
///
/// Always annotate struct fields with:
/// `#[serde(default, skip_serializing_if = "Patch::is_unchanged")]`
/// so `Unchanged` is omitted on serialization; attempting to serialize
/// `Patch::Unchanged` directly is an error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Patch<T> {
    #[default]
    Unchanged,
    Clear,
    Set(T),
}

impl<T> Patch<T> {
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    pub const fn is_clear(&self) -> bool {
        matches!(self, Self::Clear)
    }

    pub fn as_set(&self) -> Option<&T> {
        match self {
            Self::Set(v) => Some(v),
            Self::Unchanged | Self::Clear => None,
        }
    }
}

impl Patch<BodyPatch> {
    /// Resolve this body patch against `existing`.
    ///
    /// Returns `None` if `Unchanged`, `Some(None)` if `Clear`, and
    /// `Some(Some(new_body))` if `Set`.
    pub fn apply(&self, existing: Option<&str>) -> Option<Option<String>> {
        match self {
            Self::Unchanged => None,
            Self::Clear => Some(None),
            Self::Set(BodyPatch::Replace(md)) => Some(Some(md.clone())),
            Self::Set(BodyPatch::Append(md)) => {
                let next = match existing {
                    Some(prev) if !prev.is_empty() => format!("{prev}{md}"),
                    _ => md.clone(),
                };
                Some(Some(next))
            }
        }
    }
}

impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unchanged => Err(serde::ser::Error::custom(
                "Patch::Unchanged must be guarded by #[serde(skip_serializing_if = \"Patch::is_unchanged\")]",
            )),
            Self::Clear => s.serialize_none(),
            Self::Set(v) => s.serialize_some(v),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Patch<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(d)? {
            Some(v) => Self::Set(v),
            None => Self::Clear,
        })
    }
}

/// Body update directive supporting full replacement or lossless append.
///
/// Accepts a plain JSON string (`"new text"` -> `Replace`), `{"replace": "..."}`,
/// or `{"append": "..."}`. Rejects unknown fields, empty objects, and objects
/// specifying both `append` and `replace`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyPatch {
    Replace(String),
    Append(String),
}

#[derive(Serialize)]
struct BodyAppendSer<'a> {
    append: &'a str,
}

impl Serialize for BodyPatch {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Replace(md) => s.serialize_str(md),
            Self::Append(md) => BodyAppendSer { append: md }.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for BodyPatch {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct BodyPatchVisitor;

        impl<'de> Visitor<'de> for BodyPatchVisitor {
            type Value = BodyPatch;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string, {\"replace\": \"...\"}, or {\"append\": \"...\"}")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BodyPatch::Replace(v.to_string()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(BodyPatch::Replace(v))
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut append: Option<String> = None;
                let mut replace: Option<String> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "append" => {
                            if append.is_some() {
                                return Err(de::Error::duplicate_field("append"));
                            }
                            append = Some(map.next_value()?);
                        }
                        "replace" => {
                            if replace.is_some() {
                                return Err(de::Error::duplicate_field("replace"));
                            }
                            replace = Some(map.next_value()?);
                        }
                        other => {
                            return Err(de::Error::unknown_field(other, &["append", "replace"]));
                        }
                    }
                }

                match (append, replace) {
                    (Some(_), Some(_)) => Err(de::Error::custom(
                        "body patch cannot specify both 'append' and 'replace'",
                    )),
                    (Some(md), None) => Ok(BodyPatch::Append(md)),
                    (None, Some(md)) => Ok(BodyPatch::Replace(md)),
                    (None, None) => Err(de::Error::custom(
                        "body patch object must specify either 'append' or 'replace'",
                    )),
                }
            }
        }

        d.deserialize_any(BodyPatchVisitor)
    }
}

/// Label patch supporting omitted (`Unchanged`), full replacement (array or `null` -> `[]`),
/// or incremental `{ "add": [...], "remove": [...] }` delta.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LabelPatch {
    #[default]
    Unchanged,
    /// Full replacement (`[]` or `null` clears all labels).
    Replace(Vec<String>),
    /// Incremental delta (`{"add": ["bug"], "remove": ["triage"]}`).
    Modify {
        add: Vec<String>,
        remove: Vec<String>,
    },
}

impl LabelPatch {
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    /// Resolve this label patch against `existing`, deduplicating and removing
    /// case-insensitively while preserving order.
    ///
    /// Returns `None` when `Unchanged`, or `Some(next_labels)` otherwise.
    pub fn apply_to(&self, existing: &[String]) -> Option<Vec<String>> {
        match self {
            Self::Unchanged => None,
            Self::Replace(labels) => {
                let mut out: Vec<String> = Vec::with_capacity(labels.len());
                for label in labels {
                    if !out.iter().any(|l| unicode_eq_ignore_case(l, label)) {
                        out.push(label.clone());
                    }
                }
                Some(out)
            }
            Self::Modify { add, remove } => {
                let mut out: Vec<String> = Vec::with_capacity(existing.len() + add.len());
                for label in existing {
                    if !remove.iter().any(|r| unicode_eq_ignore_case(label, r))
                        && !out.iter().any(|l| unicode_eq_ignore_case(l, label))
                    {
                        out.push(label.clone());
                    }
                }
                for name in add {
                    if !out.iter().any(|l| unicode_eq_ignore_case(l, name)) {
                        out.push(name.clone());
                    }
                }
                Some(out)
            }
        }
    }
}

#[derive(Serialize)]
struct LabelModifySer<'a> {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    add: &'a Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remove: &'a Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelModifyWire {
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
}

impl Serialize for LabelPatch {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unchanged => Err(serde::ser::Error::custom(
                "LabelPatch::Unchanged must be guarded by #[serde(skip_serializing_if = \"LabelPatch::is_unchanged\")]",
            )),
            Self::Replace(labels) => labels.serialize(s),
            Self::Modify { add, remove } => {
                if add.is_empty() && remove.is_empty() {
                    return Err(serde::ser::Error::custom(
                        "LabelPatch::Modify must specify at least one label in 'add' or 'remove'",
                    ));
                }
                LabelModifySer { add, remove }.serialize(s)
            }
        }
    }
}

impl<'de> Deserialize<'de> for LabelPatch {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct LabelPatchVisitor;

        impl<'de> Visitor<'de> for LabelPatchVisitor {
            type Value = LabelPatch;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "null, an array of label strings, or {\"add\": [...], \"remove\": [...]}",
                )
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LabelPatch::Replace(Vec::new()))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LabelPatch::Replace(Vec::new()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut labels = Vec::new();
                while let Some(label) = seq.next_element::<String>()? {
                    labels.push(label);
                }
                Ok(LabelPatch::Replace(labels))
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                let wire =
                    LabelModifyWire::deserialize(de::value::MapAccessDeserializer::new(map))?;
                if wire.add.is_empty() && wire.remove.is_empty() {
                    return Err(de::Error::custom(
                        "label patch object must specify at least one label in 'add' or 'remove'",
                    ));
                }
                Ok(LabelPatch::Modify {
                    add: wire.add,
                    remove: wire.remove,
                })
            }
        }

        d.deserialize_any(LabelPatchVisitor)
    }
}

/// Untyped input from CLI `--field K=V` or declarative `apply` JSON before
/// schema-guided coercion into [`AttributeValue`].
///
/// Uses [`serde_json::Number`] to preserve exact integer vs float representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttributeInput {
    Text(String),
    Number(serde_json::Number),
    Bool(bool),
    List(Vec<String>),
}

impl AttributeInput {
    pub fn int(n: i64) -> Self {
        Self::Number(serde_json::Number::from(n))
    }

    pub fn float(f: f64) -> Option<Self> {
        serde_json::Number::from_f64(f).map(Self::Number)
    }
}

impl From<&AttributeInput> for AttributeValue {
    fn from(input: &AttributeInput) -> Self {
        match input {
            AttributeInput::Text(s) => Self::Text(s.clone()),
            AttributeInput::Number(n) => Self::Number(n.clone()),
            AttributeInput::Bool(b) => Self::Bool(*b),
            AttributeInput::List(vs) => Self::MultiEnum(vs.clone()),
        }
    }
}

impl From<AttributeValue> for AttributeInput {
    fn from(value: AttributeValue) -> Self {
        match value {
            AttributeValue::Text(s) | AttributeValue::Period(s) | AttributeValue::Enum(s) => {
                Self::Text(s)
            }
            AttributeValue::Number(n) => Self::Number(n),
            AttributeValue::Bool(b) => Self::Bool(b),
            AttributeValue::Date(d) => Self::Text(d.to_string()),
            AttributeValue::MultiEnum(vs) => Self::List(vs),
            AttributeValue::User(u) => Self::Text(u.handle),
            AttributeValue::Json(v) => match v {
                serde_json::Value::String(s) => Self::Text(s),
                serde_json::Value::Number(n) => Self::Number(n),
                serde_json::Value::Bool(b) => Self::Bool(b),
                serde_json::Value::Array(items)
                    if items.iter().all(serde_json::Value::is_string) =>
                {
                    Self::List(
                        items
                            .into_iter()
                            .filter_map(|v| match v {
                                serde_json::Value::String(s) => Some(s),
                                _ => None,
                            })
                            .collect(),
                    )
                }
                other => Self::Text(other.to_string()),
            },
        }
    }
}

/// Target for a workflow status transition: either an explicit backend status
/// name (`"Done"`) or a canonical stage (`{"stage": "in_progress"}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionTarget {
    Stage { stage: StageCategory },
    StatusName(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StageTargetWire {
    stage: StageCategory,
}

impl Serialize for TransitionTarget {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::StatusName(name) => s.serialize_str(name),
            Self::Stage { stage } => StageTargetWire { stage: *stage }.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for TransitionTarget {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct TransitionTargetVisitor;

        impl<'de> Visitor<'de> for TransitionTargetVisitor {
            type Value = TransitionTarget;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a status name string or {\"stage\": \"<stage_category>\"}")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(TransitionTarget::StatusName(v.to_string()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(TransitionTarget::StatusName(v))
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                let wire =
                    StageTargetWire::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(TransitionTarget::Stage { stage: wire.stage })
            }
        }

        d.deserialize_any(TransitionTargetVisitor)
    }
}

/// Command payload for creating a new work item via [`crate::ports::CorePort::create_item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkItem<A = AttributeValue> {
    pub project_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_status: Option<TransitionTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_key: Option<String>,
    #[serde(default = "BTreeMap::new", skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, A>,
}

impl<A> Default for CreateWorkItem<A> {
    fn default() -> Self {
        Self {
            project_key: String::new(),
            kind: None,
            milestone: None,
            title: String::new(),
            body: None,
            initial_status: None,
            priority: None,
            assignees: Vec::new(),
            labels: Vec::new(),
            parent_key: None,
            attributes: BTreeMap::new(),
        }
    }
}

impl CreateWorkItem {
    /// Convert typed [`AttributeValue`] entries to untyped [`AttributeInput`]
    /// so `--json` payloads can pass through schema validation.
    pub fn into_untyped(self) -> CreateWorkItem<AttributeInput> {
        CreateWorkItem {
            project_key: self.project_key,
            kind: self.kind,
            milestone: self.milestone,
            title: self.title,
            body: self.body,
            initial_status: self.initial_status,
            priority: self.priority,
            assignees: self.assignees,
            labels: self.labels,
            parent_key: self.parent_key,
            attributes: self
                .attributes
                .into_iter()
                .map(|(k, v)| (k, AttributeInput::from(v)))
                .collect(),
        }
    }
}

/// Field-only patch for updating an existing work item.
///
/// Workflow status changes intentionally live in [`TransitionRequest`] rather
/// than here so transition pre-checks and transition screens stay atomic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkItemPatch<A = AttributeValue> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub body: Patch<BodyPatch>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub kind: Patch<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub milestone: Patch<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub priority: Patch<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub assignees: Patch<Vec<String>>,
    #[serde(default, skip_serializing_if = "LabelPatch::is_unchanged")]
    pub labels: LabelPatch,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub parent_key: Patch<String>,
    /// `Some(v)` sets the attribute; `None` (`null` in JSON) clears it; absent key leaves it unchanged.
    #[serde(default = "BTreeMap::new", skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, Option<A>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
}

impl<A> Default for WorkItemPatch<A> {
    fn default() -> Self {
        Self {
            title: None,
            body: Patch::Unchanged,
            kind: Patch::Unchanged,
            milestone: Patch::Unchanged,
            priority: Patch::Unchanged,
            assignees: Patch::Unchanged,
            labels: LabelPatch::Unchanged,
            parent_key: Patch::Unchanged,
            attributes: BTreeMap::new(),
            expected_version: None,
        }
    }
}

impl<A> WorkItemPatch<A> {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.body.is_unchanged()
            && self.kind.is_unchanged()
            && self.milestone.is_unchanged()
            && self.priority.is_unchanged()
            && self.assignees.is_unchanged()
            && self.labels.is_unchanged()
            && self.parent_key.is_unchanged()
            && self.attributes.is_empty()
    }
}

impl WorkItemPatch {
    /// Convert typed [`AttributeValue`] entries to untyped [`AttributeInput`]
    /// so `--json` payloads can pass through schema validation.
    pub fn into_untyped(self) -> WorkItemPatch<AttributeInput> {
        WorkItemPatch {
            title: self.title,
            body: self.body,
            kind: self.kind,
            milestone: self.milestone,
            priority: self.priority,
            assignees: self.assignees,
            labels: self.labels,
            parent_key: self.parent_key,
            attributes: self
                .attributes
                .into_iter()
                .map(|(k, v)| (k, v.map(AttributeInput::from)))
                .collect(),
            expected_version: self.expected_version,
        }
    }
}

/// Request payload for transitioning a work item's workflow status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionRequest<A = AttributeValue> {
    pub target: TransitionTarget,
    /// Optional fields required on a transition screen (e.g. Jira `Resolution`).
    #[serde(default = "BTreeMap::new", skip_serializing_if = "BTreeMap::is_empty")]
    pub transition_attributes: BTreeMap<String, A>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
}

impl TransitionRequest {
    /// Convert typed [`AttributeValue`] entries to untyped [`AttributeInput`]
    /// so `--json` payloads can pass through schema validation.
    pub fn into_untyped(self) -> TransitionRequest<AttributeInput> {
        TransitionRequest {
            target: self.target,
            transition_attributes: self
                .transition_attributes
                .into_iter()
                .map(|(k, v)| (k, AttributeInput::from(v)))
                .collect(),
            comment: self.comment,
            expected_version: self.expected_version,
        }
    }
}

/// Enforce an optimistic concurrency precondition, returning [`DomainError::Conflict`]
/// when `expected` is `Some` and does not match `actual`.
pub fn check_expected_version(
    expected: Option<&str>,
    actual: Option<&str>,
    key: &str,
) -> DomainResult<()> {
    if let Some(expected) = expected
        && actual != Some(expected)
    {
        return Err(DomainError::Conflict(format!(
            "Version mismatch for '{key}': expected '{expected}', found '{}'",
            actual.unwrap_or("<none>")
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_unchanged_errors_on_direct_serialize_but_omits_in_struct() {
        let err = serde_json::to_string(&Patch::<String>::Unchanged).unwrap_err();
        assert!(err.to_string().contains("skip_serializing_if"));

        let empty_patch = WorkItemPatch::<AttributeValue>::default();
        assert!(empty_patch.is_empty());
        assert_eq!(serde_json::to_string(&empty_patch).unwrap(), "{}");

        let parsed: WorkItemPatch =
            serde_json::from_str(r#"{"priority":null,"kind":"Bug"}"#).unwrap();
        assert_eq!(parsed.priority, Patch::Clear);
        assert_eq!(parsed.kind, Patch::Set("Bug".into()));
        assert_eq!(parsed.milestone, Patch::Unchanged);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            serde_json::json!({"kind": "Bug", "priority": null})
        );
    }

    #[test]
    fn body_patch_handles_plain_replace_append_and_rejects_dual_or_unknown() {
        let plain: BodyPatch = serde_json::from_str(r#""hello""#).unwrap();
        assert_eq!(plain, BodyPatch::Replace("hello".into()));
        assert_eq!(serde_json::to_string(&plain).unwrap(), r#""hello""#);

        let replace: BodyPatch = serde_json::from_str(r#"{"replace":"new"}"#).unwrap();
        assert_eq!(replace, BodyPatch::Replace("new".into()));

        let append: BodyPatch = serde_json::from_str(r#"{"append":"\nmore"}"#).unwrap();
        assert_eq!(append, BodyPatch::Append("\nmore".into()));
        assert_eq!(
            serde_json::to_string(&append).unwrap(),
            r#"{"append":"\nmore"}"#
        );

        // Must fail when both keys are provided
        let dual = serde_json::from_str::<BodyPatch>(r#"{"append":"a","replace":"b"}"#);
        assert!(dual.is_err());

        // Must fail on unknown key or empty object
        assert!(serde_json::from_str::<BodyPatch>(r#"{"append":"a","extra":"x"}"#).is_err());
        assert!(serde_json::from_str::<BodyPatch>(r#"{}"#).is_err());
    }

    #[test]
    fn body_patch_and_label_patch_apply_helpers() {
        assert_eq!(Patch::<BodyPatch>::Unchanged.apply(Some("a")), None);
        assert_eq!(Patch::<BodyPatch>::Clear.apply(Some("a")), Some(None));
        assert_eq!(
            Patch::Set(BodyPatch::Replace("b".into())).apply(Some("a")),
            Some(Some("b".into()))
        );
        assert_eq!(
            Patch::Set(BodyPatch::Append("\nb".into())).apply(Some("a")),
            Some(Some("a\nb".into()))
        );
        assert_eq!(
            Patch::Set(BodyPatch::Append("b".into())).apply(Some("")),
            Some(Some("b".into()))
        );
        assert_eq!(
            Patch::Set(BodyPatch::Append("b".into())).apply(None),
            Some(Some("b".into()))
        );

        let existing = vec!["Bug".into(), "Triage".into(), "P1".into()];
        assert_eq!(LabelPatch::Unchanged.apply_to(&existing), None);
        assert_eq!(
            LabelPatch::Replace(vec!["bug".into(), "BUG".into(), "ui".into()]).apply_to(&existing),
            Some(vec!["bug".into(), "ui".into()])
        );
        assert_eq!(
            LabelPatch::Modify {
                add: vec!["bug".into(), "Urgent".into()],
                remove: vec!["triage".into()],
            }
            .apply_to(&existing),
            Some(vec!["Bug".into(), "P1".into(), "Urgent".into()])
        );
    }

    #[test]
    fn label_patch_explicit_serde_and_edge_cases() {
        // Direct serialize of Unchanged must fail
        assert!(serde_json::to_string(&LabelPatch::Unchanged).is_err());

        // null -> Replace([])
        let from_null: LabelPatch = serde_json::from_str("null").unwrap();
        assert_eq!(from_null, LabelPatch::Replace(vec![]));

        // Inside WorkItemPatch: omitted -> Unchanged, null -> Replace([])
        let omitted: WorkItemPatch = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.labels, LabelPatch::Unchanged);
        let cleared: WorkItemPatch = serde_json::from_str(r#"{"labels":null}"#).unwrap();
        assert_eq!(cleared.labels, LabelPatch::Replace(vec![]));

        // Array -> Replace
        let arr: LabelPatch = serde_json::from_str(r#"["bug","p1"]"#).unwrap();
        assert_eq!(arr, LabelPatch::Replace(vec!["bug".into(), "p1".into()]));
        assert_eq!(serde_json::to_string(&arr).unwrap(), r#"["bug","p1"]"#);

        // Modify delta
        let delta: LabelPatch =
            serde_json::from_str(r#"{"add":["bug"],"remove":["triage"]}"#).unwrap();
        assert_eq!(
            delta,
            LabelPatch::Modify {
                add: vec!["bug".into()],
                remove: vec!["triage".into()],
            }
        );
        assert_eq!(
            serde_json::to_value(&delta).unwrap(),
            serde_json::json!({"add": ["bug"], "remove": ["triage"]})
        );

        // Reject empty {}, empty {add:[], remove:[]}, and unknown fields like {set:[...]}
        assert!(serde_json::from_str::<LabelPatch>(r#"{}"#).is_err());
        assert!(serde_json::from_str::<LabelPatch>(r#"{"add":[],"remove":[]}"#).is_err());
        assert!(serde_json::from_str::<LabelPatch>(r#"{"set":["bug"]}"#).is_err());
    }

    #[test]
    fn transition_target_custom_deserialize_and_helpful_errors() {
        let by_name: TransitionTarget = serde_json::from_str(r#""In Review""#).unwrap();
        assert_eq!(by_name, TransitionTarget::StatusName("In Review".into()));
        assert_eq!(serde_json::to_string(&by_name).unwrap(), r#""In Review""#);

        let by_stage: TransitionTarget =
            serde_json::from_str(r#"{"stage":"in_progress"}"#).unwrap();
        assert_eq!(
            by_stage,
            TransitionTarget::Stage {
                stage: StageCategory::InProgress
            }
        );
        assert_eq!(
            serde_json::to_string(&by_stage).unwrap(),
            r#"{"stage":"in_progress"}"#
        );

        // Typo surfaces StageCategory variants instead of generic untagged error
        let err =
            serde_json::from_str::<TransitionTarget>(r#"{"stage":"in-progress"}"#).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("in_progress"),
            "expected valid stage variants in error, got: {msg}"
        );

        // Extra field rejected
        assert!(serde_json::from_str::<TransitionTarget>(r#"{"stage":"done","extra":1}"#).is_err());
    }

    #[test]
    fn attribute_input_preserves_integer_vs_float() {
        let int_in: AttributeInput = serde_json::from_str("3").unwrap();
        assert_eq!(int_in, AttributeInput::int(3));
        assert_eq!(serde_json::to_string(&int_in).unwrap(), "3");

        let float_in: AttributeInput = serde_json::from_str("3.5").unwrap();
        assert_eq!(float_in, AttributeInput::float(3.5).unwrap());
        assert_eq!(serde_json::to_string(&float_in).unwrap(), "3.5");
    }

    #[test]
    fn mutation_payloads_deny_unknown_fields_and_convert_untyped() {
        assert!(
            serde_json::from_str::<CreateWorkItem>(r#"{"project_key":"P","title":"T","extra":1}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<WorkItemPatch>(r#"{"extra":1}"#).is_err());
        assert!(
            serde_json::from_str::<TransitionRequest>(r#"{"target":"Done","extra":1}"#).is_err()
        );

        let typed = CreateWorkItem {
            project_key: "P".into(),
            title: "T".into(),
            attributes: BTreeMap::from([("Points".into(), AttributeValue::int(5))]),
            ..Default::default()
        };
        let untyped = typed.into_untyped();
        assert_eq!(
            untyped.attributes.get("Points"),
            Some(&AttributeInput::int(5))
        );

        assert!(check_expected_version(None, Some("v1"), "P-1").is_ok());
        assert!(check_expected_version(Some("v1"), Some("v1"), "P-1").is_ok());
        assert!(matches!(
            check_expected_version(Some("v1"), Some("v2"), "P-1"),
            Err(DomainError::Conflict(_))
        ));
    }

    #[test]
    fn work_item_patch_attributes_map_clear_vs_set() {
        let raw =
            r#"{"attributes":{"Components":null,"Story Points":{"kind":"number","value":5}}}"#;
        let patch: WorkItemPatch = serde_json::from_str(raw).unwrap();
        assert_eq!(patch.attributes.get("Components"), Some(&None));
        assert_eq!(
            patch.attributes.get("Story Points"),
            Some(&Some(AttributeValue::int(5)))
        );
        let round_trip = serde_json::to_string(&patch).unwrap();
        assert_eq!(round_trip, raw);
    }
}
