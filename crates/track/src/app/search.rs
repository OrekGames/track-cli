//! Search service: workflow template precedence, `FilterCaps` fail-fast
//! validation, and cursor/offset/capped pagination.

use super::AppContext;
use crate::domain::*;
use crate::ports::*;
use chrono::{Duration, Utc};
use std::collections::HashSet;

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

/// Workflow inputs available without constructing an authenticated client.
#[derive(Default)]
pub struct TemplateSources<'a> {
    pub pack: Option<&'a [WorkflowQueryDef]>,
    pub overrides: Vec<WorkflowQueryDef>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TemplateSource {
    Pack { shadows_builtin: bool },
    Server,
    Builtin,
}

impl<'a> TemplateSources<'a> {
    pub(crate) fn from_context(ctx: &'a AppContext<'_>) -> Self {
        Self {
            pack: ctx.workflow_pack.as_deref(),
            overrides: ctx.backend.template_overrides(),
        }
    }

    /// Preserve the order of portable defaults, appending any new names.
    fn builtins(self) -> Vec<WorkflowQueryDef> {
        let mut defaults = builtin_templates();
        let mut seen = HashSet::new();
        for def in self.overrides {
            if !seen.insert(case_key(&def.name)) {
                continue;
            }
            if let Some(slot) = defaults
                .iter_mut()
                .find(|d| unicode_eq_ignore_case(&d.name, &def.name))
            {
                *slot = def;
            } else {
                defaults.push(def);
            }
        }
        defaults
    }

    /// First definition wins within and across pack, cached server and default
    /// tiers. Retain the source for discovery and for built-in-only adaptation.
    pub(crate) fn entries(
        self,
        snap: Option<&CacheSnapshot>,
        project: Option<&str>,
    ) -> Vec<(WorkflowQueryDef, TemplateSource)> {
        let pack = self.pack.unwrap_or_default();
        let server = snap
            .and_then(|snap| {
                let selected = project.or(snap.default_project.as_deref())?;
                let key = snap
                    .find_project(selected)
                    .map_or(selected, |p| p.key.as_str());
                snap.find_schema(key)
            })
            .map_or(&[][..], |e| e.schema.server_templates.as_slice());
        let defaults = self.builtins();
        let mut seen = HashSet::new();
        pack.iter()
            .map(|def| {
                let shadows_builtin = defaults
                    .iter()
                    .any(|d| unicode_eq_ignore_case(&d.name, &def.name));
                (def, TemplateSource::Pack { shadows_builtin })
            })
            .chain(server.iter().map(|def| (def, TemplateSource::Server)))
            .chain(defaults.iter().map(|def| (def, TemplateSource::Builtin)))
            .filter(|(def, _)| seen.insert(case_key(&def.name)))
            .map(|(def, source)| (def.clone(), source))
            .collect()
    }

    pub(crate) fn definitions(
        self,
        snap: Option<&CacheSnapshot>,
        project: Option<&str>,
    ) -> Vec<WorkflowQueryDef> {
        self.entries(snap, project)
            .into_iter()
            .map(|(def, _)| def)
            .collect()
    }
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
    /// 3. Backend defaults and portable `FilterSpec` built-ins
    pub fn list_templates(&self, project: Option<&str>) -> Vec<WorkflowQueryDef> {
        TemplateSources::from_context(self.ctx).definitions(
            self.template_snapshot().as_ref(),
            project.or(self.ctx.default_project.as_deref()),
        )
    }

