//! `track issue` subcommand handlers wired over `crate::app` services and `crate::ports`.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::adapters::http::{fetch_cursor_pages, get_max_results};
use crate::app::{
    AppContext, BatchSummary, ExecMode, MutationReceipt, PagingMode, TransitionDraft,
    ValidationMode, WorkItemDraft, WorkItemPatchDraft, parse_duration_str,
};
use crate::cli::{
    IssueAttachArgs, IssueCommands, IssueCommentArgs, IssueCreateArgs, IssueSearchArgs,
    IssueUpdateArgs, ValidationArgs,
};
use crate::domain::{
    AttributeInput, BodyPatch, CreateWorkItem, DomainError, FilterSpec, LabelPatch, PageReq, Patch,
    RelationKind, StageCategory, TransitionTarget, WorkItem, WorkItemPatch,
};
use crate::errors::{self, CliCode, CliError};
use crate::output::{Fetched, PageTotal, Presenter, clean_inline, item_ack};

use super::resolve_body;

pub fn handle_issue(
    ctx: &AppContext<'_>,
    action: &IssueCommands,
    presenter: &Presenter<'_>,
) -> Result<()> {
    match action {
        IssueCommands::Get { id, full } => handle_get(ctx, id, *full, presenter),
        IssueCommands::Create(args) => handle_create(ctx, args, presenter),
        IssueCommands::Update(args) => handle_update(ctx, args, presenter),
        IssueCommands::Search(args) => handle_search(ctx, args, presenter),
        IssueCommands::Inspect(args) => super::inspect::handle_inspect(ctx, args, presenter),
        IssueCommands::Delete { ids } => handle_delete(ctx, ids, presenter),
        IssueCommands::Attachments { id } => handle_list_attachments(ctx, id, presenter),
        IssueCommands::Attach(args) => handle_attach(ctx, args, presenter),
        IssueCommands::Comment(args) => handle_comment(ctx, args, presenter),
        IssueCommands::Comments {
            id,
            limit,
            cursor,
            all,
        } => handle_comments(ctx, id, *limit, cursor.as_deref(), *all, presenter),
        IssueCommands::History { id, field, since } => {
            handle_history(ctx, id, field.as_deref(), since.as_deref(), presenter)
        }
        IssueCommands::Link {
            source,
            target,
            link_type,
        } => handle_link(ctx, source, target, link_type, presenter),
        IssueCommands::Unlink { source, link_id } => handle_unlink(ctx, source, link_id, presenter),
        IssueCommands::Start { ids, status, field } => handle_transition_shortcut(
            ctx,
            ids,
            status.as_deref(),
            field.as_deref(),
            StageCategory::InProgress,
            "started",
            presenter,
        ),
        IssueCommands::Complete { ids, status, field } => handle_transition_shortcut(
            ctx,
            ids,
            status.as_deref(),
            field.as_deref(),
            StageCategory::Done,
            "completed",
            presenter,
        ),
    }
}

/// Convert template `NotFound` errors from `SearchService::resolve_query` into
/// `CliCode::TemplateNotFound` with a helpful hint.
pub(crate) fn map_template_error(err: DomainError, template: Option<&str>) -> anyhow::Error {
    if template.is_some() && matches!(err, DomainError::NotFound(_)) {
        CliError::new(CliCode::TemplateNotFound, err.to_string())
            .with_hint("`track workflow list` shows the available templates.")
            .into()
    } else {
        err.into()
    }
}

fn ctx_with_validation<'a>(ctx: &'a AppContext<'a>, args: ValidationArgs) -> AppContext<'a> {
    let mode = if args.no_validate {
        ValidationMode::Off
    } else if args.validate {
        ValidationMode::Strict
    } else {
        ctx.validation_mode
    };
    ctx.clone_with_validation_mode(mode)
}

pub(crate) fn handle_get(
    ctx: &AppContext<'_>,
    id: &str,
    full: bool,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let view = ctx.items().get(id, full, 0)?;

    if !full {
        return presenter.render_item(&view.item);
    }

    presenter.render_item(&view)?;
    if let Some(comments) = &view.comments
        && comments.capped
    {
        presenter.render_cap_notice(
            comments.items.len(),
            Fetched::Capped {
                cap: comments.items.len(),
            },
        );
    }
    Ok(())
}

fn parse_field_pairs(fields: &[String]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::with_capacity(fields.len());
    for raw in fields {
        let Some((k, v)) = raw.split_once('=') else {
            return Err(CliError::new(
                CliCode::InvalidInput,
                format!("Invalid --field '{raw}': expected FIELD=VALUE"),
            )
            .into());
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(CliError::new(
                CliCode::InvalidInput,
                format!("Invalid --field '{raw}': field name cannot be empty"),
            )
            .into());
        }
        out.push((key.to_string(), v.to_string()));
    }
    Ok(out)
}

