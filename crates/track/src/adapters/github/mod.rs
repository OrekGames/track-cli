//! GitHub Issues & Wiki outbound adapter (`v3.0` hexagonal architecture).
//!
//! Implements [`Backend`], [`CorePort`], [`GraphPort`] (GitHub sub-issues),
//! [`KnowledgePort`] (pure-Rust `git` CLI [`GitHubWiki`]), [`HistoryPort`]
//! (issue timeline events), and [`LabelWritePort`]. Leaves `as_deletable()`,
//! `as_attachments()`, `as_batch()`, and `as_schema_admin()` as `None`.

mod convert;
pub mod wiki;

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::sync::OnceLock;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::typestate::{WithBody, WithoutBody};
use ureq::{Agent, RequestBuilder};

use crate::adapters::http::{self, RawPage, Response, fetch_pages_to_end, read_json};
use crate::domain::{
    ActorRef, BodyPatch, Comment, CreateDoc, CreateWorkItem, DocPatch, DocRef, Document,
    DomainError, DomainResult, FieldProblem, HistoryEvent, LabelPatch, LabelRef, LinkTypeDef, Page,
    PageReq, Patch, Project, ProjectRef, ProjectSchema, QueryInput, Relation, RelationKind,
    TransitionRequest, UpsertLabel, ValidationReport, WorkItem, WorkItemPatch,
    unicode_eq_ignore_case,
};
use crate::ports::{
    Backend, Capabilities, CorePort, FilterCaps, GraphPort, HistoryPort, KnowledgePort,
    LabelWritePort,
};

use convert::{
    CreateGitHubComment, CreateGitHubIssue, CreateGitHubLabel, GitHubComment, GitHubIssue,
    GitHubLabel, GitHubMilestone, GitHubRepo, GitHubSearchResult, GitHubSubIssue,
    GitHubTimelineEvent, GitHubUser, UpdateGitHubIssue, UpdateGitHubLabel, compile_query,
    create_issue_payload, github_comment_to_domain, github_issue_to_work_item, github_label_to_ref,
    github_project_schema, github_repo_to_project, github_timeline_to_events, github_user_to_actor,
    parse_repo_from_api_url, resolve_transition_target,
};
use wiki::slugify;
pub use wiki::{GitHubWiki, WikiAttachment, WikiPage};

/// Media type GitHub recommends for REST API requests.
const GITHUB_ACCEPT: &str = "application/vnd.github+json";
/// REST API version the request and response models target.
const GITHUB_API_VERSION: &str = "2022-11-28";
/// Synthetic error message for a 403 with `x-ratelimit-remaining: 0`.
const RATE_LIMIT_MESSAGE: &str = "GitHub API rate limit exceeded";

fn rate_limit_error() -> DomainError {
    DomainError::Api {
        status: 429,
        message: RATE_LIMIT_MESSAGE.to_string(),
    }
}

/// Whether `err` is GitHub's exhausted rate limit (a 403 with
/// `x-ratelimit-remaining: 0`), as opposed to another 403 or a plain HTTP 429.
pub fn is_rate_limit_error(err: &DomainError) -> bool {
    matches!(err, DomainError::Api { status: 429, message } if message == RATE_LIMIT_MESSAGE)
}

/// Derive the web host (serving both browser UI and git) from the REST API base URL.
pub(crate) fn web_base_url(api_base_url: &str) -> String {
    let api_base_url = api_base_url.trim_end_matches('/');
    if let Some(host_root) = api_base_url.strip_suffix("/api/v3") {
        return host_root.to_string();
    }
    match api_base_url.split_once("://api.") {
        Some((scheme, host)) => format!("{scheme}://{host}"),
        None => api_base_url.to_string(),
    }
}

fn github_capabilities() -> Capabilities {
    Capabilities {
        backend_kind: Cow::Borrowed("github"),
        filter: FilterCaps {
            stages: true,
            statuses: true,
            priorities: false,
            kinds: false,
            assignee: true,
            labels: true,
            milestone: true,
            parent_key: false,
            text: true,
            updated_since: true,
            ready_dag: false,
        },
        deletable_items: false,
        relation_kinds: BTreeSet::from([RelationKind::ParentOf]),
        unlink: true,
        knowledge_base: true,
        knowledge_hierarchy: true,
        knowledge_comments: false,
        history: true,
        item_attachments: false,
        comment_attachments: false,
        atomic_batch: false,
        label_write: true,
        schema_ddl: false,
        optimistic_locking: false,
    }
}

/// Outbound adapter for GitHub Issues REST API and GitHub Wikis.
pub struct GitHubAdapter {
    agent: Agent,
    base_url: String,
    owner: String,
    repo: String,
    token: String,
    capabilities: Capabilities,
    wiki: OnceLock<GitHubWiki>,
}

