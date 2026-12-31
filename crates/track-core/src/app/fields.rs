//! Resolve named assignments and workflow shortcuts before preparing a typed write.

use super::{WorkItemPatchDraft, WorkItemService};
use crate::domain::*;
use crate::ports::{AssigneePolicy, IssueField};
use std::collections::BTreeMap;

/// A named field may have different roles on two projects in one update.
pub enum FieldTarget<'a> {
    Project(&'a str),
    Items(&'a [String]),
}

/// Dedicated inputs plus legacy named assignments, before create/patch semantics.
#[derive(Debug, Default)]
pub struct IssueFields {
    pub priority: Option<String>,
    pub status: Option<TransitionTarget>,
    pub kind: Option<String>,
    pub assignees: Vec<String>,
    /// An explicit empty list means replace with no labels.
    pub labels: Option<Vec<String>>,
    pub custom: BTreeMap<String, String>,
}

impl WorkItemService<'_> {
    fn field_matches(
        &self,
        scope: &FieldTarget<'_>,
        matches: impl Fn(&ProjectSchema) -> bool,
    ) -> DomainResult<bool> {
        let lookup = self.ctx.lookup();
        match scope {
            FieldTarget::Project(project) => Ok(matches(lookup.schema(project)?.as_ref())),
            FieldTarget::Items(ids) => {
                let mut answer = None;
                for id in *ids {
                    let project = lookup
                        .resolve_target_schema_key(id, None, self.ctx.default_project.as_deref())
                        .ok_or_else(|| {
                            DomainError::InvalidInput(format!("Cannot resolve project for {id}"))
                        })?;
                    let value = matches(lookup.schema(&project)?.as_ref());
                    if answer.replace(value).is_some_and(|prev| prev != value) {
                        return Err(DomainError::InvalidInput(
                            "Field has different roles across projects".into(),
                        ));
                    }
                }
                answer.ok_or_else(|| DomainError::InvalidInput("No work item keys provided".into()))
            }
        }
    }

    pub fn resolve_fields(
        &self,
        scope: FieldTarget<'_>,
        mut fields: IssueFields,
        pairs: Vec<(String, String)>,
    ) -> DomainResult<IssueFields> {
        let policy = self.ctx.backend.issue_policy();
        let dedicated_assignees = !fields.assignees.is_empty();
        for (name, value) in pairs {
            let raw_role = policy.field(&name);
            let role = if raw_role == Some(IssueField::StatusUnlessCustom)
                || (policy.named_state_fields
                    && matches!(raw_role, None | Some(IssueField::Status)))
            {
                self.field_matches(&scope, |s| {
                    s.is_primary_status(&name, fields.kind.as_deref())
                })?
                .then_some(IssueField::Status)
            } else {
                raw_role
            };
            let duplicate = || DomainError::InvalidInput(format!("Duplicate value for '{name}'"));
            match role {
                Some(IssueField::Assignee) => {
                    let clear = |s: &str| s.is_empty() || s == "0";
                    if dedicated_assignees
                        || (!fields.assignees.is_empty()
                            && (policy.assignees != AssigneePolicy::Multiple
                                || clear(&value)
                                || fields.assignees.iter().any(|s| clear(s) || s == &value)))
                    {
                        return Err(duplicate());
                    }
                    fields.assignees.push(value);
                }
                Some(IssueField::Labels) => {
                    if fields.labels.is_some() {
                        return Err(duplicate());
                    }
                    fields.labels = Some(
                        value
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    );
                }
                Some(IssueField::Status | IssueField::StatusUnlessCustom) => {
                    if fields.status.is_some() || value.trim().is_empty() {
                        return Err(DomainError::InvalidInput(
                            "Provide one non-empty workflow status or --stage".into(),
                        ));
                    }
                    fields.status = Some(TransitionTarget::StatusName(value));
                }
                Some(IssueField::Priority | IssueField::Kind) => {
                    let dest = if role == Some(IssueField::Priority) {
                        &mut fields.priority
                    } else {
                        &mut fields.kind
                    };
                    if dest.replace(value).is_some() {
                        return Err(duplicate());
                    }
                }
                None => {
                    if fields
                        .custom
                        .keys()
                        .any(|k| unicode_eq_ignore_case(k, &name))
                    {
                        return Err(duplicate());
                    }
                    fields.custom.insert(name, value);
                }
            }
        }
        Ok(fields)
    }

    /// A named secondary workflow field is a patch. It must never also advance
    /// the primary workflow, even in a batch spanning multiple projects.
    pub fn secondary_state_patch(
        &self,
        ids: &[String],
        field: Option<&str>,
        target: &TransitionTarget,
    ) -> DomainResult<Option<WorkItemPatchDraft>> {
        let Some(field) = field else {
            return Ok(None);
        };
        if !self.ctx.backend.issue_policy().named_state_fields {
            if is_state_field_name(field) {
                return Ok(None);
            }
            return Err(DomainError::Unsupported(
                "This backend supports only the primary status field on start/complete".into(),
            ));
        }
        if self.field_matches(&FieldTarget::Items(ids), |s| {
            s.is_primary_status(field, None)
        })? {
            return Ok(None);
        }
        let TransitionTarget::StatusName(value) = target else {
            return Err(DomainError::InvalidInput(
                "Specify --state for a secondary state field".into(),
            ));
        };
        Ok(Some(WorkItemPatchDraft {
            attributes: BTreeMap::from([(
                field.to_owned(),
                Some(AttributeInput::Text(value.clone())),
            )]),
            ..Default::default()
        }))
    }
}
