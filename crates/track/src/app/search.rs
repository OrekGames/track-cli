//! Search service: workflow template precedence, `FilterCaps` fail-fast
//! validation, and cursor/offset/capped pagination.

use super::AppContext;
use crate::adapters::http::{RawPage, fetch_cursor_pages, fetch_window};
use crate::domain::*;
use crate::ports::*;
use chrono::{Duration, Utc};

/// Pagination strategy requested by a search or inspect caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PagingMode {
    /// Single cursor-based page request (`--limit`, `--cursor`).
    Single(PageReq),
    /// Offset window emulated over native cursor pages (`--limit`, `--skip`).
    Offset { limit: usize, skip: usize },
    /// Fetch all matching pages up to `max_results` (`--all`).
    All { max_results: usize },
}

/// Paginated search output returned by [`SearchService::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResultPage {
    pub items: Vec<WorkItem>,
    pub next_cursor: Option<String>,
    pub total: Option<u64>,
    pub capped_at: Option<usize>,
}

/// Universal portable `FilterSpec` built-in templates (lowest precedence).
pub fn builtin_templates() -> Vec<WorkflowQueryDef> {
    SearchService::builtin_templates()
}

/// Stateless search and workflow-template service.
pub struct SearchService<'a> {
    ctx: &'a AppContext<'a>,
}

impl<'a> SearchService<'a> {
    pub fn new(ctx: &'a AppContext<'a>) -> Self {
        Self { ctx }
    }

    /// Universal portable `FilterSpec` built-in templates (lowest precedence).
    pub fn builtin_templates() -> Vec<WorkflowQueryDef> {
        vec![
            WorkflowQueryDef {
                name: "unresolved".into(),
                description: "Open / unresolved work items".into(),
                query: QueryInput::Filter(Box::new(FilterSpec {
                    stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
                    ..Default::default()
                })),
            },
            WorkflowQueryDef {
                name: "in_progress".into(),
                description: "Work items currently in progress".into(),
                query: QueryInput::Filter(Box::new(FilterSpec {
                    stages_in: vec![StageCategory::InProgress],
                    ..Default::default()
                })),
            },
            WorkflowQueryDef {
                name: "my_issues".into(),
                description: "Unresolved work items assigned to the current user".into(),
                query: QueryInput::Filter(Box::new(FilterSpec {
                    assignee: Some(AssigneeFilter::Me),
                    stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
                    ..Default::default()
                })),
            },
            WorkflowQueryDef {
                name: "high_priority".into(),
                description: "Unresolved urgent or high priority work items".into(),
                query: QueryInput::Filter(Box::new(FilterSpec {
                    priorities_in: vec![PriorityLevel::Urgent, PriorityLevel::High],
                    stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
                    ..Default::default()
                })),
            },
            WorkflowQueryDef {
                name: "bugs".into(),
                description: "Unresolved bug work items".into(),
                query: QueryInput::Filter(Box::new(FilterSpec {
                    kinds_in: vec!["Bug".into()],
                    stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
                    ..Default::default()
                })),
            },
            WorkflowQueryDef {
                name: "recent".into(),
                description: "Work items updated in the last 7 days".into(),
                query: QueryInput::Filter(Box::new(FilterSpec {
                    updated_since: Some(Utc::now() - Duration::days(7)),
                    sort: Some(SortOrder::UpdatedDesc),
                    ..Default::default()
                })),
            },
        ]
    }

    /// Effective merged query templates in precedence order:
    /// 1. Repo/user `[workflow_pack]`
    /// 2. Cached `ProjectSchema.server_templates` for `project`
    /// 3. Universal canonical `FilterSpec` built-ins
    pub fn list_templates(&self, project: Option<&str>) -> Vec<WorkflowQueryDef> {
        let mut merged: Vec<WorkflowQueryDef> = Vec::new();
        let mut push_unique = |defs: Vec<WorkflowQueryDef>| {
            for def in defs {
                if !merged
                    .iter()
                    .any(|existing| unicode_eq_ignore_case(&existing.name, &def.name))
                {
                    merged.push(def);
                }
            }
        };

        if let Some(ref pack) = self.ctx.workflow_pack {
            push_unique(pack.clone());
        }

        let target_project = project.or(self.ctx.default_project.as_deref());
        if let Ok(SnapshotLoad::Usable(snap)) = self.ctx.cache.load_snapshot()
            && let Some(proj) = target_project
            && let Some(entry) = snap.find_schema(proj)
        {
            push_unique(entry.schema.server_templates.clone());
        }

        push_unique(Self::builtin_templates());
        merged
    }