impl GitHubAdapter {
    /// Create a new adapter targeting `https://api.github.com`.
    pub fn new(owner: &str, repo: &str, token: &str, use_system_certs: bool) -> Self {
        Self::with_base_url(
            "https://api.github.com",
            owner,
            repo,
            token,
            use_system_certs,
        )
    }

    /// Create a new adapter targeting a custom API base URL (GitHub Enterprise or tests).
    pub fn with_base_url(
        base_url: &str,
        owner: &str,
        repo: &str,
        token: &str,
        use_system_certs: bool,
    ) -> Self {
        Self {
            agent: http::agent(use_system_certs),
            base_url: base_url.trim_end_matches('/').to_string(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            token: token.to_string(),
            capabilities: github_capabilities(),
            wiki: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_wiki(self, wiki: GitHubWiki) -> Self {
        let _ = self.wiki.set(wiki);
        self
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// Lazily initialized [`GitHubWiki`] manager for this repository.
    pub fn wiki(&self) -> &GitHubWiki {
        self.wiki
            .get_or_init(|| GitHubWiki::new(&self.base_url, &self.owner, &self.repo, &self.token))
    }

    fn is_configured_repo(&self, project_key: &str) -> bool {
        project_key.eq_ignore_ascii_case(&format!("{}/{}", self.owner, self.repo))
    }

    fn repo_url(&self, path: &str) -> String {
        format!(
            "{}/repos/{}/{}{}",
            self.base_url, self.owner, self.repo, path
        )
    }

    fn scoped_repo_url(&self, project_key: Option<&str>, path: &str) -> String {
        match project_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(proj) if proj.contains('/') => format!("{}/repos/{}{}", self.base_url, proj, path),
            Some(repo_name) => format!(
                "{}/repos/{}/{}{}",
                self.base_url, self.owner, repo_name, path
            ),
            None => self.repo_url(path),
        }
    }

    fn issues_web_url(&self, repo_path: Option<&str>, number: Option<u64>) -> String {
        let configured = format!("{}/{}", self.owner, self.repo);
        let issues_url = format!(
            "{}/{}/issues",
            web_base_url(&self.base_url),
            repo_path.unwrap_or(&configured)
        );
        match number {
            Some(number) => format!("{issues_url}/{number}"),
            None => issues_url,
        }
    }

    fn auth_header(&self) -> String {
        format!("Bearer {}", self.token)
    }

    fn with_github_headers<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        request
            .header("Authorization", &self.auth_header())
            .header("Accept", GITHUB_ACCEPT)
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
    }

    fn check_response(&self, response: Response) -> DomainResult<Response> {
        if response.status().as_u16() == 403
            && let Some(remaining) = response.headers().get("x-ratelimit-remaining")
            && remaining.to_str().unwrap_or("") == "0"
        {
            return Err(rate_limit_error());
        }
        http::check_response(response, error_message).map_err(|err| match err {
            DomainError::Api { status, message } => DomainError::Api {
                status,
                message: http::without_secret(&message, &self.token),
            },
            other => other,
        })
    }

    fn call(&self, request: RequestBuilder<WithoutBody>) -> DomainResult<Response> {
        let response = self
            .with_github_headers(request)
            .call()
            .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
        self.check_response(response)
    }

    fn send_json(
        &self,
        request: RequestBuilder<WithBody>,
        body: &impl Serialize,
    ) -> DomainResult<Response> {
        let response = self
            .with_github_headers(request)
            .header("Content-Type", "application/json")
            .send_json(body)
            .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
        self.check_response(response)
    }

    fn delete_json(&self, url: &str, body: &impl Serialize) -> DomainResult<Response> {
        let response = self
            .with_github_headers(self.agent.delete(url))
            .header("Content-Type", "application/json")
            .force_send_body()
            .send_json(body)
            .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
        self.check_response(response)
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        read_json(self.call(self.agent.get(url))?)
    }

    fn get_json_with_etag<T: DeserializeOwned>(
        &self,
        url: &str,
    ) -> DomainResult<(T, Option<String>)> {
        let response = self.call(self.agent.get(url))?;
        let etag = extract_etag(&response);
        Ok((read_json(response)?, etag))
    }

    fn get_all_pages<T: DeserializeOwned>(&self, url: &str) -> DomainResult<Vec<T>> {
        const PER_PAGE: usize = 100;
        let sep = if url.contains('?') { '&' } else { '?' };
        let mut page = 1usize;
        fetch_pages_to_end(&format!("'{url}'"), || {
            let batch: Vec<T> =
                self.get_json(&format!("{url}{sep}per_page={PER_PAGE}&page={page}"))?;
            page += 1;
            let last = batch.len() < PER_PAGE;
            Ok(RawPage { items: batch, last })
        })
    }

    // ---- Low-level GitHub REST helpers ----

    fn fetch_issue_raw(&self, number: u64) -> DomainResult<(GitHubIssue, Option<String>)> {
        self.get_json_with_etag(&self.repo_url(&format!("/issues/{number}")))
    }

    fn create_issue_raw(
        &self,
        payload: &CreateGitHubIssue,
    ) -> DomainResult<(GitHubIssue, Option<String>)> {
        let response = self.send_json(self.agent.post(&self.repo_url("/issues")), payload)?;
        let etag = extract_etag(&response);
        Ok((read_json(response)?, etag))
    }

    fn update_issue_raw(
        &self,
        number: u64,
        payload: &UpdateGitHubIssue,
    ) -> DomainResult<(GitHubIssue, Option<String>)> {
        let response = self.send_json(
            self.agent
                .patch(&self.repo_url(&format!("/issues/{number}"))),
            payload,
        )?;
        let etag = extract_etag(&response);
        Ok((read_json(response)?, etag))
    }

    fn search_issues_raw(
        &self,
        q: &str,
        sort: Option<&str>,
        order: Option<&str>,
        per_page: usize,
        page: usize,
    ) -> DomainResult<GitHubSearchResult> {
        let mut url = format!(
            "{}/search/issues?q={}&per_page={}&page={}",
            self.base_url,
            urlencoding::encode(q),
            per_page.clamp(1, 100),
            page.max(1),
        );
        if let Some(sort) = sort {
            url.push_str("&sort=");
            url.push_str(sort);
        }
        if let Some(order) = order {
            url.push_str("&order=");
            url.push_str(order);
        }
        self.get_json(&url)
    }

    fn add_sub_issue(&self, parent_number: u64, child_id: u64) -> DomainResult<()> {
        let body = serde_json::json!({
            "sub_issue_id": child_id,
            "replace_parent": true,
        });
        self.send_json(
            self.agent
                .post(&self.repo_url(&format!("/issues/{parent_number}/sub_issues"))),
            &body,
        )?;
        Ok(())
    }

    fn remove_sub_issue(&self, parent_number: u64, child_id: u64) -> DomainResult<()> {
        let body = serde_json::json!({
            "sub_issue_id": child_id,
        });
        self.delete_json(
            &self.repo_url(&format!("/issues/{parent_number}/sub_issue")),
            &body,
        )?;
        Ok(())
    }

    fn resolve_milestone_number(&self, milestone: &str) -> DomainResult<u64> {
        let trimmed = milestone.trim();
        if let Ok(number) = trimmed.parse::<u64>() {
            return Ok(number);
        }
        let milestones: Vec<GitHubMilestone> =
            self.get_all_pages(&self.repo_url("/milestones?state=all"))?;
        milestones
            .into_iter()
            .find(|m| unicode_eq_ignore_case(&m.title, trimmed))
            .map(|m| m.number)
            .ok_or_else(|| {
                DomainError::InvalidInput(format!(
                    "Milestone '{milestone}' not found in '{}/{}'",
                    self.owner, self.repo
                ))
            })
    }

    fn normalize_doc_slug<'a>(&self, key: &'a str) -> &'a str {
        if let Some((prefix, slug)) = key.split_once('#')
            && self.is_configured_repo(prefix)
        {
            return slug;
        }
        key
    }

