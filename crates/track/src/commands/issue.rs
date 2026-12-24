//! `track issue` subcommand handlers wired over `crate::app` services and `crate::ports`.

use std::collections::BTreeMap;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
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
    AssigneeFilter, AttachmentUpload, AttachmentUploadFile, AttributeInput, BodyPatch,
    CreateWorkItem, DomainError, FilterSpec, LabelPatch, PageReq, Patch, RelationKind,
    StageCategory, TransitionTarget, WorkItem, WorkItemPatch, canonical_field_name,
    unicode_eq_ignore_case,
};
use crate::errors::{CliCode, CliError};
use crate::output::{Displayable, Fetched, PageTotal, Presenter, agent_item_ack};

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
        IssueCommands::Start { ids, status } => handle_transition_shortcut(
            ctx,
            ids,
            status.as_deref(),
            StageCategory::InProgress,
            "started",
            presenter,
        ),
        IssueCommands::Complete { ids, status } => handle_transition_shortcut(
            ctx,
            ids,
            status.as_deref(),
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
    AppContext {
        backend: ctx.backend,
        cache: ctx.cache,
        backend_name: ctx.backend_name.clone(),
        base_url: ctx.base_url.clone(),
        scope: ctx.scope.clone(),
        default_project: ctx.default_project.clone(),
        workflow_pack: ctx.workflow_pack.clone(),
        use_cache: ctx.use_cache,
        validation_mode: mode,
    }
}

