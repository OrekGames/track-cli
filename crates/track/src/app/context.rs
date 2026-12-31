//! Context pack & offline `track prime` application service.
//!
//! [`ContextPackService::build_prime_offline`] reads ONLY `snapshot.json` and
//! `runtime.json` without ever constructing an HTTP client or touching TLS,
//! preserving sub-2ms hook latency and 4-state `SnapshotLoad` diagnostics.

use super::search::merge_templates;
use super::{AppContext, DEFAULT_CACHE_STALE_HOURS, fetch_live_snapshot, refresh_cache_snapshot};
use crate::domain::*;
use crate::ports::*;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use std::collections::BTreeMap;

/// Default maximum enum values shown per field in `track prime`.
pub const DEFAULT_PRIME_MAX_VALUES: usize = 12;

/// Options for building a compact `track prime` briefing.
#[derive(Debug, Clone)]
pub struct PrimeOpts {
    pub project: Option<String>,
    pub max_values: usize,
}

impl Default for PrimeOpts {
    fn default() -> Self {
        Self {
            project: None,
            max_values: DEFAULT_PRIME_MAX_VALUES,
        }
    }
}

/// Diagnostic state of the local cache snapshot during `track prime`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PrimeCacheStatus {
    Usable,
    Stale { age_seconds: i64 },
    ScopeMismatch { found_backend: String },
    IncompatibleVersion,
    Missing,
}

/// Compact per-project summary rendered by `track prime`.
#[derive(Debug, Clone, Serialize)]
pub struct PrimeProjectSummary {
    pub id: String,
    pub key: String,
    pub name: String,
    pub status_field_name: String,
    pub states: Vec<StatusSchemaDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub priorities: Vec<Priority>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldSchemaDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignable_users: Vec<ActorRef>,
    #[serde(default)]
    pub truncated_values: usize,
}

/// Offline briefing payload returned by `ContextPackService::build_prime_offline`.
#[derive(Debug, Clone, Serialize)]
pub struct PrimeContext {
    pub backend: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_user: Option<ActorRef>,
    pub cache_status: PrimeCacheStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_updated_at: Option<DateTime<Utc>>,
    pub projects: Vec<PrimeProjectSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<LabelRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_types: Vec<LinkTypeDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<WorkflowQueryDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_items: Vec<RecentItemEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Options for `track context`.
#[derive(Debug, Clone)]
pub struct ContextOpts {
    pub project: Option<String>,
    pub refresh: bool,
    pub include_issues: bool,
    pub issue_limit: usize,
}

impl Default for ContextOpts {
    fn default() -> Self {
        Self {
            project: None,
            refresh: false,
            include_issues: false,
            issue_limit: 20,
        }
    }
}

/// Full aggregated JSON/text context returned by `track context`.
#[derive(Debug, Clone, Serialize)]
pub struct AggregatedContext {
    pub generated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_updated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_age_seconds: Option<i64>,
    pub stale: bool,
    pub backend: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_user: Option<ActorRef>,
    pub projects: Vec<Project>,
    pub schemas: BTreeMap<String, ProjectSchema>,
    pub labels: Vec<LabelRef>,
    pub link_types: Vec<LinkTypeDef>,
    pub query_templates: Vec<WorkflowQueryDef>,
    pub recent_items: Vec<RecentItemEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<DocRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<WorkItem>>,
}

/// Service constructing offline `track prime` briefings and live-capable `track context` packs.
pub struct ContextPackService<'a> {
    ctx: &'a AppContext<'a>,
}

impl<'a> ContextPackService<'a> {
    pub fn new(ctx: &'a AppContext<'a>) -> Self {
        Self { ctx }
    }

    /// Build a `track prime` briefing strictly from local disk/memory cache
    /// (zero network or TLS initialization).
    pub fn build_prime_offline(
        cache: &dyn MetadataCachePort,
        backend_name: &str,
        base_url: &str,
        default_project: Option<&str>,
        workflow_pack: Option<&[WorkflowQueryDef]>,
        opts: &PrimeOpts,
    ) -> PrimeContext {
        Self::build_prime_offline_with_ttl(
            cache,
            backend_name,
            base_url,
            default_project,
            workflow_pack,
            opts,
            Duration::hours(DEFAULT_CACHE_STALE_HOURS),
        )
    }

