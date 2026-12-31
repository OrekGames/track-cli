//! Transport-free, stdout-free application services composing [`crate::domain`]
//! models and [`crate::ports`] driven ports.
//!
//! Zero process globals (`OnceLock` / `AtomicBool` / `RefCell`) live here: every
//! service borrows an immutable [`AppContext`] and returns typed domain values.

pub mod context;
pub mod doctor;
mod fields;
pub mod items;
pub mod lookup;
pub mod plan;
pub mod search;

pub use context::{
    AggregatedContext, ContextOpts, ContextPackService, PrimeCacheStatus, PrimeContext, PrimeOpts,
    PrimeProjectSummary,
};
pub use doctor::{BackendDiagnostic, CheckResult, CheckStatus, DiagnosticOpts, DiagnosticService};
pub use fields::{FieldTarget, IssueFields};
pub use items::{
    BatchItemError, BatchItemOutcome, BatchSummary, ExecMode, IncludeMask, IncludeWarning,
    InspectError, InspectItem, InspectOutcome, InspectReport, InspectSelector,
    InspectStreamSummary, MutationReceipt, TransitionDraft, WorkItemDraft, WorkItemPatchDraft,
    WorkItemService, WorkItemView,
};
pub use lookup::SchemaLookup;
pub use plan::{PlanApplyService, PlanExecOpts};
pub use search::{PagingMode, SearchResultPage, SearchService};

pub(crate) use lookup::LookupMemo;

use crate::domain::*;
use crate::ports::*;
use chrono::{Duration, Utc};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Default staleness threshold for cached metadata snapshots (24 hours).
pub const DEFAULT_CACHE_STALE_HOURS: i64 = 24;

/// Schema validation strictness for work item mutations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ValidationMode {
    /// Skip local schema validation completely (`--no-validate`).
    Off,
    /// Validate using backend schema rules (hard errors on exhaustive schemas,
    /// warnings on non-exhaustive schemas like Jira).
    #[default]
    Default,
    /// Promote unknown fields/values to hard errors (`--validate`).
    Strict,
}

/// Shared execution context passed to all application services.
pub struct AppContext<'a> {
    pub backend: &'a dyn Backend,
    pub cache: &'a dyn MetadataCachePort,
    pub backend_name: String,
    pub base_url: String,
    pub scope: String,
    pub default_project: Option<String>,
    pub workflow_pack: Option<Vec<WorkflowQueryDef>>,
    pub use_cache: bool,
    pub validation_mode: ValidationMode,
    pub max_results: usize,
    pub schema_ttl: Duration,
    pub(crate) memo: Arc<LookupMemo>,
}

impl<'a> AppContext<'a> {
    pub fn new(
        backend: &'a dyn Backend,
        cache: &'a dyn MetadataCachePort,
        backend_name: impl Into<String>,
        base_url: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        Self {
            backend,
            cache,
            backend_name: backend_name.into(),
            base_url: base_url.into(),
            scope: scope.into(),
            default_project: None,
            workflow_pack: None,
            use_cache: true,
            validation_mode: ValidationMode::Default,
            max_results: DEFAULT_MAX_RESULTS,
            schema_ttl: Duration::hours(DEFAULT_CACHE_STALE_HOURS),
            memo: Arc::new(LookupMemo::default()),
        }
    }

    pub fn with_default_project(mut self, project: Option<String>) -> Self {
        self.default_project = project;
        self
    }

    pub fn with_workflow_pack(mut self, pack: Option<Vec<WorkflowQueryDef>>) -> Self {
        self.workflow_pack = pack;
        self
    }

    pub fn with_use_cache(mut self, use_cache: bool) -> Self {
        self.use_cache = use_cache;
        self
    }

    pub fn with_validation_mode(mut self, mode: ValidationMode) -> Self {
        self.validation_mode = mode;
        self
    }

    pub fn with_max_results(mut self, max_results: usize) -> Self {
        self.max_results = if max_results == 0 {
            DEFAULT_MAX_RESULTS
        } else {
            max_results
        };
        self
    }

    pub fn with_schema_ttl(mut self, ttl: Duration) -> Self {
        self.schema_ttl = ttl;
        self
    }

    /// Derive a context copy overriding `validation_mode` while sharing the
    /// in-run [`LookupMemo`], `max_results`, and `schema_ttl`.
    pub fn clone_with_validation_mode(&self, mode: ValidationMode) -> Self {
        self.clone_with_defaults(self.default_project.clone(), mode)
    }

    /// Derive a context copy overriding `default_project` and `validation_mode`
    /// while sharing the in-run [`LookupMemo`], `max_results`, and `schema_ttl`.
    pub fn clone_with_defaults(
        &self,
        default_project: Option<String>,
        mode: ValidationMode,
    ) -> Self {
        Self {
            backend: self.backend,
            cache: self.cache,
            backend_name: self.backend_name.clone(),
            base_url: self.base_url.clone(),
            scope: self.scope.clone(),
            default_project,
            workflow_pack: self.workflow_pack.clone(),
            use_cache: self.use_cache,
            validation_mode: mode,
            max_results: self.max_results,
            schema_ttl: self.schema_ttl,
            memo: Arc::clone(&self.memo),
        }
    }