// Backends expose core fields alongside custom fields in the v2 CLI.
// Route them before attribute coercion so they get normal validation and writes.
struct IssueFields {
    priority: Option<String>,
    status: Option<String>,
    kind: Option<String>,
    assignee: Option<String>,
    labels: Option<String>,
    custom: Vec<(String, String)>,
}

impl IssueFields {
    fn assignees(&self, dedicated: &[String]) -> Result<Vec<String>> {
        match &self.assignee {
            Some(_) if !dedicated.is_empty() => {
                Err(DomainError::InvalidInput("Specify Assignee only once".into()).into())
            }
            Some(value) => Ok(vec![value.clone()]),
            None => Ok(dedicated.to_vec()),
        }
    }

    fn labels(&self, dedicated: &[String]) -> Result<Vec<String>> {
        match &self.labels {
            Some(_) if !dedicated.is_empty() => {
                Err(DomainError::InvalidInput("Specify Labels only once".into()).into())
            }
            Some(value) => Ok(value
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect()),
            None => Ok(dedicated.to_vec()),
        }
    }
}

fn has_custom_stage(ctx: &AppContext<'_>, project: Option<&str>) -> Result<bool> {
    let Some(project) = project.or(ctx.default_project.as_deref()) else {
        return Ok(false);
    };
    let schema = ctx.lookup().schema(project)?;
    Ok(schema.find_field("Stage", None).is_some())
}

fn issue_fields(
    ctx: &AppContext<'_>,
    project: Option<&str>,
    fields: &[String],
    priority: &Option<String>,
    status: &Option<String>,
    stage: Option<StageCategory>,
    kind: &Option<String>,
) -> Result<IssueFields> {
    let mut parsed = IssueFields {
        priority: priority.clone(),
        status: status.clone(),
        kind: kind.clone(),
        assignee: None,
        labels: None,
        custom: Vec::new(),
    };
    let backend = ctx.backend.capabilities().backend_kind.as_ref();
    for (name, value) in parse_field_pairs(fields)? {
        // A real Jira custom field named Stage takes precedence over this legacy alias.
        let custom_stage = backend == "jira"
            && name.eq_ignore_ascii_case("Stage")
            && has_custom_stage(ctx, project)?;
        let slot = if !matches!(
            backend,
            "youtrack" | "jira" | "linear" | "github" | "gitlab"
        ) || custom_stage
        {
            None
        } else if matches!(backend, "jira" | "linear" | "github" | "gitlab")
            && name.eq_ignore_ascii_case("Assignee")
        {
            Some(&mut parsed.assignee)
        } else if (backend == "jira" && name.eq_ignore_ascii_case("Labels"))
            || (backend == "linear"
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "labels" | "label" | "tags" | "tag"
                ))
        {
            Some(&mut parsed.labels)
        } else if !matches!(backend, "github" | "gitlab") && name.eq_ignore_ascii_case("Priority") {
            Some(&mut parsed.priority)
        } else if (!matches!(backend, "linear" | "github" | "gitlab")
            && name.eq_ignore_ascii_case("Type"))
            || (backend == "jira"
                && (name.eq_ignore_ascii_case("issuetype")
                    || name.eq_ignore_ascii_case("Issue Type")))
        {
            Some(&mut parsed.kind)
        } else if crate::domain::is_state_field_name(&name) {
            if stage.is_some() || value.trim().is_empty() {
                return Err(CliError::new(
                    CliCode::InvalidInput,
                    "Provide one non-empty workflow status or --stage",
                )
                .into());
            }
            Some(&mut parsed.status)
        } else {
            None
        };
        if let Some(slot) = slot {
            if slot.replace(value).is_some() {
                return Err(CliError::new(
                    CliCode::InvalidInput,
                    format!("Duplicate value for '{name}'"),
                )
                .into());
            }
        } else {
            parsed.custom.push((name, value));
        }
    }
    if matches!(backend, "github" | "gitlab")
        && (parsed.kind.is_some() || parsed.priority.is_some())
    {
        let name = if backend == "github" {
            "GitHub"
        } else {
            "GitLab"
        };
        return Err(DomainError::Unsupported(format!(
            "The {name} adapter cannot write issue types or priorities. Use --label instead."
        ))
        .into());
    }
    if backend == "linear" {
        if parsed.kind.is_some() {
            return Err(DomainError::Unsupported(
                "Linear does not support issue types. Use --label instead.".into(),
            )
            .into());
        }
        if let Some(p) = &mut parsed.priority {
            *p = crate::adapters::linear::canonical_priority(p).to_owned();
        }
    }
    Ok(parsed)
}

