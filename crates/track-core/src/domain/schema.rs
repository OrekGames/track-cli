//! Project metadata and serializable per-project schema definitions.

use super::item::{ActorRef, Priority, StageCategory};
use super::mutation::TransitionTarget;
use super::query::WorkflowQueryDef;
use super::strings::unicode_eq_ignore_case;
use serde::{Deserialize, Serialize};

/// Full project representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// Canonical value type for a custom/extension field in [`ProjectSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldValueType {
    Text,
    Number,
    Bool,
    Date,
    Period,
    SingleEnum,
    MultiEnum,
    User,
}

/// Workflow status definition within a project or work-item kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSchemaDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub stage: StageCategory,
    pub ordinal: i32,
    /// Disambiguates `track i start` (`InProgress`) and `track i done` (`Done`)
    /// when a project defines multiple statuses in the same stage.
    #[serde(default)]
    pub is_default_for_stage: bool,
    /// Known valid source states (e.g. Jira transitions). `None` = unconstrained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_from: Option<Vec<String>>,
    /// Fields required when entering this state (e.g. Jira transition screens).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_attributes: Vec<String>,
}

/// Schema definition for one custom/extension field valid in `WorkItem.attributes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSchemaDef {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub value_type: FieldValueType,
    #[serde(default)]
    pub required_on_create: bool,
    /// If `Some(hint)`, setting via `--field` is rejected with `ReadOnlyField` + `hint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_values: Vec<String>,
    #[serde(default)]
    pub values_exhaustive: bool,
}

/// Optional per-work-item-kind schema overrides (e.g. Jira `Bug` vs `Epic`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindSchemaDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub states_override: Option<Vec<StatusSchemaDef>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_fields: Vec<FieldSchemaDef>,
}

/// Complete, serializable schema for a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSchema {
    pub project_key: String,
    /// True on backends like GitHub where every repo shares the same static schema.
    #[serde(default)]
    pub is_project_independent: bool,
    /// True when an unknown attribute name is a hard error (false = warning only, e.g. Jira).
    #[serde(default)]
    pub exhaustive_fields: bool,
    /// Native name of the status field on the backend (e.g. `"State"` on YouTrack, `"Status"` elsewhere).
    pub status_field_name: String,
    pub states: Vec<StatusSchemaDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub priorities: Vec<Priority>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<KindSchemaDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldSchemaDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignable_users: Vec<ActorRef>,
    /// Server-advertised workflow templates, overlaid below repo `[workflow_pack]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_templates: Vec<WorkflowQueryDef>,
}

impl ProjectSchema {
    /// Effective workflow states for `(project, kind)`.
    pub fn states_for_kind(&self, kind: Option<&str>) -> &[StatusSchemaDef] {
        kind.and_then(|k| {
            self.kinds
                .iter()
                .find(|kd| unicode_eq_ignore_case(&kd.name, k))
                .and_then(|kd| kd.states_override.as_deref())
        })
        .unwrap_or(&self.states)
    }

    /// Effective fields for `(project, kind)` (project base fields + kind-specific extras).
    pub fn fields_for_kind(&self, kind: Option<&str>) -> Vec<&FieldSchemaDef> {
        let mut out: Vec<&FieldSchemaDef> = self.fields.iter().collect();
        if let Some(k) = kind
            && let Some(kd) = self
                .kinds
                .iter()
                .find(|kd| unicode_eq_ignore_case(&kd.name, k))
        {
            out.extend(kd.extra_fields.iter());
        }
        out
    }

    /// Look up a field definition by canonical name or alias (Unicode case-insensitive).
    pub fn find_field(&self, name: &str, kind: Option<&str>) -> Option<&FieldSchemaDef> {
        let fields = self.fields_for_kind(kind);
        fields
            .iter()
            .copied()
            .find(|f| unicode_eq_ignore_case(&f.name, name))
            .or_else(|| {
                fields.into_iter().find(|f| {
                    f.aliases
                        .iter()
                        .any(|alias| unicode_eq_ignore_case(alias, name))
                })
            })
    }

    /// A project may have a separate custom field whose name is a portable
    /// status alias. An explicit native field takes precedence over the alias.
    pub fn is_primary_status(&self, name: &str, kind: Option<&str>) -> bool {
        if let Some(field) = self.find_field(name, kind) {
            unicode_eq_ignore_case(&field.name, &self.status_field_name)
        } else {
            unicode_eq_ignore_case(name, &self.status_field_name)
                || super::is_state_field_name(name)
        }
    }

    /// Look up a status definition by name or alias for `(project, kind)` (Unicode case-insensitive).
    pub fn find_status(&self, name: &str, kind: Option<&str>) -> Option<&StatusSchemaDef> {
        let states = self.states_for_kind(kind);
        states
            .iter()
            .find(|s| unicode_eq_ignore_case(&s.name, name))
            .or_else(|| {
                states.iter().find(|s| {
                    s.aliases
                        .iter()
                        .any(|alias| unicode_eq_ignore_case(alias, name))
                })
            })
    }

