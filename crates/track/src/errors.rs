//! Error codes, exit statuses, and next-step hints for `track-cli` v3.0.
//!
//! Every failure is reported with a short, stable code and, where the CLI
//! knows one, the command that gets past it. An agent can branch on the code
//! without parsing prose, and a hint saves the round trip of asking how.
//!
//! | Exit | Meaning |
//! |------|---------|
//! | 1 | Any other failure |
//! | 2 | Usage: the command line did not parse (set by clap) |
//! | 3 | Not found |
//! | 4 | Not allowed: authentication, permission, configuration |
//! | 5 | Invalid: the request was refused as given |
//! | 6 | Partial: some items of a batch failed |
//! | 7 | Retryable: the tracker is unreachable, limiting or failing |

use std::fmt;

use serde::Serialize;

use crate::domain::{DomainError, ErrorCode, FieldProblem, nearest};
use crate::output::CappedList;

/// Exit status of a failure nothing more specific is known about.
pub const EXIT_OTHER: u8 = 1;
pub const EXIT_NOT_FOUND: u8 = 3;
pub const EXIT_NOT_ALLOWED: u8 = 4;
pub const EXIT_INVALID: u8 = 5;
pub const EXIT_PARTIAL: u8 = 6;
pub const EXIT_RETRYABLE: u8 = 7;

/// Stable code for a failure detected by the CLI layer itself.
///
/// Backend/domain failures carry [`DomainError::code`] instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliCode {
    /// No usable configuration.
    NotConfigured,
    /// A repository config tried to send the token to a host it chose.
    TokenRefused,
    /// No such `-T` template, or it does not apply to the project.
    TemplateNotFound,
    /// `track guide` has no such topic.
    UnknownTopic,
    /// A field name the project schema does not have.
    UnknownField,
    /// A value the field does not accept.
    InvalidValue,
    /// A field that cannot be set.
    ReadOnlyField,
    /// A requested workflow state is invalid for the project/kind.
    InvalidState,
    /// `--select` paths matched nothing in the command's JSON output.
    SelectNoMatch,
    /// Some items of a batch failed.
    PartialFailure,
    /// Invalid CLI input or incompatible flags.
    InvalidInput,
    /// Requested operation or capability port is not supported by this backend.
    Unsupported,
    /// A structured filter predicate is not supported by this backend.
    UnsupportedFilter,
    /// Optimistic concurrency / version conflict.
    Conflict,
}

impl CliCode {
    #[cfg(test)]
    pub(crate) const ALL: [CliCode; 14] = [
        CliCode::NotConfigured,
        CliCode::TokenRefused,
        CliCode::TemplateNotFound,
        CliCode::UnknownTopic,
        CliCode::UnknownField,
        CliCode::InvalidValue,
        CliCode::ReadOnlyField,
        CliCode::InvalidState,
        CliCode::SelectNoMatch,
        CliCode::PartialFailure,
        CliCode::InvalidInput,
        CliCode::Unsupported,
        CliCode::UnsupportedFilter,
        CliCode::Conflict,
    ];

    /// The machine-readable code string.
    pub const fn as_str(self) -> &'static str {
        match self {
            CliCode::NotConfigured => "not_configured",
            CliCode::TokenRefused => "token_refused",
            CliCode::TemplateNotFound => "template_not_found",
            CliCode::UnknownTopic => "unknown_topic",
            CliCode::UnknownField => "unknown_field",
            CliCode::InvalidValue => "invalid_value",
            CliCode::ReadOnlyField => "read_only_field",
            CliCode::InvalidState => "invalid_state",
            CliCode::SelectNoMatch => "select_no_match",
            CliCode::PartialFailure => "partial_failure",
            CliCode::InvalidInput => "invalid_input",
            CliCode::Unsupported => "unsupported",
            CliCode::UnsupportedFilter => "unsupported_filter",
            CliCode::Conflict => "conflict",
        }
    }

    pub const fn exit_code(self) -> u8 {
        match self {
            CliCode::TemplateNotFound | CliCode::UnknownTopic => EXIT_NOT_FOUND,
            CliCode::NotConfigured | CliCode::TokenRefused => EXIT_NOT_ALLOWED,
            CliCode::UnknownField
            | CliCode::InvalidValue
            | CliCode::ReadOnlyField
            | CliCode::InvalidState
            | CliCode::SelectNoMatch
            | CliCode::InvalidInput
            | CliCode::Unsupported
            | CliCode::UnsupportedFilter
            | CliCode::Conflict => EXIT_INVALID,
            CliCode::PartialFailure => EXIT_PARTIAL,
        }
    }
}