fn handle_create(
    ctx: &AppContext<'_>,
    args: &IssueCreateArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let draft = if let Some(json_str) = &args.json {
        let cmd: CreateWorkItem = serde_json::from_str(json_str).map_err(|e| {
            CliError::new(
                CliCode::InvalidInput,
                format!("Failed to parse --json as v3 CreateWorkItem: {e}"),
            )
        })?;
        cmd.into_untyped()
    } else {
        let project_key = args
            .project
            .clone()
            .or_else(|| ctx.default_project.clone())
            .ok_or_else(|| {
                CliError::new(
                    CliCode::InvalidInput,
                    "Project is required. Specify --project <KEY> or set default_project via `track config project <KEY>`.",
                )
            })?;

        let title = args
            .title
            .clone()
            .ok_or_else(|| CliError::new(CliCode::InvalidInput, "--title is required"))?;
        let body = resolve_body(args.body.as_deref(), args.body_file.as_deref())?;

        let fields = issue_fields(
            ctx,
            Some(&project_key),
            &args.fields,
            &args.priority,
            &args.status,
            args.stage,
            &args.kind,
        )?;
        let initial_status = if let Some(stage) = args.stage {
            Some(TransitionTarget::Stage { stage })
        } else {
            fields
                .status
                .as_ref()
                .map(|s| TransitionTarget::StatusName(s.clone()))
        };

        let assignees = fields.assignees(&args.assignees)?;
        let labels = fields.labels(&args.labels)?;
        let mut attributes = BTreeMap::new();
        for (k, v) in fields.custom {
            attributes.insert(k, AttributeInput::Text(v));
        }

        WorkItemDraft {
            project_key,
            kind: fields.kind,
            milestone: args.milestone.clone(),
            title,
            body,
            initial_status,
            priority: fields.priority,
            assignees,
            labels,
            parent_key: args.parent.clone(),
            attributes,
        }
    };

    let scoped = ctx_with_validation(ctx, args.validation);
    let exec_mode = if args.dry_run {
        ExecMode::DryRun
    } else {
        ExecMode::Execute
    };
    let receipt = scoped.items().create(&draft, exec_mode)?;
    presenter.warn(&receipt.warnings);

    if receipt.dry_run {
        if presenter.is_json() {
            return presenter.render_json(&serde_json::json!({
                "dry_run": true,
                "valid": true,
                "project": draft.project_key,
                "title": draft.title,
                "warnings": receipt.warnings,
            }));
        }
        return presenter.render_text(&format!(
            "dry-run create {}  {} | ok",
            clean_inline(&draft.project_key),
            clean_inline(&draft.title)
        ));
    }

    let created = receipt
        .item
        .ok_or_else(|| anyhow!("WorkItemService::create returned no item"))?;
    render_single_mutation("created", &created, presenter)
}

fn clean_batch_ids(raw: &[String]) -> Result<Vec<String>> {
    let cleaned: Vec<String> = raw
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if cleaned.is_empty() {
        return Err(CliError::new(
            CliCode::InvalidInput,
            "At least one work item key is required",
        )
        .into());
    }
    Ok(cleaned)
}

