//! Adapter declarations for legacy field names and native workflow behavior.
//! These are independent of cached project metadata.

use crate::domain::{DomainError, DomainResult, is_state_field_name, unicode_eq_ignore_case};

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

/// Static semantics that cannot be inferred from a project's list of values.
/// An empty list of kinds/priorities in a partial schema does not imply read-only.
#[derive(Debug, Clone, Copy, Default)]
pub struct IssuePolicy {
    pub aliases: &'static [(&'static str, IssueField)],
    /// Native primary and secondary state fields can have project-specific names.
    pub named_state_fields: bool,
    /// User-facing reason for an unsupported write, including explicit clears.
    pub kind_read_only: Option<&'static str>,
    pub priority_read_only: Option<&'static str>,
}

impl IssuePolicy {
    pub fn field(&self, name: &str) -> Option<IssueField> {
        self.aliases
            .iter()
            .find(|(alias, _)| unicode_eq_ignore_case(alias, name))
            .map(|(_, field)| *field)
            .or_else(|| is_state_field_name(name).then_some(IssueField::Status))
    }

    pub fn check_writable(&self, kind: bool, priority: bool) -> DomainResult<()> {
        if kind && let Some(reason) = self.kind_read_only {
            return Err(DomainError::Unsupported(reason.into()));
        }
        if priority && let Some(reason) = self.priority_read_only {
            return Err(DomainError::Unsupported(reason.into()));
        }
        Ok(())
    }
}