    fn wiki_page_to_document(&self, page: WikiPage, has_children: bool) -> Document {
        let project_key = format!("{}/{}", self.owner, self.repo);
        let url = format!(
            "{}/{}/wiki/{}",
            web_base_url(&self.base_url),
            project_key,
            page.slug
        );
        Document {
            id: page.slug.clone(),
            key: format!("{project_key}#{}", page.slug),
            project: ProjectRef {
                id: project_key.clone(),
                key: project_key.clone(),
                name: Some(self.repo.clone()),
            },
            title: page.title,
            body: Some(page.content),
            body_lossy: false,
            parent: page.parent.map(|p| DocRef {
                id: p.clone(),
                key: format!("{project_key}#{p}"),
                title: Some(p.replace('-', " ")),
            }),
            has_children,
            labels: page
                .tags
                .into_iter()
                .map(|t| LabelRef {
                    id: Some(t.clone()),
                    name: t,
                    color: None,
                    description: None,
                })
                .collect(),
            author: page.author.map(|name| ActorRef {
                id: None,
                handle: name.clone(),
                name: Some(name),
            }),
            url: Some(url),
            created_at: page.created,
            updated_at: page.updated,
        }
    }

    fn paginate_wiki_pages(
        &self,
        pages: Vec<WikiPage>,
        page_req: PageReq,
    ) -> DomainResult<Page<Document>> {
        if page_req.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let offset = parse_doc_cursor(page_req.cursor.as_deref())?;
        let total = pages.len();
        let parent_slugs: HashSet<String> = pages.iter().filter_map(|p| p.parent.clone()).collect();

        let items: Vec<Document> = pages
            .into_iter()
            .skip(offset)
            .take(page_req.limit)
            .map(|page| {
                let has_children = parent_slugs.contains(&page.slug);
                self.wiki_page_to_document(page, has_children)
            })
            .collect();

        let next_offset = offset.saturating_add(items.len());
        let next_cursor = (next_offset < total).then(|| next_offset.to_string());

        Ok(Page {
            items,
            next_cursor,
            total: Some(total as u64),
        })
    }
}