    /// Resolve a CLI/service search specification into a [`QueryInput`].
    pub fn resolve_query(
        &self,
        raw: Option<&str>,
        template: Option<&str>,
        filter_flags: Option<FilterSpec>,
        project: Option<&str>,
    ) -> DomainResult<QueryInput> {
        let effective_project = project
            .or(self.ctx.default_project.as_deref())
            .map(str::to_string);

        if let Some(tpl_name) = template {
            let templates = self.list_templates(effective_project.as_deref());
            let found = templates
                .into_iter()
                .find(|t| unicode_eq_ignore_case(&t.name, tpl_name))
                .ok_or_else(|| {
                    DomainError::NotFound(format!("Unknown query template '{tpl_name}'"))
                })?;

            return Ok(attach_project_and_adapt(
                found.query,
                effective_project,
                &self.ctx.backend.capabilities().filter,
            ));
        }

        if let Some(mut spec) = filter_flags {
            if spec.project.is_none() {
                spec.project = effective_project;
            }
            if let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty())
                && spec.text.is_none()
            {
                spec.text = Some(text.to_string());
            }
            return Ok(QueryInput::Filter(Box::new(spec)));
        }

        if let Some(raw_query) = raw.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(QueryInput::Native {
                query: raw_query.to_string(),
                project: effective_project,
            });
        }

        // Default empty search: portable FilterSpec scoped to effective project.
        Ok(QueryInput::Filter(Box::new(FilterSpec {
            project: effective_project,
            ..Default::default()
        })))
    }

    /// Validate that every populated predicate in `spec` is natively supported
    /// by the active backend's [`FilterCaps`].
    pub fn validate_filter_caps(&self, spec: &FilterSpec) -> DomainResult<()> {
        validate_filter_against_caps(spec, &self.ctx.backend.capabilities().filter)
    }

    /// Execute a query using the requested [`PagingMode`].
    pub fn search(&self, query: &QueryInput, paging: PagingMode) -> DomainResult<SearchResultPage> {
        if let QueryInput::Filter(spec) = query {
            self.validate_filter_caps(spec)?;
        }

        match paging {
            PagingMode::Single(req) => {
                let page = self.ctx.backend.search_items(query, req)?;
                Ok(SearchResultPage {
                    items: page.items,
                    next_cursor: page.next_cursor,
                    total: page.total,
                    capped_at: None,
                })
            }
            PagingMode::Offset { limit, skip } => {
                if limit == 0 {
                    return Ok(SearchResultPage {
                        items: Vec::new(),
                        next_cursor: None,
                        total: None,
                        capped_at: None,
                    });
                }
                if skip == 0 {
                    let page = self.ctx.backend.search_items(query, PageReq::new(limit))?;
                    return Ok(SearchResultPage {
                        items: page.items,
                        next_cursor: page.next_cursor,
                        total: page.total,
                        capped_at: None,
                    });
                }

                let mut cursor: Option<String> = None;
                let mut total: Option<u64> = None;
                let items = fetch_window(limit, skip, |need| {
                    let page = self.ctx.backend.search_items(
                        query,
                        PageReq::new(need.min(100)).with_cursor(cursor.clone()),
                    )?;
                    if total.is_none() {
                        total = page.total;
                    }
                    cursor = page.next_cursor.clone();
                    let last = page.next_cursor.is_none() || page.items.is_empty();
                    Ok(RawPage {
                        items: page.items,
                        last,
                    })
                })?;

                Ok(SearchResultPage {
                    items,
                    next_cursor: cursor,
                    total,
                    capped_at: None,
                })
            }
            PagingMode::All { max_results } => {
                let mut total: Option<u64> = None;
                let capped = fetch_cursor_pages(max_results, |cursor, need| {
                    let page = self.ctx.backend.search_items(
                        query,
                        PageReq::new(need.min(100)).with_cursor(cursor.map(str::to_string)),
                    )?;
                    if total.is_none() {
                        total = page.total;
                    }
                    Ok((page.items, page.next_cursor))
                })?;
                let capped_at = capped.capped.then_some(capped.items.len());
                Ok(SearchResultPage {
                    items: capped.items,
                    next_cursor: None,
                    total,
                    capped_at,
                })
            }
        }
    }

    /// Count matching items via [`CorePort::count_items`] after validating filter caps.
    pub fn count(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        if let QueryInput::Filter(spec) = query {
            self.validate_filter_caps(spec)?;
        }
        self.ctx.backend.count_items(query)
    }
}

