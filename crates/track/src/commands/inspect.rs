//! `track issue inspect` — thin CLI adapter over [`crate::app::WorkItemService::inspect_stream`].

use std::collections::HashSet;
use std::io::{BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::Serialize;

use crate::adapters::http::get_max_results;
use crate::app::{
    AppContext, IncludeMask, InspectError, InspectItem, InspectOutcome, InspectSelector, PagingMode,
};
use crate::cli::IssueInspectArgs;
use crate::domain::PageReq;
use crate::errors::{CliCode, CliError};
use crate::output::{Presenter, clean_inline, format_work_item_detail};

const DEFAULT_QUERY_LIMIT: usize = 20;

#[derive(Serialize)]
struct JsonlSuccess<'a> {
    success: bool,
    #[serde(flatten)]
    item: &'a InspectItem,
}

#[derive(Serialize)]
struct JsonlFailure<'a> {
    success: bool,
    #[serde(flatten)]
    error: &'a InspectError,
}

pub fn handle_inspect(
    ctx: &AppContext<'_>,
    args: &IssueInspectArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let includes = IncludeMask::parse(&args.include)?;
    let query_mode = args.query.is_some() || args.template.is_some();

    if !query_mode
        && (args.limit.is_some() || args.skip.is_some() || args.cursor.is_some() || args.all)
    {
        return Err(CliError::new(
            CliCode::InvalidInput,
            "--limit, --skip, --cursor, and --all are only valid with --query or --template",
        )
        .into());
    }

    let selector = if query_mode {
        let query = ctx
            .search()
            .resolve_query(
                args.query.as_deref(),
                args.template.as_deref(),
                None,
                args.project.as_deref(),
            )
            .map_err(|err| super::issue::map_template_error(err, args.template.as_deref()))?;

        let paging = if args.all {
            PagingMode::All {
                max_results: get_max_results(),
            }
        } else if let Some(cursor) = &args.cursor {
            PagingMode::Single(
                PageReq::new(args.limit.unwrap_or(DEFAULT_QUERY_LIMIT))
                    .with_cursor(Some(cursor.clone())),
            )
        } else {
            PagingMode::Offset {
                limit: args.limit.unwrap_or(DEFAULT_QUERY_LIMIT),
                skip: args.skip.unwrap_or(0),
            }
        };

        InspectSelector::Query { query, paging }
    } else {
        let keys = collect_keys(&args.ids, args.ids_file.as_deref())?;
        if keys.is_empty() {
            return Err(CliError::new(
                CliCode::InvalidInput,
                "No work item keys given. Provide positional keys, --ids <path>, --query, or --template",
            )
            .into());
        }
        InspectSelector::Keys(keys)
    };

    if presenter.is_json() {
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        let mut write_err: Option<anyhow::Error> = None;
        let mut first_error: Option<InspectError> = None;
        let mut saw_any = false;
        let mut any_select_match = false;

        let stream_res =
            ctx.items()
                .inspect_stream(selector, includes, get_max_results(), |outcome| {
                    saw_any = true;
                    let line = match &outcome {
                        InspectOutcome::Success(item) => presenter.jsonl_line(&JsonlSuccess {
                            success: true,
                            item,
                        }),
                        InspectOutcome::Failure(error) => {
                            if first_error.is_none() {
                                first_error = Some(error.clone());
                            }
                            presenter.jsonl_line(&JsonlFailure {
                                success: false,
                                error,
                            })
                        }
                    };
                    match line.and_then(|(l, matched)| {
                        any_select_match |= matched;
                        writeln!(writer, "{l}").map_err(Into::into)
                    }) {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            let is_pipe = e.chain().any(|c| {
                                c.downcast_ref::<std::io::Error>()
                                    .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
                            });
                            write_err = Some(e);
                            if is_pipe {
                                return Err(crate::domain::DomainError::Io("broken pipe".into()));
                            }
                            Ok(())
                        }
                    }
                });
        if let Some(e) = write_err {
            let _ = writer.flush();
            return Err(e);
        }
        writer.flush()?;
        let summary = stream_res?;

        if saw_any
            && !any_select_match
            && presenter
                .opts()
                .selection
                .as_ref()
                .is_some_and(|s| s.must_match)
            && let Some(err) = presenter.select_no_match_error()
        {
            return Err(err);
        }

        if let Some(cap) = summary.capped_at {
            eprintln!(
                "warning: {} results shown (cut at TRACK_MAX_RESULTS={cap}); more exist: narrow the query or raise TRACK_MAX_RESULTS",
                summary.total
            );
        }
        if args.strict && summary.failed > 0 {
            return Err(strict_inspect_error(
                summary.succeeded,
                summary.failed,
                summary.total,
                first_error.as_ref(),
            ));
        }
        return Ok(());
    }

    let report = ctx.items().inspect(selector, includes, get_max_results())?;

    render_text_report(
        &report.outcomes,
        report.total,
        report.succeeded,
        report.failed,
        report.capped_at,
        presenter,
    )?;

    if args.strict && report.failed > 0 {
        let first_error = report.outcomes.iter().find_map(|o| match o {
            InspectOutcome::Failure(e) => Some(e),
            InspectOutcome::Success(_) => None,
        });
        return Err(strict_inspect_error(
            report.succeeded,
            report.failed,
            report.total,
            first_error,
        ));
    }

    Ok(())
}