// ============================================================================
// Port Implementations
// ============================================================================

impl Backend for GitHubAdapter {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn as_graph(&self) -> Option<&dyn GraphPort> {
        Some(self)
    }

    fn as_knowledge(&self) -> Option<&dyn KnowledgePort> {
        Some(self)
    }

    fn as_history(&self) -> Option<&dyn HistoryPort> {
        Some(self)
    }

    fn as_label_write(&self) -> Option<&dyn LabelWritePort> {
        Some(self)
    }
}

impl CorePort for GitHubAdapter {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        let user: GitHubUser = self.get_json(&format!("{}/user", self.base_url))?;
        Ok(Some(github_user_to_actor(user)))
    }

    fn web_url(&self, item_key: Option<&str>) -> DomainResult<String> {
        let Some(key) = item_key else {
            return Ok(self.issues_web_url(None, None));
        };
        let number = parse_issue_number(key)?;
        let repo_path = key
            .rsplit_once('#')
            .map(|(repo_path, _)| repo_path)
            .filter(|repo_path| repo_path.contains('/'));
        Ok(self.issues_web_url(repo_path, Some(number)))
    }

    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        let repos: Vec<GitHubRepo> = self.get_json(&format!(
            "{}/user/repos?per_page=100&sort=updated",
            self.base_url
        ))?;
        Ok(repos.into_iter().map(github_repo_to_project).collect())
    }

    fn get_project(&self, key_or_id: &str) -> DomainResult<Project> {
        let (owner, repo) = match key_or_id.split_once('/') {
            Some((o, r)) => (o, r),
            None => (self.owner.as_str(), key_or_id),
        };
        let url = format!("{}/repos/{owner}/{repo}", self.base_url);
        self.get_json::<GitHubRepo>(&url)
            .map(github_repo_to_project)
            .map_err(|err| match err {
                DomainError::Api { status: 404, .. } => {
                    DomainError::ProjectNotFound(key_or_id.to_string())
                }
                other => other,
            })
    }

    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        let full = if identifier.contains('/') {
            identifier.to_string()
        } else {
            format!("{}/{identifier}", self.owner)
        };
        let project = self.get_project(&full)?;
        Ok(project.key)
    }

    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema> {
        let key = if project_key.trim().is_empty() {
            format!("{}/{}", self.owner, self.repo)
        } else {
            project_key.to_string()
        };
        Ok(github_project_schema(&key))
    }

    fn list_labels(&self, project_key: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        let url = self.scoped_repo_url(project_key, "/labels");
        let labels: Vec<GitHubLabel> = self.get_all_pages(&url)?;
        Ok(labels.into_iter().map(github_label_to_ref).collect())
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        let number = parse_issue_number(key)?;
        let (issue, etag) = self.fetch_issue_raw(number)?;
        if issue.is_pull_request() {
            return Err(DomainError::ItemNotFound(key.to_string()));
        }
        Ok(github_issue_to_work_item(
            issue,
            &self.owner,
            &self.repo,
            etag,
        ))
    }

    fn search_items(&self, query: &QueryInput, page_req: PageReq) -> DomainResult<Page<WorkItem>> {
        let compiled = compile_query(query, &self.owner, &self.repo)?;
        let Some(q) = compiled.q else {
            return Ok(Page::with_total(Vec::new(), 0));
        };
        if page_req.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }

        let (mut page, mut in_page_skip, per_page) =
            parse_page_cursor(page_req.cursor.as_deref(), page_req.limit)?;

        let mut collected = Vec::new();
        let mut total: Option<u64> = None;
        let mut next_cursor: Option<String> = None;

        while collected.len() < page_req.limit {
            let result =
                self.search_issues_raw(&q, compiled.sort, compiled.order, per_page, page)?;
            if total.is_none() {
                total = Some(result.total_count);
            }
            let raw_len = result.items.len();
            let last_raw_page = raw_len < per_page;

            let filtered: Vec<GitHubIssue> = result
                .items
                .into_iter()
                .filter(|i| !i.is_pull_request())
                .collect();

            if in_page_skip >= filtered.len() {
                in_page_skip -= filtered.len();
                page += 1;
                if last_raw_page {
                    break;
                }
                continue;
            }

            let need = page_req.limit - collected.len();
            let available = filtered.len() - in_page_skip;
            let take = available.min(need);

            for gh_issue in filtered.into_iter().skip(in_page_skip).take(take) {
                collected.push(github_issue_to_work_item(
                    gh_issue,
                    &self.owner,
                    &self.repo,
                    None,
                ));
            }

            if take < available {
                next_cursor = Some(format!("{page}:{}:{per_page}", in_page_skip + take));
                break;
            }

            in_page_skip = 0;
            page += 1;

            if last_raw_page {
                break;
            }

            if collected.len() >= page_req.limit {
                let reached_total =
                    total.is_some_and(|t| ((page - 1) as u64).saturating_mul(per_page as u64) >= t);
                if !reached_total {
                    next_cursor = Some(format!("{page}:0:{per_page}"));
                }
                break;
            }
        }

        Ok(Page {
            items: collected,
            next_cursor,
            total,
        })
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        let compiled = compile_query(query, &self.owner, &self.repo)?;
        let Some(q) = compiled.q else {
            return Ok(Some(0));
        };
        let result = self.search_issues_raw(&q, None, None, 1, 1)?;
        Ok(Some(result.total_count))
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        reject_unknown_attributes(cmd.attributes.keys().map(String::as_str))?;

        let milestone = match cmd.milestone.as_deref() {
            Some(m) => Some(self.resolve_milestone_number(m)?),
            None => None,
        };
        let payload = create_issue_payload(cmd, milestone);
        let (mut created, mut etag) = self.create_issue_raw(&payload)?;

        if let Some(ref initial) = cmd.initial_status {
            let (state, state_reason) = resolve_transition_target(initial)?;
            if state == "closed" {
                let update = UpdateGitHubIssue {
                    state: Some(state.to_string()),
                    state_reason: state_reason.map(str::to_string),
                    ..Default::default()
                };
                let (updated, new_etag) = self.update_issue_raw(created.number, &update)?;
                created = updated;
                etag = new_etag;
            }
        }

        let mut linked_parent_key = None;
        if let Some(ref parent_key) = cmd.parent_key {
            let parent_number = parse_issue_number(parent_key)?;
            self.add_sub_issue(parent_number, created.id)?;
            linked_parent_key = Some(format!("{}/{}#{parent_number}", self.owner, self.repo));
        }

        let mut item = github_issue_to_work_item(created, &self.owner, &self.repo, etag);
        if item.parent_key.is_none() {
            item.parent_key = linked_parent_key;
        }
        Ok(item)
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        reject_unknown_attributes(patch.attributes.keys().map(String::as_str))?;

        let number = parse_issue_number(key)?;

        let needs_existing = matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. })
            || matches!(patch.parent_key, Patch::Clear);

        let existing = if needs_existing {
            let (issue, etag) = self.fetch_issue_raw(number)?;
            if issue.is_pull_request() {
                return Err(DomainError::ItemNotFound(key.to_string()));
            }
            Some((issue, etag))
        } else {
            None
        };

        let body = match &patch.body {
            Patch::Unchanged => None,
            Patch::Clear => Some(String::new()),
            Patch::Set(BodyPatch::Replace(md)) => Some(md.clone()),
            Patch::Set(BodyPatch::Append(extra)) => {
                let current = existing
                    .as_ref()
                    .and_then(|(i, _)| i.body.as_deref())
                    .unwrap_or("");
                Some(format!("{current}{extra}"))
            }
        };

        let labels = match &patch.labels {
            LabelPatch::Unchanged => None,
            LabelPatch::Replace(list) => Some(list.clone()),
            LabelPatch::Modify { add, remove } => {
                let mut current: Vec<String> = existing
                    .as_ref()
                    .map(|(i, _)| i.labels.iter().map(|l| l.name.clone()).collect())
                    .unwrap_or_default();
                current.retain(|existing_label| {
                    !remove
                        .iter()
                        .any(|r| unicode_eq_ignore_case(existing_label, r))
                });
                for label in add {
                    if !current.iter().any(|c| unicode_eq_ignore_case(c, label)) {
                        current.push(label.clone());
                    }
                }
                Some(current)
            }
        };

        let assignees = match &patch.assignees {
            Patch::Unchanged => None,
            Patch::Clear => Some(Vec::new()),
            Patch::Set(list) => Some(list.clone()),
        };

        let milestone = match &patch.milestone {
            Patch::Unchanged => None,
            Patch::Clear => Some(None),
            Patch::Set(m) => Some(Some(self.resolve_milestone_number(m)?)),
        };

        let update = UpdateGitHubIssue {
            title: patch.title.clone(),
            body,
            state: None,
            state_reason: None,
            labels,
            assignees,
            milestone,
        };

        let (updated_issue, etag) = if !update.is_empty() {
            self.update_issue_raw(number, &update)?
        } else if let Some(pair) = existing {
            pair
        } else {
            self.fetch_issue_raw(number)?
        };

        let mut parent_override = None;
        match &patch.parent_key {
            Patch::Unchanged => {}
            Patch::Set(parent_key) => {
                let parent_number = parse_issue_number(parent_key)?;
                self.add_sub_issue(parent_number, updated_issue.id)?;
                parent_override = Some(Some(format!(
                    "{}/{}#{parent_number}",
                    self.owner, self.repo
                )));
            }
            Patch::Clear => {
                if let Some(parent_url) = updated_issue.parent_issue_url.as_deref()
                    && let Some(parent_key) = convert::parse_issue_key_from_api_url(parent_url)
                    && let Ok(parent_number) = parse_issue_number(&parent_key)
                {
                    self.remove_sub_issue(parent_number, updated_issue.id)?;
                }
                parent_override = Some(None);
            }
        }

        let mut item = github_issue_to_work_item(updated_issue, &self.owner, &self.repo, etag);
        if let Some(override_parent) = parent_override {
            item.parent_key = override_parent;
        }
        Ok(item)
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let number = parse_issue_number(key)?;
        let (state, state_reason) = resolve_transition_target(&req.target)?;

        let update = UpdateGitHubIssue {
            state: Some(state.to_string()),
            state_reason: state_reason.map(str::to_string),
            ..Default::default()
        };
        let (updated, etag) = self.update_issue_raw(number, &update)?;

        if let Some(comment_body) = req.comment.as_deref()
            && !comment_body.is_empty()
        {
            self.add_comment(key, comment_body)?;
        }

        Ok(github_issue_to_work_item(
            updated,
            &self.owner,
            &self.repo,
            etag,
        ))
    }

    fn list_comments(&self, key: &str, page_req: PageReq) -> DomainResult<Page<Comment>> {
        if page_req.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let number = parse_issue_number(key)?;
        let (mut page, mut in_page_skip, per_page) =
            parse_page_cursor(page_req.cursor.as_deref(), page_req.limit)?;

        let mut collected = Vec::new();
        let mut next_cursor: Option<String> = None;

        while collected.len() < page_req.limit {
            let url = format!(
                "{}?per_page={}&page={}",
                self.repo_url(&format!("/issues/{number}/comments")),
                per_page,
                page,
            );
            let batch: Vec<GitHubComment> = self.get_json(&url)?;
            let raw_len = batch.len();
            let last_raw_page = raw_len < per_page;

            if in_page_skip >= batch.len() {
                in_page_skip -= batch.len();
                page += 1;
                if last_raw_page {
                    break;
                }
                continue;
            }

            let need = page_req.limit - collected.len();
            let available = batch.len() - in_page_skip;
            let take = available.min(need);

            for comment in batch.into_iter().skip(in_page_skip).take(take) {
                collected.push(github_comment_to_domain(comment));
            }

            if take < available {
                next_cursor = Some(format!("{page}:{}:{per_page}", in_page_skip + take));
                break;
            }

            in_page_skip = 0;
            page += 1;

            if last_raw_page {
                break;
            }

            if collected.len() >= page_req.limit {
                next_cursor = Some(format!("{page}:0:{per_page}"));
                break;
            }
        }

        Ok(Page {
            items: collected,
            next_cursor,
            total: None,
        })
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let number = parse_issue_number(key)?;
        let payload = CreateGitHubComment {
            body: body.to_string(),
        };
        let response = self.send_json(
            self.agent
                .post(&self.repo_url(&format!("/issues/{number}/comments"))),
            &payload,
        )?;
        let comment: GitHubComment = read_json(response)?;
        Ok(github_comment_to_domain(comment))
    }
}

