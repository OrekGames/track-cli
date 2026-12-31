//! Work item application service: get, inspect (streaming + report), create,
//! transition-before-patch update, and delete.

use super::lookup::SchemaLookup;
use super::search::{PagingMode, SearchService};
use super::{AppContext, ValidationMode};
use crate::domain::*;
use crate::ports::*;
use chrono::{Duration, Utc};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Whether a mutation service executes live writes or stops after pre-validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecMode {
    Execute,
    DryRun,
}

/// Full view returned by [`WorkItemService::get`].
#[derive(Debug, Clone, Serialize)]
pub struct WorkItemView {
    pub item: WorkItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<Relation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<Capped<Comment>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<IncludeWarning>,
}

/// Which expensive context sections to attach during `inspect`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IncludeMask {
    pub comments: bool,
    pub relations: bool,
    pub subtasks: bool,
    pub history: bool,
}

impl IncludeMask {
    /// Parse `--include` tokens (`comments`, `links`/`relations`, `subtasks`, `history`, `all`).
    pub fn parse(values: &[String]) -> DomainResult<Self> {
        let mut mask = Self::default();
        for raw in values {
            for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                match token.to_ascii_lowercase().as_str() {
                    "comments" => mask.comments = true,
                    "links" | "relations" => mask.relations = true,
                    "subtasks" => mask.subtasks = true,
                    "history" => mask.history = true,
                    "all" => {
                        mask.comments = true;
                        mask.relations = true;
                        mask.subtasks = true;
                        mask.history = true;
                    }
                    other => {
                        return Err(DomainError::InvalidInput(format!(
                            "Unknown --include value '{other}'. Valid values: comments, links, relations, subtasks, history, all"
                        )));
                    }
                }
            }
        }
        Ok(mask)
    }
}

/// Structured warning attached to an inspected item when a requested capability
/// is unavailable or capped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IncludeWarning {
    pub include: &'static str,
    pub message: String,
}

/// Enriched work item returned inside [`InspectOutcome::Success`].
#[derive(Debug, Clone, Serialize)]
pub struct InspectItem {
    #[serde(flatten)]
    pub item: WorkItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<Vec<Comment>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<Relation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtasks: Option<Vec<Relation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<HistoryEvent>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<IncludeWarning>,
}

/// Non-aborting per-item failure envelope during `inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectError {
    pub key: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
}

/// Per-item outcome emitted by `inspect`.
#[derive(Debug, Clone)]
pub enum InspectOutcome {
    Success(Box<InspectItem>),
    Failure(InspectError),
}

/// Summary of a streamed inspection pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectStreamSummary {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub query_total: Option<u64>,
    pub capped_at: Option<usize>,
}

/// Buffered multi-item inspection report.
#[derive(Debug, Clone)]
pub struct InspectReport {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub query_total: Option<u64>,
    pub capped_at: Option<usize>,
    pub outcomes: Vec<InspectOutcome>,
}

/// Selector for `WorkItemService::inspect`.
#[derive(Debug, Clone)]
pub enum InspectSelector {
    Keys(Vec<String>),
    Query {
        query: QueryInput,
        paging: PagingMode,
    },
}

/// Untyped create draft before schema-guided attribute coercion.
pub type WorkItemDraft = CreateWorkItem<AttributeInput>;

/// Untyped field-only patch draft before schema-guided attribute coercion.
pub type WorkItemPatchDraft = WorkItemPatch<AttributeInput>;

/// Untyped workflow transition draft.
pub type TransitionDraft = TransitionRequest<AttributeInput>;

/// Outcome of a single create/update/transition/delete operation.
#[derive(Debug, Clone, Serialize)]
pub struct MutationReceipt<T> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<T>,
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Structured error for one failed item in a batch mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatchItemError {
    pub code: &'static str,
    pub message: String,
}

/// Per-key outcome in a batch mutation.
#[derive(Debug, Clone)]
pub struct BatchItemOutcome<T> {
    pub key: String,
    pub result: Result<T, BatchItemError>,
}

/// Summary for multi-key batch mutations (supports exit code 6 partial failures).
#[derive(Debug, Clone)]
pub struct BatchSummary<T> {
    pub outcomes: Vec<BatchItemOutcome<T>>,
    pub succeeded: usize,
    pub failed: usize,
}

impl<T> BatchSummary<T> {
    pub fn has_partial_failure(&self) -> bool {
        self.succeeded > 0 && self.failed > 0
    }

    pub fn all_failed(&self) -> bool {
        self.succeeded == 0 && self.failed > 0
    }
}

pub(crate) struct PreparedUpdate {
    schema: Option<Arc<ProjectSchema>>,
    pub(crate) patch: Option<WorkItemPatch>,
    pub(crate) transition_attrs: BTreeMap<String, AttributeValue>,
    warnings: Vec<String>,
    destination: Option<TransitionDraft>,
}

/// Pure application service for work item workflows.
pub struct WorkItemService<'a> {
    pub(super) ctx: &'a AppContext<'a>,
}

impl<'a> WorkItemService<'a> {
    pub fn new(ctx: &'a AppContext<'a>) -> Self {
        Self { ctx }
    }

    /// Fetch a single work item, recording MRU in `runtime.json`, and optionally
    /// enriching with relations and capped comments (`--full`).
    pub fn get(&self, key: &str, full: bool, max_comments: usize) -> DomainResult<WorkItemView> {
        let item = self.ctx.backend.get_item(key)?;
        if self.ctx.use_cache {
            let _ = self.ctx.cache.record_recent_item(&item);
        }

        if !full {
            return Ok(WorkItemView {
                item,
                relations: None,
                comments: None,
                warnings: Vec::new(),
            });
        }

        let mut warnings = Vec::new();
        let relations = match self.ctx.backend.as_graph() {
            None => None,
            Some(g) => match g.list_relations(&item.key) {
                Ok(rels) => Some(rels),
                Err(err) => {
                    warnings.push(IncludeWarning {
                        include: "relations",
                        message: err.to_string(),
                    });
                    None
                }
            },
        };

        let comments_cap = if max_comments == 0 {
            self.ctx.max_results
        } else {
            max_comments
        };
        let comments = match fetch_cursor_pages(comments_cap, |cursor, need| {
            let page = self.ctx.backend.list_comments(
                &item.key,
                PageReq::new(need.min(100)).with_cursor(cursor.map(str::to_string)),
            )?;
            Ok((page.items, page.next_cursor))
        }) {
            Ok(capped) => Some(capped),
            Err(err) => {
                warnings.push(IncludeWarning {
                    include: "comments",
                    message: err.to_string(),
                });
                None
            }
        };

        Ok(WorkItemView {
            item,
            relations,
            comments,
            warnings,
        })
    }

