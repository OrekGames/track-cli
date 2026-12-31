//! `track apply` — thin CLI adapter over [`crate::app::PlanApplyService`].

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};

use crate::adapters::journal_fs::FsResumeJournal;
use crate::app::{AppContext, PlanExecOpts, ValidationMode};
use crate::cli::ApplyArgs;
use crate::domain::{ErrorCode, PlanOpStatus, PlanOutput};
use crate::errors::{AlreadyReported, CliCode, CliError};
use crate::output::Presenter;
use crate::ports::ResumeJournalPort;

pub fn handle_apply(
    ctx: &AppContext<'_>,
    args: &ApplyArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let raw_bytes = read_plan_bytes(&args.plan)?;
    let validation_override = if args.validation.no_validate {
        Some(ValidationMode::Off)
    } else if args.validation.validate {
        Some(ValidationMode::Strict)
    } else {
        None
    };

    let journal = args.resume.as_deref().map(FsResumeJournal);
    let opts = PlanExecOpts {
        dry_run: args.dry_run,
        allow_delete: args.allow_delete,
        validation_override,
        journal: journal
            .as_ref()
            .map(|store| store as &dyn ResumeJournalPort),
    };

    let output = ctx.plan().execute(&raw_bytes, &opts)?;
    render_apply_output(&output, presenter)?;

    if output.success {
        Ok(())
    } else {
        let failure = output
            .results
            .iter()
            .find(|r| r.status == PlanOpStatus::Failed);
        let msg = failure
            .and_then(|r| r.error.clone())
            .unwrap_or_else(|| "apply failed".to_string());
        let has_success = output.results.iter().any(|r| {
            r.key.is_some() || !matches!(r.status, PlanOpStatus::Failed | PlanOpStatus::Skipped)
        });
        let code = if has_success {
            CliCode::PartialFailure
        } else {
            // Keep the established apply exit status while retaining more
            // specific input failures in the CLI and in each JSONL outcome.
            match failure.and_then(|r| r.error_code) {
                Some(ErrorCode::Conflict) => CliCode::Conflict,
                Some(ErrorCode::InvalidValue) => CliCode::InvalidValue,
                Some(ErrorCode::InvalidState) => CliCode::InvalidState,
                Some(ErrorCode::UnknownField) => CliCode::UnknownField,
                Some(ErrorCode::ReadOnlyField) => CliCode::ReadOnlyField,
                Some(ErrorCode::Unsupported) => CliCode::Unsupported,
                Some(ErrorCode::UnsupportedFilter) => CliCode::UnsupportedFilter,
                _ => CliCode::InvalidInput,
            }
        };
        let err: anyhow::Error = CliError::new(code, msg).into();
        if presenter.is_json() {
            return Err(AlreadyReported {
                exit_code: code.exit_code(),
                source: err,
            }
            .into());
        }
        Err(err)
    }
}

fn read_plan_bytes(path: &Path) -> Result<Vec<u8>> {
    if path.as_os_str() == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .lock()
            .read_to_end(&mut buf)
            .context("Failed to read plan from stdin")?;
        Ok(buf)
    } else {
        std::fs::read(path)
            .with_context(|| format!("Failed to read plan file '{}'", path.display()))
    }
}

fn render_apply_output(output: &PlanOutput, presenter: &Presenter<'_>) -> Result<()> {
    if presenter.is_json() {
        return presenter.render_json(output);
    }

    let mut lines = Vec::new();
    let mode = if output.dry_run { "dry-run" } else { "apply" };
    let status = if output.success { "ok" } else { "failed" };
    let failed = output
        .summary
        .by_status
        .get(PlanOpStatus::Failed.as_str())
        .copied()
        .unwrap_or(0);
    let skipped = output
        .summary
        .by_status
        .get(PlanOpStatus::Skipped.as_str())
        .copied()
        .unwrap_or(0);
    let succeeded = output.summary.total.saturating_sub(failed + skipped);
    lines.push(format!(
        "{mode} ({status}): {} total, {succeeded} succeeded, {skipped} skipped, {failed} failed",
        output.summary.total,
    ));

    for op in &output.results {
        let key_part = op
            .key
            .as_deref()
            .map(|k| format!(" -> {k}"))
            .unwrap_or_default();
        let ref_part = op
            .ref_name
            .as_deref()
            .map(|r| format!(" (${r})"))
            .unwrap_or_default();
        let err_part = op
            .error
            .as_deref()
            .map(|e| format!(": {e}"))
            .unwrap_or_default();
        lines.push(format!(
            "  [{}] {} [{}{ref_part}]{key_part}{err_part}",
            op.index, op.op, op.status
        ));
        if !op.warnings.is_empty() {
            presenter.warn(&op.warnings);
        }
    }

    presenter.render_text(&lines.join("\n"))
}