fn handle_get(ctx: &AppContext<'_>, id: &str, full: bool, presenter: &Presenter<'_>) -> Result<()> {
    let view = ctx.items().get(id, full, 0)?;

    if !full {
        return presenter.render_item(&view.item);
    }

    if presenter.is_json() {
        presenter.render_json(&view)?;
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
        return Ok(());
    }

    let mut out = if presenter.is_agent() {
        view.item.display_agent()
    } else {
        view.item.display()
    };

    if let Some(rels) = &view.relations
        && !rels.is_empty()
    {
        out.push_str("\n\nRelations:");
        for r in rels {
            let title = r
                .target_title
                .as_deref()
                .map(|t| format!(" - {t}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "\n  [{}] {} -> {}{title}",
                r.id, r.kind, r.target_key
            ));
        }
    }

    if let Some(comments) = &view.comments
        && !comments.items.is_empty()
    {
        out.push_str(&format!("\n\nComments ({}):", comments.items.len()));
        for c in &comments.items {
            let rendered = if presenter.is_agent() {
                c.display_agent()
            } else {
                c.display()
            };
            out.push_str(&format!("\n  {rendered}"));
        }
    }

    presenter.render_text(&out)?;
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

fn parse_attribute_input(raw: &str) -> AttributeInput {
    if raw.contains(',') {
        let list: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if list.len() > 1 {
            return AttributeInput::List(list);
        }
    }
    AttributeInput::Text(raw.to_string())
}

fn handle_create(
    ctx: &AppContext<'_>,
    args: &IssueCreateArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    if let Some(json_str) = &args.json {
        let cmd: CreateWorkItem = serde_json::from_str(json_str)
            .context("Failed to parse --json as v3 CreateWorkItem")?;
        let created = ctx.backend.create_item(&cmd)?;
        if ctx.use_cache {
            let _ = ctx.cache.record_recent_item(&created);
        }
        return render_single_mutation("created", &created, presenter);
    }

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

    let initial_status = if let Some(stage) = args.stage {
        Some(TransitionTarget::Stage { stage })
    } else {
        args.status
            .as_ref()
            .map(|s| TransitionTarget::StatusName(s.clone()))
    };

    let mut attributes = BTreeMap::new();
    for (k, v) in parse_field_pairs(&args.fields)? {
        attributes.insert(k, parse_attribute_input(&v));
    }

    let draft = WorkItemDraft {
        project_key,
        kind: args.kind.clone(),
        milestone: args.milestone.clone(),
        title,
        body,
        initial_status,
        priority: args.priority.clone(),
        assignees: args.assignees.clone(),
        labels: args.labels.clone(),
        parent_key: args.parent.clone(),
        attributes,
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
            "Dry run OK: create '{}' in {}",
            draft.title, draft.project_key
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
        if old.body != after.body {
            lines.push("  Body: updated".to_string());
        }
        for (name, new_val) in &after.attributes {
            let old_txt = old
                .attributes
                .get(name)
                .and_then(|v| v.display_text())
                .unwrap_or_else(|| "(none)".to_string());
            let new_txt = new_val
                .display_text()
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

    if let Some(json_str) = &args.json {
        let patch: WorkItemPatch =
            serde_json::from_str(json_str).context("Failed to parse --json as v3 WorkItemPatch")?;
        if ids.len() == 1 {
            let before = (presenter.is_verbose() && !presenter.is_json() && !presenter.is_agent())
                .then(|| ctx.backend.get_item(&ids[0]).ok())
                .flatten();
            let updated = ctx.backend.patch_item(&ids[0], &patch)?;
            if ctx.use_cache {
                let _ = ctx.cache.record_recent_item(&updated);
            }
            render_single_mutation("updated", &updated, presenter)?;
            if presenter.is_verbose() && !presenter.is_json() && !presenter.is_agent() {
                render_change_summary(before.as_ref(), &updated, presenter)?;
            }
            return Ok(());
        }
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for key in &ids {
            match ctx.backend.patch_item(key, &patch) {
                Ok(item) => {
                    if ctx.use_cache {
                        let _ = ctx.cache.record_recent_item(&item);
                    }
                    items.push(item);
                }
                Err(e) => errors.push(serde_json::json!({
                    "key": key,
                    "code": e.code(),
                    "error": e.to_string(),
                })),
            }
        }
        if presenter.is_json() {
            presenter.render_json(&serde_json::json!({
                "succeeded": items.len(),
                "failed": errors.len(),
                "items": items,
                "errors": errors,
            }))?;
        } else {
            for item in &items {
                render_single_mutation("updated", item, presenter)?;
            }
        }
        if !errors.is_empty() {
            return Err(CliError::new(
                CliCode::PartialFailure,
                format!("{} of {} updates failed", errors.len(), ids.len()),
            )
            .into());
        }
        return Ok(());
    }

    let body = if let Some(append) = &args.append_body {
        Patch::Set(BodyPatch::Append(append.clone()))
    } else if let Some(resolved) = resolve_body(args.body.as_deref(), args.body_file.as_deref())? {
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

    let assignees = if args.assignees.is_empty() {
        Patch::Unchanged
    } else if args.assignees.len() == 1
        && (args.assignees[0].is_empty() || args.assignees[0] == "0")
    {
        Patch::Clear
    } else {
        Patch::Set(args.assignees.clone())
    };

    let labels = if !args.labels.is_empty() {
        LabelPatch::Replace(args.labels.clone())
    } else if !args.add_labels.is_empty() || !args.remove_labels.is_empty() {
        LabelPatch::Modify {
            add: args.add_labels.clone(),
            remove: args.remove_labels.clone(),
        }
    } else {
        LabelPatch::Unchanged
    };

    let mut attributes = BTreeMap::new();
    for (k, v) in parse_field_pairs(&args.fields)? {
        if v.is_empty() {
            attributes.insert(k, None);
        } else {
            attributes.insert(k, Some(parse_attribute_input(&v)));
        }
    }

    let patch_draft = WorkItemPatchDraft {
        title: args.title.clone(),
        body,
        kind: patch_string(&args.kind),
        milestone: patch_string(&args.milestone),
        priority: patch_string(&args.priority),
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
        args.status.as_ref().map(|name| TransitionDraft {
            target: TransitionTarget::StatusName(name.clone()),
            transition_attributes: BTreeMap::new(),
            comment: None,
            expected_version: args.expected_version.clone(),
        })
    };

    let scoped = ctx_with_validation(ctx, args.validation);
    let exec_mode = if args.dry_run {
        ExecMode::DryRun
    } else {
        ExecMode::Execute
    };

    let patch_ref = (!patch_draft.is_empty()).then_some(&patch_draft);

    if ids.len() == 1 {
        let want_diff = presenter.is_verbose()
            && !presenter.is_json()
            && !presenter.is_agent()
            && !args.dry_run;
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
            return presenter.render_text(&format!("Dry run OK: updated {}", ids[0]));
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

    render_batch_mutation("updated", &summary, presenter)
}

fn handle_search(
    ctx: &AppContext<'_>,
    args: &IssueSearchArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let filter_flags = args.has_structured_filters().then(|| {
        let assignee = args.assignee.as_deref().map(|a| {
            if a.eq_ignore_ascii_case("me") {
                AssigneeFilter::Me
            } else if a.eq_ignore_ascii_case("unassigned") || a.eq_ignore_ascii_case("none") {
                AssigneeFilter::Unassigned
            } else {
                AssigneeFilter::User(a.to_string())
            }
        });
        FilterSpec {
            project: args.project.clone(),
            stages_in: args.stage.clone(),
            statuses_in: args.status.clone(),
            priorities_in: args.priority.clone(),
            kinds_in: args.kind.clone(),
            assignee,
            labels_all: args.labels.clone(),
            milestone: args.milestone.clone(),
            text: args.text.clone(),
            ..Default::default()
        }
    });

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

    let res = ctx.search().search(&query, paging)?;
    presenter.render_list(&res.items)?;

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
    if ctx.backend.as_deletable().is_none() {
        return Err(CliError::unsupported(
            "Deleting work items",
            &ctx.backend.capabilities().backend_kind,
        )
        .into());
    }

    if ids.len() == 1 {
        ctx.items().delete(&ids[0])?;
        if presenter.is_json() {
            return presenter.render_json(&serde_json::json!({
                "success": true,
                "key": ids[0],
                "action": "deleted",
            }));
        }
        return presenter.render_text(&format!("Deleted {}", ids[0]));
    }

    let mut deleted = Vec::new();
    let mut errors = Vec::new();
    for key in &ids {
        match ctx.items().delete(key) {
            Ok(()) => deleted.push(key.clone()),
            Err(e) => errors.push(serde_json::json!({
                "key": key,
                "code": e.code(),
                "error": e.to_string(),
            })),
        }
    }

    if presenter.is_json() {
        presenter.render_json(&serde_json::json!({
            "succeeded": deleted.len(),
            "failed": errors.len(),
            "deleted": deleted,
            "errors": errors,
        }))?;
    } else {
        presenter.render_text(&format!(
            "Deleted {} of {} work items ({} failed)",
            deleted.len(),
            ids.len(),
            errors.len()
        ))?;
    }

    if !errors.is_empty() {
        return Err(CliError::new(
            CliCode::PartialFailure,
            format!("{} of {} deletions failed", errors.len(), ids.len()),
        )
        .into());
    }
    Ok(())
}

fn handle_list_attachments(
    ctx: &AppContext<'_>,
    id: &str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let port = ctx.backend.as_attachments().ok_or_else(|| {
        CliError::unsupported(
            "Listing item attachments",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;
    let attachments = port.list_item_attachments(id)?;
    presenter.render_list(&attachments)
}

fn handle_attach(
    ctx: &AppContext<'_>,
    args: &IssueAttachArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let port = ctx.backend.as_attachments().ok_or_else(|| {
        CliError::unsupported(
            "Uploading item attachments",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;
    let upload = build_upload(
        &args.paths,
        args.name.as_deref(),
        args.mime_type.as_deref(),
        args.comment.as_deref(),
        args.silent,
        false,
    )?;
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
        let port = ctx.backend.as_attachments().ok_or_else(|| {
            CliError::unsupported(
                "Comment attachments",
                &ctx.backend.capabilities().backend_kind,
            )
        })?;
        let upload = build_upload(
            &args.attach,
            args.name.as_deref(),
            args.mime_type.as_deref(),
            None,
            args.silent,
            false,
        )?;
        port.add_comment_with_attachments(&args.id, &body, &upload)?
    } else {
        ctx.backend.add_comment(&args.id, &body)?
    };

    presenter.render_item(&comment)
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
        presenter.render_list(&capped.items)?;
        presenter.render_cap_notice(capped.items.len(), Fetched::from_all(Some(&capped)));
        return Ok(());
    }

    let page = ctx.backend.list_comments(
        id,
        PageReq::new(limit).with_cursor(cursor.map(str::to_string)),
    )?;
    presenter.render_list(&page.items)?;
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
    let port = ctx.backend.as_history().ok_or_else(|| {
        CliError::unsupported(
            "Work item history",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;
    let mut events = port.list_history(id)?;

    if let Some(field) = field_filter {
        let canonical = canonical_field_name(field);
        events.retain(|e| unicode_eq_ignore_case(&canonical_field_name(&e.field), &canonical));
    }
    if let Some(since_str) = since {
        let duration = parse_duration_str(since_str)?;
        let cutoff = Utc::now() - duration;
        events.retain(|e| e.at >= cutoff);
    }

    presenter.render_list(&events)
}

fn parse_relation_kind_cli(raw: &str) -> Result<RelationKind> {
    let trimmed = raw.trim();
    let kind = match trimmed.to_ascii_lowercase().as_str() {
        "relates" | "relates_to" | "related" => RelationKind::RelatesTo,
        "depends" | "blocks" => RelationKind::Blocks,
        "blocked_by" | "required" => RelationKind::BlockedBy,
        "duplicates" | "duplicate" => RelationKind::Duplicates,
        "duplicated_by" => RelationKind::DuplicatedBy,
        "parent" | "parent_of" => RelationKind::ParentOf,
        "subtask" | "child" | "child_of" => RelationKind::ChildOf,
        _ => {
            RelationKind::from_str(trimmed).map_err(|e| CliError::new(CliCode::InvalidInput, e))?
        }
    };
    Ok(kind)
}

fn handle_link(
    ctx: &AppContext<'_>,
    source: &str,
    target: &str,
    link_type: &str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let graph = ctx.backend.as_graph().ok_or_else(|| {
        CliError::unsupported(
            "Linking work items",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;
    let kind = parse_relation_kind_cli(link_type)?;
    graph.add_relation(source, &kind, target)?;

    if presenter.is_json() {
        return presenter.render_json(&serde_json::json!({
            "success": true,
            "from": source,
            "kind": kind,
            "to": target,
        }));
    }
    presenter.render_text(&format!("Linked {source} --({kind})--> {target}"))
}

fn handle_unlink(
    ctx: &AppContext<'_>,
    source: &str,
    link_id: &str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let graph = ctx.backend.as_graph().ok_or_else(|| {
        CliError::unsupported(
            "Unlinking work items",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;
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
    presenter.render_text(&format!("Unlinked relation '{link_id}' from {source}"))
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
    default_stage: StageCategory,
    action_verb: &'static str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let ids = clean_batch_ids(raw_ids)?;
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

    if ids.len() == 1 {
        let receipt = ctx
            .items()
            .update_one(&ids[0], None, Some(&draft), ExecMode::Execute)?;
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
        if presenter.is_agent() {
            return presenter.render_text(&agent_item_ack(action_verb, item));
        }
        return presenter.render_text(&format!(
            "{} {} -> {} [{}]",
            action_verb,
            item.key,
            item.status.name,
            item.status.stage.as_str()
        ));
    }

    let summary = ctx
        .items()
        .update_and_transition(&ids, None, Some(&draft), ExecMode::Execute)?;

    render_batch_mutation(action_verb, &summary, presenter)
}

fn render_single_mutation(verb: &str, item: &WorkItem, presenter: &Presenter<'_>) -> Result<()> {
    if presenter.is_json() {
        return presenter.render_json(item);
    }
    if presenter.is_agent() {
        return presenter.render_text(&agent_item_ack(verb, item));
    }
    presenter.render_item(item)
}

fn render_batch_mutation(
    verb: &str,
    summary: &BatchSummary<MutationReceipt<WorkItem>>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    if summary.outcomes.len() == 1 {
        let outcome = &summary.outcomes[0];
        match &outcome.result {
            Ok(receipt) => {
                presenter.warn(&receipt.warnings);
                if receipt.dry_run {
                    if presenter.is_json() {
                        return presenter.render_json(&serde_json::json!({
                            "dry_run": true,
                            "valid": true,
                            "key": outcome.key,
                            "warnings": receipt.warnings,
                        }));
                    }
                    return presenter.render_text(&format!("Dry run OK: {verb} {}", outcome.key));
                }
                let item = receipt
                    .item
                    .as_ref()
                    .ok_or_else(|| anyhow!("Mutation returned no work item"))?;
                return render_single_mutation(verb, item, presenter);
            }
            Err(err) => {
                return Err(anyhow!("{}: {}", err.code, err.message));
            }
        }
    }

    let mut succeeded_items = Vec::new();
    let mut errors = Vec::new();
    for outcome in &summary.outcomes {
        match &outcome.result {
            Ok(receipt) => {
                presenter.warn(&receipt.warnings);
                if let Some(item) = &receipt.item {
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
        presenter.render_json(&serde_json::json!({
            "action": verb,
            "succeeded": summary.succeeded,
            "failed": summary.failed,
            "items": succeeded_items,
            "errors": errors,
        }))?;
    } else {
        for item in &succeeded_items {
            if presenter.is_agent() {
                presenter.render_text(&agent_item_ack(verb, item))?;
            } else {
                presenter.render_text(&format!("{verb} {} - {}", item.key, item.title))?;
            }
        }
        for outcome in &summary.outcomes {
            if let Err(err) = &outcome.result {
                eprintln!(
                    "Error updating {}: {} ({})",
                    outcome.key, err.message, err.code
                );
            }
        }
    }

    if summary.failed > 0 {
        return Err(CliError::new(
            CliCode::PartialFailure,
            format!(
                "{} of {} items failed during {verb}",
                summary.failed,
                summary.outcomes.len()
            ),
        )
        .into());
    }
    Ok(())
}

pub(crate) fn build_upload(
    paths: &[std::path::PathBuf],
    name: Option<&str>,
    mime_type: Option<&str>,
    comment: Option<&str>,
    silent: bool,
    minor_edit: bool,
) -> Result<AttachmentUpload> {
    if paths.len() > 1 && (name.is_some() || mime_type.is_some()) {
        return Err(CliError::new(
            CliCode::InvalidInput,
            "--name and --mime-type are only valid when uploading a single file",
        )
        .into());
    }
    let files = paths
        .iter()
        .map(|path| AttachmentUploadFile {
            path: path.clone(),
            name: name.map(str::to_string),
            mime_type: mime_type.map(str::to_string),
        })
        .collect();
    Ok(AttachmentUpload {
        files,
        comment: comment.map(str::to_string),
        silent,
        minor_edit,
    })
}