fn render_change_summary(
    before: Option<&WorkItem>,
    after: &WorkItem,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let mut lines = vec!["\n--- Change Summary ---".to_string()];
    if let Some(old) = before {
        if old.title != after.title {
            lines.push(format!("  Title: {} -> {}", old.title, after.title));
        }
        if old.status != after.status {
            lines.push(format!(
                "  Status: {} [{}] -> {} [{}]",
                old.status.name, old.status.stage, after.status.name, after.status.stage
            ));
        }
        let old_prio = old.priority.as_ref().map_or("(none)", |p| p.name.as_str());
        let new_prio = after
            .priority
            .as_ref()
            .map_or("(none)", |p| p.name.as_str());
        if old_prio != new_prio {
            lines.push(format!("  Priority: {old_prio} -> {new_prio}"));
        }
        if old.kind != after.kind {
            lines.push(format!(
                "  Kind: {} -> {}",
                old.kind.as_deref().unwrap_or("(none)"),
                after.kind.as_deref().unwrap_or("(none)")
            ));
        }
        if old.milestone != after.milestone {
            lines.push(format!(
                "  Milestone: {} -> {}",
                old.milestone.as_deref().unwrap_or("(none)"),
                after.milestone.as_deref().unwrap_or("(none)")
            ));
        }
        let old_assignees: Vec<&str> = old.assignees.iter().map(|a| a.handle.as_str()).collect();
        let new_assignees: Vec<&str> = after.assignees.iter().map(|a| a.handle.as_str()).collect();
        if old_assignees != new_assignees {
            let fmt = |xs: &[&str]| {
                if xs.is_empty() {
                    "(none)".to_string()
                } else {
                    xs.join(", ")
                }
            };
            lines.push(format!(
                "  Assignees: {} -> {}",
                fmt(&old_assignees),
                fmt(&new_assignees)
            ));
        }
        let old_labels: Vec<&str> = old.labels.iter().map(|l| l.name.as_str()).collect();
        let new_labels: Vec<&str> = after.labels.iter().map(|l| l.name.as_str()).collect();
        if old_labels != new_labels {
            let fmt = |xs: &[&str]| {
                if xs.is_empty() {
                    "(none)".to_string()
                } else {
                    xs.join(", ")
                }
            };
            lines.push(format!(
                "  Labels: {} -> {}",
                fmt(&old_labels),
                fmt(&new_labels)
            ));
        }
        if old.parent_key != after.parent_key {
            lines.push(format!(
                "  Parent: {} -> {}",
                old.parent_key.as_deref().unwrap_or("(none)"),
                after.parent_key.as_deref().unwrap_or("(none)")
            ));
        }
        if old.body != after.body {
            lines.push("  Body: updated".to_string());
        }
        let attr_keys: BTreeSet<&str> = old
            .attributes
            .keys()
            .chain(after.attributes.keys())
            .map(String::as_str)
            .collect();
        for name in attr_keys {
            let old_txt = old
                .attributes
                .get(name)
                .and_then(|v| v.display_text())
                .unwrap_or_else(|| "(none)".to_string());
            let new_txt = after
                .attributes
                .get(name)
                .and_then(|v| v.display_text())
                .unwrap_or_else(|| "(none)".to_string());
            if old_txt != new_txt {
                lines.push(format!("  {name}: {old_txt} -> {new_txt}"));
            }
        }
    } else {
        lines.push(format!("  Key: {}", after.key));
        lines.push(format!("  Title: {}", after.title));
        lines.push(format!(
            "  Status: {} [{}]",
            after.status.name, after.status.stage
        ));
    }
    if lines.len() == 1 {
        lines.push("  (no changes detected)".to_string());
    }
    presenter.render_text(&lines.join("\n"))
}

