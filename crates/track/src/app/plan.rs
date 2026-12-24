//! Declarative v3.0 plan execution service (`track apply`).
//!
//! Performs topological `$ref` checks, capability & `--allow-delete` preflight
//! validation before op `#0`, optional `BatchPort::apply_atomic` delegation,
//! and sequential execution with `0600` FNV-1a checksummed `ResumeJournal`.

use super::items::{ExecMode, TransitionDraft, WorkItemDraft, WorkItemPatchDraft, WorkItemService};
use super::lookup::SchemaLookup;
use super::search::validate_filter_against_caps;
use super::{AppContext, ValidationMode};
use crate::domain::*;
use crate::ports::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Execution options for [`PlanApplyService::execute`].
#[derive(Debug, Clone, Default)]
pub struct PlanExecOpts {
    pub dry_run: bool,
    pub allow_delete: bool,
    pub validation_override: Option<ValidationMode>,
    pub resume_path: Option<PathBuf>,
}

/// Application service executing v3.0 [`DeclarativePlan`] files.
pub struct PlanApplyService<'a> {
    ctx: &'a AppContext<'a>,
}

impl<'a> PlanApplyService<'a> {
    pub fn new(ctx: &'a AppContext<'a>) -> Self {
        Self { ctx }
    }

    /// 64-bit FNV-1a hex checksum used to bind a [`ResumeJournal`] to its plan.
    pub fn plan_checksum(raw_bytes: &[u8]) -> String {
        let mut hash: u64 = 0xcbf29ce484222325;
        for &byte in raw_bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }

    /// Parse and version-check a raw v3.0 plan payload.
    pub fn parse_plan(raw_bytes: &[u8]) -> DomainResult<DeclarativePlan> {
        let plan: DeclarativePlan = serde_json::from_slice(raw_bytes).map_err(|e| {
            DomainError::InvalidInput(format!("Invalid declarative plan JSON: {e}"))
        })?;
        if plan.version != PLAN_VERSION {
            return Err(DomainError::InvalidInput(format!(
                "Unsupported plan version {}: expected version {PLAN_VERSION}",
                plan.version
            )));
        }
        Ok(plan)
    }

    /// Verify every `$ref` is defined before use and ref names are unique.
    pub fn validate_ref_order(plan: &DeclarativePlan) -> Result<(), (usize, &'static str, String)> {
        let mut defined: BTreeSet<String> = BTreeSet::new();

        for (idx, op) in plan.operations.iter().enumerate() {
            for val in op.referenced_values() {
                if let Some(ref_name) = val.strip_prefix('$') {
                    if ref_name.is_empty() {
                        return Err((idx, op.op_name(), "Invalid empty '$' reference".to_string()));
                    }
                    if !defined.contains(ref_name) {
                        return Err((
                            idx,
                            op.op_name(),
                            format!("Reference '${ref_name}' used before it is defined"),
                        ));
                    }
                }
            }

            if let Some(def) = op.defined_ref() {
                if def.is_empty() || def.starts_with('$') {
                    return Err((
                        idx,
                        op.op_name(),
                        format!(
                            "Invalid ref name '{def}': must be non-empty and without leading '$'"
                        ),
                    ));
                }
                if !defined.insert(def.to_string()) {
                    return Err((idx, op.op_name(), format!("Duplicate ref name '{def}'")));
                }
            }
        }

        Ok(())
    }