impl GraphPort for GitHubAdapter {
    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        Ok(vec![LinkTypeDef {
            id: "sub_issue".to_string(),
            name: "Sub-issue".to_string(),
            outward: Some("parent of".to_string()),
            inward: Some("child of".to_string()),
            directed: true,
        }])
    }

    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>> {
        let number = parse_issue_number(key)?;
        let sub_issues: Vec<GitHubSubIssue> =
            self.get_all_pages(&self.repo_url(&format!("/issues/{number}/sub_issues")))?;
        let default_repo = format!("{}/{}", self.owner, self.repo);

        Ok(sub_issues
            .into_iter()
            .map(|child| {
                let repo_path = child
                    .repository_url
                    .as_deref()
                    .and_then(parse_repo_from_api_url)
                    .unwrap_or(&default_repo);
                Relation {
                    id: child.id.to_string(),
                    kind: RelationKind::ParentOf,
                    direction: Some("outward".to_string()),
                    target_key: format!("{repo_path}#{}", child.number),
                    target_id: Some(child.id.to_string()),
                    target_title: Some(child.title),
                    native_type: Some("sub_issue".to_string()),
                }
            })
            .collect())
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        let (parent_key, child_key) = match kind {
            RelationKind::ParentOf => (from, to),
            RelationKind::ChildOf => (to, from),
            other => {
                return Err(DomainError::Unsupported(format!(
                    "GitHub only supports parent_of sub-issue relations, not '{other}'"
                )));
            }
        };

        let parent_number = parse_issue_number(parent_key)?;
        let child_number = parse_issue_number(child_key)?;
        let (child_issue, _) = self.fetch_issue_raw(child_number)?;
        self.add_sub_issue(parent_number, child_issue.id)
    }

    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()> {
        let parent_number = parse_issue_number(from)?;
        let sub_issue_id = if relation_id.contains('#') {
            let child_number = parse_issue_number(relation_id)?;
            let (child_issue, _) = self.fetch_issue_raw(child_number)?;
            child_issue.id
        } else {
            relation_id.trim().parse::<u64>().map_err(|_| {
                DomainError::InvalidInput(format!(
                    "Invalid GitHub sub-issue relation id '{relation_id}'; expected numeric sub_issue_id or issue key"
                ))
            })?
        };
        self.remove_sub_issue(parent_number, sub_issue_id)
    }
}