fn strict_inspect_error(
    succeeded: usize,
    failed: usize,
    total: usize,
    first_error: Option<&InspectError>,
) -> anyhow::Error {
    if succeeded == 0
        && let Some(err) = first_error
        && let Some(code) = err.code
    {
        return crate::errors::from_code_str(code, err.error.clone());
    }
    CliError::new(
        CliCode::PartialFailure,
        format!("{failed} of {total} items failed to inspect"),
    )
    .into()
}

fn collect_keys(positional: &[String], file: Option<&Path>) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    let mut push = |raw: &str| {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            keys.push(trimmed.to_string());
        }
    };

    for id in positional {
        push(id);
    }

    if let Some(path) = file {
        let content = if path.as_os_str() == "-" {
            let mut buf = String::new();
            std::io::stdin()
                .lock()
                .read_to_string(&mut buf)
                .context("Failed to read keys from stdin")?;
            buf
        } else {
            std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read keys file '{}'", path.display()))?
        };
        for line in content.lines() {
            let stripped = line.split('#').next().unwrap_or("").trim();
            for token in stripped.split(',').map(str::trim) {
                push(token);
            }
        }
    }

    Ok(keys)
}

fn render_text_report(
    outcomes: &[InspectOutcome],
    total: usize,
    succeeded: usize,
    failed: usize,
    capped_at: Option<usize>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let mut blocks = Vec::with_capacity(outcomes.len());
    for outcome in outcomes {
        match outcome {
            InspectOutcome::Success(inspected) => {
                blocks.push(format_work_item_detail(
                    &inspected.item,
                    inspected.relations.as_deref(),
                    inspected.subtasks.as_deref(),
                    inspected.comments.as_deref(),
                    inspected.history.as_deref(),
                    &inspected.warnings,
                ));
            }
            InspectOutcome::Failure(err) => {
                let code = err.code.map(|c| format!(" [{c}]")).unwrap_or_default();
                blocks.push(format!(
                    "ERROR {}{code}: {}",
                    clean_inline(&err.key),
                    clean_inline(&err.error)
                ));
            }
        }
    }

    let mut out = blocks.join("\n---\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!(
        "# inspected {total} ({succeeded} ok, {failed} failed)"
    ));
    if let Some(cap) = capped_at {
        out.push_str(&format!(
            "\n# cut at TRACK_MAX_RESULTS={cap}; more exist: narrow the query or raise TRACK_MAX_RESULTS"
        ));
    }

    presenter.render_text(&out).map_err(|e| anyhow!("{e}"))
}