/// A failure detected by the CLI layer, with a stable code and optional next-step hint.
#[derive(Debug)]
pub struct CliError {
    pub code: CliCode,
    pub message: String,
    pub hint: Option<String>,
}

impl CliError {
    pub fn new(code: CliCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Convenience constructor when an optional capability port is `None`.
    pub fn unsupported(what: &str, backend_kind: &str) -> Self {
        Self::new(
            CliCode::Unsupported,
            format!("{what} is not supported by the '{backend_kind}' backend"),
        )
        .with_hint("`track doctor` lists what this backend supports.")
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

/// Give an untyped error a stable [`CliCode`], preserving its formatted message.
pub fn coded(code: CliCode, err: anyhow::Error) -> anyhow::Error {
    CliError::new(code, format!("{err:#}")).into()
}

/// Wraps a failure whose structured JSON payload was already written to stdout,
/// so `cli_main` preserves the exit status without duplicating an error report on stderr.
#[derive(Debug)]
pub struct AlreadyReported {
    pub exit_code: u8,
    pub source: anyhow::Error,
}

impl fmt::Display for AlreadyReported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.source)
    }
}

impl std::error::Error for AlreadyReported {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Reconstruct a typed error carrying the matching exit code, retryability, and
/// code string for a batch/inspect failure whose original `DomainError` was flattened.
pub fn from_code_str(code: &str, message: String) -> anyhow::Error {
    match code {
        "item_not_found" => DomainError::ItemNotFound(message).into(),
        "project_not_found" => DomainError::ProjectNotFound(message).into(),
        "not_found" => DomainError::NotFound(message).into(),
        "auth" => DomainError::Unauthorized.into(),
        "permission" => DomainError::Api {
            status: 403,
            message,
        }
        .into(),
        "rate_limited" => DomainError::Api {
            status: 429,
            message,
        }
        .into(),
        "server" => DomainError::Api {
            status: 500,
            message,
        }
        .into(),
        "network" => DomainError::Http(message).into(),
        "invalid_input" => CliError::new(CliCode::InvalidInput, message).into(),
        "invalid_value" => CliError::new(CliCode::InvalidValue, message).into(),
        "invalid_state" => CliError::new(CliCode::InvalidState, message).into(),
        "unknown_field" => CliError::new(CliCode::UnknownField, message).into(),
        "read_only_field" => CliError::new(CliCode::ReadOnlyField, message).into(),
        "unsupported" => CliError::new(CliCode::Unsupported, message).into(),
        "unsupported_filter" => CliError::new(CliCode::UnsupportedFilter, message).into(),
        "conflict" => CliError::new(CliCode::Conflict, message).into(),
        "template_not_found" => CliError::new(CliCode::TemplateNotFound, message).into(),
        "not_configured" => CliError::new(CliCode::NotConfigured, message).into(),
        "token_refused" => CliError::new(CliCode::TokenRefused, message).into(),
        _ => anyhow::anyhow!("{message}"),
    }
}

/// Scrub `secret` from text-carrying `DomainError` variants while preserving the
/// exact error variant and exit code.
pub fn redact_domain_error(err: DomainError, secret: Option<&str>) -> DomainError {
    let Some(secret) = secret.filter(|s| !s.is_empty()) else {
        return err;
    };
    let scrub = |s: String| crate::adapters::http::without_secret(&s, secret);
    match err {
        DomainError::Unauthorized => DomainError::Unauthorized,
        DomainError::PartialCreate { key, step, message } => DomainError::PartialCreate {
            key: scrub(key),
            step,
            message: scrub(message),
        },
        DomainError::ItemNotFound(s) => DomainError::ItemNotFound(scrub(s)),
        DomainError::ProjectNotFound(s) => DomainError::ProjectNotFound(scrub(s)),
        DomainError::NotFound(s) => DomainError::NotFound(scrub(s)),
        DomainError::InvalidInput(s) => DomainError::InvalidInput(scrub(s)),
        DomainError::Unsupported(s) => DomainError::Unsupported(scrub(s)),
        DomainError::UnsupportedFilter(s) => DomainError::UnsupportedFilter(scrub(s)),
        DomainError::Conflict(s) => DomainError::Conflict(scrub(s)),
        DomainError::Validation(report) => DomainError::Validation(report),
        DomainError::Api { status, message } => DomainError::Api {
            status,
            message: scrub(message),
        },
        DomainError::Http(s) => DomainError::Http(scrub(s)),
        DomainError::Parse(s) => DomainError::Parse(scrub(s)),
        DomainError::PaginationStalled(s) => DomainError::PaginationStalled(scrub(s)),
        DomainError::Io(s) => DomainError::Io(scrub(s)),
    }
}

/// Field updates that failed pre-write schema validation.
#[derive(Debug)]
pub struct FieldValidationError {
    pub problems: Vec<FieldProblem>,
}

impl FieldValidationError {
    fn code(&self) -> CliCode {
        match self.problems.first() {
            Some(FieldProblem::DuplicateField { .. }) => CliCode::InvalidInput,
            Some(FieldProblem::UnknownField { .. }) => CliCode::UnknownField,
            Some(FieldProblem::ReadOnlyField { .. }) => CliCode::ReadOnlyField,
            Some(FieldProblem::InvalidState { .. }) => CliCode::InvalidState,
            Some(FieldProblem::InvalidValue { .. } | FieldProblem::MissingRequired { .. })
            | None => CliCode::InvalidValue,
        }
    }
}

impl fmt::Display for FieldValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lines: Vec<String> = self.problems.iter().map(ToString::to_string).collect();
        f.write_str(&lines.join("\n"))
    }
}