fn handle_update(
    ctx: &AppContext<'_>,
    args: &IssueUpdateArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let ids = clean_batch_ids(&args.ids)?;

    let (patch_draft, transition_draft) = if let Some(json_str) = &args.json {
        let patch: WorkItemPatch = serde_json::from_str(json_str).map_err(|e| {
            CliError::new(
                CliCode::InvalidInput,
                format!("Failed to parse --json as v3 WorkItemPatch: {e}"),
            )
        })?;
        if patch.is_empty() {
            return Err(CliError::new(
                CliCode::InvalidInput,
                "JSON patch is empty: specify at least one field to update",
            )
            .with_hint("Use --status or --stage to transition workflow status.")
            .into());
        }
        (patch.into_untyped(), None)
    } else {
        let body = if let Some(append) = &args.append_body {
            Patch::Set(BodyPatch::Append(append.clone()))
        } else if let Some(resolved) =
            resolve_body(args.body.as_deref(), args.body_file.as_deref())?
        {
            if resolved.is_empty() {
                Patch::Clear
            } else {
                Patch::Set(BodyPatch::Replace(resolved))
            }
        } else {
            Patch::Unchanged
        };

        let patch_string = |opt: &Option<String>| match opt {
            None => Patch::Unchanged,
            Some(v) if v.is_empty() => Patch::Clear,
            Some(v) => Patch::Set(v.clone()),
        };

        let fields = issue_fields(
            ctx,
            crate::app::SchemaLookup::derive_project_key(&ids[0]).as_deref(),
            &args.fields,
            &args.priority,
            &args.status,
            args.stage,
            &args.kind,
        )?;
        let assignees = fields.assignees(&args.assignees)?;
        let assignees = if assignees.is_empty() {
            Patch::Unchanged
        } else if assignees.len() == 1 && (assignees[0].is_empty() || assignees[0] == "0") {
            Patch::Clear
        } else {
            Patch::Set(assignees)
        };

        if fields.labels.is_some()
            && (!args.add_labels.is_empty() || !args.remove_labels.is_empty())
        {
            return Err(DomainError::InvalidInput(
                "Cannot replace and modify labels together".into(),
            )
            .into());
        }
        let labels = if fields.labels.is_some() || !args.labels.is_empty() {
            LabelPatch::Replace(fields.labels(&args.labels)?)
        } else if !args.add_labels.is_empty() || !args.remove_labels.is_empty() {
            LabelPatch::Modify {
                add: args.add_labels.clone(),
                remove: args.remove_labels.clone(),
            }
        } else {
            LabelPatch::Unchanged
        };

        let mut attributes = BTreeMap::new();
        for (k, v) in fields.custom {
            if v.is_empty() {
                attributes.insert(k, None);
            } else {
                attributes.insert(k, Some(AttributeInput::Text(v)));
            }
        }

        let patch_draft = WorkItemPatchDraft {
            title: args.title.clone(),
            body,
            kind: patch_string(&fields.kind),
            milestone: patch_string(&args.milestone),
            priority: patch_string(&fields.priority),
            assignees,
            labels,
            parent_key: patch_string(&args.parent),
            attributes,
            expected_version: args.expected_version.clone(),
        };

        let transition_draft = if let Some(stage) = args.stage {
            Some(TransitionDraft {
                target: TransitionTarget::Stage { stage },
                transition_attributes: BTreeMap::new(),
                comment: None,
                expected_version: args.expected_version.clone(),
            })
        } else {
            fields.status.as_ref().map(|name| TransitionDraft {
                target: TransitionTarget::StatusName(name.clone()),
                transition_attributes: BTreeMap::new(),
                comment: None,
                expected_version: args.expected_version.clone(),
            })
        };

        (patch_draft, transition_draft)
    };

    let scoped = ctx_with_validation(ctx, args.validation);
    let exec_mode = if args.dry_run {
        ExecMode::DryRun
    } else {
        ExecMode::Execute
    };

    let patch_ref = (!patch_draft.is_empty()).then_some(&patch_draft);

    if ids.len() == 1 {
        let want_diff = presenter.is_verbose() && !presenter.is_json() && !args.dry_run;
        let before = want_diff
            .then(|| scoped.backend.get_item(&ids[0]).ok())
            .flatten();
        let receipt =
            scoped
                .items()
                .update_one(&ids[0], patch_ref, transition_draft.as_ref(), exec_mode)?;
        presenter.warn(&receipt.warnings);
        if receipt.dry_run {
            if presenter.is_json() {
                return presenter.render_json(&serde_json::json!({
                    "dry_run": true,
                    "valid": true,
                    "key": ids[0],
                    "warnings": receipt.warnings,
                }));
            }
            return presenter.render_text(&format!("dry-run update {}  ok", clean_inline(&ids[0])));
        }
        let item = receipt
            .item
            .as_ref()
            .ok_or_else(|| anyhow!("Mutation returned no work item"))?;
        render_single_mutation("updated", item, presenter)?;
        if want_diff {
            render_change_summary(before.as_ref(), item, presenter)?;
        }
        return Ok(());
    }

    let summary = scoped.items().update_and_transition(
        &ids,
        patch_ref,
        transition_draft.as_ref(),
        exec_mode,
    )?;

    render_batch_mutation("updated", args.dry_run, &summary, presenter)
}

fn handle_search(
    ctx: &AppContext<'_>,
    args: &IssueSearchArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let filter_flags = args
        .has_structured_filters()
        .then(|| FilterSpec::from(args));

    let query = ctx
        .search()
        .resolve_query(
            args.query.as_deref(),
            args.template.as_deref(),
            filter_flags,
            args.project.as_deref(),
        )
        .map_err(|err| map_template_error(err, args.template.as_deref()))?;

    let paging = if args.all {
        PagingMode::All {
            max_results: get_max_results(),
        }
    } else if let Some(cursor) = &args.cursor {
        PagingMode::Single(PageReq::new(args.limit).with_cursor(Some(cursor.clone())))
    } else {
        PagingMode::Offset {
            limit: args.limit,
            skip: args.skip,
        }
    };

    if ctx.backend.capabilities().backend_kind == "gitlab"
        && let crate::domain::QueryInput::Native { query, .. } = &query
    {
        presenter.warn(&crate::adapters::gitlab::native_query_warnings(query));
    }
    let res = ctx.search().search(&query, paging)?;
    presenter.render_rows(&res.items)?;

    let fetched = if args.all {
        match res.capped_at {
            Some(cap) => Fetched::Capped { cap },
            None => Fetched::All,
        }
    } else {
        Fetched::Page
    };
    let total = res.total.map(PageTotal::Live);
    presenter.render_page_hint(
        res.items.len(),
        args.limit,
        args.skip,
        res.next_cursor.as_deref(),
        total,
        fetched,
    );
    Ok(())
}