    /// Pick the default status for a canonical [`StageCategory`] in `(project, kind)`.
    ///
    /// Prefers a status marked `is_default_for_stage`, falling back to the lowest-ordinal
    /// status matching `stage`. On project-independent schemas (e.g. GitHub/GitLab),
    /// `Canceled` may fall back to `Done`. Non-terminal stages fall back to the
    /// default/lowest non-terminal status when no `InProgress` status exists only
    /// for `InProgress` or project-independent schemas.
    pub fn default_status_for_stage(
        &self,
        stage: StageCategory,
        kind: Option<&str>,
    ) -> Option<&StatusSchemaDef> {
        let states = self.states_for_kind(kind);
        let pick = |wanted: StageCategory| {
            states
                .iter()
                .find(|s| s.stage == wanted && s.is_default_for_stage)
                .or_else(|| {
                    states
                        .iter()
                        .filter(|s| s.stage == wanted)
                        .min_by_key(|s| s.ordinal)
                })
        };
        pick(stage)
            .or_else(|| {
                if stage == StageCategory::Canceled && self.is_project_independent {
                    pick(StageCategory::Done)
                } else {
                    None
                }
            })
            .or_else(|| {
                if !stage.is_terminal()
                    && (stage == StageCategory::InProgress || self.is_project_independent)
                    && !states.iter().any(|s| s.stage == StageCategory::InProgress)
                {
                    states
                        .iter()
                        .find(|s| !s.stage.is_terminal() && s.is_default_for_stage)
                        .or_else(|| {
                            states
                                .iter()
                                .filter(|s| !s.stage.is_terminal())
                                .min_by_key(|s| s.ordinal)
                        })
                } else {
                    None
                }
            })
    }

    /// Resolve a [`TransitionTarget`] against `(project, kind)`.
    pub fn resolve_transition_target(
        &self,
        target: &TransitionTarget,
        kind: Option<&str>,
    ) -> Option<&StatusSchemaDef> {
        match target {
            TransitionTarget::StatusName(name) => self.find_status(name, kind),
            TransitionTarget::Stage { stage } => self.default_status_for_stage(*stage, kind),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_schema() -> ProjectSchema {
        ProjectSchema {
            project_key: "PROJ".into(),
            is_project_independent: false,
            exhaustive_fields: true,
            status_field_name: "State".into(),
            states: vec![
                StatusSchemaDef {
                    name: "Open".into(),
                    aliases: vec!["To Do".into()],
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "In Dev".into(),
                    aliases: vec![],
                    stage: StageCategory::InProgress,
                    ordinal: 1,
                    is_default_for_stage: false,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "Active".into(),
                    aliases: vec![],
                    stage: StageCategory::InProgress,
                    ordinal: 2,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "Done".into(),
                    aliases: vec![],
                    stage: StageCategory::Done,
                    ordinal: 3,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
            ],
            priorities: vec![],
            kinds: vec![KindSchemaDef {
                name: "Epic".into(),
                states_override: Some(vec![StatusSchemaDef {
                    name: "Draft".into(),
                    aliases: vec![],
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                }]),
                required_fields: vec![],
                extra_fields: vec![],
            }],
            fields: vec![FieldSchemaDef {
                id: "f-1".into(),
                name: "Components".into(),
                aliases: vec!["Component".into()],
                value_type: FieldValueType::MultiEnum,
                required_on_create: false,
                read_only_hint: None,
                allowed_values: vec!["TLS".into(), "Auth".into()],
                values_exhaustive: true,
            }],
            assignable_users: vec![],
            server_templates: vec![],
        }
    }

    #[test]
    fn project_schema_resolves_default_stage_and_kind_override() {
        let schema = sample_schema();
        let active = schema
            .default_status_for_stage(StageCategory::InProgress, None)
            .unwrap();
        assert_eq!(active.name, "Active");

        assert_eq!(schema.states_for_kind(Some("epic")).len(), 1);
        assert_eq!(schema.states_for_kind(Some("epic"))[0].name, "Draft");
        assert_eq!(schema.states_for_kind(Some("Bug")).len(), 4);

        let field = schema.find_field("component", None).unwrap();
        assert_eq!(field.name, "Components");

        let status = schema.find_status("to do", None).unwrap();
        assert_eq!(status.name, "Open");

        // Project-specific schema must NOT fall back Canceled -> Done.
        assert!(
            schema
                .default_status_for_stage(StageCategory::Canceled, None)
                .is_none()
        );

        // Project-independent schema allows Canceled -> Done and non-terminal -> Open.
        let simple = ProjectSchema {
            project_key: "owner/repo".into(),
            is_project_independent: true,
            exhaustive_fields: true,
            status_field_name: "Status".into(),
            states: vec![
                StatusSchemaDef {
                    name: "open".into(),
                    aliases: vec![],
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "closed".into(),
                    aliases: vec![],
                    stage: StageCategory::Done,
                    ordinal: 1,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
            ],
            priorities: vec![],
            kinds: vec![],
            fields: vec![],
            assignable_users: vec![],
            server_templates: vec![],
        };
        assert_eq!(
            simple
                .default_status_for_stage(StageCategory::Canceled, None)
                .unwrap()
                .name,
            "closed"
        );
        assert_eq!(
            simple
                .default_status_for_stage(StageCategory::Blocked, None)
                .unwrap()
                .name,
            "open"
        );

        // Project-specific schema without InProgress allows InProgress fallback, NOT Blocked.
        let mut proj_two_state = simple.clone();
        proj_two_state.is_project_independent = false;
        assert_eq!(
            proj_two_state
                .default_status_for_stage(StageCategory::InProgress, None)
                .unwrap()
                .name,
            "open"
        );
        assert!(
            proj_two_state
                .default_status_for_stage(StageCategory::Blocked, None)
                .is_none()
        );
        assert!(
            proj_two_state
                .default_status_for_stage(StageCategory::Canceled, None)
                .is_none()
        );
    }
}
