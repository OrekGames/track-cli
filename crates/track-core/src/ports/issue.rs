//! Adapter declarations for legacy field names and native workflow behavior.
//! These are independent of cached project metadata.

use crate::domain::{
    CreateWorkItem, DomainError, DomainResult, Patch, WorkItemPatch, is_state_field_name,
    unicode_eq_ignore_case,
};
use std::collections::BTreeMap;

/// Destination of a named assignment before project-specific attribute coercion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueField {
    Assignee,
    Labels,
    Priority,
    Kind,
    Status,
    /// A workflow synonym only when no actual project field claims this name.
    StatusUnlessCustom,
}

/// Whether the adapter can assign multiple users to one work item.
/// A project-specific limit is checked by the adapter against native metadata.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AssigneePolicy {
    Single,
    Multiple,
    #[default]
    ProjectDefined,
}

/// Static semantics that cannot be inferred from a project's list of values.
/// An empty list of kinds/priorities in a partial schema does not imply read-only.
#[derive(Debug, Clone, Copy, Default)]
pub struct IssuePolicy {
    pub aliases: &'static [(&'static str, IssueField)],
    /// Native primary and secondary state fields can have project-specific names.
    pub named_state_fields: bool,
    pub assignees: AssigneePolicy,
    /// User-facing reason for an unsupported write, including explicit clears.
    pub kind_read_only: Option<&'static str>,
    pub priority_read_only: Option<&'static str>,
    pub milestone_read_only: Option<&'static str>,
    /// The same native destination is also writable as a named attribute.
    pub milestone_attribute: Option<&'static str>,
    /// A tracker may require an issue type even when changing it is allowed.
    pub kind_clear_error: Option<&'static str>,
}

impl IssuePolicy {
    pub fn field(&self, name: &str) -> Option<IssueField> {
        self.aliases
            .iter()
            .find(|(alias, _)| unicode_eq_ignore_case(alias, name))
            .map(|(_, field)| *field)
            .or_else(|| is_state_field_name(name).then_some(IssueField::Status))
    }

    pub fn check_create<A>(&self, command: &CreateWorkItem<A>) -> DomainResult<()> {
        self.check_create_fields(
            command.kind.as_deref(),
            command.priority.as_deref(),
            command.milestone.as_deref(),
            &command.assignees,
            &command.attributes,
        )
    }

    pub fn check_patch<A>(&self, patch: &WorkItemPatch<A>) -> DomainResult<()> {
        self.check_patch_fields(
            &patch.kind,
            &patch.priority,
            &patch.milestone,
            &patch.assignees,
            &patch.attributes,
        )
    }

    pub(crate) fn check_create_fields<A>(
        &self,
        kind: Option<&str>,
        priority: Option<&str>,
        milestone: Option<&str>,
        assignees: &[String],
        attributes: &BTreeMap<String, A>,
    ) -> DomainResult<()> {
        self.check_writable(
            kind.is_some(),
            priority.is_some(),
            milestone.is_some(),
            assignees,
            attributes,
        )
    }

    pub(crate) fn check_patch_fields<A>(
        &self,
        kind: &Patch<String>,
        priority: &Patch<String>,
        milestone: &Patch<String>,
        assignees: &Patch<Vec<String>>,
        attributes: &BTreeMap<String, A>,
    ) -> DomainResult<()> {
        if matches!(kind, Patch::Clear)
            && let Some(message) = self.kind_clear_error
        {
            return Err(DomainError::InvalidInput(message.into()));
        }
        self.check_writable(
            !kind.is_unchanged(),
            !priority.is_unchanged(),
            !milestone.is_unchanged(),
            assignees.as_set().map(Vec::as_slice).unwrap_or_default(),
            attributes,
        )
    }

    fn check_writable<A>(
        &self,
        kind: bool,
        priority: bool,
        milestone: bool,
        assignees: &[String],
        attributes: &BTreeMap<String, A>,
    ) -> DomainResult<()> {
        if kind && let Some(reason) = self.kind_read_only {
            return Err(DomainError::Unsupported(reason.into()));
        }
        if priority && let Some(reason) = self.priority_read_only {
            return Err(DomainError::Unsupported(reason.into()));
        }
        if milestone && let Some(reason) = self.milestone_read_only {
            return Err(DomainError::Unsupported(reason.into()));
        }
        if milestone
            && let Some(field) = self.milestone_attribute
            && attributes
                .keys()
                .any(|name| unicode_eq_ignore_case(name, field))
        {
            return Err(DomainError::InvalidInput(format!(
                "Duplicate value for '{field}': specify either milestone or the attribute"
            )));
        }
        if assignees.len() > 1 && assignees.iter().any(|s| matches!(s.trim(), "" | "0")) {
            return Err(DomainError::InvalidInput(
                "Cannot clear and set assignees together".into(),
            ));
        }
        if self.assignees == AssigneePolicy::Single && assignees.len() > 1 {
            return Err(DomainError::InvalidInput(
                "This backend supports at most one assignee per work item".into(),
            ));
        }
        Ok(())
    }
}