/// Validate a [`FilterSpec`] against a backend's [`FilterCaps`], failing fast
/// with [`DomainError::UnsupportedFilter`] when an unsupported predicate is set.
pub fn validate_filter_against_caps(spec: &FilterSpec, caps: &FilterCaps) -> DomainResult<()> {
    if spec.is_ready.is_some() && !caps.ready_dag {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support 'is_ready' dependency-DAG filtering".into(),
        ));
    }
    if (!spec.stages_in.is_empty() || !spec.stages_not_in.is_empty()) && !caps.stages {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support stage filtering".into(),
        ));
    }
    if !spec.statuses_in.is_empty() && !caps.statuses {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support status filtering".into(),
        ));
    }
    if !spec.priorities_in.is_empty() && !caps.priorities {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support priority filtering".into(),
        ));
    }
    if !spec.kinds_in.is_empty() && !caps.kinds {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support kind/type filtering".into(),
        ));
    }
    if spec.assignee.is_some() && !caps.assignee {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support assignee filtering".into(),
        ));
    }
    if (!spec.labels_all.is_empty() || !spec.labels_any.is_empty()) && !caps.labels {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support label filtering".into(),
        ));
    }
    if spec.milestone.is_some() && !caps.milestone {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support milestone filtering".into(),
        ));
    }
    if spec.parent_key.is_some() && !caps.parent_key {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support parent_key filtering".into(),
        ));
    }
    if spec.text.is_some() && !caps.text {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support text search filtering".into(),
        ));
    }
    if spec.updated_since.is_some() && !caps.updated_since {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support updated_since filtering".into(),
        ));
    }
    Ok(())
}

/// Attach a default project to a template query and adapt built-in `bugs` from
/// `kinds_in: ["Bug"]` to `labels_any: ["bug"]` on backends without `kinds` support
/// (such as GitHub or Linear).
fn attach_project_and_adapt(
    query: QueryInput,
    project: Option<String>,
    caps: &FilterCaps,
) -> QueryInput {
    match query {
        QueryInput::Filter(mut spec) => {
            if spec.project.is_none() {
                spec.project = project;
            }
            if !caps.kinds && caps.labels && spec.kinds_in == ["Bug"] {
                spec.kinds_in.clear();
                spec.labels_any.push("bug".into());
            }
            QueryInput::Filter(spec)
        }
        QueryInput::Native {
            query: raw,
            project: existing,
        } => {
            let eff_project = existing.or(project);
            let expanded = expand_project_placeholder(&raw, eff_project.as_deref());
            QueryInput::Native {
                query: expanded,
                project: eff_project,
            }
        }
    }
}

fn expand_project_placeholder(raw: &str, project: Option<&str>) -> String {
    if !raw.contains("{PROJECT}") {
        return raw.to_string();
    }
    match project {
        Some(proj) => raw.replace("{PROJECT}", proj),
        None => raw
            .replace("project: {PROJECT}", "")
            .replace("project = {PROJECT} AND ", "")
            .replace("project = {PROJECT}", "")
            .replace("{PROJECT}", "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;
    use crate::adapters::mock::MockBackend;
    use tempfile::TempDir;

    fn mock_dir_with_empty_search() -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        std::fs::write(dir.path().join("responses/items.json"), "[]").unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[[responses]]
method = "search_items"
file = "items.json"
"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn workflow_pack_overrides_builtin_template_and_caps_reject_ready_dag() {
        let dir = mock_dir_with_empty_search();
        let backend = MockBackend::new_without_logging(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");

        let custom = vec![WorkflowQueryDef {
            name: "unresolved".into(),
            description: "Custom team unresolved".into(),
            query: QueryInput::Native {
                query: "custom:unresolved".into(),
                project: None,
            },
        }];

        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test")
            .with_default_project(Some("PROJ".into()))
            .with_workflow_pack(Some(custom));

        let svc = ctx.search();
        let resolved = svc
            .resolve_query(None, Some("unresolved"), None, None)
            .unwrap();
        assert_eq!(
            resolved,
            QueryInput::Native {
                query: "custom:unresolved".into(),
                project: Some("PROJ".into()),
            }
        );

        let unsupported = QueryInput::Filter(Box::new(FilterSpec {
            is_ready: Some(true),
            ..Default::default()
        }));
        assert!(matches!(
            svc.search(&unsupported, PagingMode::Single(PageReq::new(10))),
            Err(DomainError::UnsupportedFilter(_))
        ));
    }
}