    fn unsupported(&self, capability: &str) -> DomainError {
        DomainError::Unsupported(format!(
            "Backend '{}' does not support {capability}",
            self.backend.capabilities().backend_kind
        ))
    }

    pub fn require_deletable(&self) -> DomainResult<&dyn DeletablePort> {
        self.backend
            .as_deletable()
            .ok_or_else(|| self.unsupported("deleting work items"))
    }

    pub fn require_graph(&self) -> DomainResult<&dyn GraphPort> {
        self.backend
            .as_graph()
            .ok_or_else(|| self.unsupported("work item relations"))
    }

    fn check_relation(&self, kind: &RelationKind) -> DomainResult<&dyn GraphPort> {
        let graph = self.require_graph()?;
        if self.backend.capabilities().relation_kinds.contains(kind)
            || (matches!(kind, RelationKind::Custom(_)) && graph.supports_custom_relations())
        {
            Ok(graph)
        } else {
            Err(self.unsupported(&format!("relation kind '{kind}'")))
        }
    }

    /// Resolve and check the requested direction before any native write.
    pub fn add_relation(&self, from: &str, input: &str, to: &str) -> DomainResult<RelationKind> {
        let kind = RelationKind::resolve(input, self.require_graph()?.relation_aliases())
            .map_err(DomainError::InvalidInput)?;
        self.check_relation(&kind)?.add_relation(from, &kind, to)?;
        Ok(kind)
    }

    pub fn require_knowledge(&self) -> DomainResult<&dyn KnowledgePort> {
        self.backend
            .as_knowledge()
            .ok_or_else(|| self.unsupported("knowledge base documents"))
    }

    pub fn require_history(&self) -> DomainResult<&dyn HistoryPort> {
        self.backend
            .as_history()
            .ok_or_else(|| self.unsupported("work item history"))
    }

    pub fn require_attachments(&self) -> DomainResult<&dyn AttachmentPort> {
        self.backend
            .as_attachments()
            .ok_or_else(|| self.unsupported("work item attachments"))
    }

    pub fn require_doc_attachments(&self) -> DomainResult<&dyn DocAttachmentPort> {
        self.backend
            .as_doc_attachments()
            .ok_or_else(|| self.unsupported("document attachments"))
    }

    pub fn require_label_write(&self) -> DomainResult<&dyn LabelWritePort> {
        self.backend
            .as_label_write()
            .ok_or_else(|| self.unsupported("creating or updating labels"))
    }

    pub fn require_schema_admin(&self) -> DomainResult<&dyn SchemaAdminPort> {
        self.backend
            .as_schema_admin()
            .ok_or_else(|| self.unsupported("schema administration (DDL)"))
    }

    pub fn lookup(&self) -> SchemaLookup<'_> {
        SchemaLookup::from_context(self)
    }

    pub fn items(&self) -> WorkItemService<'_> {
        WorkItemService::new(self)
    }

    pub fn plan(&self) -> PlanApplyService<'_> {
        PlanApplyService::new(self)
    }

    pub fn search(&self) -> SearchService<'_> {
        SearchService::new(self)
    }

    pub fn context_pack(&self) -> ContextPackService<'_> {
        ContextPackService::new(self)
    }

    pub fn doctor(&self) -> DiagnosticService<'_> {
        DiagnosticService::new(self)
    }

    /// Return cached project keys for `"Did you mean?"` diagnostics without
    /// reading global state.
    pub fn known_project_keys(&self) -> Vec<String> {
        if !self.use_cache {
            return Vec::new();
        }
        match self.cache.load_snapshot() {
            Ok(SnapshotLoad::Usable(snap)) => snap.projects.into_iter().map(|p| p.key).collect(),
            _ => Vec::new(),
        }
    }
}

/// Insert `schema` into `schemas`, evicting any existing key that collides
/// Unicode case-insensitively.
pub(crate) fn upsert_schema_entry(
    schemas: &mut BTreeMap<String, CachedSchemaEntry>,
    fetched_at: chrono::DateTime<Utc>,
    schema: ProjectSchema,
) {
    schemas.retain(|k, _| !unicode_eq_ignore_case(k, &schema.project_key));
    schemas.insert(
        schema.project_key.clone(),
        CachedSchemaEntry { fetched_at, schema },
    );
}