    /// Check `--allow-delete`, backend capability flags, and `FilterCaps` for
    /// every operation before running op `#0`.
    pub fn preflight_check(
        &self,
        plan: &DeclarativePlan,
        opts: &PlanExecOpts,
    ) -> Result<(), (usize, &'static str, String)> {
        let caps = self.ctx.backend.capabilities();

        for (idx, op) in plan.operations.iter().enumerate() {
            match op {
                PlanOp::DeleteItem { .. } => {
                    if !opts.dry_run && !opts.allow_delete {
                        return Err((
                            idx,
                            op.op_name(),
                            "delete_item operations require --allow-delete".to_string(),
                        ));
                    }
                    if !caps.deletable_items || self.ctx.backend.as_deletable().is_none() {
                        return Err((
                            idx,
                            op.op_name(),
                            format!(
                                "Backend '{}' does not support deleting work items",
                                caps.backend_kind
                            ),
                        ));
                    }
                }
                PlanOp::Link { kind, .. } => {
                    if self.ctx.backend.as_graph().is_none() {
                        return Err((
                            idx,
                            op.op_name(),
                            format!(
                                "Backend '{}' does not support work item relations",
                                caps.backend_kind
                            ),
                        ));
                    }
                    if !matches!(kind, RelationKind::Custom(_))
                        && !caps.relation_kinds.contains(kind)
                    {
                        return Err((
                            idx,
                            op.op_name(),
                            format!(
                                "Backend '{}' does not support relation kind '{kind}'",
                                caps.backend_kind
                            ),
                        ));
                    }
                }
                PlanOp::Unlink { .. } => {
                    if !caps.unlink || self.ctx.backend.as_graph().is_none() {
                        return Err((
                            idx,
                            op.op_name(),
                            format!(
                                "Backend '{}' does not support unlinking relations",
                                caps.backend_kind
                            ),
                        ));
                    }
                }
                PlanOp::CreateItem {
                    dedupe: Some(d), ..
                } => {
                    if let DedupeQuery::Filter(ref spec) = d.query
                        && let Err(err) = validate_filter_against_caps(spec, &caps.filter)
                    {
                        return Err((idx, op.op_name(), err.to_string()));
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    /// Execute a raw v3.0 declarative plan JSON payload.
    pub fn execute(&self, raw_bytes: &[u8], opts: &PlanExecOpts) -> DomainResult<PlanOutput> {
        let checksum = Self::plan_checksum(raw_bytes);
        let plan = Self::parse_plan(raw_bytes)?;
        let (mut journal, resumed) = load_resume_journal(opts.resume_path.as_deref(), &checksum)?;

        if let Err((index, op_name, msg)) = Self::validate_ref_order(&plan) {
            return Ok(preflight_failure_output(
                &plan,
                opts.dry_run,
                resumed,
                journal.refs,
                index,
                op_name,
                msg,
            ));
        }

        if let Err((index, op_name, msg)) = self.preflight_check(&plan, opts) {
            return Ok(preflight_failure_output(
                &plan,
                opts.dry_run,
                resumed,
                journal.refs,
                index,
                op_name,
                msg,
            ));
        }

        let effective_validation =
            opts.validation_override
                .unwrap_or(match plan.defaults.validate {
                    Some(true) => ValidationMode::Strict,
                    Some(false) => ValidationMode::Off,
                    None => self.ctx.validation_mode,
                });

        let has_dedupe = plan.operations.iter().any(|op| {
            matches!(
                op,
                PlanOp::CreateItem {
                    dedupe: Some(_),
                    ..
                }
            )
        });

        // Delegate to atomic BatchPort when available, live, non-resuming, and no interactive dedupe probes.
        if !opts.dry_run
            && opts.resume_path.is_none()
            && !has_dedupe
            && let Some(batch) = self.ctx.backend.as_batch()
        {
            return self.execute_atomic(&plan, batch, effective_validation);
        }

        let exec_ctx = AppContext {
            backend: self.ctx.backend,
            cache: self.ctx.cache,
            backend_name: self.ctx.backend_name.clone(),
            base_url: self.ctx.base_url.clone(),
            scope: self.ctx.scope.clone(),
            default_project: plan
                .defaults
                .project
                .clone()
                .or_else(|| self.ctx.default_project.clone()),
            workflow_pack: self.ctx.workflow_pack.clone(),
            use_cache: self.ctx.use_cache,
            validation_mode: effective_validation,
        };
        let item_svc = WorkItemService::new(&exec_ctx);
        let mode = if opts.dry_run {
            ExecMode::DryRun
        } else {
            ExecMode::Execute
        };

        let mut results: Vec<PlanOpOutcome> = Vec::with_capacity(plan.operations.len());
        let mut all_ok = true;

        for (idx, op) in plan.operations.iter().enumerate() {
            if journal.completed.contains(&idx) {
                if let Some(prev) = journal.results.iter().find(|r| r.index == idx) {
                    let mut skipped = prev.clone();
                    skipped.status = "skipped".to_string();
                    results.push(skipped);
                } else {
                    results.push(PlanOpOutcome {
                        index: idx,
                        op: op.op_name().to_string(),
                        status: "skipped".to_string(),
                        key: None,
                        ref_name: op.defined_ref().map(str::to_string),
                        error: None,
                        warnings: vec![],
                    });
                }
                continue;
            }

            let outcome =
                self.run_single_op(&exec_ctx, &item_svc, idx, op, &mut journal.refs, mode);

            let failed = outcome.status == "failed";
            results.push(outcome.clone());

            if failed {
                all_ok = false;
                if let Some(ref resume_path) = opts.resume_path
                    && !opts.dry_run
                {
                    journal.results = results.clone();
                    let _ = save_resume_journal(resume_path, &journal);
                }
                break;
            }

            if !opts.dry_run {
                journal.completed.insert(idx);
                journal.results.push(outcome);
                if let Some(ref resume_path) = opts.resume_path {
                    save_resume_journal(resume_path, &journal)?;
                }
            }
        }

        let summary = build_summary(&results);
        Ok(PlanOutput {
            success: all_ok,
            dry_run: opts.dry_run,
            resumed,
            summary,
            refs: journal.refs,
            results,
        })
    }

    fn execute_atomic(
        &self,
        plan: &DeclarativePlan,
        batch: &dyn BatchPort,
        validation_mode: ValidationMode,
    ) -> DomainResult<PlanOutput> {
        let lookup = self.ctx.lookup();
        let default_project = plan
            .defaults
            .project
            .as_deref()
            .or(self.ctx.default_project.as_deref());
        let mut resolved_ops = Vec::with_capacity(plan.operations.len());

        for op in &plan.operations {
            resolved_ops.push(resolve_plan_op_for_batch(
                op,
                default_project,
                &lookup,
                validation_mode,
            )?);
        }

        let results = batch.apply_atomic(&resolved_ops)?;
        let mut refs = BTreeMap::new();
        let mut success = true;
        for outcome in &results {
            if outcome.status == "failed" {
                success = false;
            }
            if let (Some(r), Some(k)) = (&outcome.ref_name, &outcome.key) {
                refs.insert(r.clone(), k.clone());
            }
        }
        let summary = build_summary(&results);
        Ok(PlanOutput {
            success,
            dry_run: false,
            resumed: false,
            summary,
            refs,
            results,
        })
    }

    fn run_single_op(
        &self,
        exec_ctx: &AppContext<'_>,
        item_svc: &WorkItemService<'_>,
        index: usize,
        op: &PlanOp,
        refs: &mut BTreeMap<String, String>,
        mode: ExecMode,
    ) -> PlanOpOutcome {
        let op_name = op.op_name().to_string();
        let defined_ref = op.defined_ref().map(str::to_string);

        match op {
            PlanOp::CreateItem {
                ref_name,
                project,
                kind,
                milestone,
                title,
                body,
                status,
                priority,
                assignees,
                labels,
                parent_key,
                attributes,
                dedupe,
            } => {
                let project_key = match project.as_deref().or(exec_ctx.default_project.as_deref()) {
                    Some(p) => p.to_string(),
                    None => {
                        return failed_outcome(
                            index,
                            &op_name,
                            defined_ref,
                            "create_item requires 'project' or defaults.project",
                        );
                    }
                };

                // Dedupe check before creating
                if let Some(d) = dedupe {
                    let query = match &d.query {
                        DedupeQuery::Native(raw) => QueryInput::Native {
                            query: raw.clone(),
                            project: Some(project_key.clone()),
                        },
                        DedupeQuery::Filter(spec) => {
                            let mut s = (**spec).clone();
                            if s.project.is_none() {
                                s.project = Some(project_key.clone());
                            }
                            QueryInput::Filter(Box::new(s))
                        }
                    };
                    match exec_ctx.backend.search_items(&query, PageReq::new(2)) {
                        Ok(page) if page.items.len() > 1 => {
                            return failed_outcome(
                                index,
                                &op_name,
                                defined_ref,
                                format!(
                                    "Dedupe query matched multiple items ({} and {}); narrow the dedupe query",
                                    page.items[0].key, page.items[1].key
                                ),
                            );
                        }
                        Ok(page) if !page.items.is_empty() => {
                            let reused_key = page.items[0].key.clone();
                            if let Some(r) = ref_name {
                                refs.insert(r.clone(), reused_key.clone());
                            }
                            return PlanOpOutcome {
                                index,
                                op: op_name,
                                status: "reused".to_string(),
                                key: Some(reused_key),
                                ref_name: defined_ref,
                                error: None,
                                warnings: vec![],
                            };
                        }
                        Ok(_) => {}
                        Err(err) => {
                            return failed_outcome(index, &op_name, defined_ref, err.to_string());
                        }
                    }
                }

                let resolved_parent =
                    match parent_key.as_deref().map(|p| resolve_ref(p, refs, mode)) {
                        Some(Ok(v)) => Some(v),
                        Some(Err(e)) => return failed_outcome(index, &op_name, defined_ref, e),
                        None => None,
                    };

                let draft = WorkItemDraft {
                    project_key,
                    kind: kind.clone(),
                    milestone: milestone.clone(),
                    title: expand_refs_in_text(title, refs),
                    body: body.as_deref().map(|b| expand_refs_in_text(b, refs)),
                    initial_status: status.clone(),
                    priority: priority.clone(),
                    assignees: assignees.clone(),
                    labels: labels.clone(),
                    parent_key: resolved_parent,
                    attributes: attributes.clone(),
                };

                match item_svc.create(&draft, mode) {
                    Ok(receipt) => {
                        let key = receipt.item.as_ref().map(|i| i.key.clone());
                        if let Some(r) = ref_name {
                            let ref_val = key.clone().unwrap_or_else(|| format!("<dry-run:${r}>"));
                            refs.insert(r.clone(), ref_val);
                        }
                        PlanOpOutcome {
                            index,
                            op: op_name,
                            status: if mode == ExecMode::DryRun {
                                "planned".to_string()
                            } else {
                                "created".to_string()
                            },
                            key,
                            ref_name: defined_ref,
                            error: None,
                            warnings: receipt.warnings,
                        }
                    }
                    Err(err) => failed_outcome(index, &op_name, defined_ref, err.to_string()),
                }
            }
            PlanOp::PatchItem {
                item,
                title,
                body,
                kind,
                milestone,
                priority,
                assignees,
                labels,
                parent_key,
                attributes,
                expected_version,
            } => {
                let target_key = match resolve_ref(item, refs, mode) {
                    Ok(k) => k,
                    Err(e) => return failed_outcome(index, &op_name, None, e),
                };

                let expanded_body = match body {
                    Patch::Unchanged => Patch::Unchanged,
                    Patch::Clear => Patch::Clear,
                    Patch::Set(BodyPatch::Replace(md)) => {
                        Patch::Set(BodyPatch::Replace(expand_refs_in_text(md, refs)))
                    }
                    Patch::Set(BodyPatch::Append(md)) => {
                        Patch::Set(BodyPatch::Append(expand_refs_in_text(md, refs)))
                    }
                };
                let resolved_parent = match parent_key {
                    Patch::Unchanged => Patch::Unchanged,
                    Patch::Clear => Patch::Clear,
                    Patch::Set(p) => match resolve_ref(p, refs, mode) {
                        Ok(k) => Patch::Set(k),
                        Err(e) => return failed_outcome(index, &op_name, None, e),
                    },
                };

                let draft = WorkItemPatchDraft {
                    title: title.as_deref().map(|t| expand_refs_in_text(t, refs)),
                    body: expanded_body,
                    kind: kind.clone(),
                    milestone: milestone.clone(),
                    priority: priority.clone(),
                    assignees: assignees.clone(),
                    labels: labels.clone(),
                    parent_key: resolved_parent,
                    attributes: attributes.clone(),
                    expected_version: expected_version.clone(),
                };

                match item_svc.update_and_transition(
                    std::slice::from_ref(&target_key),
                    Some(&draft),
                    None,
                    mode,
                ) {
                    Ok(summary) => match summary.outcomes.into_iter().next() {
                        Some(o) => match o.result {
                            Ok(receipt) => PlanOpOutcome {
                                index,
                                op: op_name,
                                status: if mode == ExecMode::DryRun {
                                    "planned".to_string()
                                } else {
                                    "updated".to_string()
                                },
                                key: Some(target_key),
                                ref_name: None,
                                error: None,
                                warnings: receipt.warnings,
                            },
                            Err(e) => failed_outcome(index, &op_name, None, e.message),
                        },
                        None => failed_outcome(index, &op_name, None, "no outcome returned"),
                    },
                    Err(err) => failed_outcome(index, &op_name, None, err.to_string()),
                }
            }
            PlanOp::TransitionItem {
                item,
                target,
                transition_attributes,
                comment,
                expected_version,
            } => {
                let target_key = match resolve_ref(item, refs, mode) {
                    Ok(k) => k,
                    Err(e) => return failed_outcome(index, &op_name, None, e),
                };
                let draft = TransitionDraft {
                    target: target.clone(),
                    transition_attributes: transition_attributes.clone(),
                    comment: comment.as_deref().map(|c| expand_refs_in_text(c, refs)),
                    expected_version: expected_version.clone(),
                };

                match item_svc.update_and_transition(
                    std::slice::from_ref(&target_key),
                    None,
                    Some(&draft),
                    mode,
                ) {
                    Ok(summary) => match summary.outcomes.into_iter().next() {
                        Some(o) => match o.result {
                            Ok(receipt) => PlanOpOutcome {
                                index,
                                op: op_name,
                                status: if mode == ExecMode::DryRun {
                                    "planned".to_string()
                                } else {
                                    "transitioned".to_string()
                                },
                                key: Some(target_key),
                                ref_name: None,
                                error: None,
                                warnings: receipt.warnings,
                            },
                            Err(e) => failed_outcome(index, &op_name, None, e.message),
                        },
                        None => failed_outcome(index, &op_name, None, "no outcome returned"),
                    },
                    Err(err) => failed_outcome(index, &op_name, None, err.to_string()),
                }
            }
            PlanOp::Comment { item, body } => {
                let target_key = match resolve_ref(item, refs, mode) {
                    Ok(k) => k,
                    Err(e) => return failed_outcome(index, &op_name, None, e),
                };
                if mode == ExecMode::DryRun {
                    return PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "planned".to_string(),
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    };
                }
                let text = expand_refs_in_text(body, refs);
                match exec_ctx.backend.add_comment(&target_key, &text) {
                    Ok(_) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "commented".to_string(),
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, err.to_string()),
                }
            }
            PlanOp::Link { from, kind, to } => {
                let from_key = match resolve_ref(from, refs, mode) {
                    Ok(k) => k,
                    Err(e) => return failed_outcome(index, &op_name, None, e),
                };
                let to_key = match resolve_ref(to, refs, mode) {
                    Ok(k) => k,
                    Err(e) => return failed_outcome(index, &op_name, None, e),
                };
                if mode == ExecMode::DryRun {
                    return PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "planned".to_string(),
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    };
                }
                let Some(graph) = exec_ctx.backend.as_graph() else {
                    return failed_outcome(index, &op_name, None, "backend lacks GraphPort");
                };
                match graph.add_relation(&from_key, kind, &to_key) {
                    Ok(()) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "linked".to_string(),
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, err.to_string()),
                }
            }
            PlanOp::Unlink { from, relation_id } => {
                let from_key = match resolve_ref(from, refs, mode) {
                    Ok(k) => k,
                    Err(e) => return failed_outcome(index, &op_name, None, e),
                };
                if mode == ExecMode::DryRun {
                    return PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "planned".to_string(),
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    };
                }
                let Some(graph) = exec_ctx.backend.as_graph() else {
                    return failed_outcome(index, &op_name, None, "backend lacks GraphPort");
                };
                match graph.remove_relation(&from_key, relation_id) {
                    Ok(()) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "unlinked".to_string(),
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, err.to_string()),
                }
            }
            PlanOp::DeleteItem { item } => {
                let target_key = match resolve_ref(item, refs, mode) {
                    Ok(k) => k,
                    Err(e) => return failed_outcome(index, &op_name, None, e),
                };
                if mode == ExecMode::DryRun {
                    return PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "planned".to_string(),
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    };
                }
                match item_svc.delete(&target_key) {
                    Ok(()) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: "deleted".to_string(),
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, err.to_string()),
                }
            }
        }
    }
}

