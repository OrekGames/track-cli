//! Work item application service: get, inspect (streaming + report), create,
//! transition-before-patch update, and delete.

use super::lookup::SchemaLookup;
use super::search::{PagingMode, SearchService};
use super::{AppContext, ValidationMode};
use crate::adapters::http::{fetch_cursor_pages, get_max_results};
use crate::domain::*;
use serde::Serialize;
use std::collections::BTreeMap;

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
#[derive(Debug, Clone, Default)]
pub struct WorkItemDraft {
    pub project_key: String,
    pub kind: Option<String>,
    pub milestone: Option<String>,
    pub title: String,
    pub body: Option<String>,
    pub initial_status: Option<TransitionTarget>,
    pub priority: Option<String>,
    pub assignees: Vec<String>,
    pub labels: Vec<String>,
    pub parent_key: Option<String>,
    pub attributes: BTreeMap<String, AttributeInput>,
}

/// Untyped field-only patch draft before schema-guided attribute coercion.
#[derive(Debug, Clone, Default)]
pub struct WorkItemPatchDraft {
    pub title: Option<String>,
    pub body: Patch<BodyPatch>,
    pub kind: Patch<String>,
    pub milestone: Patch<String>,
    pub priority: Patch<String>,
    pub assignees: Patch<Vec<String>>,
    pub labels: LabelPatch,
    pub parent_key: Patch<String>,
    pub attributes: BTreeMap<String, Option<AttributeInput>>,
    pub expected_version: Option<String>,
}

impl WorkItemPatchDraft {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.body.is_unchanged()
            && self.kind.is_unchanged()
            && self.milestone.is_unchanged()
            && self.priority.is_unchanged()
            && self.assignees.is_unchanged()
            && self.labels.is_unchanged()
            && self.parent_key.is_unchanged()
            && self.attributes.is_empty()
    }
}

/// Untyped workflow transition draft.
#[derive(Debug, Clone)]
pub struct TransitionDraft {
    pub target: TransitionTarget,
    pub transition_attributes: BTreeMap<String, AttributeInput>,
    pub comment: Option<String>,
    pub expected_version: Option<String>,
}

/// Outcome of a single create/update/transition operation.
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