    /// Fetch and optionally filter changelog history for a single work item.
    pub fn history(
        &self,
        key: &str,
        field: Option<&str>,
        since: Option<Duration>,
    ) -> DomainResult<Vec<HistoryEvent>> {
        let mut events = self.ctx.require_history()?.list_history(key)?;
        let filter = field.map(str::trim).filter(|s| !s.is_empty());
        let schema = if self.ctx.backend.issue_policy().named_state_fields
            && (filter.is_some_and(is_state_field_name)
                || events.iter().any(|e| is_state_field_name(&e.field)))
        {
            let lookup = self.ctx.lookup();
            lookup
                .resolve_target_schema_key(key, None, self.ctx.default_project.as_deref())
                .and_then(|project| lookup.schema(&project).ok())
        } else {
            None
        };
        if let Some(name) = filter {
            if let Some(schema) = &schema {
                let native = if schema.is_primary_status(name, None) {
                    &schema.status_field_name
                } else {
                    name
                };
                events.retain(|e| unicode_eq_ignore_case(&e.field, native));
            } else {
                let wanted = canonical_field_name(name);
                events.retain(|e| unicode_eq_ignore_case(&canonical_field_name(&e.field), &wanted));
            }
        }
        // Fold the primary State/Status name only after disambiguating
        // secondary fields. Keep all other native names in the result.
        for event in &mut events {
            if schema
                .as_ref()
                .is_none_or(|s| s.is_primary_status(&event.field, None))
            {
                event.field = canonical_field_name(&event.field);
            }
        }
        if let Some(window) = since {
            let cutoff = Utc::now() - window;
            events.retain(|e| e.at >= cutoff);
        }
        Ok(events)
    }

    /// Inspect multiple work items (by keys or query), buffering all outcomes.
    pub fn inspect(
        &self,
        selector: InspectSelector,
        includes: IncludeMask,
        max_results: usize,
    ) -> DomainResult<InspectReport> {
        let mut outcomes = Vec::new();
        let summary = self.inspect_stream(selector, includes, max_results, |outcome| {
            outcomes.push(outcome);
            Ok(())
        })?;
        Ok(InspectReport {
            total: summary.total,
            succeeded: summary.succeeded,
            failed: summary.failed,
            query_total: summary.query_total,
            capped_at: summary.capped_at,
            outcomes,
        })
    }

    /// Inspect multiple work items, invoking `on_outcome` immediately for each
    /// item (streaming zero-buffer path for `-o jsonl`).
    pub fn inspect_stream<F>(
        &self,
        selector: InspectSelector,
        includes: IncludeMask,
        max_results: usize,
        mut on_outcome: F,
    ) -> DomainResult<InspectStreamSummary>
    where
        F: FnMut(InspectOutcome) -> DomainResult<()>,
    {
        let comments_cap = if max_results == 0 {
            self.ctx.max_results
        } else {
            max_results
        };
        let mut succeeded = 0usize;
        let mut failed = 0usize;
        let mut query_total: Option<u64> = None;
        let mut capped_at: Option<usize> = None;
        let mut recent_batch: Vec<RecentItemEntry> = Vec::new();

        let mut emit = |outcome: InspectOutcome| -> DomainResult<()> {
            match &outcome {
                InspectOutcome::Success(_) => succeeded += 1,
                InspectOutcome::Failure(_) => failed += 1,
            }
            on_outcome(outcome)
        };

        let result: DomainResult<()> = (|| {
            match selector {
                InspectSelector::Query { query, paging } => {
                    let page = SearchService::new(self.ctx).search(&query, paging)?;
                    query_total = page.total;
                    capped_at = page.capped_at;
                    for item in page.items {
                        let enriched = self.enrich_item(item, includes, comments_cap);
                        emit(InspectOutcome::Success(Box::new(enriched)))?;
                    }
                }
                InspectSelector::Keys(keys) => {
                    if keys.is_empty() {
                        return Err(DomainError::InvalidInput(
                            "No work item keys provided for inspect".to_string(),
                        ));
                    }
                    for key in keys {
                        let outcome = match self.ctx.backend.get_item(&key) {
                            Ok(item) => {
                                if self.ctx.use_cache {
                                    recent_batch
                                        .push(RecentItemEntry::from_item(&item, Utc::now()));
                                }
                                InspectOutcome::Success(Box::new(self.enrich_item(
                                    item,
                                    includes,
                                    comments_cap,
                                )))
                            }
                            Err(err) => InspectOutcome::Failure(InspectError {
                                key,
                                error: err.to_string(),
                                code: Some(err.code()),
                            }),
                        };
                        emit(outcome)?;
                    }
                }
            }
            Ok(())
        })();

        if self.ctx.use_cache && !recent_batch.is_empty() {
            flush_recent_items(self.ctx.cache, &self.ctx.scope, recent_batch);
        }

        result?;

        Ok(InspectStreamSummary {
            total: succeeded + failed,
            succeeded,
            failed,
            query_total,
            capped_at,
        })
    }

