//! Domain errors, stable error codes, and field/schema validation types.

use super::schema::FieldSchemaDef;
use super::strings::{nearest, unicode_eq_ignore_case};
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

/// Canonical alias pairs for the workflow status field.
pub const STATE_FIELD_ALIASES: &[(&str, &str)] = &[("State", "Status"), ("Stage", "Status")];

/// True for `"Status"` or one of [`STATE_FIELD_ALIASES`], compared case-insensitively.
pub fn is_state_field_name(name: &str) -> bool {
    unicode_eq_ignore_case(name, "Status")
        || STATE_FIELD_ALIASES
            .iter()
            .any(|(alias, _)| unicode_eq_ignore_case(alias, name))
}

/// Stable machine-readable error code for domain and backend failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Auth,
    Permission,
    ItemNotFound,
    ProjectNotFound,
    NotFound,
    InvalidInput,
    Unsupported,
    UnsupportedFilter,
    UnknownField,
    InvalidValue,
    ReadOnlyField,
    InvalidState,
    Conflict,
    PartialFailure,
    RateLimited,
    Server,
    Api,
    Network,
    Parse,
    PaginationStalled,
    Io,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Permission => "permission",
            Self::ItemNotFound => "item_not_found",
            Self::ProjectNotFound => "project_not_found",
            Self::NotFound => "not_found",
            Self::InvalidInput => "invalid_input",
            Self::Unsupported => "unsupported",
            Self::UnsupportedFilter => "unsupported_filter",
            Self::UnknownField => "unknown_field",
            Self::InvalidValue => "invalid_value",
            Self::ReadOnlyField => "read_only_field",
            Self::InvalidState => "invalid_state",
            Self::Conflict => "conflict",
            Self::PartialFailure => "partial_failure",
            Self::RateLimited => "rate_limited",
            Self::Server => "server",
            Self::Api => "api",
            Self::Network => "network",
            Self::Parse => "parse",
            Self::PaginationStalled => "pagination_stalled",
            Self::Io => "io",
        }
    }

    /// Whether retrying the exact same operation later may succeed.
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Network | Self::RateLimited | Self::Server)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Verdict on one value against a schema field's allowed values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueCheck {
    Valid,
    Invalid { valid_values: Vec<String> },
    Unknown,
}

/// Check whether `value` is a valid member of `field.allowed_values`.
///
/// Fields without exhaustive value lists (or empty allowed lists) yield
/// [`ValueCheck::Unknown`].
pub fn check_field_membership(field: &FieldSchemaDef, value: &str) -> ValueCheck {
    if !field.values_exhaustive || field.allowed_values.is_empty() {
        return ValueCheck::Unknown;
    }
    if field
        .allowed_values
        .iter()
        .any(|known| unicode_eq_ignore_case(known, value))
    {
        ValueCheck::Valid
    } else {
        ValueCheck::Invalid {
            valid_values: field.allowed_values.clone(),
        }
    }
}

/// A single schema or field validation problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FieldProblem {
    DuplicateField {
        name: String,
    },
    UnknownField {
        name: String,
        available: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggestion: Option<String>,
    },
    InvalidValue {
        field: String,
        value: String,
        valid_values: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggestion: Option<String>,
    },
    ReadOnlyField {
        name: String,
        hint: String,
    },
    InvalidState {
        requested: String,
        valid_states: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggestion: Option<String>,
    },
    MissingRequired {
        field: String,
    },
}

impl FieldProblem {
    pub fn unknown_field(name: &str, available: Vec<String>) -> Self {
        let suggestion = nearest(name, &available).map(str::to_string);
        Self::UnknownField {
            name: name.to_string(),
            available,
            suggestion,
        }
    }

    pub fn invalid_value(field: &str, value: &str, valid_values: Vec<String>) -> Self {
        let suggestion = nearest(value, &valid_values).map(str::to_string);
        Self::InvalidValue {
            field: field.to_string(),
            value: value.to_string(),
            valid_values,
            suggestion,
        }
    }

