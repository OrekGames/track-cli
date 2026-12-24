//! Transport-free, stdout-free application services composing [`crate::domain`]
//! models and [`crate::ports`] driven ports.
//!
//! Zero process globals (`OnceLock` / `AtomicBool` / `RefCell`) live here: every
//! service borrows an immutable [`AppContext`] and returns typed domain values.

pub mod context;
pub mod doctor;
pub mod items;
pub mod lookup;
pub mod plan;
pub mod search;

pub use context::{
    AggregatedContext, ContextOpts, ContextPackService, PrimeCacheStatus, PrimeContext, PrimeOpts,
    PrimeProjectSummary,
};
pub use doctor::{BackendDiagnostic, CheckResult, CheckStatus, DiagnosticOpts, DiagnosticService};
pub use items::{
    BatchItemError, BatchItemOutcome, BatchSummary, ExecMode, IncludeMask, IncludeWarning,
    InspectError, InspectItem, InspectOutcome, InspectReport, InspectSelector,
    InspectStreamSummary, MutationReceipt, TransitionDraft, WorkItemDraft, WorkItemPatchDraft,
    WorkItemService, WorkItemView,
};
pub use lookup::SchemaLookup;
pub use plan::{PlanApplyService, PlanExecOpts};
pub use search::{PagingMode, SearchResultPage, SearchService};

use crate::domain::*;
use crate::ports::*;
use chrono::{Duration, Utc};
use std::collections::BTreeMap;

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
        match self.cache.load_snapshot() {
            Ok(SnapshotLoad::Usable(snap)) => snap.projects.into_iter().map(|p| p.key).collect(),
            _ => Vec::new(),
        }
    }
}

/// Refresh `snapshot.json` from live backend reads.
///
/// Scopes `project_schema` fetching to `default_project` (or the single
/// accessible project on single-project instances) so large Jira instances with
/// 100+ projects do not suffer N+1 schema calls during refresh; other projects
/// populate opportunistically via [`SchemaLookup`].
pub fn refresh_cache_snapshot(
    backend: &dyn Backend,
    cache: &dyn MetadataCachePort,
    backend_name: &str,
    base_url: &str,
    scope: &str,
    default_project: Option<&str>,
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

    // Preserve previously cached schemas for non-default projects when updating
    // an existing usable snapshot for the same instance.
    let mut schemas: BTreeMap<String, CachedSchemaEntry> = match cache.load_snapshot() {
        Ok(SnapshotLoad::Usable(existing)) => existing.schemas,
        _ => BTreeMap::new(),
    };

    if let Some(ref key) = target_project_key
        && let Ok(schema) = backend.project_schema(key)
    {
        schemas.insert(
            schema.project_key.clone(),
            CachedSchemaEntry {
                fetched_at: now,
                schema,
                template_counts: BTreeMap::new(),
            },
        );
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

    let snapshot = CacheSnapshot {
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
    };

    cache.save_snapshot(&snapshot, true)?;
    Ok(snapshot)
}

/// Parse a human duration string such as `"30m"`, `"24h"`, `"7d"`, or `"60s"`.
pub fn parse_duration_str(input: &str) -> DomainResult<Duration> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DomainError::InvalidInput(
            "duration cannot be empty (expected e.g. '30m', '24h', '7d')".to_string(),
        ));
    }
    let (digits, unit) = trimmed.split_at(
        trimmed
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(trimmed.len()),
    );
    let amount: i64 = digits.parse().map_err(|_| {
        DomainError::InvalidInput(format!(
            "invalid duration '{input}' (expected e.g. '30m', '24h', '7d')"
        ))
    })?;
    match unit.trim().to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" => Ok(Duration::seconds(amount)),
        "m" | "min" | "mins" => Ok(Duration::minutes(amount)),
        "h" | "hr" | "hrs" | "" => Ok(Duration::hours(amount)),
        "d" | "day" | "days" => Ok(Duration::days(amount)),
        _ => Err(DomainError::InvalidInput(format!(
            "unknown duration unit in '{input}' (use s, m, h, or d)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_str_supports_common_units() {
        assert_eq!(parse_duration_str("45s").unwrap(), Duration::seconds(45));
        assert_eq!(parse_duration_str("30m").unwrap(), Duration::minutes(30));
        assert_eq!(parse_duration_str("24h").unwrap(), Duration::hours(24));
        assert_eq!(parse_duration_str("7d").unwrap(), Duration::days(7));
        assert!(parse_duration_str("").is_err());
        assert!(parse_duration_str("10w").is_err());
    }
}