impl std::error::Error for FieldValidationError {}

/// Code for failures nothing more specific is known about.
pub const GENERIC_CODE: &str = "error";

/// Structured error report rendered to stderr (and JSON error envelope).
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ErrorReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<&'static str>,
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Whether retrying the exact same command later may succeed.
    pub retryable: bool,
    /// Process exit status (`1..=7`).
    #[serde(skip)]
    pub exit_code: u8,
}

/// Wraps a [`DomainError`] with custom outer message and hint while preserving
/// its error code, retryability, and exit status.
#[derive(Debug)]
pub struct DomainErrorWithHint {
    pub message: String,
    pub hint: String,
    pub source: DomainError,
}

impl fmt::Display for DomainErrorWithHint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DomainErrorWithHint {}

enum Cause<'a> {
    Cli(&'a CliError),
    Validation(&'a FieldValidationError),
    DomainHint(&'a DomainErrorWithHint),
    Domain(&'a DomainError),
}

fn classify(err: &anyhow::Error) -> Option<Cause<'_>> {
    err.chain().find_map(|cause| {
        if let Some(cli) = cause.downcast_ref::<CliError>() {
            Some(Cause::Cli(cli))
        } else if let Some(validation) = cause.downcast_ref::<FieldValidationError>() {
            Some(Cause::Validation(validation))
        } else if let Some(wrapped) = cause.downcast_ref::<DomainErrorWithHint>() {
            Some(Cause::DomainHint(wrapped))
        } else {
            cause.downcast_ref::<DomainError>().map(Cause::Domain)
        }
    })
}

impl Cause<'_> {
    fn code(&self) -> &'static str {
        match self {
            Cause::Cli(cli) => cli.code.as_str(),
            Cause::Validation(validation) => validation.code().as_str(),
            Cause::DomainHint(wrapped) => wrapped.source.code(),
            Cause::Domain(domain) => domain.code(),
        }
    }

    fn retryable(&self) -> bool {
        match self {
            Cause::DomainHint(wrapped) => wrapped.source.retryable(),
            Cause::Domain(domain) => domain.retryable(),
            Cause::Cli(_) | Cause::Validation(_) => false,
        }
    }

    fn exit_code(&self) -> u8 {
        match self {
            Cause::Cli(cli) => cli.code.exit_code(),
            Cause::Validation(validation) => validation.code().exit_code(),
            Cause::DomainHint(wrapped) => domain_exit_code(&wrapped.source),
            Cause::Domain(domain) => domain_exit_code(domain),
        }
    }

    fn hint(&self, known_project_keys: &[String]) -> Option<String> {
        match self {
            Cause::Cli(cli) => cli.hint.clone(),
            Cause::Validation(_) => Some(
                "`track prime` lists this project's fields and their values; \
                 --no-validate sends the fields as given."
                    .to_string(),
            ),
            Cause::DomainHint(wrapped) => Some(wrapped.hint.clone()),
            Cause::Domain(domain) => domain_hint(domain, known_project_keys),
        }
    }
}

/// Classify `err` by the first typed error in its chain.
#[cfg(test)]
pub fn describe(err: &anyhow::Error) -> ErrorReport {
    describe_with_context(err, &[], false)
}