    fn enrich_item(
        &self,
        item: WorkItem,
        includes: IncludeMask,
        comments_cap: usize,
    ) -> InspectItem {
        let mut warnings = Vec::new();
        let mut comments = None;
        let mut relations = None;
        let mut subtasks = None;
        let mut history = None;

        if includes.comments {
            match fetch_cursor_pages(comments_cap, |cursor, need| {
                let page = self.ctx.backend.list_comments(
                    &item.key,
                    PageReq::new(need.min(100)).with_cursor(cursor.map(str::to_string)),
                )?;
                Ok((page.items, page.next_cursor))
            }) {
                Ok(capped) => {
                    if capped.capped {
                        warnings.push(IncludeWarning {
                            include: "comments",
                            message: format!(
                                "comments truncated at cap ({}); raise TRACK_MAX_RESULTS for more",
                                capped.items.len()
                            ),
                        });
                    }
                    comments = Some(capped.items);
                }
                Err(err) => warnings.push(IncludeWarning {
                    include: "comments",
                    message: err.to_string(),
                }),
            }
        }

        if includes.relations || includes.subtasks {
            match self.ctx.backend.as_graph() {
                None => {
                    if includes.relations {
                        warnings.push(IncludeWarning {
                            include: "relations",
                            message: "backend does not support work item relations".into(),
                        });
                    }
                    if includes.subtasks {
                        warnings.push(IncludeWarning {
                            include: "subtasks",
                            message: "backend does not support subtask relations".into(),
                        });
                    }
                }
                Some(graph) => match graph.list_relations(&item.key) {
                    Ok(all_rels) => {
                        if includes.subtasks {
                            let subs: Vec<Relation> = all_rels
                                .iter()
                                .filter(|r| r.kind == RelationKind::ParentOf)
                                .cloned()
                                .collect();
                            subtasks = Some(subs);
                        }
                        if includes.relations {
                            relations = Some(all_rels);
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if includes.relations {
                            warnings.push(IncludeWarning {
                                include: "relations",
                                message: msg.clone(),
                            });
                        }
                        if includes.subtasks {
                            warnings.push(IncludeWarning {
                                include: "subtasks",
                                message: msg,
                            });
                        }
                    }
                },
            }
        }

        if includes.history {
            match self.ctx.backend.as_history() {
                None => warnings.push(IncludeWarning {
                    include: "history",
                    message: "backend does not support work item history".into(),
                }),
                Some(_) => match self.history(&item.key, None, None) {
                    Ok(events) => history = Some(events),
                    Err(err) => warnings.push(IncludeWarning {
                        include: "history",
                        message: err.to_string(),
                    }),
                },
            }
        }

        InspectItem {
            item,
            comments,
            relations,
            subtasks,
            history,
            warnings,
        }
    }

    /// Resolve project key, coerce attributes once, and validate a create draft
    /// against the project schema (retrying live once if cached schema rejects).
    pub(crate) fn prepare_create(
        &self,
        draft: &WorkItemDraft,
    ) -> DomainResult<(CreateWorkItem, Option<Arc<ProjectSchema>>, Vec<String>)> {
        let lookup = self.ctx.lookup();
        let backend = self.ctx.backend;
        backend.issue_policy().check_create(draft)?;
        let priority = draft
            .priority
            .as_deref()
            .map(|value| backend.canonical_priority(value));
        let project_key = lookup.resolve_project_key(&draft.project_key)?;
        if draft.assignees.len() > 1 {
            backend.check_assignee_count(&project_key, draft.assignees.len())?;
        }
        let validation_mode = self.ctx.validation_mode;

        let mut warnings: Vec<String> = Vec::new();
        let (schema_opt, coerced_attrs) = if validation_mode == ValidationMode::Off
            && draft.attributes.is_empty()
        {
            (None, BTreeMap::new())
        } else {
            let (schema, coerced, report) = lookup.validate_with_live_retry(&project_key, |s| {
                let (coerced, mut combined) = SchemaLookup::coerce_and_validate_attributes(
                    s,
                    draft.kind.as_deref(),
                    &draft.attributes,
                    validation_mode,
                );
                if let Some(ref kind) = draft.kind {
                    let kr = SchemaLookup::validate_kind(s, kind, validation_mode);
                    combined.errors.extend(kr.errors);
                    combined.warnings.extend(kr.warnings);
                }
                if let Some(priority) = priority {
                    let pr = SchemaLookup::validate_priority(s, priority, validation_mode);
                    combined.errors.extend(pr.errors);
                    combined.warnings.extend(pr.warnings);
                }
                if let Some(ref status) = draft.initial_status {
                    let sr = SchemaLookup::validate_transition(
                        s,
                        draft.kind.as_deref(),
                        status,
                        None,
                        validation_mode,
                    );
                    combined.errors.extend(sr.errors);
                    combined.warnings.extend(sr.warnings);
                }
                let req =
                    SchemaLookup::validate_required_on_create(s, draft, &coerced, validation_mode);
                combined.errors.extend(req.errors);
                combined.warnings.extend(req.warnings);
                (coerced, combined)
            })?;

            warnings.extend(report.warnings.iter().map(ToString::to_string));
            if !report.is_ok() {
                return Err(DomainError::Validation(report));
            }
            (Some(schema), coerced)
        };

        if validation_mode == ValidationMode::Strict {
            self.ctx
                .backend
                .validate_assignments(&project_key, &draft.assignees, &draft.labels)?;
        }
        let cmd = CreateWorkItem {
            project_key,
            kind: draft.kind.clone(),
            milestone: draft.milestone.clone(),
            title: draft.title.clone(),
            body: draft.body.clone(),
            initial_status: draft.initial_status.clone(),
            priority: priority.map(str::to_owned),
            assignees: draft.assignees.clone(),
            labels: draft.labels.clone(),
            parent_key: draft.parent_key.clone(),
            attributes: coerced_attrs,
        };

        Ok((cmd, schema_opt, warnings))
    }

    pub(crate) fn execute_prepared_create(
        &self,
        cmd: &CreateWorkItem,
        schema: Option<&ProjectSchema>,
        mut warnings: Vec<String>,
        existing: Option<&str>,
        checkpoint: &mut dyn FnMut(&str) -> DomainResult<()>,
    ) -> DomainResult<MutationReceipt<WorkItem>> {
        let created = self
            .ctx
            .backend
            .create_item_with_checkpoint(cmd, existing, checkpoint)?;
        if self.ctx.use_cache {
            let _ = self.ctx.cache.record_recent_item(&created);
        }

        verify_post_write_create(cmd, &created, schema, &mut warnings);

        Ok(MutationReceipt {
            item: Some(created),
            dry_run: false,
            warnings,
        })
    }

    /// Create a work item after schema-guided coercion, validation (with live
    /// schema retry), and post-write verification.
    pub fn create(
        &self,
        draft: &WorkItemDraft,
        mode: ExecMode,
    ) -> DomainResult<MutationReceipt<WorkItem>> {
        let (cmd, schema, warnings) = self.prepare_create(draft)?;
        if mode == ExecMode::DryRun {
            return Ok(MutationReceipt {
                item: None,
                dry_run: true,
                warnings,
            });
        }
        self.execute_prepared_create(&cmd, schema.as_deref(), warnings, None, &mut |_| Ok(()))
    }

    /// Validate and coerce patch and/or transition drafts once against the
    /// resolved project schema (including project-independent fallback).
    pub(crate) fn prepare_update(
        &self,
        key: &str,
        patch_draft: Option<&WorkItemPatchDraft>,
        transition_draft: Option<&TransitionDraft>,
        project_hint: Option<&str>,
    ) -> DomainResult<PreparedUpdate> {
        let lookup = self.ctx.lookup();
        let validation_mode = self.ctx.validation_mode;
        let mut warnings = Vec::new();

        let backend = self.ctx.backend;
        if let Some(pd) = patch_draft {
            backend.issue_policy().check_patch(pd)?;
        }
        let priority = match patch_draft.map(|pd| &pd.priority) {
            Some(Patch::Set(value)) => Patch::Set(backend.canonical_priority(value).to_owned()),
            Some(Patch::Clear) => Patch::Clear,
            _ => Patch::Unchanged,
        };
        let prepared_patch = |attributes| {
            patch_draft.map(|pd| WorkItemPatch {
                title: pd.title.clone(),
                body: pd.body.clone(),
                kind: pd.kind.clone(),
                milestone: pd.milestone.clone(),
                priority: priority.clone(),
                assignees: pd.assignees.clone(),
                labels: pd.labels.clone(),
                parent_key: pd.parent_key.clone(),
                attributes,
                expected_version: pd.expected_version.clone(),
            })
        };

        if let Some(assignees) = patch_draft.and_then(|p| p.assignees.as_set())
            && assignees.len() > 1
        {
            let project = lookup.resolve_target_schema_key(
                key,
                project_hint,
                self.ctx.default_project.as_deref(),
            );
            backend
                .check_assignee_count(project.as_deref().unwrap_or_default(), assignees.len())?;
        }
        let needs_schema = validation_mode != ValidationMode::Off
            || patch_draft.is_some_and(|p| !p.attributes.is_empty())
            || transition_draft.is_some_and(|t| !t.transition_attributes.is_empty());

        let project_key = if needs_schema {
            lookup.resolve_target_schema_key(key, project_hint, self.ctx.default_project.as_deref())
        } else {
            None
        };

        if let Some(ref pkey) = project_key {
            let (schema, (coerced_patch, coerced_trans), mut report) = lookup
                .validate_with_live_retry(pkey, |s| {
                    let mut combined = ValidationReport::default();
                    let kind_hint = patch_draft.and_then(|p| p.kind.as_set().map(String::as_str));
                    let mut patch_attrs = BTreeMap::new();
                    let mut trans_attrs = BTreeMap::new();

                    if let Some(pd) = patch_draft {
                        let (coerced, attr_rep) =
                            SchemaLookup::coerce_and_validate_patch_attributes(
                                s,
                                kind_hint,
                                &pd.attributes,
                                validation_mode,
                            );
                        patch_attrs = coerced;
                        combined.errors.extend(attr_rep.errors);
                        combined.warnings.extend(attr_rep.warnings);

                        if let Patch::Set(ref kind) = pd.kind {
                            let kr = SchemaLookup::validate_kind(s, kind, validation_mode);
                            combined.errors.extend(kr.errors);
                            combined.warnings.extend(kr.warnings);
                        }

                        if let Patch::Set(ref prio) = priority {
                            let pr = SchemaLookup::validate_priority(s, prio, validation_mode);
                            combined.errors.extend(pr.errors);
                            combined.warnings.extend(pr.warnings);
                        }
                    }

                    if let Some(td) = transition_draft {
                        let tr = SchemaLookup::validate_transition(
                            s,
                            kind_hint,
                            &td.target,
                            None,
                            validation_mode,
                        );
                        combined.errors.extend(tr.errors);
                        combined.warnings.extend(tr.warnings);

                        let (coerced, ta) = SchemaLookup::coerce_and_validate_attributes(
                            s,
                            kind_hint,
                            &td.transition_attributes,
                            validation_mode,
                        );
                        trans_attrs = coerced;
                        combined.errors.extend(ta.errors);
                        combined.warnings.extend(ta.warnings);
                    }

                    ((patch_attrs, trans_attrs), combined)
                })?;

            // Jira workflow actions can differ from their destination status.
            // Validate and verify the destination, but execute the original action:
            // multiple actions may lead to the same status.
            let mut destination = None;
            if report
                .errors
                .iter()
                .any(|p| matches!(p, FieldProblem::InvalidState { .. }))
                && let Some(td) = transition_draft
                && let TransitionTarget::StatusName(name) = &td.target
                && !key.starts_with(['<', '$'])
                && let Some(status) = self.ctx.backend.transition_destination(key, name)?
            {
                let target = TransitionTarget::StatusName(status);
                let kind = patch_draft.and_then(|p| p.kind.as_set().map(String::as_str));
                let resolved = SchemaLookup::validate_transition(
                    &schema,
                    kind,
                    &target,
                    None,
                    validation_mode,
                );
                report
                    .errors
                    .retain(|p| !matches!(p, FieldProblem::InvalidState { .. }));
                report.errors.extend(resolved.errors);
                report.warnings.extend(resolved.warnings);
                destination = Some(TransitionDraft {
                    target,
                    ..td.clone()
                });
            }
            warnings.extend(report.warnings.iter().map(ToString::to_string));
            if !report.is_ok() {
                return Err(DomainError::Validation(report));
            }
            if validation_mode == ValidationMode::Strict
                && let Some(pd) = patch_draft
            {
                let labels = match &pd.labels {
                    LabelPatch::Replace(labels) | LabelPatch::Modify { add: labels, .. } => {
                        labels.as_slice()
                    }
                    LabelPatch::Unchanged => &[],
                };
                self.ctx.backend.validate_assignments(
                    pkey,
                    pd.assignees.as_set().map(Vec::as_slice).unwrap_or_default(),
                    labels,
                )?;
            }
            Ok(PreparedUpdate {
                schema: Some(schema),
                patch: prepared_patch(coerced_patch),
                transition_attrs: coerced_trans,
                warnings,
                destination,
            })
        } else {
            let mut coerced_patch_attrs = BTreeMap::new();
            let mut coerced_trans_attrs = BTreeMap::new();
            if let Some(pd) = patch_draft {
                for (k, v_opt) in &pd.attributes {
                    coerced_patch_attrs.insert(k.clone(), v_opt.as_ref().map(AttributeValue::from));
                }
            }
            if let Some(td) = transition_draft {
                for (k, v) in &td.transition_attributes {
                    coerced_trans_attrs.insert(k.clone(), AttributeValue::from(v));
                }
            }
            Ok(PreparedUpdate {
                schema: None,
                patch: prepared_patch(coerced_patch_attrs),
                transition_attrs: coerced_trans_attrs,
                warnings,
                destination: None,
            })
        }
    }

    /// Update fields and/or transition workflow status for one or more items.
    ///
    /// Pre-validates *both* patch and transition before executing any write, and
    /// executes `transition_item` **before** `patch_item` so an illegal workflow
    /// transition fails cleanly without leaving a partial field mutation behind.
    pub fn update_and_transition(
        &self,
        keys: &[String],
        patch_draft: Option<&WorkItemPatchDraft>,
        transition_draft: Option<&TransitionDraft>,
        mode: ExecMode,
    ) -> DomainResult<BatchSummary<MutationReceipt<WorkItem>>> {
        if keys.is_empty() {
            return Err(DomainError::InvalidInput(
                "No work item keys provided for update".to_string(),
            ));
        }

        let mut outcomes = Vec::with_capacity(keys.len());
        let mut succeeded = 0usize;
        let mut failed = 0usize;

        for key in keys {
            match self.update_one(key, patch_draft, transition_draft, mode) {
                Ok(receipt) => {
                    succeeded += 1;
                    outcomes.push(BatchItemOutcome {
                        key: key.clone(),
                        result: Ok(receipt),
                    });
                }
                Err(err) => {
                    failed += 1;
                    outcomes.push(BatchItemOutcome {
                        key: key.clone(),
                        result: Err(BatchItemError {
                            code: err.code(),
                            message: err.to_string(),
                        }),
                    });
                }
            }
        }

        Ok(BatchSummary {
            outcomes,
            succeeded,
            failed,
        })
    }

    /// Update fields and/or transition workflow status for a single item,
    /// preserving the typed [`DomainError`] on failure.
    pub fn update_one(
        &self,
        key: &str,
        patch_draft: Option<&WorkItemPatchDraft>,
        transition_draft: Option<&TransitionDraft>,
        mode: ExecMode,
    ) -> DomainResult<MutationReceipt<WorkItem>> {
        self.update_one_with_hint(key, patch_draft, transition_draft, mode, None)
    }

    /// Same as [`Self::update_one`], accepting an optional `project_hint` so
    /// dry-run plan references can validate against the target project schema.
    pub fn update_one_with_hint(
        &self,
        key: &str,
        patch_draft: Option<&WorkItemPatchDraft>,
        transition_draft: Option<&TransitionDraft>,
        mode: ExecMode,
        project_hint: Option<&str>,
    ) -> DomainResult<MutationReceipt<WorkItem>> {
        let PreparedUpdate {
            schema: schema_opt,
            patch,
            transition_attrs: coerced_trans_attrs,
            mut warnings,
            destination,
        } = self.prepare_update(key, patch_draft, transition_draft, project_hint)?;

        if (mode == ExecMode::DryRun || transition_draft.is_some())
            && let Some(patch) = patch.as_ref()
            && !key.starts_with("<dry-run:")
        {
            self.ctx.backend.validate_patch_target(key, patch)?;
        }

        if mode == ExecMode::DryRun {
            return Ok(MutationReceipt {
                item: None,
                dry_run: true,
                warnings,
            });
        }

        let mut patch = patch.filter(|p| !p.is_empty());
        let transition = transition_draft.map(|td| TransitionRequest {
            target: td.target.clone(),
            transition_attributes: coerced_trans_attrs,
            comment: td.comment.clone(),
            expected_version: td.expected_version.clone(),
        });

        let backend = self.ctx.backend;
        let item = match (patch.as_mut(), transition.as_ref()) {
            (Some(patch), Some(transition)) => {
                if let Some(result) = backend.patch_with_transition(key, patch, transition) {
                    result?
                } else {
                    // Transition first on multi-step backends so a rejected
                    // workflow change never leaves a field patch behind.
                    let transitioned = backend.transition_item(key, transition)?;
                    if patch.expected_version.is_some() && transitioned.version.is_some() {
                        patch.expected_version.clone_from(&transitioned.version);
                    }
                    backend.patch_item(key, patch).map_err(|err| {
                        if self.ctx.use_cache {
                            let _ = self.ctx.cache.record_recent_item(&transitioned);
                        }
                        annotate_partial_transition_error(err, key, &transitioned.status.name)
                    })?
                }
            }
            (Some(patch), None) => backend.patch_item(key, patch)?,
            (None, Some(transition)) => backend.transition_item(key, transition)?,
            (None, None) => backend.get_item(key)?,
        };
        if self.ctx.use_cache {
            let _ = self.ctx.cache.record_recent_item(&item);
        }

        verify_post_write_update(
            patch.as_ref(),
            destination.as_ref().or(transition_draft),
            &item,
            schema_opt.as_deref(),
            &mut warnings,
        );

        Ok(MutationReceipt {
            item: Some(item),
            dry_run: false,
            warnings,
        })
    }

    /// Delete a work item if the backend implements [`DeletablePort`].
    pub fn delete(&self, key: &str) -> DomainResult<()> {
        self.ctx.require_deletable()?.delete_item(key)
    }

    /// Delete one or more work items, returning per-key outcomes suitable for
    /// partial-failure exit handling.
    pub fn delete_batch(
        &self,
        keys: &[String],
        mode: ExecMode,
    ) -> BatchSummary<MutationReceipt<()>> {
        let mut outcomes = Vec::with_capacity(keys.len());
        let mut succeeded = 0usize;
        let mut failed = 0usize;

        let deletable = match self.ctx.require_deletable() {
            Ok(port) => port,
            Err(err) => {
                let code = err.code();
                let message = err.to_string();
                for key in keys {
                    failed += 1;
                    outcomes.push(BatchItemOutcome {
                        key: key.clone(),
                        result: Err(BatchItemError {
                            code,
                            message: message.clone(),
                        }),
                    });
                }
                return BatchSummary {
                    outcomes,
                    succeeded,
                    failed,
                };
            }
        };

        for key in keys {
            if mode == ExecMode::DryRun {
                succeeded += 1;
                outcomes.push(BatchItemOutcome {
                    key: key.clone(),
                    result: Ok(MutationReceipt {
                        item: None,
                        dry_run: true,
                        warnings: Vec::new(),
                    }),
                });
                continue;
            }
            match deletable.delete_item(key) {
                Ok(()) => {
                    succeeded += 1;
                    outcomes.push(BatchItemOutcome {
                        key: key.clone(),
                        result: Ok(MutationReceipt {
                            item: Some(()),
                            dry_run: false,
                            warnings: Vec::new(),
                        }),
                    });
                }
                Err(err) => {
                    failed += 1;
                    outcomes.push(BatchItemOutcome {
                        key: key.clone(),
                        result: Err(BatchItemError {
                            code: err.code(),
                            message: err.to_string(),
                        }),
                    });
                }
            }
        }

        BatchSummary {
            outcomes,
            succeeded,
            failed,
        }
    }
}

fn flush_recent_items(cache: &dyn MetadataCachePort, scope: &str, entries: Vec<RecentItemEntry>) {
    let mut runtime = match cache.load_runtime() {
        Ok(Some(rt)) => rt,
        _ => CacheRuntime {
            version: CACHE_VERSION,
            scope: scope.to_string(),
            ..Default::default()
        },
    };
    let mut merged: Vec<RecentItemEntry> = Vec::with_capacity(MAX_RECENT_ITEMS);
    for entry in entries.into_iter().rev() {
        if merged.len() >= MAX_RECENT_ITEMS {
            break;
        }
        if !merged
            .iter()
            .any(|existing| unicode_eq_ignore_case(&existing.key, &entry.key))
        {
            merged.push(entry);
        }
    }
    for existing in runtime.recent_items {
        if merged.len() >= MAX_RECENT_ITEMS {
            break;
        }
        if !merged
            .iter()
            .any(|e| unicode_eq_ignore_case(&e.key, &existing.key))
        {
            merged.push(existing);
        }
    }
    runtime.version = CACHE_VERSION;
    runtime.scope = scope.to_string();
    runtime.recent_items = merged;
    let _ = cache.save_runtime(&runtime);
}

fn annotate_partial_transition_error(
    err: DomainError,
    key: &str,
    status_name: &str,
) -> DomainError {
    let prefix = format!(
        "item '{key}' already transitioned to '{status_name}' before the field patch failed: "
    );
    match err {
        DomainError::ItemNotFound(m) => DomainError::ItemNotFound(format!("{prefix}{m}")),
        DomainError::ProjectNotFound(m) => DomainError::ProjectNotFound(format!("{prefix}{m}")),
        DomainError::NotFound(m) => DomainError::NotFound(format!("{prefix}{m}")),
        DomainError::InvalidInput(m) => DomainError::InvalidInput(format!("{prefix}{m}")),
        DomainError::Unsupported(m) => DomainError::Unsupported(format!("{prefix}{m}")),
        DomainError::UnsupportedFilter(m) => DomainError::UnsupportedFilter(format!("{prefix}{m}")),
        DomainError::Conflict(m) => DomainError::Conflict(format!("{prefix}{m}")),
        DomainError::Api { status, message } => DomainError::Api {
            status,
            message: format!("{prefix}{message}"),
        },
        DomainError::Http(m) => DomainError::Http(format!("{prefix}{m}")),
        DomainError::Parse(m) => DomainError::Parse(format!("{prefix}{m}")),
        DomainError::PaginationStalled(m) => DomainError::PaginationStalled(format!("{prefix}{m}")),
        DomainError::Io(m) => DomainError::Io(format!("{prefix}{m}")),
        other => DomainError::Conflict(format!("{prefix}{other}")),
    }
}

fn stage_matches(
    requested: StageCategory,
    actual: StageCategory,
    schema: Option<&ProjectSchema>,
    kind: Option<&str>,
) -> bool {
    if actual == requested {
        return true;
    }
    let Some(s) = schema else {
        return false;
    };
    let schema_lacks_stage = !s
        .states_for_kind(kind)
        .iter()
        .any(|st| st.stage == requested);
    if (schema_lacks_stage || s.is_project_independent)
        && let Some(fallback) = s.default_status_for_stage(requested, kind)
    {
        return fallback.stage == actual;
    }
    false
}

fn find_attr_ci<'a>(
    attrs: &'a BTreeMap<String, AttributeValue>,
    name: &str,
) -> Option<&'a AttributeValue> {
    attrs.get(name).or_else(|| {
        attrs
            .iter()
            .find(|(k, _)| unicode_eq_ignore_case(k, name))
            .map(|(_, v)| v)
    })
}