/// Pure application service for work item workflows.
pub struct WorkItemService<'a> {
    ctx: &'a AppContext<'a>,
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
            });
        }

        let relations = self
            .ctx
            .backend
            .as_graph()
            .and_then(|g| g.list_relations(&item.key).ok());

        let comments_cap = if max_comments == 0 {
            get_max_results()
        } else {
            max_comments
        };
        let comments = fetch_cursor_pages(comments_cap, |cursor, need| {
            let page = self.ctx.backend.list_comments(
                &item.key,
                PageReq::new(need.min(100)).with_cursor(cursor.map(str::to_string)),
            )?;
            Ok((page.items, page.next_cursor))
        })
        .ok();

        Ok(WorkItemView {
            item,
            relations,
            comments,
        })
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
    /// item (streaming zero-buffer path for `--jsonl`).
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
            get_max_results()
        } else {
            max_results
        };
        let mut succeeded = 0usize;
        let mut failed = 0usize;
        let mut query_total: Option<u64> = None;
        let mut capped_at: Option<usize> = None;

        let mut emit = |outcome: InspectOutcome| -> DomainResult<()> {
            match &outcome {
                InspectOutcome::Success(_) => succeeded += 1,
                InspectOutcome::Failure(_) => failed += 1,
            }
            on_outcome(outcome)
        };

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
                                let _ = self.ctx.cache.record_recent_item(&item);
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
                    Err(err) => warnings.push(IncludeWarning {
                        include: if includes.relations {
                            "relations"
                        } else {
                            "subtasks"
                        },
                        message: err.to_string(),
                    }),
                },
            }
        }

        if includes.history {
            match self.ctx.backend.as_history() {
                None => warnings.push(IncludeWarning {
                    include: "history",
                    message: "backend does not support work item history".into(),
                }),
                Some(hist) => match hist.list_history(&item.key) {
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

    /// Create a work item after schema-guided coercion, validation (with live
    /// schema retry), and post-write verification.
    pub fn create(
        &self,
        draft: &WorkItemDraft,
        mode: ExecMode,
    ) -> DomainResult<MutationReceipt<WorkItem>> {
        let lookup = self.ctx.lookup();
        let project_key = lookup.resolve_project_key(&draft.project_key)?;
        let validation_mode = self.ctx.validation_mode;

        let mut warnings: Vec<String> = Vec::new();
        let coerced_attrs = if validation_mode == ValidationMode::Off && draft.attributes.is_empty()
        {
            BTreeMap::new()
        } else {
            let (schema, report) = lookup.validate_with_live_retry(&project_key, |s| {
                let mut combined = SchemaLookup::coerce_and_validate_attributes(
                    s,
                    draft.kind.as_deref(),
                    &draft.attributes,
                    validation_mode,
                )
                .1;
                if let Some(ref priority) = draft.priority {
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
                combined
            })?;

            warnings.extend(report.warnings.iter().map(ToString::to_string));
            if !report.is_ok() {
                return Err(DomainError::Validation(report));
            }
            SchemaLookup::coerce_and_validate_attributes(
                &schema,
                draft.kind.as_deref(),
                &draft.attributes,
                ValidationMode::Off,
            )
            .0
        };

        if mode == ExecMode::DryRun {
            return Ok(MutationReceipt {
                item: None,
                dry_run: true,
                warnings,
            });
        }

        let cmd = CreateWorkItem {
            project_key,
            kind: draft.kind.clone(),
            milestone: draft.milestone.clone(),
            title: draft.title.clone(),
            body: draft.body.clone(),
            initial_status: draft.initial_status.clone(),
            priority: draft.priority.clone(),
            assignees: draft.assignees.clone(),
            labels: draft.labels.clone(),
            parent_key: draft.parent_key.clone(),
            attributes: coerced_attrs,
        };

        let created = self.ctx.backend.create_item(&cmd)?;
        if self.ctx.use_cache {
            let _ = self.ctx.cache.record_recent_item(&created);
        }

        // Post-write verification warnings for requested priority/initial_status mismatches.
        verify_post_write_create(&cmd, &created, &mut warnings);

        Ok(MutationReceipt {
            item: Some(created),
            dry_run: false,
            warnings,
        })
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
        let lookup = self.ctx.lookup();
        let validation_mode = self.ctx.validation_mode;
        let mut warnings = Vec::new();

        let project_key =
            SchemaLookup::derive_project_key(key).or_else(|| self.ctx.default_project.clone());

        let has_patch = patch_draft.is_some_and(|p| !p.is_empty());
        let needs_schema = validation_mode != ValidationMode::Off
            || patch_draft.is_some_and(|p| !p.attributes.is_empty())
            || transition_draft.is_some_and(|t| !t.transition_attributes.is_empty());

        let mut coerced_patch_attrs: BTreeMap<String, Option<AttributeValue>> = BTreeMap::new();
        let mut coerced_trans_attrs: BTreeMap<String, AttributeValue> = BTreeMap::new();

        if needs_schema && let Some(ref pkey) = project_key {
            let (schema, report) = lookup.validate_with_live_retry(pkey, |s| {
                let mut combined = ValidationReport::default();
                let kind_hint = patch_draft.and_then(|p| p.kind.as_set().map(String::as_str));

                if let Some(pd) = patch_draft {
                    let attr_rep = SchemaLookup::coerce_and_validate_patch_attributes(
                        s,
                        kind_hint,
                        &pd.attributes,
                        validation_mode,
                    )
                    .1;
                    combined.errors.extend(attr_rep.errors);
                    combined.warnings.extend(attr_rep.warnings);

                    if let Patch::Set(ref prio) = pd.priority {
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

                    let ta = SchemaLookup::coerce_and_validate_attributes(
                        s,
                        kind_hint,
                        &td.transition_attributes,
                        validation_mode,
                    )
                    .1;
                    combined.errors.extend(ta.errors);
                    combined.warnings.extend(ta.warnings);
                }

                combined
            })?;

            warnings.extend(report.warnings.iter().map(ToString::to_string));
            if !report.is_ok() {
                return Err(DomainError::Validation(report));
            }

            let kind_hint = patch_draft.and_then(|p| p.kind.as_set().map(String::as_str));
            if let Some(pd) = patch_draft {
                coerced_patch_attrs = SchemaLookup::coerce_and_validate_patch_attributes(
                    &schema,
                    kind_hint,
                    &pd.attributes,
                    ValidationMode::Off,
                )
                .0;
            }
            if let Some(td) = transition_draft {
                coerced_trans_attrs = SchemaLookup::coerce_and_validate_attributes(
                    &schema,
                    kind_hint,
                    &td.transition_attributes,
                    ValidationMode::Off,
                )
                .0;
            }
        } else {
            if let Some(pd) = patch_draft {
                for (k, v_opt) in &pd.attributes {
                    coerced_patch_attrs.insert(k.clone(), v_opt.as_ref().map(untyped_to_attr));
                }
            }
            if let Some(td) = transition_draft {
                for (k, v) in &td.transition_attributes {
                    coerced_trans_attrs.insert(k.clone(), untyped_to_attr(v));
                }
            }
        }

        if mode == ExecMode::DryRun {
            return Ok(MutationReceipt {
                item: None,
                dry_run: true,
                warnings,
            });
        }

        // CRITICAL ORDER (#10 §3.1.1 / #17 §4.1): execute workflow transition
        // BEFORE field patch so a rejected transition never leaves a partial
        // field write behind!
        let mut latest_item: Option<WorkItem> = None;

        if let Some(td) = transition_draft {
            let req = TransitionRequest {
                target: td.target.clone(),
                transition_attributes: coerced_trans_attrs,
                comment: td.comment.clone(),
                expected_version: td.expected_version.clone(),
            };
            latest_item = Some(self.ctx.backend.transition_item(key, &req)?);
        }

        if has_patch && let Some(pd) = patch_draft {
            let patch = WorkItemPatch {
                title: pd.title.clone(),
                body: pd.body.clone(),
                kind: pd.kind.clone(),
                milestone: pd.milestone.clone(),
                priority: pd.priority.clone(),
                assignees: pd.assignees.clone(),
                labels: pd.labels.clone(),
                parent_key: pd.parent_key.clone(),
                attributes: coerced_patch_attrs,
                // If we already transitioned the item above, its version advanced;
                // avoid self-conflict on the subsequent field patch.
                expected_version: if transition_draft.is_some() {
                    latest_item.as_ref().and_then(|i| i.version.clone())
                } else {
                    pd.expected_version.clone()
                },
            };
            latest_item = Some(self.ctx.backend.patch_item(key, &patch)?);
        }

        let item = match latest_item {
            Some(item) => item,
            None => self.ctx.backend.get_item(key)?,
        };
        if self.ctx.use_cache {
            let _ = self.ctx.cache.record_recent_item(&item);
        }

        verify_post_write_update(patch_draft, transition_draft, &item, &mut warnings);

        Ok(MutationReceipt {
            item: Some(item),
            dry_run: false,
            warnings,
        })
    }

    /// Delete a work item if the backend implements [`DeletablePort`].
    pub fn delete(&self, key: &str) -> DomainResult<()> {
        let deletable = self.ctx.backend.as_deletable().ok_or_else(|| {
            DomainError::Unsupported(format!(
                "Backend '{}' does not support deleting work items",
                self.ctx.backend.capabilities().backend_kind
            ))
        })?;
        deletable.delete_item(key)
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

fn verify_post_write_create(cmd: &CreateWorkItem, created: &WorkItem, warnings: &mut Vec<String>) {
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
    if let Some(TransitionTarget::StatusName(ref requested_status)) = cmd.initial_status
        && !unicode_eq_ignore_case(&created.status.name, requested_status)
    {
        warnings.push(format!(
            "Requested initial status '{requested_status}' resolved to '{}' on '{}'",
            created.status.name, created.key
        ));
    }
}

fn verify_post_write_update(
    patch_draft: Option<&WorkItemPatchDraft>,
    transition_draft: Option<&TransitionDraft>,
    updated: &WorkItem,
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
        if let Patch::Set(ref requested_prio) = pd.priority
            && !updated
                .priority
                .as_ref()
                .is_some_and(|p| unicode_eq_ignore_case(&p.name, requested_prio))
        {
            warnings.push(format!(
                "Requested priority '{requested_prio}' was not reflected on updated item '{}'",
                updated.key
            ));
        }
    }

    if let Some(td) = transition_draft {
        match &td.target {
            TransitionTarget::StatusName(requested) => {
                if !unicode_eq_ignore_case(&updated.status.name, requested) {
                    warnings.push(format!(
                        "Requested status '{requested}' did not take effect on '{}' (actual status: '{}')",
                        updated.key, updated.status.name
                    ));
                }
            }
            TransitionTarget::Stage { stage } => {
                let stage_ok = if stage.is_terminal() {
                    updated.status.stage == *stage
                } else {
                    updated.status.stage == *stage || !updated.status.stage.is_terminal()
                };
                if !stage_ok {
                    warnings.push(format!(
                        "Requested stage '{stage}' did not take effect on '{}' (actual status: '{}' [{}])",
                        updated.key, updated.status.name, updated.status.stage
                    ));
                }
            }
        }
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
