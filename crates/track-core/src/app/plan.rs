//! Declarative v3.0 plan execution service (`track apply`).
//!
//! Performs topological `$ref` checks, capability & `--allow-delete` preflight
//! validation before op `#0`, optional `BatchPort::apply_atomic` delegation,
//! and sequential execution with an optional checksummed [`ResumeJournal`].

use super::items::{ExecMode, TransitionDraft, WorkItemDraft, WorkItemPatchDraft, WorkItemService};
use super::search::validate_filter_against_caps;
use super::{AppContext, ValidationMode};
use crate::domain::*;
use crate::ports::*;
use std::collections::{BTreeMap, BTreeSet};

/// Execution options for [`PlanApplyService::execute`].
#[derive(Clone, Default)]
pub struct PlanExecOpts<'a> {
    pub dry_run: bool,
    pub allow_delete: bool,
    pub validation_override: Option<ValidationMode>,
    pub journal: Option<&'a dyn ResumeJournalPort>,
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
        let all_defined: BTreeSet<&str> = plan
            .operations
            .iter()
            .filter_map(PlanOp::defined_ref)
            .collect();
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

            for ref_name in op.text_refs() {
                if all_defined.contains(ref_name) && !defined.contains(ref_name) {
                    return Err((
                        idx,
                        op.op_name(),
                        format!("Reference '${ref_name}' used before it is defined"),
                    ));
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
        opts: &PlanExecOpts<'_>,
    ) -> Result<(), (usize, &'static str, String)> {
        self.check_operations(plan, opts)
            .map_err(|(idx, op, failure)| (idx, op, failure.1))
    }

    fn check_operations(
        &self,
        plan: &DeclarativePlan,
        opts: &PlanExecOpts<'_>,
    ) -> Result<(), (usize, &'static str, OpFailure)> {
        let caps = self.ctx.backend.capabilities();

        for (idx, op) in plan.operations.iter().enumerate() {
            match op {
                PlanOp::DeleteItem { .. } => {
                    if !opts.dry_run && !opts.allow_delete {
                        return Err((
                            idx,
                            op.op_name(),
                            "delete_item operations require --allow-delete".into(),
                        ));
                    }
                    if !caps.deletable_items || self.ctx.backend.as_deletable().is_none() {
                        return Err((
                            idx,
                            op.op_name(),
                            OpFailure(
                                ErrorCode::Unsupported,
                                format!(
                                    "Backend '{}' does not support deleting work items",
                                    caps.backend_kind
                                ),
                            ),
                        ));
                    }
                }
                PlanOp::Link { kind, .. } => {
                    self.ctx
                        .check_relation(kind)
                        .map_err(|err| (idx, op.op_name(), OpFailure::from(&err)))?;
                }
                PlanOp::Unlink { .. } => {
                    if !caps.unlink || self.ctx.backend.as_graph().is_none() {
                        return Err((
                            idx,
                            op.op_name(),
                            OpFailure(
                                ErrorCode::Unsupported,
                                format!(
                                    "Backend '{}' does not support unlinking relations",
                                    caps.backend_kind
                                ),
                            ),
                        ));
                    }
                }
                PlanOp::PatchItem {
                    kind,
                    priority,
                    milestone,
                    attributes,
                    assignees,
                    ..
                } => {
                    self.ctx
                        .backend
                        .issue_policy()
                        .check_patch_fields(kind, priority, milestone, assignees, attributes)
                        .map_err(|e| (idx, op.op_name(), OpFailure::from(&e)))?;
                }
                PlanOp::CreateItem {
                    kind,
                    priority,
                    milestone,
                    attributes,
                    assignees,
                    dedupe,
                    ..
                } => {
                    self.ctx
                        .backend
                        .issue_policy()
                        .check_create_fields(
                            kind.as_deref(),
                            priority.as_deref(),
                            milestone.as_deref(),
                            assignees,
                            attributes,
                        )
                        .map_err(|e| (idx, op.op_name(), OpFailure::from(&e)))?;
                    if let Some(d) = dedupe
                        && let DedupeQuery::Filter(ref spec) = d.query
                        && let Err(err) = validate_filter_against_caps(spec, &caps.filter)
                    {
                        return Err((idx, op.op_name(), OpFailure::from(&err)));
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    /// Execute a raw v3.0 declarative plan JSON payload.
    pub fn execute(&self, raw_bytes: &[u8], opts: &PlanExecOpts<'_>) -> DomainResult<PlanOutput> {
        let checksum = Self::plan_checksum(raw_bytes);
        let mut plan = Self::parse_plan(raw_bytes)?;
        let (mut journal, resumed) = load_resume_journal(opts.journal, &checksum, &plan)?;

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

        // Prepare links once. Dry run, sequential writes, and the atomic batch
        // all consume the same canonical operations checked by preflight.
        let aliases = self
            .ctx
            .backend
            .as_graph()
            .map_or(&[][..], GraphPort::relation_aliases);
        let preflight = plan
            .resolve_link_inputs(raw_bytes, aliases)
            .map_err(|(idx, msg)| (idx, "link", OpFailure::from(msg)))
            .and_then(|()| self.check_operations(&plan, opts));
        if let Err((index, op_name, msg)) = preflight {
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

        let exec_ctx = self.ctx.clone_with_defaults(
            plan.defaults
                .project
                .clone()
                .or_else(|| self.ctx.default_project.clone()),
            effective_validation,
        );
        let item_svc = WorkItemService::new(&exec_ctx);

        // Delegate to atomic BatchPort when available, live, non-resuming, and no interactive dedupe probes.
        if !opts.dry_run
            && opts.journal.is_none()
            && !has_dedupe
            && let Some(batch) = self.ctx.backend.as_batch()
        {
            return self.execute_atomic(&plan, batch, &exec_ctx, &item_svc);
        }

        let mode = if opts.dry_run {
            ExecMode::DryRun
        } else {
            ExecMode::Execute
        };

        let mut results: Vec<PlanOpOutcome> = Vec::with_capacity(plan.operations.len());
        let mut ref_projects: BTreeMap<String, String> = BTreeMap::new();
        let mut all_ok = true;

        for (idx, op) in plan.operations.iter().enumerate() {
            if journal.completed.contains(&idx) {
                // Loading validated the saved results as a contiguous prefix.
                let mut skipped = journal.results[idx].clone();
                skipped.status = PlanOpStatus::Skipped;
                results.push(skipped);
                continue;
            }

            let outcome = self.run_single_op(
                &exec_ctx,
                &item_svc,
                idx,
                op,
                &mut journal,
                opts.journal,
                &mut ref_projects,
                mode,
            );

            let failed = outcome.status == PlanOpStatus::Failed;
            results.push(outcome.clone());

            if failed {
                all_ok = false;
                break;
            }

            if !opts.dry_run {
                journal.completed.insert(idx);
                journal.pending_create = None;
                journal.results.push(outcome);
                if let Some(store) = opts.journal
                    && let Err(err) = store.save(&journal)
                {
                    // The remote mutation succeeded. Preserve that fact and any
                    // new key even when persistence fails, then stop this run.
                    let last = results.last_mut().expect("just recorded result");
                    last.status = PlanOpStatus::Failed;
                    last.error_code = Some(err.error_code());
                    last.error = Some(format!(
                        "Operation {idx} succeeded but its checkpoint failed: {err}. Reconcile the remote change before retrying."
                    ));
                    all_ok = false;
                    break;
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
        exec_ctx: &AppContext<'_>,
        item_svc: &WorkItemService<'_>,
    ) -> DomainResult<PlanOutput> {
        let empty_refs = BTreeMap::new();
        let mut ref_projects: BTreeMap<String, String> = BTreeMap::new();
        let mut resolved_ops = Vec::with_capacity(plan.operations.len());

        for (idx, op) in plan.operations.iter().enumerate() {
            match resolve_plan_op_for_batch(op, exec_ctx, item_svc, &empty_refs, &mut ref_projects)
            {
                Ok(resolved) => resolved_ops.push(resolved),
                Err(err @ (DomainError::Validation(_) | DomainError::InvalidInput(_))) => {
                    return Ok(preflight_failure_output(
                        plan,
                        false,
                        false,
                        BTreeMap::new(),
                        idx,
                        op.op_name(),
                        &err,
                    ));
                }
                Err(err) => return Err(err),
            }
        }

        let results = batch.apply_atomic(&resolved_ops)?;
        let mut refs = BTreeMap::new();
        let mut success = true;
        for outcome in &results {
            if outcome.status == PlanOpStatus::Failed {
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

    #[allow(clippy::too_many_arguments)]
    fn run_single_op(
        &self,
        exec_ctx: &AppContext<'_>,
        item_svc: &WorkItemService<'_>,
        index: usize,
        op: &PlanOp,
        journal: &mut ResumeJournal,
        store: Option<&dyn ResumeJournalPort>,
        ref_projects: &mut BTreeMap<String, String>,
        mode: ExecMode,
    ) -> PlanOpOutcome {
        let refs = &mut journal.refs;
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
                let raw_project = match project.as_deref().or(exec_ctx.default_project.as_deref()) {
                    Some(p) => p,
                    None => {
                        return failed_outcome(
                            index,
                            &op_name,
                            defined_ref,
                            "create_item requires 'project' or defaults.project",
                        );
                    }
                };

                let project_key = match exec_ctx.lookup().resolve_project_key(raw_project) {
                    Ok(k) => k,
                    Err(err) => {
                        return failed_outcome(index, &op_name, defined_ref, &err);
                    }
                };

                let resolved_parent =
                    match parent_key.as_deref().map(|p| resolve_ref(p, refs, mode)) {
                        Some(Ok(v)) => Some(v),
                        Some(Err(e)) => return failed_outcome(index, &op_name, defined_ref, e),
                        None => None,
                    };

                let draft = WorkItemDraft {
                    project_key: project_key.clone(),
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

                // Validate and coerce against schema before running any live dedupe query.
                let (cmd, schema, warnings) = match item_svc.prepare_create(&draft) {
                    Ok(prepared) => prepared,
                    Err(err) => {
                        return failed_outcome(index, &op_name, defined_ref, &err);
                    }
                };

                if mode == ExecMode::DryRun {
                    if let Some(r) = ref_name {
                        refs.insert(r.clone(), format!("<dry-run:{r}>"));
                        ref_projects.insert(r.clone(), cmd.project_key.clone());
                    }
                    return PlanOpOutcome {
                        index,
                        op: op_name,
                        status: PlanOpStatus::Planned,
                        key: None,
                        ref_name: defined_ref,
                        error: None,
                        error_code: None,
                        warnings,
                    };
                }

                // A pending key belongs to this create, even if its dedupe query now matches.
                let pending = journal
                    .pending_create
                    .as_ref()
                    .filter(|(idx, _)| *idx == index)
                    .map(|(_, key)| key.clone());
                if pending.is_none()
                    && let Some(d) = dedupe
                {
                    let query = match &d.query {
                        DedupeQuery::Native(raw) => QueryInput::Native {
                            query: raw.clone(),
                            project: Some(cmd.project_key.clone()),
                        },
                        DedupeQuery::Filter(spec) => {
                            let mut s = (**spec).clone();
                            if s.project.is_none() {
                                s.project = Some(cmd.project_key.clone());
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
                            let reused_proj = page.items[0].project.key.clone();
                            if let Some(r) = ref_name {
                                refs.insert(r.clone(), reused_key.clone());
                                ref_projects.insert(r.clone(), reused_proj);
                            }
                            return PlanOpOutcome {
                                index,
                                op: op_name,
                                status: PlanOpStatus::Reused,
                                key: Some(reused_key),
                                ref_name: defined_ref,
                                error: None,
                                error_code: None,
                                warnings,
                            };
                        }
                        Ok(_) => {}
                        Err(err) => {
                            return failed_outcome(index, &op_name, defined_ref, &err);
                        }
                    }
                }

                let mut checkpoint = |key: &str| {
                    if let Some(store) = store {
                        journal.pending_create = Some((index, key.to_string()));
                        store.save(journal)?;
                    }
                    Ok(())
                };
                match item_svc.execute_prepared_create(
                    &cmd,
                    schema.as_deref(),
                    warnings,
                    pending.as_deref(),
                    &mut checkpoint,
                ) {
                    Ok(receipt) => {
                        let key = receipt.item.as_ref().map(|i| i.key.clone());
                        if let Some(r) = ref_name {
                            if let Some(ref k) = key {
                                journal.refs.insert(r.clone(), k.clone());
                            }
                            let proj = receipt
                                .item
                                .as_ref()
                                .map(|i| i.project.key.clone())
                                .unwrap_or_else(|| cmd.project_key.clone());
                            ref_projects.insert(r.clone(), proj);
                        }
                        PlanOpOutcome {
                            index,
                            op: op_name,
                            status: PlanOpStatus::Created,
                            key,
                            ref_name: defined_ref,
                            error: None,
                            error_code: None,
                            warnings: receipt.warnings,
                        }
                    }
                    Err(err) => {
                        let mut outcome = failed_outcome(index, &op_name, defined_ref, &err);
                        if let DomainError::PartialCreate { key, .. } = err {
                            if let Some(r) = ref_name {
                                journal.refs.insert(r.clone(), key.clone());
                            }
                            outcome.key = Some(key);
                        }
                        outcome
                    }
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
                let project_hint = item
                    .strip_prefix('$')
                    .and_then(|r| ref_projects.get(r).map(String::as_str));

                let expanded_body = expand_body_patch(body, refs);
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

                match item_svc.update_one_with_hint(
                    &target_key,
                    Some(&draft),
                    None,
                    mode,
                    project_hint,
                ) {
                    Ok(receipt) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: if mode == ExecMode::DryRun {
                            PlanOpStatus::Planned
                        } else {
                            PlanOpStatus::Updated
                        },
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: receipt.warnings,
                    },
                    Err(err) => failed_outcome(index, &op_name, None, &err),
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
                let project_hint = item
                    .strip_prefix('$')
                    .and_then(|r| ref_projects.get(r).map(String::as_str));
                let draft = TransitionDraft {
                    target: target.clone(),
                    transition_attributes: transition_attributes.clone(),
                    comment: comment.as_deref().map(|c| expand_refs_in_text(c, refs)),
                    expected_version: expected_version.clone(),
                };

                match item_svc.update_one_with_hint(
                    &target_key,
                    None,
                    Some(&draft),
                    mode,
                    project_hint,
                ) {
                    Ok(receipt) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: if mode == ExecMode::DryRun {
                            PlanOpStatus::Planned
                        } else {
                            PlanOpStatus::Transitioned
                        },
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: receipt.warnings,
                    },
                    Err(err) => failed_outcome(index, &op_name, None, &err),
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
                        status: PlanOpStatus::Planned,
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: vec![],
                    };
                }
                let text = expand_refs_in_text(body, refs);
                match exec_ctx.backend.add_comment(&target_key, &text) {
                    Ok(_) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: PlanOpStatus::Commented,
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, &err),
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
                        status: PlanOpStatus::Planned,
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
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
                        status: PlanOpStatus::Linked,
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, &err),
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
                        status: PlanOpStatus::Planned,
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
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
                        status: PlanOpStatus::Unlinked,
                        key: Some(from_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, &err),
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
                        status: PlanOpStatus::Planned,
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: vec![],
                    };
                }
                match item_svc.delete(&target_key) {
                    Ok(()) => PlanOpOutcome {
                        index,
                        op: op_name,
                        status: PlanOpStatus::Deleted,
                        key: Some(target_key),
                        ref_name: None,
                        error: None,
                        error_code: None,
                        warnings: vec![],
                    },
                    Err(err) => failed_outcome(index, &op_name, None, &err),
                }
            }
        }
    }
}

fn expand_body_patch(body: &Patch<BodyPatch>, refs: &BTreeMap<String, String>) -> Patch<BodyPatch> {
    match body {
        Patch::Unchanged => Patch::Unchanged,
        Patch::Clear => Patch::Clear,
        Patch::Set(BodyPatch::Replace(md)) => {
            Patch::Set(BodyPatch::Replace(expand_refs_in_text(md, refs)))
        }
        Patch::Set(BodyPatch::Append(md)) => {
            Patch::Set(BodyPatch::Append(expand_refs_in_text(md, refs)))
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

fn resolve_plan_op_for_batch(
    op: &PlanOp,
    exec_ctx: &AppContext<'_>,
    item_svc: &WorkItemService<'_>,
    refs: &BTreeMap<String, String>,
    ref_projects: &mut BTreeMap<String, String>,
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
            let pkey = project
                .as_deref()
                .or(exec_ctx.default_project.as_deref())
                .ok_or_else(|| {
                    DomainError::InvalidInput(
                        "create_item requires 'project' or defaults.project".into(),
                    )
                })?;
            let draft = WorkItemDraft {
                project_key: pkey.to_string(),
                kind: kind.clone(),
                milestone: milestone.clone(),
                title: expand_refs_in_text(title, refs),
                body: body.as_deref().map(|b| expand_refs_in_text(b, refs)),
                initial_status: status.clone(),
                priority: priority.clone(),
                assignees: assignees.clone(),
                labels: labels.clone(),
                parent_key: parent_key.clone(),
                attributes: attributes.clone(),
            };
            let (command, _, _) = item_svc.prepare_create(&draft)?;
            if let Some(r) = ref_name {
                ref_projects.insert(r.clone(), command.project_key.clone());
            }
            Ok(ResolvedPlanOp::CreateItem {
                ref_name: ref_name.clone(),
                command,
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
            let project_hint = item
                .strip_prefix('$')
                .and_then(|r| ref_projects.get(r).map(String::as_str));
            let draft = WorkItemPatchDraft {
                title: title.as_deref().map(|t| expand_refs_in_text(t, refs)),
                body: expand_body_patch(body, refs),
                kind: kind.clone(),
                milestone: milestone.clone(),
                priority: priority.clone(),
                assignees: assignees.clone(),
                labels: labels.clone(),
                parent_key: parent_key.clone(),
                attributes: attributes.clone(),
                expected_version: expected_version.clone(),
            };
            let patch = item_svc
                .prepare_update(item, Some(&draft), None, project_hint)?
                .patch
                .expect("a patch draft always produces a prepared patch");
            Ok(ResolvedPlanOp::PatchItem {
                key: item.clone(),
                patch,
            })
        }
        PlanOp::TransitionItem {
            item,
            target,
            transition_attributes,
            comment,
            expected_version,
        } => {
            let project_hint = item
                .strip_prefix('$')
                .and_then(|r| ref_projects.get(r).map(String::as_str));
            let draft = TransitionDraft {
                target: target.clone(),
                transition_attributes: transition_attributes.clone(),
                comment: comment.as_deref().map(|c| expand_refs_in_text(c, refs)),
                expected_version: expected_version.clone(),
            };
            let coerced_trans_attrs = item_svc
                .prepare_update(item, None, Some(&draft), project_hint)?
                .transition_attrs;
            Ok(ResolvedPlanOp::TransitionItem {
                key: item.clone(),
                request: TransitionRequest {
                    target: draft.target,
                    transition_attributes: coerced_trans_attrs,
                    comment: draft.comment,
                    expected_version: draft.expected_version,
                },
            })
        }
        PlanOp::Comment { item, body } => Ok(ResolvedPlanOp::Comment {
            key: item.clone(),
            body: expand_refs_in_text(body, refs),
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

/// Preserve adapter and validation categories alongside the error message
/// in each failed outcome. Local plan syntax failures are invalid input.
struct OpFailure(ErrorCode, String);

impl From<&DomainError> for OpFailure {
    fn from(error: &DomainError) -> Self {
        Self(error.error_code(), error.to_string())
    }
}

impl From<String> for OpFailure {
    fn from(message: String) -> Self {
        Self(ErrorCode::InvalidInput, message)
    }
}

impl From<&str> for OpFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

fn failed_outcome(
    index: usize,
    op: &str,
    ref_name: Option<String>,
    error: impl Into<OpFailure>,
) -> PlanOpOutcome {
    let OpFailure(code, message) = error.into();
    PlanOpOutcome {
        index,
        op: op.to_string(),
        status: PlanOpStatus::Failed,
        key: None,
        ref_name,
        error: Some(message),
        error_code: Some(code),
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
    message: impl Into<OpFailure>,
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
        *by_status.entry(r.status.as_str().to_string()).or_insert(0) += 1;
        *by_op.entry(r.op.clone()).or_insert(0) += 1;
    }
    PlanSummary {
        total: results.len(),
        by_status,
        by_op,
    }
}

/// A plan checksum identifies the input, but cannot catch a damaged checkpoint.
/// Reconcile the completed prefix with the stored keys before resolving any
/// `$ref` that could otherwise point a write at the wrong item.
fn completed_results_match(journal: &ResumeJournal, completed: &[PlanOp]) -> bool {
    let mut refs = 0;
    for (index, (op, result)) in completed.iter().zip(&journal.results).enumerate() {
        if result.index != index
            || result.op != op.op_name()
            || result.ref_name.as_deref() != op.defined_ref()
            || result.error.is_some()
            || result.error_code.is_some()
        {
            return false;
        }
        let Some(key) = result.key.as_deref().filter(|s| !s.trim().is_empty()) else {
            return false;
        };
        // The journal stores the source key for a link and the target item
        // for other mutations. Only a create can introduce a new key.
        let target = match (op, result.status) {
            (PlanOp::CreateItem { .. }, PlanOpStatus::Created)
            | (
                PlanOp::CreateItem {
                    dedupe: Some(_), ..
                },
                PlanOpStatus::Reused,
            ) => None,
            (PlanOp::PatchItem { item, .. }, PlanOpStatus::Updated)
            | (PlanOp::TransitionItem { item, .. }, PlanOpStatus::Transitioned)
            | (PlanOp::Comment { item, .. }, PlanOpStatus::Commented)
            | (PlanOp::DeleteItem { item }, PlanOpStatus::Deleted) => Some(item),
            (PlanOp::Link { from, .. }, PlanOpStatus::Linked)
            | (PlanOp::Unlink { from, .. }, PlanOpStatus::Unlinked) => Some(from),
            _ => return false,
        };
        if let Some(target) = target
            && resolve_ref(target, &journal.refs, ExecMode::Execute).as_deref() != Ok(key)
        {
            return false;
        }
        if let Some(name) = op.defined_ref() {
            refs += 1;
            if journal.refs.get(name).map(String::as_str) != Some(key) {
                return false;
            }
        }
    }
    refs == journal.refs.len()
}

fn load_resume_journal(
    store: Option<&dyn ResumeJournalPort>,
    expected_checksum: &str,
    plan: &DeclarativePlan,
) -> DomainResult<(ResumeJournal, bool)> {
    let empty_journal = || ResumeJournal {
        version: PLAN_VERSION,
        plan_checksum: expected_checksum.to_string(),
        completed: BTreeSet::new(),
        pending_create: None,
        refs: BTreeMap::new(),
        results: Vec::new(),
    };
    let Some(store) = store else {
        return Ok((empty_journal(), false));
    };
    let Some(journal) = store.load()? else {
        return Ok((empty_journal(), false));
    };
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
    let next = journal.completed.len();
    if next > plan.operations.len()
        || !journal.completed.iter().copied().eq(0..next)
        || journal.results.len() != next
        || !completed_results_match(&journal, &plan.operations[..next])
        || journal.pending_create.as_ref().is_some_and(|(index, key)| {
            *index != next
                || key.trim().is_empty()
                || !matches!(plan.operations.get(*index), Some(PlanOp::CreateItem { .. }))
        })
    {
        return Err(DomainError::InvalidInput(
            "Corrupt resume journal: inconsistent completed operations or pending create".into(),
        ));
    }
    Ok((journal, true))
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::test_support::InMemoryMetadataCache;
    use chrono::Utc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct TestJournal {
        state: Mutex<Option<ResumeJournal>>,
        fail_load: AtomicBool,
        fail_save: AtomicBool,
    }

    impl ResumeJournalPort for TestJournal {
        fn load(&self) -> DomainResult<Option<ResumeJournal>> {
            if self.fail_load.load(Ordering::SeqCst) {
                return Err(DomainError::Io("unavailable journal".into()));
            }
            Ok(self.state.lock().unwrap().clone())
        }
        fn save(&self, journal: &ResumeJournal) -> DomainResult<()> {
            if self.fail_save.swap(false, Ordering::SeqCst) {
                return Err(DomainError::Io("checkpoint unavailable".into()));
            }
            *self.state.lock().unwrap() = Some(journal.clone());
            Ok(())
        }
    }

    struct PlanStubBackend {
        caps: Capabilities,
        schema: ProjectSchema,
        fail_followup_once: AtomicBool,
        fail_comment_once: AtomicBool,
        writes: Mutex<Vec<ResolvedPlanOp>>,
    }

    impl Backend for PlanStubBackend {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }

        fn as_graph(&self) -> Option<&dyn GraphPort> {
            Some(self)
        }

        fn as_batch(&self) -> Option<&dyn BatchPort> {
            self.caps.atomic_batch.then_some(self)
        }
    }

    impl GraphPort for PlanStubBackend {
        fn relation_aliases(&self) -> &[(&str, RelationKind)] {
            &[
                ("depends", RelationKind::BlockedBy),
                ("required", RelationKind::Blocks),
                ("ambiguous", RelationKind::Blocks),
                ("AMBIGUOUS", RelationKind::BlockedBy),
            ]
        }

        fn supports_custom_relations(&self) -> bool {
            false
        }

        fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
            unreachable!()
        }

        fn list_relations(&self, _: &str) -> DomainResult<Vec<Relation>> {
            unreachable!()
        }

        fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
            assert!(!self.caps.atomic_batch);
            self.writes.lock().unwrap().push(ResolvedPlanOp::Link {
                from: from.to_owned(),
                kind: kind.clone(),
                to: to.to_owned(),
            });
            Ok(())
        }

        fn remove_relation(&self, _: &str, _: &str) -> DomainResult<()> {
            unreachable!()
        }
    }

    impl BatchPort for PlanStubBackend {
        fn apply_atomic(&self, ops: &[ResolvedPlanOp]) -> DomainResult<Vec<PlanOpOutcome>> {
            self.writes.lock().unwrap().extend_from_slice(ops);
            Ok(ops
                .iter()
                .enumerate()
                .map(|(index, op)| {
                    let (name, status, ref_name) = match op {
                        ResolvedPlanOp::CreateItem { ref_name, .. } => {
                            ("create_item", PlanOpStatus::Created, ref_name.clone())
                        }
                        ResolvedPlanOp::Link { .. } => ("link", PlanOpStatus::Linked, None),
                        _ => unreachable!(),
                    };
                    PlanOpOutcome {
                        index,
                        op: name.into(),
                        status,
                        key: Some("PROJ-1".into()),
                        ref_name,
                        error: None,
                        error_code: None,
                        warnings: vec![],
                    }
                })
                .collect())
        }
    }

    impl CorePort for PlanStubBackend {
        fn identity(&self) -> DomainResult<Option<ActorRef>> {
            Ok(None)
        }
        fn web_url(&self, _: Option<&str>) -> DomainResult<String> {
            Ok("https://stub.local".into())
        }
        fn list_projects(&self) -> DomainResult<Vec<Project>> {
            Ok(vec![])
        }
        fn get_project(&self, _: &str) -> DomainResult<Project> {
            Err(DomainError::NotFound("project".into()))
        }
        fn resolve_project_key(&self, id: &str) -> DomainResult<String> {
            Ok(id.to_uppercase())
        }
        fn project_schema(&self, _: &str) -> DomainResult<ProjectSchema> {
            Ok(self.schema.clone())
        }
        fn list_labels(&self, _: Option<&str>) -> DomainResult<Vec<LabelRef>> {
            Ok(vec![])
        }
        fn get_item(&self, _: &str) -> DomainResult<WorkItem> {
            Err(DomainError::ItemNotFound("x".into()))
        }
        fn search_items(&self, _: &QueryInput, _: PageReq) -> DomainResult<Page<WorkItem>> {
            Ok(Page::from_items(vec![]))
        }
        fn count_items(&self, _: &QueryInput) -> DomainResult<Option<u64>> {
            Ok(None)
        }
        fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
            self.create_item_with_checkpoint(cmd, None, &mut |_| Ok(()))
        }

        fn create_item_with_checkpoint(
            &self,
            cmd: &CreateWorkItem,
            existing: Option<&str>,
            checkpoint: &mut dyn FnMut(&str) -> DomainResult<()>,
        ) -> DomainResult<WorkItem> {
            let key = format!("{}-1", cmd.project_key);
            let partial = |step, message| DomainError::PartialCreate {
                key: key.clone(),
                step,
                message,
            };
            if let Some(saved) = existing {
                assert_eq!(saved, key);
            } else {
                self.writes
                    .lock()
                    .unwrap()
                    .push(ResolvedPlanOp::CreateItem {
                        ref_name: None,
                        command: cmd.clone(),
                    });
                checkpoint(&key).map_err(|err| partial("checkpoint", err.to_string()))?;
            }
            if self.fail_followup_once.swap(false, Ordering::SeqCst) {
                return Err(partial("follow-up", "temporary failure".into()));
            }
            Ok(WorkItem {
                id: "1".into(),
                key: format!("{}-1", cmd.project_key),
                project: ProjectRef {
                    id: "p1".into(),
                    key: cmd.project_key.clone(),
                    name: Some("Core".into()),
                },
                kind: cmd.kind.clone(),
                milestone: None,
                title: cmd.title.clone(),
                body: cmd.body.clone(),
                body_lossy: false,
                status: WorkflowStatus {
                    name: "Open".into(),
                    stage: StageCategory::Todo,
                },
                priority: None,
                assignees: vec![],
                labels: vec![],
                parent_key: None,
                attributes: cmd.attributes.clone(),
                url: None,
                version: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                resolved_at: None,
            })
        }
        fn patch_item(&self, _: &str, _: &WorkItemPatch) -> DomainResult<WorkItem> {
            Err(DomainError::Unsupported("stub".into()))
        }
        fn transition_item(&self, _: &str, _: &TransitionRequest) -> DomainResult<WorkItem> {
            Err(DomainError::Unsupported("stub".into()))
        }
        fn list_comments(&self, _: &str, _: PageReq) -> DomainResult<Page<Comment>> {
            Ok(Page::from_items(vec![]))
        }
        fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
            if self.fail_comment_once.swap(false, Ordering::SeqCst) {
                return Err(DomainError::Http("transient error".into()));
            }
            self.writes.lock().unwrap().push(ResolvedPlanOp::Comment {
                key: key.into(),
                body: body.into(),
            });
            Ok(Comment {
                id: "c1".into(),
                author: None,
                body: format!("{key}:{body}"),
                created_at: Some(Utc::now()),
            })
        }
    }

    fn test_schema() -> ProjectSchema {
        ProjectSchema {
            project_key: "PROJ".into(),
            is_project_independent: false,
            exhaustive_fields: true,
            status_field_name: "Status".into(),
            states: vec![StatusSchemaDef {
                name: "Open".into(),
                aliases: vec![],
                stage: StageCategory::Todo,
                ordinal: 0,
                is_default_for_stage: true,
                allowed_from: None,
                required_attributes: vec![],
            }],
            priorities: vec![],
            kinds: vec![],
            fields: vec![],
            assignable_users: vec![],
            server_templates: vec![],
        }
    }

    fn graph_backend(atomic_batch: bool) -> PlanStubBackend {
        PlanStubBackend {
            caps: Capabilities {
                relation_kinds: BTreeSet::from([RelationKind::BlockedBy]),
                atomic_batch,
                ..Default::default()
            },
            schema: test_schema(),
            writes: Mutex::default(),
            fail_followup_once: AtomicBool::new(false),
            fail_comment_once: AtomicBool::new(false),
        }
    }

    #[test]
    fn prepared_link_reaches_dry_run_sequential_and_atomic_paths_with_local_refs() {
        let raw = br#"{"version":3,"operations":[
            {"op":"create_item","project":"PROJ","title":"Test","ref":"task","kind":"Story"},
            {"op":"link","from":"$task","to":"PROJ-2","kind":" DePeNdS "}
        ]}"#;
        for atomic in [false, true] {
            let backend = graph_backend(atomic);
            let cache = InMemoryMetadataCache::new("stub", "scope");
            let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");

            let dry = ctx
                .plan()
                .execute(
                    raw,
                    &PlanExecOpts {
                        dry_run: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(dry.success, "{dry:?}");
            assert_eq!(dry.results[1].status, PlanOpStatus::Planned);
            assert!(backend.writes.lock().unwrap().is_empty());

            let result = ctx.plan().execute(raw, &PlanExecOpts::default()).unwrap();
            assert!(result.success, "{result:?}");
            assert_eq!(result.refs["task"], "PROJ-1");
            let writes = backend.writes.lock().unwrap();
            assert_eq!(writes.len(), 2);
            let ResolvedPlanOp::CreateItem { command, ref_name } = &writes[0] else {
                panic!()
            };
            assert_eq!(command.kind.as_deref(), Some("Story"));
            if atomic {
                assert_eq!(ref_name.as_deref(), Some("task"));
            }
            assert_eq!(
                writes[1],
                ResolvedPlanOp::Link {
                    // Batch adapters receive the local reference alongside its defining create.
                    from: if atomic { "$task" } else { "PROJ-1" }.into(),
                    kind: RelationKind::BlockedBy,
                    to: "PROJ-2".into(),
                }
            );
        }
    }

    #[test]
    fn preflight_rejects_resolved_unsupported_and_ambiguous_names_before_writing() {
        for atomic in [true, false] {
            let backend = graph_backend(atomic);
            let cache = InMemoryMetadataCache::new("stub", "scope");
            let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
            for (input, error) in [
                ("required", "blocks"),
                ("ambiguous", "Ambiguous"),
                ("unknown", "unknown"),
            ] {
                let plan = serde_json::json!({"version":3,"operations":[
                    {"op":"link","from":"A","to":"B","kind":"depends"},
                    {"op":"link","from":"A","to":"C","kind":input},
                ]});
                let result = ctx
                    .plan()
                    .execute(plan.to_string().as_bytes(), &PlanExecOpts::default())
                    .unwrap();
                assert!(!result.success);
                assert_eq!(result.results[0].index, 1);
                assert!(
                    result.results[0].error.as_ref().unwrap().contains(error),
                    "{result:?}"
                );
                assert!(backend.writes.lock().unwrap().is_empty());
            }
        }
    }

    const RESUMABLE: &[u8] = br#"{"version":3,"operations":[
        {"op":"create_item","project":"PROJ","title":"Demo","ref":"new"},
        {"op":"comment","item":"$new","body":"Ready"}
    ]}"#;

    #[test]
    fn pending_create_recovers_without_duplicates_and_resume_bypasses_atomic_batch() {
        let backend = graph_backend(true);
        backend.fail_followup_once.store(true, Ordering::SeqCst);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let store = TestJournal::default();
        let opts = PlanExecOpts {
            journal: Some(&store),
            ..Default::default()
        };
        let preview = ctx
            .plan()
            .execute(
                RESUMABLE,
                &PlanExecOpts {
                    dry_run: true,
                    ..opts.clone()
                },
            )
            .unwrap();
        assert!(preview.success);
        assert!(store.load().unwrap().is_none());
        assert!(backend.writes.lock().unwrap().is_empty());

        let first = ctx.plan().execute(RESUMABLE, &opts).unwrap();
        assert!(!first.success);
        assert_eq!(first.results[0].key.as_deref(), Some("PROJ-1"));
        let pending = store.load().unwrap().unwrap();
        assert!(pending.completed.is_empty());
        assert_eq!(pending.pending_create, Some((0, "PROJ-1".into())));

        let second = ctx.plan().execute(RESUMABLE, &opts).unwrap();
        assert!(second.resumed && second.success);
        assert_eq!(second.refs["new"], "PROJ-1");
        assert_eq!(second.results[1].status, PlanOpStatus::Commented);
        assert!(store.load().unwrap().unwrap().pending_create.is_none());

        let third = ctx.plan().execute(RESUMABLE, &opts).unwrap();
        assert!(
            third
                .results
                .iter()
                .all(|r| r.status == PlanOpStatus::Skipped)
        );
        let writes = backend.writes.lock().unwrap();
        assert!(matches!(
            writes.as_slice(),
            [
                ResolvedPlanOp::CreateItem { ref_name: None, .. },
                ResolvedPlanOp::Comment { key, body }
            ] if key == "PROJ-1" && body == "Ready"
        ));
    }

    #[test]
    fn failed_checkpoint_reports_the_created_key_and_stops_before_followup() {
        let backend = graph_backend(false);
        backend.fail_followup_once.store(true, Ordering::SeqCst);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let store = TestJournal::default();
        store.fail_save.store(true, Ordering::SeqCst);
        let opts = PlanExecOpts {
            journal: Some(&store),
            ..Default::default()
        };
        let result = ctx.plan().execute(RESUMABLE, &opts).unwrap();
        assert!(!result.success);
        assert_eq!(result.results.len(), 1);
        assert_eq!(result.results[0].key.as_deref(), Some("PROJ-1"));
        assert!(
            result.results[0]
                .error
                .as_deref()
                .unwrap()
                .contains("checkpoint unavailable")
        );
        assert_eq!(backend.writes.lock().unwrap().len(), 1);
        assert!(backend.fail_followup_once.load(Ordering::SeqCst));
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn failed_completion_save_does_not_start_the_next_operation() {
        let backend = graph_backend(false);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let store = TestJournal::default();
        store.fail_save.store(true, Ordering::SeqCst);
        let opts = PlanExecOpts {
            journal: Some(&store),
            ..Default::default()
        };
        let result = ctx
            .plan()
            .execute(
                br#"{"version":3,"operations":[
            {"op":"link","from":"A","to":"B","kind":"blocked_by"},
            {"op":"link","from":"C","to":"D","kind":"blocked_by"}
        ]}"#,
                &opts,
            )
            .unwrap();
        assert!(!result.success);
        assert_eq!(result.results.len(), 1);
        assert!(
            result.results[0]
                .error
                .as_deref()
                .unwrap()
                .contains("Reconcile")
        );
        assert_eq!(backend.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn incompatible_or_unreadable_journals_stop_before_any_mutation() {
        let backend = graph_backend(false);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let store = TestJournal::default();
        let opts = PlanExecOpts {
            journal: Some(&store),
            ..Default::default()
        };
        let run = || ctx.plan().execute(RESUMABLE, &opts);
        store.fail_load.store(true, Ordering::SeqCst);
        assert!(matches!(run(), Err(DomainError::Io(_))));
        store.fail_load.store(false, Ordering::SeqCst);
        let mut invalid = ResumeJournal {
            version: 1,
            plan_checksum: PlanApplyService::plan_checksum(RESUMABLE),
            completed: Default::default(),
            pending_create: None,
            refs: Default::default(),
            results: Vec::new(),
        };
        store.save(&invalid).unwrap();
        assert!(matches!(run(), Err(DomainError::InvalidInput(_))));
        invalid.version = PLAN_VERSION;
        invalid.pending_create = Some((1, "PROJ-1".into()));
        store.save(&invalid).unwrap();
        assert!(matches!(run(), Err(DomainError::InvalidInput(_))));
        invalid.pending_create = None;
        invalid.completed.insert(1);
        store.save(&invalid).unwrap();
        assert!(matches!(run(), Err(DomainError::InvalidInput(_))));
        assert!(backend.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn inconsistent_resume_refs_cannot_redirect_or_repeat_a_write() {
        let backend = graph_backend(false);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let store = TestJournal::default();
        let opts = PlanExecOpts {
            journal: Some(&store),
            ..Default::default()
        };
        backend.fail_comment_once.store(true, Ordering::SeqCst);
        let first = ctx.plan().execute(RESUMABLE, &opts).unwrap();
        assert!(!first.success);
        let saved = store.load().unwrap().unwrap();
        assert_eq!(saved.completed, BTreeSet::from([0]));
        assert_eq!(saved.refs["new"], "PROJ-1");

        // These journals are valid JSON with the right plan checksum. Trusting
        // them would redirect the comment or repeat the create.
        for edit in [
            |j: &mut ResumeJournal| {
                j.refs.insert("new".into(), "PROJ-2".into());
            },
            |j: &mut ResumeJournal| j.completed.clear(),
            |j: &mut ResumeJournal| j.results[0].status = PlanOpStatus::Failed,
        ] {
            let mut invalid = saved.clone();
            edit(&mut invalid);
            store.save(&invalid).unwrap();
            assert!(matches!(
                ctx.plan().execute(RESUMABLE, &opts),
                Err(DomainError::InvalidInput(_))
            ));
        }
        assert_eq!(backend.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn completed_checkpoints_require_the_right_operation_status_and_target() {
        let backend = graph_backend(false);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let store = TestJournal::default();
        let opts = PlanExecOpts {
            journal: Some(&store),
            ..Default::default()
        };
        assert!(ctx.plan().execute(RESUMABLE, &opts).unwrap().success);
        let saved = store.load().unwrap().unwrap();
        for edit in [
            |j: &mut ResumeJournal| j.results[0].status = PlanOpStatus::Deleted,
            |j: &mut ResumeJournal| j.results[0].status = PlanOpStatus::Reused,
            |j: &mut ResumeJournal| j.results[1].key = None,
            |j: &mut ResumeJournal| j.results[1].key = Some("PROJ-2".into()),
        ] {
            let mut invalid = saved.clone();
            edit(&mut invalid);
            store.save(&invalid).unwrap();
            assert!(matches!(
                ctx.plan().execute(RESUMABLE, &opts),
                Err(DomainError::InvalidInput(_))
            ));
        }
        assert_eq!(backend.writes.lock().unwrap().len(), 2);
    }

    #[test]
    fn resume_checksum_binds_the_original_alias_spelling() {
        let backend = graph_backend(false);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let store = TestJournal::default();
        let opts = PlanExecOpts {
            journal: Some(&store),
            ..Default::default()
        };
        let raw =
            r#"{"version":3,"operations":[{"op":"link","from":"A","to":"B","kind":"depends"}]}"#;
        assert!(ctx.plan().execute(raw.as_bytes(), &opts).unwrap().success);
        assert!(ctx.plan().execute(raw.as_bytes(), &opts).unwrap().resumed);
        let equivalent = raw.replace("depends", "blocked_by");
        assert!(matches!(
            ctx.plan().execute(equivalent.as_bytes(), &opts),
            Err(DomainError::Conflict(_))
        ));
        assert_eq!(backend.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn invalid_link_inputs_are_rejected_before_any_mutation() {
        let backend = graph_backend(false);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        for fields in [
            r#""kind":"depends","kind":"blocked_by""#,
            r#""kind":"depends","unknown":true"#,
            r#""kind":"   ""#,
            r#""kind":null"#,
        ] {
            let raw = format!(
                r#"{{"version":3,"operations":[{{"op":"link","from":"A","to":"B",{fields}}}]}}"#
            );
            let result = ctx.plan().execute(raw.as_bytes(), &PlanExecOpts::default());
            assert!(
                matches!(result, Err(DomainError::InvalidInput(_))),
                "{result:?}"
            );
        }
        assert!(backend.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn resume_journal_retry_after_failure_never_persists_failed_or_skipped_outcomes() {
        let store = TestJournal::default();
        let backend = PlanStubBackend {
            caps: Capabilities::default(),
            schema: test_schema(),
            writes: Mutex::default(),
            fail_followup_once: AtomicBool::new(false),
            fail_comment_once: AtomicBool::new(true),
        };
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let raw = br#"{
            "version": 3,
            "operations": [
                { "ref": "epic", "op": "create_item", "project": "PROJ", "title": "Epic" },
                { "op": "comment", "item": "$epic", "body": "See $epic and $$100" }
            ]
        }"#;

        let first = ctx
            .plan()
            .execute(
                raw,
                &PlanExecOpts {
                    journal: Some(&store),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!first.success);
        let saved: ResumeJournal = store.load().unwrap().unwrap();
        assert_eq!(saved.completed.len(), 1);
        assert_eq!(saved.results.len(), 1);
        assert_eq!(saved.results[0].status, PlanOpStatus::Created);

        let second = ctx
            .plan()
            .execute(
                raw,
                &PlanExecOpts {
                    journal: Some(&store),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(second.success);
        assert!(second.resumed);
        assert_eq!(second.results[0].status, PlanOpStatus::Skipped);
        assert_eq!(second.results[1].status, PlanOpStatus::Commented);

        let saved_after: ResumeJournal = store.load().unwrap().unwrap();
        assert_eq!(saved_after.results.len(), 2);
        assert_eq!(saved_after.results[0].status, PlanOpStatus::Created);
        assert_eq!(saved_after.results[1].status, PlanOpStatus::Commented);
    }

    #[test]
    fn dry_run_binds_placeholder_without_dollar_and_validates_target_project() {
        let backend = PlanStubBackend {
            caps: Capabilities::default(),
            schema: test_schema(),
            writes: Mutex::default(),
            fail_followup_once: AtomicBool::new(false),
            fail_comment_once: AtomicBool::new(false),
        };
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let raw = br#"{
            "version": 3,
            "operations": [
                { "ref": "task", "op": "create_item", "project": "PROJ", "title": "Task" },
                { "op": "patch_item", "item": "$task", "attributes": { "UnknownField": "x" } }
            ]
        }"#;

        let out = ctx
            .plan()
            .execute(
                raw,
                &PlanExecOpts {
                    dry_run: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            out.refs.get("task").map(String::as_str),
            Some("<dry-run:task>")
        );
        assert!(!out.success);
        assert!(
            out.results[1]
                .error
                .as_deref()
                .unwrap()
                .contains("Unknown field 'UnknownField'")
        );
    }
}