fn attribute_values_match(requested: &AttributeValue, actual: &AttributeValue) -> bool {
    match (requested, actual) {
        (AttributeValue::Enum(a), AttributeValue::Enum(b))
        | (AttributeValue::Enum(a), AttributeValue::Text(b))
        | (AttributeValue::Text(a), AttributeValue::Enum(b)) => unicode_eq_ignore_case(a, b),
        (AttributeValue::MultiEnum(a), AttributeValue::MultiEnum(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|x| b.iter().any(|y| unicode_eq_ignore_case(x, y)))
        }
        (AttributeValue::User(a), AttributeValue::User(b)) => {
            unicode_eq_ignore_case(&a.handle, &b.handle)
                || (a.id.is_some() && a.id == b.id)
                || a.name
                    .as_deref()
                    .is_some_and(|n| unicode_eq_ignore_case(n, &b.handle))
                || b.name
                    .as_deref()
                    .is_some_and(|n| unicode_eq_ignore_case(n, &a.handle))
        }
        (AttributeValue::Number(a), AttributeValue::Number(b)) => {
            a == b || (a.as_f64().is_some() && a.as_f64() == b.as_f64())
        }
        (AttributeValue::Period(a), AttributeValue::Period(b)) => {
            unicode_eq_ignore_case(a.trim(), b.trim())
        }
        _ => requested == actual,
    }
}