    pub fn invalid_state(requested: &str, valid_states: Vec<String>) -> Self {
        let suggestion = nearest(requested, &valid_states).map(str::to_string);
        Self::InvalidState {
            requested: requested.to_string(),
            valid_states,
            suggestion,
        }
    }

    pub fn read_only(name: &str, hint: impl Into<String>) -> Self {
        Self::ReadOnlyField {
            name: name.to_string(),
            hint: hint.into(),
        }
    }

    pub fn missing_required(field: &str) -> Self {
        Self::MissingRequired {
            field: field.to_string(),
        }
    }

    pub const fn error_code(&self) -> ErrorCode {
        match self {
            Self::DuplicateField { .. } => ErrorCode::InvalidInput,
            Self::UnknownField { .. } => ErrorCode::UnknownField,
            Self::InvalidValue { .. } | Self::MissingRequired { .. } => ErrorCode::InvalidValue,
            Self::ReadOnlyField { .. } => ErrorCode::ReadOnlyField,
            Self::InvalidState { .. } => ErrorCode::InvalidState,
        }
    }
}

impl fmt::Display for FieldProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateField { name } => write!(f, "Duplicate value for '{name}'"),
            Self::UnknownField {
                name,
                available,
                suggestion,
            } => {
                write!(f, "Unknown field '{name}'.")?;
                if let Some(suggestion) = suggestion {
                    write!(f, " Did you mean '{suggestion}'?")?;
                }
                if !available.is_empty() {
                    write!(f, " Available fields: {}", available.join(", "))?;
                }
                Ok(())
            }
            Self::InvalidValue {
                field,
                value,
                valid_values,
                suggestion,
            } => {
                write!(f, "Invalid value '{value}' for field '{field}'.")?;
                if let Some(suggestion) = suggestion {
                    write!(f, " Did you mean '{suggestion}'?")?;
                }
                if !valid_values.is_empty() {
                    write!(f, " Valid values: {}", valid_values.join(", "))?;
                }
                Ok(())
            }
            Self::ReadOnlyField { name, hint } => write!(
                f,
                "Field '{name}' cannot be set with --field on this backend (it would be ignored). {hint}"
            ),
            Self::InvalidState {
                requested,
                valid_states,
                suggestion,
            } => {
                write!(f, "Invalid workflow state '{requested}'.")?;
                if let Some(suggestion) = suggestion {
                    write!(f, " Did you mean '{suggestion}'?")?;
                }
                if !valid_states.is_empty() {
                    write!(f, " Valid states: {}", valid_states.join(", "))?;
                }
                Ok(())
            }
            Self::MissingRequired { field } => {
                write!(f, "Missing required field '{field}'.")
            }
        }
    }
}

/// Aggregated result of validating fields/transitions against a project schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldProblem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<FieldProblem>,
}

impl ValidationReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    pub fn first_error_code(&self) -> ErrorCode {
        self.errors
            .first()
            .map_or(ErrorCode::InvalidValue, FieldProblem::error_code)
    }
}

impl fmt::Display for ValidationReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lines: Vec<String> = self.errors.iter().map(ToString::to_string).collect();
        f.write_str(&lines.join("\n"))
    }
}

/// Transport-free domain error shared across all ports and application services.
#[derive(Error, Debug)]
pub enum DomainError {
    #[error("Created {key}, but {step} failed: {message}. Do not create it again.")]
    PartialCreate {
        key: String,
        step: &'static str,
        message: String,
    },

    #[error("Authentication failed")]
    Unauthorized,

    #[error("Work item not found: {0}")]
    ItemNotFound(String),

    #[error("Project not found: {0}")]
    ProjectNotFound(String),

    #[error("Resource not found: {0}")]
    NotFound(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    /// The backend or capability does not support this operation.
    #[error("{0}")]
    Unsupported(String),

    /// A structured filter predicate is not supported by this backend.
    #[error("Unsupported filter: {0}")]
    UnsupportedFilter(String),

    /// Optimistic concurrency / version conflict.
    #[error("Conflict: {0}")]
    Conflict(String),

    /// Pre-write schema/field validation failure.
    #[error("{0}")]
    Validation(ValidationReport),

    #[error("API error ({status}): {message}")]
    Api { status: u16, message: String },

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("Parse error: {0}")]
    Parse(String),