fn resolve_ref(
    value: &str,
    refs: &BTreeMap<String, String>,
    mode: ExecMode,
) -> Result<String, String> {
    if let Some(name) = value.strip_prefix('$') {
        refs.get(name).cloned().ok_or_else(|| {
            if mode == ExecMode::DryRun {
                format!("Unresolved reference '${name}'")
            } else {
                format!("Reference '${name}' was not resolved by an earlier operation")
            }
        })
    } else {
        Ok(value.to_string())
    }
}

fn expand_refs_in_text(text: &str, refs: &BTreeMap<String, String>) -> String {
    let mut out = text.to_string();
    // Replace longer ref names first so `$task10` isn't partially matched by `$task1`.
    let mut entries: Vec<(&String, &String)> = refs.iter().collect();
    entries.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    for (name, key) in entries {
        out = out.replace(&format!("${name}"), key);
    }
    out
}

fn resolve_plan_op_for_batch(
    op: &PlanOp,
    default_project: Option<&str>,
    lookup: &SchemaLookup<'_>,
    mode: ValidationMode,
) -> DomainResult<ResolvedPlanOp> {
    match op {
        PlanOp::CreateItem {
            ref_name,
            project,
            kind,
            milestone,
            title,
            body,
            status,
            priority,
            assignees,
            labels,
            parent_key,
            attributes,
            ..
        } => {
            let pkey = project.as_deref().or(default_project).ok_or_else(|| {
                DomainError::InvalidInput(
                    "create_item requires 'project' or defaults.project".into(),
                )
            })?;
            let resolved_pkey = lookup.resolve_project_key(pkey)?;
            let attrs = if attributes.is_empty() && mode == ValidationMode::Off {
                BTreeMap::new()
            } else {
                let schema = lookup.schema(&resolved_pkey)?;
                let (coerced, report) = SchemaLookup::coerce_and_validate_attributes(
                    &schema,
                    kind.as_deref(),
                    attributes,
                    mode,
                );
                if !report.is_ok() {
                    return Err(DomainError::Validation(report));
                }
                coerced
            };
            Ok(ResolvedPlanOp::CreateItem {
                ref_name: ref_name.clone(),
                command: CreateWorkItem {
                    project_key: resolved_pkey,
                    kind: kind.clone(),
                    milestone: milestone.clone(),
                    title: title.clone(),
                    body: body.clone(),
                    initial_status: status.clone(),
                    priority: priority.clone(),
                    assignees: assignees.clone(),
                    labels: labels.clone(),
                    parent_key: parent_key.clone(),
                    attributes: attrs,
                },
            })
        }
        PlanOp::PatchItem {
            item,
            title,
            body,
            kind,
            milestone,
            priority,
            assignees,
            labels,
            parent_key,
            attributes,
            expected_version,
        } => {
            let attrs = attributes
                .iter()
                .map(|(k, v)| (k.clone(), v.as_ref().map(untyped_to_attr)))
                .collect();
            Ok(ResolvedPlanOp::PatchItem {
                key: item.clone(),
                patch: WorkItemPatch {
                    title: title.clone(),
                    body: body.clone(),
                    kind: kind.clone(),
                    milestone: milestone.clone(),
                    priority: priority.clone(),
                    assignees: assignees.clone(),
                    labels: labels.clone(),
                    parent_key: parent_key.clone(),
                    attributes: attrs,
                    expected_version: expected_version.clone(),
                },
            })
        }
        PlanOp::TransitionItem {
            item,
            target,
            transition_attributes,
            comment,
            expected_version,
        } => Ok(ResolvedPlanOp::TransitionItem {
            key: item.clone(),
            request: TransitionRequest {
                target: target.clone(),
                transition_attributes: transition_attributes
                    .iter()
                    .map(|(k, v)| (k.clone(), untyped_to_attr(v)))
                    .collect(),
                comment: comment.clone(),
                expected_version: expected_version.clone(),
            },
        }),
        PlanOp::Comment { item, body } => Ok(ResolvedPlanOp::Comment {
            key: item.clone(),
            body: body.clone(),
        }),
        PlanOp::Link { from, kind, to } => Ok(ResolvedPlanOp::Link {
            from: from.clone(),
            kind: kind.clone(),
            to: to.clone(),
        }),
        PlanOp::Unlink { from, relation_id } => Ok(ResolvedPlanOp::Unlink {
            from: from.clone(),
            relation_id: relation_id.clone(),
        }),
        PlanOp::DeleteItem { item } => Ok(ResolvedPlanOp::DeleteItem { key: item.clone() }),
    }
}