fn verify_attributes(
    key: &str,
    requested: &BTreeMap<String, Option<AttributeValue>>,
    actual: &BTreeMap<String, AttributeValue>,
    warnings: &mut Vec<String>,
) {
    for (name, expected_opt) in requested {
        match (expected_opt, find_attr_ci(actual, name)) {
            (Some(expected), Some(got)) if !attribute_values_match(expected, got) => {
                warnings.push(format!(
                    "Requested attribute '{name}' did not match stored value on '{key}'"
                ));
            }
            (Some(_), None) => {
                warnings.push(format!(
                    "Requested attribute '{name}' was not present on '{key}'"
                ));
            }
            (None, Some(AttributeValue::Json(serde_json::Value::Null))) => {}
            (None, Some(AttributeValue::MultiEnum(values))) if values.is_empty() => {}
            (None, Some(_)) => {
                warnings.push(format!(
                    "Requested clearing attribute '{name}' on '{key}', but a value is still present"
                ));
            }
            _ => {}
        }
    }
}

fn verify_target(
    key: &str,
    target: &TransitionTarget,
    actual_status: &WorkflowStatus,
    schema: Option<&ProjectSchema>,
    kind: Option<&str>,
    context_label: &str,
    warnings: &mut Vec<String>,
) {
    match target {
        TransitionTarget::StatusName(requested) => {
            let expected = schema.and_then(|s| s.find_status(requested, kind));
            // A close reason may be the only distinction between two terminal
            // statuses. GitHub returns "closed" for both done and canceled.
            let matches_reason = schema.is_some_and(|s| {
                s.is_project_independent
                    && actual_status.stage == StageCategory::Canceled
                    && expected.is_some_and(|e| e.stage == actual_status.stage)
                    && s.find_status(&actual_status.name, kind)
                        .is_some_and(|e| e.stage == StageCategory::Done)
            });
            let name = expected.map_or(requested.as_str(), |s| &s.name);
            if !matches_reason && !unicode_eq_ignore_case(&actual_status.name, name) {
                warnings.push(format!(
                    "Requested {context_label} '{requested}' did not take effect on '{key}' (actual status: '{}')",
                    actual_status.name
                ));
            }
        }
        TransitionTarget::Stage { stage } => {
            if !stage_matches(*stage, actual_status.stage, schema, kind) {
                warnings.push(format!(
                    "Requested {context_label} stage '{stage}' did not take effect on '{key}' (actual status: '{}' [{}])",
                    actual_status.name, actual_status.stage
                ));
            }
        }
    }
}