    #[error("Pagination stalled: {0}")]
    PaginationStalled(String),

    #[error("IO error: {0}")]
    Io(String),
}

impl DomainError {
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::Unauthorized => ErrorCode::Auth,
            Self::ItemNotFound(_) => ErrorCode::ItemNotFound,
            Self::ProjectNotFound(_) => ErrorCode::ProjectNotFound,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::InvalidInput(_) => ErrorCode::InvalidInput,
            Self::Unsupported(_) => ErrorCode::Unsupported,
            Self::UnsupportedFilter(_) => ErrorCode::UnsupportedFilter,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::PartialCreate { .. } => ErrorCode::PartialFailure,
            Self::Validation(report) => report.first_error_code(),
            Self::Api { status, .. } => match status {
                401 => ErrorCode::Auth,
                403 => ErrorCode::Permission,
                404 => ErrorCode::NotFound,
                409 | 412 => ErrorCode::Conflict,
                429 => ErrorCode::RateLimited,
                500..=599 => ErrorCode::Server,
                _ => ErrorCode::Api,
            },
            Self::Http(_) => ErrorCode::Network,
            Self::Parse(_) => ErrorCode::Parse,
            Self::PaginationStalled(_) => ErrorCode::PaginationStalled,
            Self::Io(_) => ErrorCode::Io,
        }
    }

    pub fn code(&self) -> &'static str {
        self.error_code().as_str()
    }

    pub fn retryable(&self) -> bool {
        self.error_code().is_retryable()
    }
}

pub type DomainResult<T> = std::result::Result<T, DomainError>;

impl From<serde_json::Error> for DomainError {
    fn from(err: serde_json::Error) -> Self {
        Self::Parse(err.to_string())
    }
}

impl From<std::io::Error> for DomainError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_error_codes_and_retryable() {
        assert_eq!(DomainError::Unauthorized.error_code(), ErrorCode::Auth);
        assert!(!DomainError::Unauthorized.retryable());

        let rate_limited = DomainError::Api {
            status: 429,
            message: "slow down".into(),
        };
        assert_eq!(rate_limited.code(), "rate_limited");
        assert!(rate_limited.retryable());

        let server = DomainError::Api {
            status: 503,
            message: "down".into(),
        };
        assert_eq!(server.error_code(), ErrorCode::Server);
        assert!(server.retryable());

        let net = DomainError::Http("connection reset".into());
        assert_eq!(net.error_code(), ErrorCode::Network);
        assert!(net.retryable());

        let not_found = DomainError::ItemNotFound("PROJ-1".into());
        assert_eq!(not_found.code(), "item_not_found");
        assert!(!not_found.retryable());

        let conflict = DomainError::Conflict("stale version".into());
        assert_eq!(conflict.code(), "conflict");
        assert!(!conflict.retryable());
    }

    #[test]
    fn field_problem_display_and_suggestions() {
        let p = FieldProblem::unknown_field("Prio", vec!["Priority".into(), "Type".into()]);
        assert_eq!(
            p.to_string(),
            "Unknown field 'Prio'. Did you mean 'Priority'? Available fields: Priority, Type"
        );
        let s = FieldProblem::invalid_state("Dne", vec!["Open".into(), "Done".into()]);
        assert_eq!(
            s.to_string(),
            "Invalid workflow state 'Dne'. Did you mean 'Done'? Valid states: Open, Done"
        );
        assert_eq!(s.error_code(), ErrorCode::InvalidState);
    }

    #[test]
    fn state_field_aliases_work() {
        assert!(is_state_field_name("Status"));
        assert!(is_state_field_name("STATE"));
        assert!(is_state_field_name("stage"));
        assert!(!is_state_field_name("Priority"));
    }
}