fn untyped_to_attr(input: &AttributeInput) -> AttributeValue {
    match input {
        AttributeInput::Text(s) => AttributeValue::Text(s.clone()),
        AttributeInput::Number(n) => AttributeValue::Number(n.clone()),
        AttributeInput::Bool(b) => AttributeValue::Bool(*b),
        AttributeInput::List(vs) => AttributeValue::MultiEnum(vs.clone()),
    }
}

fn failed_outcome(
    index: usize,
    op: &str,
    ref_name: Option<String>,
    error: impl Into<String>,
) -> PlanOpOutcome {
    PlanOpOutcome {
        index,
        op: op.to_string(),
        status: "failed".to_string(),
        key: None,
        ref_name,
        error: Some(error.into()),
        warnings: vec![],
    }
}

fn preflight_failure_output(
    plan: &DeclarativePlan,
    dry_run: bool,
    resumed: bool,
    refs: BTreeMap<String, String>,
    index: usize,
    op_name: &str,
    message: String,
) -> PlanOutput {
    let results = vec![failed_outcome(
        index,
        op_name,
        plan.operations
            .get(index)
            .and_then(PlanOp::defined_ref)
            .map(str::to_string),
        message,
    )];
    let summary = build_summary(&results);
    PlanOutput {
        success: false,
        dry_run,
        resumed,
        summary,
        refs,
        results,
    }
}