impl KnowledgePort for GitHubAdapter {
    fn get_doc(&self, key: &str) -> DomainResult<Document> {
        let slug = self.normalize_doc_slug(key);
        let wiki = self.wiki();
        let page = wiki.get_page(slug)?;
        let has_children = wiki
            .get_child_pages(slug)
            .map(|children| !children.is_empty())
            .unwrap_or(false);
        Ok(self.wiki_page_to_document(page, has_children))
    }

    fn list_docs(
        &self,
        project_key: Option<&str>,
        page_req: PageReq,
    ) -> DomainResult<Page<Document>> {
        if project_key.is_some_and(|proj| !self.is_configured_repo(proj)) {
            return Ok(Page::from_items(Vec::new()));
        }
        let pages = self.wiki().list_pages()?;
        self.paginate_wiki_pages(pages, page_req)
    }

    fn search_docs(&self, query: &str, page_req: PageReq) -> DomainResult<Page<Document>> {
        let pages = self.wiki().search_pages(query)?;
        self.paginate_wiki_pages(pages, page_req)
    }

    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        if !self.is_configured_repo(&cmd.project_key) {
            return Err(DomainError::InvalidInput(format!(
                "Project '{}' does not match current repository '{}/{}'",
                cmd.project_key, self.owner, self.repo
            )));
        }