fn handle_delete(
    ctx: &AppContext<'_>,
    raw_ids: &[String],
    presenter: &Presenter<'_>,
) -> Result<()> {
    let ids = clean_batch_ids(raw_ids)?;
    ctx.require_deletable()?;

    if ids.len() == 1 {
        ctx.items().delete(&ids[0])?;
        if presenter.is_json() {
            return presenter.render_json(&serde_json::json!({
                "success": true,
                "key": ids[0],
                "action": "deleted",
            }));
        }
        return presenter.render_text(&format!("deleted {}", clean_inline(&ids[0])));
    }

    let summary = ctx.items().delete_batch(&ids, ExecMode::Execute);
    let mut deleted = Vec::new();
    let mut errors = Vec::new();
    for outcome in &summary.outcomes {
        match &outcome.result {
            Ok(_) => deleted.push(outcome.key.clone()),
            Err(e) => errors.push(serde_json::json!({
                "key": outcome.key,
                "code": e.code,
                "error": e.message,
            })),
        }
    }

    if presenter.is_json() {
        presenter.render_json(&serde_json::json!({
            "succeeded": summary.succeeded,
            "failed": summary.failed,
            "deleted": deleted,
            "errors": errors,
        }))?;
    } else {
        for key in &deleted {
            presenter.render_text(&format!("deleted {}", clean_inline(key)))?;
        }
        for outcome in &summary.outcomes {
            if let Err(e) = &outcome.result {
                eprintln!("error deleting {}: {} ({})", outcome.key, e.message, e.code);
            }
        }
    }

    if summary.failed > 0 {
        return Err(batch_failure_error("deleted", &summary));
    }
    Ok(())
}

fn handle_list_attachments(
    ctx: &AppContext<'_>,
    id: &str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let port = ctx.require_attachments()?;
    let attachments = port.list_item_attachments(id)?;
    presenter.render_list(&attachments)
}

fn handle_attach(
    ctx: &AppContext<'_>,
    args: &IssueAttachArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let port = ctx.require_attachments()?;
    let upload = super::attachments::build_attachment_upload(
        &args.paths,
        args.name.as_deref(),
        args.mime_type.as_deref(),
        args.comment.as_deref(),
        args.silent,
        false,
    )
    .map_err(|err| errors::coded(CliCode::InvalidInput, err))?;
    let uploaded = port.upload_item_attachments(&args.id, &upload)?;
    presenter.render_list(&uploaded)
}

fn handle_comment(
    ctx: &AppContext<'_>,
    args: &IssueCommentArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let body = resolve_body(args.text.as_deref(), args.body_file.as_deref())?
        .ok_or_else(|| CliError::new(CliCode::InvalidInput, "Comment body is required"))?;

    let comment = if !args.attach.is_empty() {
        let port = ctx.require_attachments()?;
        let upload = super::attachments::build_attachment_upload(
            &args.attach,
            args.name.as_deref(),
            args.mime_type.as_deref(),
            None,
            args.silent,
            false,
        )
        .map_err(|err| errors::coded(CliCode::InvalidInput, err))?;
        port.add_comment_with_attachments(&args.id, &body, &upload)?
    } else {
        ctx.backend.add_comment(&args.id, &body)?
    };

    if presenter.is_json() {
        presenter.render_json(&comment)
    } else {
        let author = comment
            .author
            .as_ref()
            .map(|a| clean_inline(&a.handle))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        presenter.render_text(&format!(
            "commented {} | id: {} | author: {author} | chars: {}",
            clean_inline(&args.id),
            clean_inline(&comment.id),
            comment.body.chars().count()
        ))
    }
}

fn handle_comments(
    ctx: &AppContext<'_>,
    id: &str,
    limit: usize,
    cursor: Option<&str>,
    all: bool,
    presenter: &Presenter<'_>,
) -> Result<()> {
    if all {
        let capped = fetch_cursor_pages(get_max_results(), |cur, need| {
            let page = ctx.backend.list_comments(
                id,
                PageReq::new(need.min(100)).with_cursor(cur.map(str::to_string)),
            )?;
            Ok((page.items, page.next_cursor))
        })?;
        presenter.render_rows(&capped.items)?;
        presenter.render_cap_notice(capped.items.len(), Fetched::from_all(Some(&capped)));
        return Ok(());
    }

    let page = ctx.backend.list_comments(
        id,
        PageReq::new(limit).with_cursor(cursor.map(str::to_string)),
    )?;
    presenter.render_rows(&page.items)?;
    presenter.render_page_hint(
        page.items.len(),
        limit,
        0,
        page.next_cursor.as_deref(),
        page.total.map(PageTotal::Live),
        Fetched::Page,
    );
    Ok(())
}

