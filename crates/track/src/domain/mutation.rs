//! Mutation payloads for creating, patching, and transitioning work items.

use super::item::{AttributeValue, StageCategory};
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
pub struct CreateWorkItem {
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, AttributeValue>,
}

/// Field-only patch for updating an existing work item.
///
/// Workflow status changes intentionally live in [`TransitionRequest`] rather
/// than here so transition pre-checks and transition screens stay atomic.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItemPatch {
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, Option<AttributeValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
}

impl WorkItemPatch {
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

/// Request payload for transitioning a work item's workflow status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionRequest {
    pub target: TransitionTarget,
    /// Optional fields required on a transition screen (e.g. Jira `Resolution`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub transition_attributes: BTreeMap<String, AttributeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_unchanged_errors_on_direct_serialize_but_omits_in_struct() {
        let err = serde_json::to_string(&Patch::<String>::Unchanged).unwrap_err();
        assert!(err.to_string().contains("skip_serializing_if"));

        let empty_patch = WorkItemPatch::default();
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