        let slug = match cmd.parent_key.as_deref() {
            Some(parent) => format!(
                "{}/{}",
                self.normalize_doc_slug(parent),
                slugify(&cmd.title)
            ),
            None => slugify(&cmd.title),
        };
        let content = cmd.body.as_deref().unwrap_or("");
        let page = self
            .wiki()
            .create_page(&slug, &cmd.title, content, cmd.labels.clone())?;
        Ok(self.wiki_page_to_document(page, false))
    }

    fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        let slug = self.normalize_doc_slug(key);
        let wiki = self.wiki();

        let existing = if matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. })
        {
            Some(wiki.get_page(slug)?)
        } else {
            None
        };

        let content_owned = match &patch.body {
            Patch::Unchanged => None,
            Patch::Clear => Some(String::new()),
            Patch::Set(BodyPatch::Replace(md)) => Some(md.clone()),
            Patch::Set(BodyPatch::Append(extra)) => {
                let current = existing.as_ref().map(|p| p.content.as_str()).unwrap_or("");
                Some(format!("{current}{extra}"))
            }
        };

        let tags = match &patch.labels {
            LabelPatch::Unchanged => None,
            LabelPatch::Replace(list) => Some(list.clone()),
            LabelPatch::Modify { add, remove } => {
                let mut current = existing
                    .as_ref()
                    .map(|p| p.tags.clone())
                    .unwrap_or_default();
                current.retain(|existing_tag| {
                    !remove
                        .iter()
                        .any(|r| unicode_eq_ignore_case(existing_tag, r))
                });
                for tag in add {
                    if !current.iter().any(|c| unicode_eq_ignore_case(c, tag)) {
                        current.push(tag.clone());
                    }
                }
                Some(current)
            }
        };

        let page =
            wiki.update_page(slug, patch.title.as_deref(), content_owned.as_deref(), tags)?;
        let has_children = wiki
            .get_child_pages(slug)
            .map(|children| !children.is_empty())
            .unwrap_or(false);
        Ok(self.wiki_page_to_document(page, has_children))
    }

    fn delete_doc(&self, key: &str) -> DomainResult<()> {
        self.wiki().delete_page(self.normalize_doc_slug(key))
    }

    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        let slug = self.normalize_doc_slug(parent_key);
        let pages = self.wiki().get_child_pages(slug)?;
        Ok(pages
            .into_iter()
            .map(|p| self.wiki_page_to_document(p, false))
            .collect())
    }

    fn move_doc(&self, key: &str, new_parent_key: Option<&str>) -> DomainResult<Document> {
        let slug = self.normalize_doc_slug(key);
        let parent_slug = new_parent_key.map(|p| self.normalize_doc_slug(p));
        let page = self.wiki().move_page(slug, parent_slug)?;
        Ok(self.wiki_page_to_document(page, false))
    }

    fn list_doc_comments(&self, _key: &str, _page: PageReq) -> DomainResult<Page<Comment>> {
        Ok(Page::from_items(Vec::new()))
    }

    fn add_doc_comment(&self, _key: &str, _body: &str) -> DomainResult<Comment> {
        Err(DomainError::Unsupported(
            "GitHub wikis do not support comments".to_string(),
        ))
    }
}