fn verify_post_write_create(
    cmd: &CreateWorkItem,
    created: &WorkItem,
    schema: Option<&ProjectSchema>,
    warnings: &mut Vec<String>,
) {
    if created.title != cmd.title {
        warnings.push(format!(
            "Requested title '{}' was stored as '{}' on '{}'",
            cmd.title, created.title, created.key
        ));
    }
    if let Some(ref requested_prio) = cmd.priority
        && !created
            .priority
            .as_ref()
            .is_some_and(|p| unicode_eq_ignore_case(&p.name, requested_prio))
    {
        warnings.push(format!(
            "Requested priority '{requested_prio}' was not reflected on created item '{}'",
            created.key
        ));
    }
    if let Some(ref target) = cmd.initial_status {
        verify_target(
            &created.key,
            target,
            &created.status,
            schema,
            cmd.kind.as_deref().or(created.kind.as_deref()),
            "initial status",
            warnings,
        );
    }
    if !cmd.attributes.is_empty() {
        let req_map: BTreeMap<String, Option<AttributeValue>> = cmd
            .attributes
            .iter()
            .map(|(k, v)| (k.clone(), Some(v.clone())))
            .collect();
        verify_attributes(&created.key, &req_map, &created.attributes, warnings);
    }
}

fn verify_post_write_update(
    patch_draft: Option<&WorkItemPatch>,
    transition_draft: Option<&TransitionDraft>,
    updated: &WorkItem,
    schema: Option<&ProjectSchema>,
    warnings: &mut Vec<String>,
) {
    if let Some(pd) = patch_draft {
        if let Some(ref requested_title) = pd.title
            && updated.title != *requested_title
        {
            warnings.push(format!(
                "Requested title '{requested_title}' was stored as '{}' on '{}'",
                updated.title, updated.key
            ));
        }
        match &pd.priority {
            Patch::Set(requested_prio)
                if !updated
                    .priority
                    .as_ref()
                    .is_some_and(|p| unicode_eq_ignore_case(&p.name, requested_prio)) =>
            {
                warnings.push(format!(
                    "Requested priority '{requested_prio}' was not reflected on updated item '{}'",
                    updated.key
                ));
            }
            Patch::Clear
                if updated
                    .priority
                    .as_ref()
                    .is_some_and(|p| !unicode_eq_ignore_case(&p.name, "No priority")) =>
            {
                warnings.push(format!(
                    "Requested clearing priority on '{}', but priority '{}' is still present",
                    updated.key,
                    updated
                        .priority
                        .as_ref()
                        .map(|p| p.name.as_str())
                        .unwrap_or_default()
                ));
            }
            _ => {}
        }
        verify_attributes(&updated.key, &pd.attributes, &updated.attributes, warnings);
    }

    if let Some(td) = transition_draft {
        let kind_hint = patch_draft
            .and_then(|p| p.kind.as_set().map(String::as_str))
            .or(updated.kind.as_deref());
        verify_target(
            &updated.key,
            &td.target,
            &updated.status,
            schema,
            kind_hint,
            "status",
            warnings,
        );
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;
    use std::sync::Mutex;

    struct PatchCaptureBackend {
        caps: Capabilities,
        item: WorkItem,
        captured_expected_versions: Mutex<Vec<Option<String>>>,
        fail_patch: bool,
    }

    impl Backend for PatchCaptureBackend {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
    }

    impl CorePort for PatchCaptureBackend {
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
            Ok(id.to_string())
        }
        fn project_schema(&self, _: &str) -> DomainResult<ProjectSchema> {
            Err(DomainError::Unsupported("stub".into()))
        }
        fn list_labels(&self, _: Option<&str>) -> DomainResult<Vec<LabelRef>> {
            Ok(vec![])
        }
        fn get_item(&self, _: &str) -> DomainResult<WorkItem> {
            Ok(self.item.clone())
        }
        fn search_items(&self, _: &QueryInput, _: PageReq) -> DomainResult<Page<WorkItem>> {
            Ok(Page::from_items(vec![]))
        }
        fn count_items(&self, _: &QueryInput) -> DomainResult<Option<u64>> {
            Ok(None)
        }
        fn create_item(&self, _: &CreateWorkItem) -> DomainResult<WorkItem> {
            Ok(self.item.clone())
        }
        fn patch_item(&self, _: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
            self.captured_expected_versions
                .lock()
                .unwrap()
                .push(patch.expected_version.clone());
            if self.fail_patch {
                return Err(DomainError::InvalidInput("bad field".into()));
            }
            Ok(self.item.clone())
        }
        fn transition_item(&self, _: &str, _: &TransitionRequest) -> DomainResult<WorkItem> {
            Ok(self.item.clone())
        }
        fn list_comments(&self, _: &str, _: PageReq) -> DomainResult<Page<Comment>> {
            Ok(Page::from_items(vec![]))
        }
        fn add_comment(&self, _: &str, _: &str) -> DomainResult<Comment> {
            Err(DomainError::Unsupported("stub".into()))
        }
    }

    fn sample_item(stage: StageCategory, status_name: &str, version: &str) -> WorkItem {
        WorkItem {
            id: "1".into(),
            key: "PROJ-1".into(),
            project: ProjectRef {
                id: "p1".into(),
                key: "PROJ".into(),
                name: Some("Core".into()),
            },
            kind: Some("Task".into()),
            milestone: None,
            title: "Hello".into(),
            body: None,
            body_lossy: false,
            status: WorkflowStatus {
                name: status_name.into(),
                stage,
            },
            priority: Some(Priority {
                name: "High".into(),
                level: PriorityLevel::High,
            }),
            assignees: vec![],
            labels: vec![],
            parent_key: None,
            attributes: BTreeMap::new(),
            url: None,
            version: Some(version.into()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            resolved_at: None,
        }
    }

    #[test]
    fn expected_version_is_not_injected_unless_requested_and_partial_error_is_annotated() {
        let backend = PatchCaptureBackend {
            caps: Capabilities::default(),
            item: sample_item(StageCategory::Done, "Done", "v2"),
            captured_expected_versions: Mutex::new(Vec::new()),
            fail_patch: false,
        };
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope")
            .with_validation_mode(ValidationMode::Off);

        let patch = WorkItemPatchDraft {
            title: Some("Hello".into()),
            ..Default::default()
        };
        let trans = TransitionDraft {
            target: TransitionTarget::Stage {
                stage: StageCategory::Done,
            },
            transition_attributes: BTreeMap::new(),
            comment: None,
            expected_version: None,
        };
        ctx.items()
            .update_one("PROJ-1", Some(&patch), Some(&trans), ExecMode::Execute)
            .unwrap();
        assert_eq!(
            *backend.captured_expected_versions.lock().unwrap(),
            vec![None]
        );

        let failing_backend = PatchCaptureBackend {
            caps: Capabilities::default(),
            item: sample_item(StageCategory::Done, "Done", "v2"),
            captured_expected_versions: Mutex::new(Vec::new()),
            fail_patch: true,
        };
        let ctx_fail = AppContext::new(
            &failing_backend,
            &cache,
            "stub",
            "https://stub.local",
            "scope",
        )
        .with_validation_mode(ValidationMode::Off);
        let err = ctx_fail
            .items()
            .update_one("PROJ-1", Some(&patch), Some(&trans), ExecMode::Execute)
            .unwrap_err();
        assert!(err.to_string().contains("already transitioned to 'Done'"));
        assert!(
            cache
                .load_runtime()
                .unwrap()
                .unwrap()
                .recent_items
                .iter()
                .any(|r| r.key == "PROJ-1")
        );
    }

    #[test]
    fn verify_post_write_update_flags_wrong_non_terminal_stage_clear_priority_and_attrs() {
        let updated = sample_item(StageCategory::Todo, "Open", "v1");
        let schema = ProjectSchema {
            project_key: "PROJ".into(),
            is_project_independent: false,
            exhaustive_fields: true,
            status_field_name: "Status".into(),
            states: vec![
                StatusSchemaDef {
                    name: "Open".into(),
                    aliases: vec![],
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "In Progress".into(),
                    aliases: vec![],
                    stage: StageCategory::InProgress,
                    ordinal: 1,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
            ],
            priorities: vec![],
            kinds: vec![],
            fields: vec![],
            assignable_users: vec![],
            server_templates: vec![],
        };
        let patch = WorkItemPatch {
            priority: Patch::Clear,
            attributes: BTreeMap::from([(
                "Severity".to_string(),
                Some(AttributeValue::Enum("Critical".into())),
            )]),
            ..Default::default()
        };
        let trans = TransitionDraft {
            target: TransitionTarget::Stage {
                stage: StageCategory::InProgress,
            },
            transition_attributes: BTreeMap::new(),
            comment: None,
            expected_version: None,
        };
        let mut warnings = Vec::new();
        verify_post_write_update(
            Some(&patch),
            Some(&trans),
            &updated,
            Some(&schema),
            &mut warnings,
        );
        assert!(warnings.iter().any(|w| w.contains("in_progress")));
        assert!(warnings.iter().any(|w| w.contains("clearing priority")));
        assert!(warnings.iter().any(|w| w.contains("Severity")));
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;
    use crate::adapters::mock::MockBackend;
    use tempfile::TempDir;

    #[test]
    fn update_and_transition_runs_transition_before_patch() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        let item_json = serde_json::json!({
            "id": "1",
            "key": "PROJ-1",
            "project": { "id": "p1", "key": "PROJ", "name": "Core" },
            "kind": "Task",
            "milestone": null,
            "title": "Updated",
            "body": null,
            "body_lossy": false,
            "status": { "name": "Done", "stage": "done" },
            "priority": null,
            "assignees": [],
            "labels": [],
            "parent_key": null,
            "attributes": {},
            "url": null,
            "version": "v2",
            "created_at": "2026-05-01T10:00:00Z",
            "updated_at": "2026-05-01T10:00:00Z",
            "resolved_at": null
        });
        std::fs::write(
            dir.path().join("responses/item.json"),
            item_json.to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[[responses]]
method = "transition_item"
file = "item.json"

[[responses]]
method = "patch_item"
file = "item.json"
"#,
        )
        .unwrap();

        let backend = MockBackend::new(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");
        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test")
            .with_validation_mode(ValidationMode::Off);

        let patch = WorkItemPatchDraft {
            title: Some("Updated".into()),
            ..Default::default()
        };
        let transition = TransitionDraft {
            target: TransitionTarget::Stage {
                stage: StageCategory::Done,
            },
            transition_attributes: BTreeMap::new(),
            comment: None,
            expected_version: None,
        };

        let summary = ctx
            .items()
            .update_and_transition(
                &["PROJ-1".into()],
                Some(&patch),
                Some(&transition),
                ExecMode::Execute,
            )
            .unwrap();
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.failed, 0);

        let calls = backend.read_call_log().unwrap();
        let methods: Vec<&str> = calls.iter().map(|c| c.method.as_str()).collect();
        assert_eq!(methods, vec!["transition_item", "patch_item"]);
    }
}