    fn build_prime_offline_with_ttl(
        cache: &dyn MetadataCachePort,
        backend_name: &str,
        base_url: &str,
        default_project: Option<&str>,
        workflow_pack: Option<&[WorkflowQueryDef]>,
        opts: &PrimeOpts,
        stale_after: Duration,
    ) -> PrimeContext {
        let now = Utc::now();
        let focus_project = opts.project.as_deref().or(default_project);

        let load = cache.load_snapshot().unwrap_or(SnapshotLoad::Missing);
        let load_recent = |project_filter: Option<&str>| -> Vec<RecentItemEntry> {
            cache
                .load_runtime()
                .ok()
                .flatten()
                .map(|rt| {
                    let mut items = rt.recent_items;
                    if let Some(proj) = project_filter {
                        items.retain(|r| unicode_eq_ignore_case(&r.project_key, proj));
                    }
                    items
                })
                .unwrap_or_default()
        };

        match load {
            SnapshotLoad::Usable(mut snap) => {
                let age = now.signed_duration_since(snap.updated_at);
                let cache_status = if age > stale_after {
                    PrimeCacheStatus::Stale {
                        age_seconds: age.num_seconds(),
                    }
                } else {
                    PrimeCacheStatus::Usable
                };

                let resolved_focus = focus_project.map(|fp| {
                    snap.find_project(fp)
                        .map(|p| p.key.clone())
                        .unwrap_or_else(|| fp.to_string())
                });
                let templates = merge_templates(
                    backend_name,
                    workflow_pack,
                    Some(&snap),
                    resolved_focus.as_deref(),
                );
                let recent_items = load_recent(resolved_focus.as_deref());

                let mut projects = Vec::with_capacity(snap.projects.len());
                for p in snap.projects {
                    if let Some(filter_proj) = opts.project.as_deref()
                        && !unicode_eq_ignore_case(&p.key, filter_proj)
                        && !unicode_eq_ignore_case(&p.id, filter_proj)
                    {
                        continue;
                    }
                    let schema = take_schema(&mut snap.schemas, &p.key);
                    projects.push(consume_project_summary(p, schema, opts.max_values));
                }

                PrimeContext {
                    backend: snap.backend,
                    base_url: snap.base_url,
                    default_project: default_project.map(str::to_string).or(snap.default_project),
                    current_user: snap.current_user,
                    cache_status,
                    cache_updated_at: Some(snap.updated_at),
                    projects,
                    labels: snap.labels,
                    link_types: snap.link_types,
                    templates,
                    recent_items,
                    warnings: Vec::new(),
                }
            }
            SnapshotLoad::ScopeMismatch { found_backend } => PrimeContext {
                backend: backend_name.to_string(),
                base_url: base_url.to_string(),
                default_project: default_project.map(str::to_string),
                current_user: None,
                cache_status: PrimeCacheStatus::ScopeMismatch { found_backend },
                cache_updated_at: None,
                projects: Vec::new(),
                labels: Vec::new(),
                link_types: Vec::new(),
                templates: merge_templates(backend_name, workflow_pack, None, None),
                recent_items: Vec::new(),
                warnings: Vec::new(),
            },
            SnapshotLoad::IncompatibleVersion => PrimeContext {
                backend: backend_name.to_string(),
                base_url: base_url.to_string(),
                default_project: default_project.map(str::to_string),
                current_user: None,
                cache_status: PrimeCacheStatus::IncompatibleVersion,
                cache_updated_at: None,
                projects: Vec::new(),
                labels: Vec::new(),
                link_types: Vec::new(),
                templates: merge_templates(backend_name, workflow_pack, None, None),
                recent_items: Vec::new(),
                warnings: Vec::new(),
            },
            SnapshotLoad::Missing => PrimeContext {
                backend: backend_name.to_string(),
                base_url: base_url.to_string(),
                default_project: default_project.map(str::to_string),
                current_user: None,
                cache_status: PrimeCacheStatus::Missing,
                cache_updated_at: None,
                projects: Vec::new(),
                labels: Vec::new(),
                link_types: Vec::new(),
                templates: merge_templates(backend_name, workflow_pack, None, None),
                recent_items: load_recent(focus_project),
                warnings: Vec::new(),
            },
        }
    }

    /// Build a `track prime` briefing using the active [`AppContext`].
    pub fn build_prime(&self, opts: &PrimeOpts) -> PrimeContext {
        Self::build_prime_offline_with_ttl(
            self.ctx.cache,
            &self.ctx.backend_name,
            &self.ctx.base_url,
            self.ctx.default_project.as_deref(),
            self.ctx.workflow_pack.as_deref(),
            opts,
            self.ctx.schema_ttl,
        )
    }