/// Classify `err`, supplying cached project keys for `ProjectNotFound` hints
/// (without reading global cache state).
pub fn describe_with_context(
    err: &anyhow::Error,
    known_project_keys: &[String],
    use_system_certs: bool,
) -> ErrorReport {
    let message = format!("{err:#}");
    let cause = classify(err);
    let hint = crate::output::untrusted_certificate_tip(&message, use_system_certs)
        .or_else(|| cause.as_ref().and_then(|c| c.hint(known_project_keys)));
    let (key, step) = match &cause {
        Some(Cause::Domain(DomainError::PartialCreate { key, step, .. })) => {
            (Some(key.clone()), Some(*step))
        }
        _ => (None, None),
    };
    ErrorReport {
        key,
        step,
        code: cause.as_ref().map_or(GENERIC_CODE, Cause::code),
        message,
        hint,
        retryable: cause.as_ref().is_some_and(Cause::retryable),
        exit_code: cause.as_ref().map_or(EXIT_OTHER, Cause::exit_code),
    }
}

/// The stable error code alone, for unit test assertions.
#[cfg(test)]
pub fn code_of(err: &anyhow::Error) -> &'static str {
    classify(err).map_or(GENERIC_CODE, |cause| cause.code())
}

fn domain_exit_code(err: &DomainError) -> u8 {
    if err.retryable() {
        return EXIT_RETRYABLE;
    }
    match err.error_code() {
        ErrorCode::ItemNotFound | ErrorCode::ProjectNotFound | ErrorCode::NotFound => {
            EXIT_NOT_FOUND
        }
        ErrorCode::Auth | ErrorCode::Permission => EXIT_NOT_ALLOWED,
        ErrorCode::PartialFailure => EXIT_PARTIAL,
        ErrorCode::InvalidInput
        | ErrorCode::Unsupported
        | ErrorCode::UnsupportedFilter
        | ErrorCode::UnknownField
        | ErrorCode::InvalidValue
        | ErrorCode::ReadOnlyField
        | ErrorCode::InvalidState
        | ErrorCode::Conflict => EXIT_INVALID,
        ErrorCode::RateLimited | ErrorCode::Server | ErrorCode::Network => EXIT_RETRYABLE,
        ErrorCode::Api | ErrorCode::Parse | ErrorCode::PaginationStalled | ErrorCode::Io => {
            EXIT_OTHER
        }
    }
}

fn domain_hint(err: &DomainError, known_project_keys: &[String]) -> Option<String> {
    if let DomainError::ProjectNotFound(wanted) = err {
        return Some(projects_hint(wanted, known_project_keys));
    }
    if matches!(err, DomainError::Validation(_)) {
        return Some(
            "`track prime` lists this project's fields and their values; \
             --no-validate sends the fields as given."
                .to_string(),
        );
    }
    let hint = match err.error_code() {
        ErrorCode::Auth => "The token was rejected. Check it with `track config test`.",
        ErrorCode::Permission => {
            "The token is valid but may not do this. `track doctor` shows what it can do."
        }
        ErrorCode::RateLimited => "The tracker is rate limiting. Wait, then run the command again.",
        ErrorCode::Server => "The tracker failed on its side. Run the command again later.",
        ErrorCode::Network => {
            "The tracker could not be reached. Check the URL and connection with `track config test`."
        }
        ErrorCode::ItemNotFound => {
            "Check the key. `track prime` shows this project's key and how its item keys look."
        }
        ErrorCode::NotFound => {
            "Nothing by that id or name exists, or this token cannot see it. Check the id."
        }
        ErrorCode::Unsupported => {
            "This backend cannot do that. `track doctor` lists what it supports."
        }
        ErrorCode::UnsupportedFilter => {
            "This backend does not support that filter predicate. Use a native query or check `track doctor`."
        }
        ErrorCode::Conflict => "The item changed since it was last read. Re-fetch it and retry.",
        _ => return None,
    };
    Some(hint.to_string())
}

const HINT_PROJECTS: usize = 15;

pub(crate) fn projects_hint(wanted: &str, keys: &[String]) -> String {
    if keys.is_empty() {
        return "`track p ls` lists the projects this token can see.".to_string();
    }
    let listed = CappedList::new(keys.iter().cloned(), HINT_PROJECTS).render("track p ls");
    match nearest(wanted, keys) {
        Some(close) => format!("Did you mean '{close}'? Known projects: {listed}"),
        None => format!("Known projects: {listed}"),
    }
}

/// How errors are written to stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum ErrorFormat {
    /// `Error:`, `Code:` and `Hint:` lines
    #[default]
    Text,
    /// One JSON object on one line: `{"error": {"code", "message", "hint", "retryable"}}`
    #[value(alias = "jsonl")]
    Json,
}