fn build_summary(results: &[PlanOpOutcome]) -> PlanSummary {
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_op: BTreeMap<String, usize> = BTreeMap::new();
    for r in results {
        *by_status.entry(r.status.clone()).or_insert(0) += 1;
        *by_op.entry(r.op.clone()).or_insert(0) += 1;
    }
    PlanSummary {
        total: results.len(),
        by_status,
        by_op,
    }
}

fn load_resume_journal(
    path: Option<&Path>,
    expected_checksum: &str,
) -> DomainResult<(ResumeJournal, bool)> {
    let Some(path) = path else {
        return Ok((
            ResumeJournal {
                version: PLAN_VERSION,
                plan_checksum: expected_checksum.to_string(),
                completed: BTreeSet::new(),
                refs: BTreeMap::new(),
                results: Vec::new(),
            },
            false,
        ));
    };

    if !path.exists() {
        return Ok((
            ResumeJournal {
                version: PLAN_VERSION,
                plan_checksum: expected_checksum.to_string(),
                completed: BTreeSet::new(),
                refs: BTreeMap::new(),
                results: Vec::new(),
            },
            false,
        ));
    }

    let bytes = fs::read(path)?;
    let journal: ResumeJournal = serde_json::from_slice(&bytes)
        .map_err(|e| DomainError::InvalidInput(format!("Corrupt resume journal: {e}")))?;
    if journal.version != PLAN_VERSION {
        return Err(DomainError::InvalidInput(format!(
            "Resume journal version {} does not match plan version {PLAN_VERSION}",
            journal.version
        )));
    }
    if journal.plan_checksum != expected_checksum {
        return Err(DomainError::Conflict(
            "Resume journal checksum does not match the supplied plan file".to_string(),
        ));
    }
    Ok((journal, true))
}