    /// Build a full aggregated context pack (optionally refreshing `snapshot.json`
    /// and fetching unresolved work items via portable `FilterSpec`).
    pub fn build_aggregated_context(&self, opts: &ContextOpts) -> DomainResult<AggregatedContext> {
        let now = Utc::now();
        let stale_after = self.ctx.schema_ttl;
        let focus_project = opts
            .project
            .as_deref()
            .or(self.ctx.default_project.as_deref());

        let snapshot = if !self.ctx.use_cache {
            fetch_live_snapshot(
                self.ctx.backend,
                &self.ctx.backend_name,
                &self.ctx.base_url,
                &self.ctx.scope,
                focus_project,
                BTreeMap::new(),
            )?
        } else if opts.refresh {
            refresh_cache_snapshot(
                self.ctx.backend,
                self.ctx.cache,
                &self.ctx.backend_name,
                &self.ctx.base_url,
                &self.ctx.scope,
                focus_project,
            )?
        } else {
            match self.ctx.cache.load_snapshot()? {
                SnapshotLoad::Usable(snap) if !snap.projects.is_empty() => snap,
                _ => refresh_cache_snapshot(
                    self.ctx.backend,
                    self.ctx.cache,
                    &self.ctx.backend_name,
                    &self.ctx.base_url,
                    &self.ctx.scope,
                    focus_project,
                )?,
            }
        };

        let age = now.signed_duration_since(snapshot.updated_at);
        let stale = age > stale_after;

        let resolved_opt_project: Option<String> = opts.project.as_deref().map(|proj| {
            snapshot
                .find_project(proj)
                .map(|p| p.key.clone())
                .unwrap_or_else(|| proj.to_string())
        });
        let resolved_focus: Option<String> = resolved_opt_project.clone().or_else(|| {
            self.ctx.default_project.as_deref().map(|dp| {
                snapshot
                    .find_project(dp)
                    .map(|p| p.key.clone())
                    .unwrap_or_else(|| dp.to_string())
            })
        });

        let query_templates = merge_templates(
            &self.ctx.backend.capabilities().backend_kind,
            self.ctx.workflow_pack.as_deref(),
            Some(&snapshot),
            resolved_focus.as_deref(),
        );

        let mut projects = snapshot.projects;
        let mut schemas: BTreeMap<String, ProjectSchema> = snapshot
            .schemas
            .into_iter()
            .map(|(k, v)| (k, v.schema))
            .collect();

        let mut recent_items = if self.ctx.use_cache {
            self.ctx
                .cache
                .load_runtime()
                .ok()
                .flatten()
                .map(|rt| rt.recent_items)
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        if let Some(ref canonical_proj) = resolved_opt_project {
            projects.retain(|p| {
                unicode_eq_ignore_case(&p.key, canonical_proj)
                    || opts
                        .project
                        .as_deref()
                        .is_some_and(|raw| unicode_eq_ignore_case(&p.id, raw))
            });
            schemas.retain(|k, s| {
                unicode_eq_ignore_case(k, canonical_proj) || s.is_project_independent
            });
            recent_items.retain(|r| unicode_eq_ignore_case(&r.project_key, canonical_proj));
        }

        let items = if opts.include_issues {
            let query = QueryInput::Filter(Box::new(FilterSpec {
                project: resolved_focus.clone(),
                stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
                ..Default::default()
            }));
            let limit = if opts.issue_limit == 0 {
                20
            } else {
                opts.issue_limit
            };
            Some(
                self.ctx
                    .backend
                    .search_items(&query, PageReq::new(limit))?
                    .items,
            )
        } else {
            None
        };

        Ok(AggregatedContext {
            generated_at: now,
            cache_updated_at: Some(snapshot.updated_at),
            cache_age_seconds: Some(age.num_seconds()),
            stale,
            backend: snapshot.backend,
            base_url: snapshot.base_url,
            default_project: self
                .ctx
                .default_project
                .clone()
                .or(snapshot.default_project),
            current_user: snapshot.current_user,
            projects,
            schemas,
            labels: snapshot.labels,
            link_types: snapshot.link_types,
            query_templates,
            recent_items,
            docs: snapshot.docs,
            items,
        })
    }
}

fn take_schema(
    schemas: &mut BTreeMap<String, CachedSchemaEntry>,
    project_key: &str,
) -> Option<ProjectSchema> {
    if let Some(entry) = schemas.get(project_key) {
        return if entry.schema.is_project_independent {
            Some(entry.schema.clone())
        } else {
            schemas.remove(project_key).map(|e| e.schema)
        };
    }
    let matched_key = schemas
        .keys()
        .find(|k| unicode_eq_ignore_case(k, project_key))
        .cloned()
        .or_else(|| {
            schemas
                .iter()
                .find(|(_, entry)| entry.schema.is_project_independent)
                .map(|(k, _)| k.clone())
        })?;
    if schemas
        .get(&matched_key)
        .is_some_and(|e| e.schema.is_project_independent)
    {
        schemas.get(&matched_key).map(|e| e.schema.clone())
    } else {
        schemas.remove(&matched_key).map(|e| e.schema)
    }
}

fn consume_project_summary(
    project: Project,
    schema: Option<ProjectSchema>,
    max_values: usize,
) -> PrimeProjectSummary {
    let Some(mut s) = schema else {
        return PrimeProjectSummary {
            id: project.id,
            key: project.key,
            name: project.name,
            status_field_name: "Status".to_string(),
            states: Vec::new(),
            priorities: Vec::new(),
            kinds: Vec::new(),
            fields: Vec::new(),
            assignable_users: Vec::new(),
            truncated_values: 0,
        };
    };

    let mut truncated = 0usize;
    for field in &mut s.fields {
        if field.allowed_values.len() > max_values {
            truncated += field.allowed_values.len() - max_values;
            field.allowed_values.truncate(max_values);
            field.values_exhaustive = false;
        }
    }

    PrimeProjectSummary {
        id: project.id,
        key: project.key,
        name: project.name,
        status_field_name: s.status_field_name,
        states: s.states,
        priorities: s.priorities,
        kinds: s.kinds.into_iter().map(|k| k.name).collect(),
        fields: s.fields,
        assignable_users: s.assignable_users,
        truncated_values: truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;

    #[test]
    fn prime_offline_distinguishes_missing_and_scope_mismatch_without_duplicate_warnings() {
        let missing_cache = InMemoryMetadataCache::new("jira", "https://a.atlassian.net");
        let prime_missing = ContextPackService::build_prime_offline(
            &missing_cache,
            "jira",
            "https://a.atlassian.net",
            Some("PROJ"),
            None,
            &PrimeOpts::default(),
        );
        assert_eq!(prime_missing.cache_status, PrimeCacheStatus::Missing);
        assert!(prime_missing.warnings.is_empty());

        // Pre-existing snapshot on disk for another backend/scope -> triggers ScopeMismatch diagnostic
        let dir = tempfile::tempdir().unwrap();
        let foreign_cache = crate::adapters::cache_fs::FsMetadataCache::from_dir(
            dir.path(),
            "youtrack",
            "https://other.yt.com",
        );
        foreign_cache
            .save_snapshot(
                &CacheSnapshot {
                    version: CACHE_VERSION,
                    updated_at: Utc::now(),
                    backend: "youtrack".into(),
                    base_url: "https://other.yt.com".into(),
                    scope: "https://other.yt.com".into(),
                    default_project: None,
                    current_user: None,
                    projects: vec![],
                    schemas: BTreeMap::new(),
                    labels: vec![],
                    link_types: vec![],
                    docs: vec![],
                },
                false,
            )
            .unwrap();
        let jira_cache = crate::adapters::cache_fs::FsMetadataCache::from_dir(
            dir.path(),
            "jira",
            "https://a.atlassian.net",
        );
        let prime_mismatch = ContextPackService::build_prime_offline(
            &jira_cache,
            "jira",
            "https://a.atlassian.net",
            Some("PROJ"),
            None,
            &PrimeOpts::default(),
        );
        assert_eq!(
            prime_mismatch.cache_status,
            PrimeCacheStatus::ScopeMismatch {
                found_backend: "youtrack".into()
            }
        );
        assert!(prime_mismatch.warnings.is_empty());
    }

    #[test]
    fn prime_truncates_max_values_zero_and_marks_non_exhaustive() {
        let project = Project {
            id: "1".into(),
            key: "PROJ".into(),
            name: "Core".into(),
            description: None,
        };
        let schema = ProjectSchema {
            project_key: "PROJ".into(),
            is_project_independent: false,
            exhaustive_fields: true,
            status_field_name: "Status".into(),
            states: vec![],
            priorities: vec![],
            kinds: vec![],
            fields: vec![FieldSchemaDef {
                id: "f1".into(),
                name: "Severity".into(),
                aliases: vec![],
                value_type: FieldValueType::SingleEnum,
                required_on_create: false,
                read_only_hint: None,
                allowed_values: vec!["Low".into(), "High".into()],
                values_exhaustive: true,
            }],
            assignable_users: vec![],
            server_templates: vec![],
        };

        let summary = consume_project_summary(project, Some(schema), 0);
        assert_eq!(summary.truncated_values, 2);
        assert!(summary.fields[0].allowed_values.is_empty());
        assert!(!summary.fields[0].values_exhaustive);
    }

    #[test]
    fn take_schema_clones_project_independent_schema_across_repos() {
        let mut schemas = BTreeMap::from([(
            "org/repo-a".to_string(),
            CachedSchemaEntry {
                fetched_at: Utc::now(),
                schema: ProjectSchema {
                    project_key: "org/repo-a".into(),
                    is_project_independent: true,
                    exhaustive_fields: true,
                    status_field_name: "State".into(),
                    states: vec![],
                    priorities: vec![],
                    kinds: vec![],
                    fields: vec![],
                    assignable_users: vec![],
                    server_templates: vec![],
                },
            },
        )]);

        assert!(take_schema(&mut schemas, "org/repo-a").is_some());
        assert!(take_schema(&mut schemas, "org/repo-b").is_some());
        assert_eq!(schemas.len(), 1);
    }
}