fn handle_history(
    ctx: &AppContext<'_>,
    id: &str,
    field_filter: Option<&str>,
    since: Option<&str>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    ctx.require_history()?;
    let duration = since.map(parse_duration_str).transpose()?;
    let events = ctx.items().history(id, field_filter, duration)?;
    presenter.render_list(&events)
}

fn handle_link(
    ctx: &AppContext<'_>,
    source: &str,
    target: &str,
    link_type: &str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let graph = ctx.require_graph()?;
    // Linear's v2 depends/required aliases describe the source issue.
    // Other backends use their own historical direction for these names.
    let name = link_type.trim();
    let kind = if ctx.backend.capabilities().backend_kind == "linear"
        && matches!(
            name.to_ascii_lowercase().as_str(),
            "depends" | "depend" | "dep"
        ) {
        RelationKind::BlockedBy
    } else if ctx.backend.capabilities().backend_kind == "linear"
        && name.eq_ignore_ascii_case("required")
    {
        RelationKind::Blocks
    } else {
        RelationKind::from_str(name).map_err(|e| CliError::new(CliCode::InvalidInput, e))?
    };
    graph.add_relation(source, &kind, target)?;

    if presenter.is_json() {
        return presenter.render_json(&serde_json::json!({
            "success": true,
            "from": source,
            "kind": kind,
            "to": target,
        }));
    }
    presenter.render_text(&format!(
        "linked {} -> {} | kind: {kind}",
        clean_inline(source),
        clean_inline(target)
    ))
}

fn handle_unlink(
    ctx: &AppContext<'_>,
    source: &str,
    link_id: &str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let graph = ctx.require_graph()?;
    if !ctx.backend.capabilities().unlink {
        return Err(CliError::unsupported(
            "Unlinking work items",
            &ctx.backend.capabilities().backend_kind,
        )
        .into());
    }
    graph.remove_relation(source, link_id)?;

    if presenter.is_json() {
        return presenter.render_json(&serde_json::json!({
            "success": true,
            "from": source,
            "relation_id": link_id,
        }));
    }
    presenter.render_text(&format!(
        "unlinked {} | relation: {}",
        clean_inline(source),
        clean_inline(link_id)
    ))
}

#[derive(Serialize)]
struct TransitionReceiptJson<'a> {
    success: bool,
    id: &'a str,
    key: &'a str,
    action: &'static str,
    requested: &'a TransitionTarget,
    status: &'a crate::domain::WorkflowStatus,
}

fn handle_transition_shortcut(
    ctx: &AppContext<'_>,
    raw_ids: &[String],
    explicit_status: Option<&str>,
    field: Option<&str>,
    default_stage: StageCategory,
    action_verb: &'static str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let ids = clean_batch_ids(raw_ids)?;
    let mut patch = None;
    if let Some(field) = field {
        if ctx.backend.capabilities().backend_kind != "youtrack"
            && !(matches!(
                ctx.backend.capabilities().backend_kind.as_ref(),
                "jira" | "linear" | "github" | "gitlab"
            ) && crate::domain::is_state_field_name(field))
        {
            return Err(DomainError::Unsupported(
                "--field on start/complete requires a YouTrack state field or Jira/Linear/GitHub/GitLab Status"
                    .into(),
            )
            .into());
        }
        if !crate::domain::is_state_field_name(field) {
            let lookup = ctx.lookup();
            let mut primary = None;
            for id in &ids {
                let project = lookup
                    .resolve_target_schema_key(id, None, ctx.default_project.as_deref())
                    .ok_or_else(|| {
                        DomainError::InvalidInput(format!("Cannot resolve project for {id}"))
                    })?;
                let schema = lookup.schema(&project)?;
                let matches =
                    crate::domain::unicode_eq_ignore_case(field, &schema.status_field_name);
                if primary.replace(matches).is_some_and(|prev| prev != matches) {
                    return Err(DomainError::InvalidInput(
                        "Field has different roles across projects".into(),
                    )
                    .into());
                }
            }
            if primary == Some(false) {
                let value = explicit_status.ok_or_else(|| {
                    DomainError::InvalidInput(
                        "Specify --state for a secondary YouTrack state field".into(),
                    )
                })?;
                patch = Some(WorkItemPatchDraft {
                    attributes: BTreeMap::from([(
                        field.to_string(),
                        Some(AttributeInput::Text(value.into())),
                    )]),
                    ..Default::default()
                });
            }
        }
    }
    let target = match explicit_status {
        Some(name) => TransitionTarget::StatusName(name.to_string()),
        None => TransitionTarget::Stage {
            stage: default_stage,
        },
    };
    let draft = TransitionDraft {
        target: target.clone(),
        transition_attributes: BTreeMap::new(),
        comment: None,
        expected_version: None,
    };

    let transition = patch.is_none().then_some(&draft);
    if ids.len() == 1 {
        let receipt =
            ctx.items()
                .update_one(&ids[0], patch.as_ref(), transition, ExecMode::Execute)?;
        presenter.warn(&receipt.warnings);
        let item = receipt
            .item
            .as_ref()
            .ok_or_else(|| anyhow!("Transition returned no work item"))?;
        if presenter.is_json() {
            return presenter.render_json(&TransitionReceiptJson {
                success: true,
                id: &item.id,
                key: &item.key,
                action: action_verb,
                requested: &target,
                status: &item.status,
            });
        }
        return presenter.render_text(&item_ack(action_verb, item));
    }

    let summary =
        ctx.items()
            .update_and_transition(&ids, patch.as_ref(), transition, ExecMode::Execute)?;

    render_batch_mutation(action_verb, false, &summary, presenter)
}