fn save_resume_journal(path: &Path, journal: &ResumeJournal) -> DomainResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(journal)?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));

    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);

    let mut file = opts.open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;
    use crate::adapters::mock::MockBackend;
    use tempfile::TempDir;

    #[test]
    fn preflight_blocks_delete_without_allow_delete_and_unsupported_capabilities() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[capabilities]
deletable_items = false
"#,
        )
        .unwrap();

        let backend = MockBackend::new_without_logging(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");
        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test");
        let svc = ctx.plan();

        let raw = br#"{
            "version": 3,
            "operations": [{ "op": "delete_item", "item": "PROJ-1" }]
        }"#;

        let out = svc
            .execute(
                raw,
                &PlanExecOpts {
                    allow_delete: false,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!out.success);
        assert!(
            out.results[0]
                .error
                .as_deref()
                .unwrap()
                .contains("--allow-delete")
        );

        let out2 = svc
            .execute(
                raw,
                &PlanExecOpts {
                    allow_delete: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!out2.success);
        assert!(
            out2.results[0]
                .error
                .as_deref()
                .unwrap()
                .contains("does not support deleting")
        );
    }

    #[test]
    fn ref_order_validation_rejects_forward_reference() {
        let raw = br#"{
            "version": 3,
            "operations": [
                { "op": "comment", "item": "$epic", "body": "early" },
                { "ref": "epic", "op": "create_item", "project": "PROJ", "title": "Epic" }
            ]
        }"#;
        let plan = PlanApplyService::parse_plan(raw).unwrap();
        let err = PlanApplyService::validate_ref_order(&plan).unwrap_err();
        assert_eq!(err.0, 0);
        assert!(err.2.contains("$epic"));
    }
}