/// Render an [`ErrorReport`] for stderr.
pub fn render(report: &ErrorReport, format: ErrorFormat) -> String {
    match format {
        ErrorFormat::Json => serde_json::json!({ "error": report }).to_string(),
        ErrorFormat::Text => {
            let mut text = format!("Error: {}\nCode: {}", report.message, report.code);
            if let Some(text_hint) = &report.hint {
                text.push_str(&format!("\nHint: {text_hint}"));
            }
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ValidationReport;
    use clap::ValueEnum;

    #[test]
    fn first_typed_cause_decides_code_and_exit() {
        let err = anyhow::Error::from(DomainError::ItemNotFound("DEMO-9".to_string()))
            .context("Failed to fetch issue 'DEMO-9'");
        let report = describe(&err);
        assert_eq!(report.code, "item_not_found");
        assert!(!report.retryable);
        assert!(report.hint.is_some());
        assert_eq!(report.exit_code, EXIT_NOT_FOUND);
        assert_eq!(code_of(&err), "item_not_found");
    }

    #[test]
    fn domain_validation_unsupported_filter_and_conflict_map_to_exit_5() {
        let val_err: anyhow::Error = DomainError::Validation(ValidationReport {
            errors: vec![FieldProblem::invalid_state("Dne", vec!["Done".into()])],
            warnings: vec![],
        })
        .into();
        let report = describe(&val_err);
        assert_eq!(report.code, "invalid_state");
        assert_eq!(report.exit_code, EXIT_INVALID);
        assert!(report.hint.unwrap().contains("track prime"));

        let filter_err: anyhow::Error =
            DomainError::UnsupportedFilter("is_ready unsupported".into()).into();
        let report = describe(&filter_err);
        assert_eq!(report.code, "unsupported_filter");
        assert_eq!(report.exit_code, EXIT_INVALID);

        let conflict_err: anyhow::Error = DomainError::Conflict("stale etag".into()).into();
        let report = describe(&conflict_err);
        assert_eq!(report.code, "conflict");
        assert_eq!(report.exit_code, EXIT_INVALID);
    }

    #[test]
    fn untyped_errors_get_generic_code() {
        let err = anyhow::anyhow!("something else");
        let report = describe(&err);
        assert_eq!(report.code, GENERIC_CODE);
        assert_eq!(report.hint, None);
        assert_eq!(report.exit_code, EXIT_OTHER);
    }

    #[test]
    fn rate_limits_and_outages_are_retryable() {
        for (status, code, retryable, exit) in [
            (429, "rate_limited", true, EXIT_RETRYABLE),
            (503, "server", true, EXIT_RETRYABLE),
            (403, "permission", false, EXIT_NOT_ALLOWED),
            (409, "conflict", false, EXIT_INVALID),
            (404, "not_found", false, EXIT_NOT_FOUND),
            (400, "api", false, EXIT_OTHER),
        ] {
            let err = anyhow::Error::from(DomainError::Api {
                status,
                message: "m".to_string(),
            });
            let report = describe(&err);
            assert_eq!(report.code, code, "{status}");
            assert_eq!(report.retryable, retryable, "{status}");
            assert_eq!(report.exit_code, exit, "{status}");
        }
    }

    #[test]
    fn project_hints_name_closest_key_and_count_rest() {
        let keys: Vec<String> = std::iter::once("DEMO".to_string())
            .chain((1..=19).map(|n| format!("K{n:02}")))
            .collect();
        let hint = projects_hint("DEMOO", &keys);
        assert!(hint.starts_with("Did you mean 'DEMO'? Known projects: DEMO, K01, K02,"));
        assert!(hint.ends_with(", K14, … +5 more (track p ls)"));
        assert_eq!(
            projects_hint("X", &[]),
            "`track p ls` lists the projects this token can see."
        );
    }

    #[test]
    fn text_and_json_renderings() {
        assert_eq!(ErrorFormat::from_str("json", false), Ok(ErrorFormat::Json));
        assert_eq!(ErrorFormat::from_str("jsonl", false), Ok(ErrorFormat::Json));
        let report = ErrorReport {
            key: None,
            step: None,
            code: "unknown_field",
            message: "Unknown field 'Prio'.".to_string(),
            hint: Some("See `track prime`.".to_string()),
            retryable: false,
            exit_code: EXIT_INVALID,
        };
        assert_eq!(
            render(&report, ErrorFormat::Text),
            "Error: Unknown field 'Prio'.\nCode: unknown_field\nHint: See `track prime`."
        );
        let json = render(&report, ErrorFormat::Json);
        assert!(!json.contains('\n'));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["error"]["code"], "unknown_field");
    }

    #[test]
    fn all_cli_codes_have_valid_exit_codes() {
        for code in CliCode::ALL {
            assert!(!code.as_str().is_empty());
            assert!((1..=7).contains(&code.exit_code()));
        }
    }
}