impl HistoryPort for GitHubAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        let number = parse_issue_number(key)?;
        let raw: Vec<Value> =
            self.get_all_pages(&self.repo_url(&format!("/issues/{number}/timeline")))?;
        let events: Vec<GitHubTimelineEvent> = raw
            .into_iter()
            .map(GitHubTimelineEvent::from_value)
            .collect::<serde_json::Result<_>>()?;
        Ok(github_timeline_to_events(events))
    }
}

impl LabelWritePort for GitHubAdapter {
    fn create_label(&self, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let color = cmd
            .color
            .as_deref()
            .unwrap_or("#ededed")
            .trim_start_matches('#')
            .to_string();
        let payload = CreateGitHubLabel {
            name: cmd.name.clone(),
            color,
            description: cmd.description.clone(),
        };
        let response = self.send_json(self.agent.post(&self.repo_url("/labels")), &payload)?;
        let label: GitHubLabel = read_json(response)?;
        Ok(github_label_to_ref(label))
    }

    fn update_label(&self, current_name: &str, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let new_name = (cmd.name != current_name).then(|| cmd.name.clone());
        let color = cmd
            .color
            .as_ref()
            .map(|c| c.trim_start_matches('#').to_string());
        let payload = UpdateGitHubLabel {
            new_name,
            color,
            description: cmd.description.clone(),
        };
        let url = self.repo_url(&format!("/labels/{}", urlencoding::encode(current_name)));
        let response = self.send_json(self.agent.patch(&url), &payload)?;
        let label: GitHubLabel = read_json(response)?;
        Ok(github_label_to_ref(label))
    }

    fn delete_label(&self, name: &str) -> DomainResult<()> {
        let url = self.repo_url(&format!("/labels/{}", urlencoding::encode(name)));
        self.call(self.agent.delete(&url))?;
        Ok(())
    }
}

// ============================================================================
// Parsing & Error Helpers
// ============================================================================

fn error_message(json: &Value) -> Option<String> {
    json.get("message")?.as_str().map(str::to_string)
}

fn extract_etag(response: &Response) -> Option<String> {
    response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Parse an issue number from `"42"`, `"#42"`, or `"owner/repo#42"`.
fn parse_issue_number(id: &str) -> DomainResult<u64> {
    if let Ok(n) = id.parse::<u64>() {
        return Ok(n);
    }
    if let Some((_, num_str)) = id.rsplit_once('#')
        && let Ok(n) = num_str.parse::<u64>()
    {
        return Ok(n);
    }
    Err(DomainError::InvalidInput(format!(
        "Invalid GitHub issue identifier: '{id}'. Expected a number or 'owner/repo#number' format."
    )))
}

/// Parse an opaque GitHub pagination cursor (`"<page>:<skip>:<per_page>"` or decimal offset).
fn parse_page_cursor(cursor: Option<&str>, limit: usize) -> DomainResult<(usize, usize, usize)> {
    let default_per_page = limit.clamp(1, 100);
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((1, 0, default_per_page));
    };

    if let Ok(offset) = raw.parse::<usize>() {
        let per_page = 100usize;
        return Ok(((offset / per_page) + 1, offset % per_page, per_page));
    }

    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() == 3
        && let (Ok(page), Ok(skip), Ok(per_page)) = (
            parts[0].parse::<usize>(),
            parts[1].parse::<usize>(),
            parts[2].parse::<usize>(),
        )
        && page >= 1
        && (1..=100).contains(&per_page)
    {
        return Ok((page, skip, per_page));
    }

    Err(DomainError::InvalidInput(format!(
        "Invalid pagination cursor '{raw}'"
    )))
}

fn parse_doc_cursor(cursor: Option<&str>) -> DomainResult<usize> {
    match cursor.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(0),
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| DomainError::InvalidInput(format!("Invalid pagination cursor '{raw}'"))),
    }
}

fn reject_unknown_attributes<'a>(names: impl Iterator<Item = &'a str>) -> DomainResult<()> {
    let errors: Vec<FieldProblem> = names
        .map(|name| FieldProblem::unknown_field(name, Vec::new()))
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(DomainError::Validation(ValidationReport {
            errors,
            warnings: Vec::new(),
        }))
    }
}