/// Build a [`CacheSnapshot`] from live backend reads without writing to disk.
pub(crate) fn fetch_live_snapshot(
    backend: &dyn Backend,
    backend_name: &str,
    base_url: &str,
    scope: &str,
    default_project: Option<&str>,
    mut schemas: BTreeMap<String, CachedSchemaEntry>,
) -> DomainResult<CacheSnapshot> {
    let now = Utc::now();
    let projects = backend.list_projects()?;
    let current_user = backend.identity().ok().flatten();

    let target_project_key: Option<String> = default_project
        .and_then(|dp| {
            projects
                .iter()
                .find(|p| unicode_eq_ignore_case(&p.key, dp) || unicode_eq_ignore_case(&p.id, dp))
                .map(|p| p.key.clone())
                .or_else(|| Some(dp.to_string()))
        })
        .or_else(|| (projects.len() == 1).then(|| projects[0].key.clone()));

    if let Some(ref key) = target_project_key {
        if let Ok(schema) = backend.project_schema(key) {
            upsert_schema_entry(&mut schemas, now, schema);
        }
    } else if projects.len() > 1
        && let Ok(schema) = backend.project_schema(&projects[0].key)
        && schema.is_project_independent
    {
        upsert_schema_entry(&mut schemas, now, schema);
    }

    let labels = backend
        .list_labels(target_project_key.as_deref())
        .unwrap_or_default();

    let link_types = backend
        .as_graph()
        .and_then(|g| g.list_link_types().ok())
        .unwrap_or_default();

    let docs: Vec<DocRef> = backend
        .as_knowledge()
        .and_then(|kb| {
            kb.list_docs(target_project_key.as_deref(), PageReq::new(50))
                .ok()
        })
        .map(|page| {
            page.items
                .into_iter()
                .map(|d| DocRef {
                    id: d.id,
                    key: d.key,
                    title: Some(d.title),
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(CacheSnapshot {
        version: CACHE_VERSION,
        updated_at: now,
        backend: backend_name.to_string(),
        base_url: base_url.to_string(),
        scope: scope.to_string(),
        default_project: default_project.map(str::to_string),
        current_user,
        projects,
        schemas,
        labels,
        link_types,
        docs,
    })
}

/// Refresh `snapshot.json` from live backend reads.
///
/// Scopes `project_schema` fetching to `default_project` (or the single
/// accessible project on single-project instances) so large Jira instances with
/// 100+ projects do not suffer N+1 schema calls during refresh; multi-project
/// backends with `is_project_independent` schemas (such as GitHub/GitLab) still
/// cache their shared schema. Other projects populate opportunistically via
/// [`SchemaLookup`].
pub fn refresh_cache_snapshot(
    backend: &dyn Backend,
    cache: &dyn MetadataCachePort,
    backend_name: &str,
    base_url: &str,
    scope: &str,
    default_project: Option<&str>,
) -> DomainResult<CacheSnapshot> {
    // Preserve previously cached schemas for non-default projects when updating
    // an existing usable snapshot for the same instance.
    let existing_schemas: BTreeMap<String, CachedSchemaEntry> = match cache.load_snapshot() {
        Ok(SnapshotLoad::Usable(existing)) => existing.schemas,
        _ => BTreeMap::new(),
    };

    let snapshot = fetch_live_snapshot(
        backend,
        backend_name,
        base_url,
        scope,
        default_project,
        existing_schemas,
    )?;

    cache.save_snapshot(&snapshot, true)?;
    Ok(snapshot)
}

/// Parse a human duration string such as `"30m"`, `"24h"`, `"7d"`, `"2w"`, or `"60s"`.
pub fn parse_duration_str(input: &str) -> DomainResult<Duration> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DomainError::InvalidInput(
            "duration cannot be empty (expected e.g. '30m', '24h', '7d', '2w')".to_string(),
        ));
    }
    let (digits, unit) = trimmed.split_at(
        trimmed
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(trimmed.len()),
    );
    let amount: i64 = digits.parse().map_err(|_| {
        DomainError::InvalidInput(format!(
            "invalid duration '{input}' (expected e.g. '30m', '24h', '7d', '2w')"
        ))
    })?;
    let unit = unit.trim().to_ascii_lowercase();
    let duration = match unit.as_str() {
        "s" | "sec" | "secs" => Duration::try_seconds(amount),
        "m" | "min" | "mins" => Duration::try_minutes(amount),
        "h" | "hr" | "hrs" => Duration::try_hours(amount),
        "d" | "day" | "days" => Duration::try_days(amount),
        "w" | "wk" | "wks" | "week" | "weeks" => Duration::try_weeks(amount),
        "" => {
            return Err(DomainError::InvalidInput(format!(
                "missing duration unit in '{input}' (use s, m, h, d, or w)"
            )));
        }
        _ => {
            return Err(DomainError::InvalidInput(format!(
                "unknown duration unit in '{input}' (use s, m, h, d, or w)"
            )));
        }
    };
    duration.ok_or_else(|| {
        DomainError::InvalidInput(format!("duration '{input}' overflows supported range"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_str_supports_common_units_and_rejects_bad_inputs() {
        assert_eq!(parse_duration_str("45s").unwrap(), Duration::seconds(45));
        assert_eq!(parse_duration_str("30m").unwrap(), Duration::minutes(30));
        assert_eq!(parse_duration_str("24h").unwrap(), Duration::hours(24));
        assert_eq!(parse_duration_str("7d").unwrap(), Duration::days(7));
        assert_eq!(parse_duration_str("10w").unwrap(), Duration::weeks(10));
        assert!(parse_duration_str("").is_err());
        assert!(parse_duration_str("10").is_err());
        assert!(parse_duration_str("9999999999999d").is_err());
        assert!(parse_duration_str("10x").is_err());
    }
}