fn render_single_mutation(verb: &str, item: &WorkItem, presenter: &Presenter<'_>) -> Result<()> {
    if presenter.is_json() {
        return presenter.render_json(item);
    }
    presenter.render_text(&item_ack(verb, item))
}

fn batch_failure_error<T>(verb: &str, summary: &BatchSummary<T>) -> anyhow::Error {
    if summary.all_failed()
        && let Some(err) = summary
            .outcomes
            .iter()
            .find_map(|o| o.result.as_ref().err())
    {
        return errors::from_code_str(err.code, err.message.clone());
    }
    CliError::new(
        CliCode::PartialFailure,
        format!(
            "{} of {} items failed during {verb}",
            summary.failed,
            summary.outcomes.len()
        ),
    )
    .into()
}

fn render_batch_mutation(
    verb: &str,
    dry_run: bool,
    summary: &BatchSummary<MutationReceipt<WorkItem>>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let mut succeeded_items = Vec::new();
    let mut dry_run_keys = Vec::new();
    let mut errors = Vec::new();
    for outcome in &summary.outcomes {
        match &outcome.result {
            Ok(receipt) => {
                presenter.warn(&receipt.warnings);
                if dry_run || receipt.dry_run {
                    dry_run_keys.push(outcome.key.clone());
                } else if let Some(item) = &receipt.item {
                    succeeded_items.push(item.clone());
                }
            }
            Err(err) => errors.push(serde_json::json!({
                "key": outcome.key,
                "code": err.code,
                "error": err.message,
            })),
        }
    }

    if presenter.is_json() {
        if dry_run {
            presenter.render_json(&serde_json::json!({
                "action": verb,
                "dry_run": true,
                "valid": summary.failed == 0,
                "succeeded": summary.succeeded,
                "failed": summary.failed,
                "keys": dry_run_keys,
                "errors": errors,
            }))?;
        } else {
            presenter.render_json(&serde_json::json!({
                "action": verb,
                "succeeded": summary.succeeded,
                "failed": summary.failed,
                "items": succeeded_items,
                "errors": errors,
            }))?;
        }
    } else if dry_run {
        let dry_verb = if verb == "updated" { "update" } else { verb };
        for key in &dry_run_keys {
            presenter.render_text(&format!("dry-run {dry_verb} {}  ok", clean_inline(key)))?;
        }
        for outcome in &summary.outcomes {
            if let Err(err) = &outcome.result {
                eprintln!(
                    "error updating {}: {} ({})",
                    outcome.key, err.message, err.code
                );
            }
        }
    } else {
        for item in &succeeded_items {
            presenter.render_text(&item_ack(verb, item))?;
        }
        for outcome in &summary.outcomes {
            if let Err(err) = &outcome.result {
                eprintln!(
                    "error updating {}: {} ({})",
                    outcome.key, err.message, err.code
                );
            }
        }
    }

    if summary.failed > 0 {
        return Err(batch_failure_error(verb, summary));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_pairs_preserve_commas_in_attribute_text() {
        let pairs = parse_field_pairs(&["Notes=a, b, c".to_string()]).unwrap();
        assert_eq!(pairs, vec![("Notes".to_string(), "a, b, c".to_string())]);
        let mut attrs = BTreeMap::new();
        for (k, v) in pairs {
            attrs.insert(k, AttributeInput::Text(v));
        }
        assert_eq!(
            attrs.get("Notes"),
            Some(&AttributeInput::Text("a, b, c".to_string()))
        );
    }
}