    fn template_snapshot(&self) -> Option<CacheSnapshot> {
        if self.ctx.use_cache
            && let Ok(SnapshotLoad::Usable(snapshot)) = self.ctx.cache.load_snapshot()
        {
            Some(snapshot)
        } else {
            None
        }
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
            .or_else(|| filter_flags.as_ref().and_then(|s| s.project.as_deref()))
            .or(self.ctx.default_project.as_deref())
            .map(str::to_string);
        let raw_text = raw.map(str::trim).filter(|s| !s.is_empty());

        if let Some(tpl_name) = template {
            let snapshot = self.template_snapshot();
            let (found, source) = TemplateSources::from_context(self.ctx)
                .entries(snapshot.as_ref(), effective_project.as_deref())
                .into_iter()
                .find(|(t, _)| unicode_eq_ignore_case(&t.name, tpl_name))
                .ok_or_else(|| {
                    DomainError::NotFound(format!("Unknown query template '{tpl_name}'"))
                })?;

            // A server template discovered via the cache default belongs to
            // that project. Do not infer this scope for pack or portable queries.
            let project = match source {
                TemplateSource::Server => effective_project.or_else(|| snapshot?.default_project),
                _ => effective_project,
            };
            let adapted = attach_project_and_adapt(
                found.query,
                project,
                source == TemplateSource::Builtin && found.name == "bugs",
                &self.ctx.backend.capabilities().filter,
            )?;

            return merge_template_overrides(tpl_name, adapted, raw_text, filter_flags);
        }

        if let Some(mut spec) = filter_flags {
            if spec.project.is_none() {
                spec.project = effective_project;
            }
            if let Some(text) = raw_text {
                if spec
                    .text
                    .as_deref()
                    .is_some_and(|existing| existing != text)
                {
                    return Err(DomainError::InvalidInput(
                        "Cannot combine query text with a conflicting --text filter".into(),
                    ));
                }
                spec.text = Some(text.to_string());
            }
            return Ok(QueryInput::Filter(Box::new(spec)));
        }

        if let Some(raw_query) = raw_text {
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
                let mut seen_cursors: HashSet<String> = HashSet::new();
                let mut total: Option<u64> = None;
                let window = fetch_window(limit, skip, |need| {
                    let page = self.ctx.backend.search_items(
                        query,
                        PageReq::new(need.min(100)).with_cursor(cursor.clone()),
                    )?;
                    if total.is_none() {
                        total = page.total;
                    }
                    let last = page.next_cursor.is_none() || page.items.is_empty();
                    if let Some(ref next) = page.next_cursor
                        && !last
                        && !seen_cursors.insert(next.clone())
                    {
                        return Err(DomainError::PaginationStalled(format!(
                            "cursor '{next}' repeated; backend pagination may be broken"
                        )));
                    }
                    cursor = page.next_cursor;
                    Ok(RawPage {
                        items: page.items,
                        last,
                    })
                })?;
                let next_cursor = if window.truncated_tail { None } else { cursor };

                Ok(SearchResultPage {
                    items: window.items,
                    next_cursor,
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
    if spec.sort == Some(SortOrder::PriorityDesc) && !caps.priority_sort {
        return Err(DomainError::UnsupportedFilter(
            "this backend does not support priority sorting".into(),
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
/// `kinds_in: ["Bug"]` to `labels_all: ["bug"]` on backends without `kinds` support
/// that support filtering by labels.
fn attach_project_and_adapt(
    query: QueryInput,
    project: Option<String>,
    builtin_bugs: bool,
    caps: &FilterCaps,
) -> DomainResult<QueryInput> {
    match query {
        QueryInput::Filter(mut spec) => {
            if spec.project.is_none() {
                spec.project = project;
            }
            if builtin_bugs && !caps.kinds && caps.labels && spec.kinds_in == ["Bug"] {
                spec.kinds_in.clear();
                spec.labels_all.push("bug".into());
            }
            Ok(QueryInput::Filter(spec))
        }
        QueryInput::Native {
            query: raw,
            project: existing,
        } => {
            let eff_project = existing.or(project);
            let expanded = expand_project_placeholder(&raw, eff_project.as_deref())?;
            Ok(QueryInput::Native {
                query: expanded,
                project: eff_project,
            })
        }
    }
}

fn merge_template_overrides(
    tpl_name: &str,
    base: QueryInput,
    raw_text: Option<&str>,
    filter_flags: Option<FilterSpec>,
) -> DomainResult<QueryInput> {
    let extra_filters = filter_flags.filter(|s| !s.is_empty());
    if raw_text.is_none() && extra_filters.is_none() {
        return Ok(base);
    }

    match base {
        QueryInput::Native { .. } => Err(DomainError::InvalidInput(format!(
            "Template '{tpl_name}' uses a native query and cannot be combined with extra query text or filter flags"
        ))),
        QueryInput::Filter(mut spec) => {
            if let Some(extra) = extra_filters {
                if let Some(proj) = extra.project {
                    spec.project = Some(proj);
                }
                if !extra.stages_in.is_empty() {
                    if !spec.stages_not_in.is_empty() {
                        return Err(DomainError::InvalidInput(format!(
                            "Cannot combine template '{tpl_name}' (which excludes stages) with --stage"
                        )));
                    }
                    spec.stages_in.extend(extra.stages_in);
                }
                if !extra.stages_not_in.is_empty() {
                    spec.stages_not_in.extend(extra.stages_not_in);
                }
                if !extra.statuses_in.is_empty() {
                    spec.statuses_in.extend(extra.statuses_in);
                }
                if !extra.priorities_in.is_empty() {
                    spec.priorities_in.extend(extra.priorities_in);
                }
                if !extra.kinds_in.is_empty() {
                    spec.kinds_in.extend(extra.kinds_in);
                }
                if extra.assignee.is_some() {
                    spec.assignee = extra.assignee;
                }
                if !extra.labels_all.is_empty() {
                    spec.labels_all.extend(extra.labels_all);
                }
                if !extra.labels_any.is_empty() {
                    spec.labels_any.extend(extra.labels_any);
                }
                if extra.milestone.is_some() {
                    spec.milestone = extra.milestone;
                }
                if extra.parent_key.is_some() {
                    spec.parent_key = extra.parent_key;
                }
                if extra.text.is_some() {
                    if spec.text.is_some() {
                        return Err(DomainError::InvalidInput(format!(
                            "Cannot combine template '{tpl_name}' with a conflicting text filter"
                        )));
                    }
                    spec.text = extra.text;
                }
                if extra.updated_since.is_some() {
                    spec.updated_since = extra.updated_since;
                }
                if extra.is_ready.is_some() {
                    spec.is_ready = extra.is_ready;
                }
                if extra.sort.is_some() {
                    spec.sort = extra.sort;
                }
            }

            if let Some(text) = raw_text {
                if spec.text.is_some() {
                    return Err(DomainError::InvalidInput(format!(
                        "Cannot combine template '{tpl_name}' with conflicting query text"
                    )));
                }
                spec.text = Some(text.to_string());
            }

            Ok(QueryInput::Filter(spec))
        }
    }
}

fn expand_project_placeholder(raw: &str, project: Option<&str>) -> DomainResult<String> {
    if !raw.contains("{PROJECT}") {
        return Ok(raw.to_string());
    }
    match project {
        Some(proj) => Ok(raw.replace("{PROJECT}", proj)),
        None => Err(DomainError::InvalidInput(
            "Query template contains '{PROJECT}' placeholder, but no project was specified (pass -p or set default_project)"
                .to_string(),
        )),
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;
    use std::sync::Mutex;

    struct PagingStubBackend {
        caps: Capabilities,
        pages: Mutex<Vec<Page<WorkItem>>>,
    }

    impl Backend for PagingStubBackend {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
    }

    impl CorePort for PagingStubBackend {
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
            Err(DomainError::ItemNotFound("x".into()))
        }
        fn search_items(&self, _: &QueryInput, _: PageReq) -> DomainResult<Page<WorkItem>> {
            let mut guard = self.pages.lock().unwrap();
            if guard.is_empty() {
                Ok(Page::from_items(vec![]))
            } else {
                Ok(guard.remove(0))
            }
        }
        fn count_items(&self, _: &QueryInput) -> DomainResult<Option<u64>> {
            Ok(None)
        }
        fn create_item(&self, _: &CreateWorkItem) -> DomainResult<WorkItem> {
            Err(DomainError::Unsupported("stub".into()))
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
        fn add_comment(&self, _: &str, _: &str) -> DomainResult<Comment> {
            Err(DomainError::Unsupported("stub".into()))
        }
    }

    fn stub_item(key: &str) -> WorkItem {
        WorkItem {
            id: key.into(),
            key: key.into(),
            project: ProjectRef {
                id: "p1".into(),
                key: "PROJ".into(),
                name: Some("Core".into()),
            },
            kind: Some("Task".into()),
            milestone: None,
            title: key.into(),
            body: None,
            body_lossy: false,
            status: WorkflowStatus {
                name: "Open".into(),
                stage: StageCategory::Todo,
            },
            priority: None,
            assignees: vec![],
            labels: vec![],
            parent_key: None,
            attributes: Default::default(),
            url: None,
            version: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            resolved_at: None,
        }
    }

    #[test]
    fn expand_project_placeholder_errors_without_project() {
        assert_eq!(
            expand_project_placeholder("project = {PROJECT}", Some("ENG")).unwrap(),
            "project = ENG"
        );
        assert!(matches!(
            expand_project_placeholder("project = {PROJECT}", None),
            Err(DomainError::InvalidInput(_))
        ));
    }

    #[test]
    fn search_offset_clears_cursor_on_truncated_tail_and_detects_repeated_cursor() {
        let caps = Capabilities::default();
        let backend_trunc = PagingStubBackend {
            caps: caps.clone(),
            pages: Mutex::new(vec![Page {
                items: vec![stub_item("P-1"), stub_item("P-2"), stub_item("P-3")],
                next_cursor: Some("c2".into()),
                total: None,
            }]),
        };
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let ctx_trunc = AppContext::new(
            &backend_trunc,
            &cache,
            "stub",
            "https://stub.local",
            "scope",
        );
        let page = ctx_trunc
            .search()
            .search(
                &QueryInput::Native {
                    query: "q".into(),
                    project: None,
                },
                PagingMode::Offset { limit: 1, skip: 1 },
            )
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].key, "P-2");
        assert_eq!(page.next_cursor, None);

        let backend_loop = PagingStubBackend {
            caps,
            pages: Mutex::new(vec![
                Page {
                    items: vec![stub_item("P-1")],
                    next_cursor: Some("same".into()),
                    total: None,
                },
                Page {
                    items: vec![stub_item("P-2")],
                    next_cursor: Some("same".into()),
                    total: None,
                },
            ]),
        };
        let ctx_loop =
            AppContext::new(&backend_loop, &cache, "stub", "https://stub.local", "scope");
        assert!(matches!(
            ctx_loop.search().search(
                &QueryInput::Native {
                    query: "q".into(),
                    project: None,
                },
                PagingMode::Offset { limit: 2, skip: 1 },
            ),
            Err(DomainError::PaginationStalled(_))
        ));
    }

    #[test]
    fn bugs_template_adapts_to_labels_all_and_dedupes_pack_case_insensitively() {
        let caps = FilterCaps {
            kinds: false,
            labels: true,
            ..Default::default()
        };
        let adapted = attach_project_and_adapt(
            QueryInput::Filter(Box::new(FilterSpec {
                kinds_in: vec!["Bug".into()],
                ..Default::default()
            })),
            Some("owner/repo".into()),
            true,
            &caps,
        )
        .unwrap();
        match adapted {
            QueryInput::Filter(spec) => {
                assert_eq!(spec.labels_all, vec!["bug".to_string()]);
                assert!(spec.labels_any.is_empty());
            }
            _ => panic!("expected Filter"),
        }

        let pack = vec![
            WorkflowQueryDef {
                name: "MyTpl".into(),
                description: "first".into(),
                query: QueryInput::Native {
                    query: "one".into(),
                    project: None,
                },
            },
            WorkflowQueryDef {
                name: "mytpl".into(),
                description: "dup".into(),
                query: QueryInput::Native {
                    query: "two".into(),
                    project: None,
                },
            },
        ];
        let merged = TemplateSources {
            pack: Some(&pack),
            ..Default::default()
        }
        .definitions(None, None);
        let hits: Vec<_> = merged
            .iter()
            .filter(|t| unicode_eq_ignore_case(&t.name, "mytpl"))
            .collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].description, "first");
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
