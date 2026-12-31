//! GitHub Issues & Wiki outbound adapter (`v3.0` hexagonal architecture).
//!
//! Implements [`Backend`], [`CorePort`], [`GraphPort`] (GitHub sub-issues),
//! [`KnowledgePort`] (pure-Rust `git` CLI [`GitHubWiki`]), [`HistoryPort`]
//! (issue timeline events), [`DocAttachmentPort`] (wiki `.track-attachments/`),
//! and [`LabelWritePort`]. Leaves `as_deletable()`, `as_attachments()`,
//! `as_batch()`, and `as_schema_admin()` as `None`.

mod convert;
pub(crate) mod wiki;

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::sync::OnceLock;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::RequestBuilder;
use ureq::typestate::{WithBody, WithoutBody};

use crate::adapters::http::{self, AuthedHttp, RawPage, Response, fetch_pages_to_end};
use crate::domain::query::{NumberedPage, paginate_numbered_pages, parse_offset_cursor};
use crate::domain::{
    ActorRef, AssigneeFilter, Attachment, AttachmentUpload, BodyPatch, Comment, CreateDoc,
    CreateWorkItem, DocPatch, DocRef, Document, DomainError, DomainResult, FieldProblem,
    FilterSpec, HistoryEvent, LabelRef, LinkTypeDef, Page, PageReq, Patch, Project, ProjectRef,
    ProjectSchema, QueryInput, Relation, RelationKind, SortOrder, StageCategory, TransitionRequest,
    UpsertLabel, ValidationReport, WorkItem, WorkItemPatch, WorkflowQueryDef,
    check_expected_version, unicode_eq_ignore_case,
};
use crate::ports::{
    AssigneePolicy, Backend, Capabilities, CorePort, DocAttachmentPort, FilterCaps, GraphPort,
    HistoryPort, IssueField, IssuePolicy, KnowledgePort, LabelWritePort,
};

use convert::{
    CreateGitHubComment, CreateGitHubIssue, CreateGitHubLabel, GitHubComment, GitHubIssue,
    GitHubLabel, GitHubMilestone, GitHubRepo, GitHubSearchResult, GitHubSubIssue,
    GitHubTimelineEvent, GitHubUser, UpdateGitHubIssue, UpdateGitHubLabel, compile_query,
    create_issue_payload, github_comment_to_domain, github_issue_to_work_item, github_label_to_ref,
    github_project_schema, github_repo_to_project, github_timeline_to_events, github_user_to_actor,
    parse_repo_from_api_url, resolve_transition_target,
};
use wiki::{GitHubWiki, WikiAttachment, WikiPage, slugify};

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
            priority_sort: false,
            ready_dag: false,
        },
        deletable_items: false,
        relation_kinds: BTreeSet::from([RelationKind::ParentOf, RelationKind::ChildOf]),
        unlink: true,
        knowledge_base: true,
        knowledge_hierarchy: true,
        knowledge_comments: false,
        history: true,
        item_attachments: false,
        comment_attachments: false,
        doc_attachments: true,
        atomic_batch: false,
        label_write: true,
        schema_ddl: false,
        optimistic_locking: true,
    }
}

fn map_item_not_found(err: DomainError, key: &str) -> DomainError {
    match err {
        DomainError::Api { status: 404, .. } => DomainError::ItemNotFound(key.to_string()),
        other => other,
    }
}

fn map_project_not_found(err: DomainError, project: &str) -> DomainError {
    match err {
        DomainError::Api { status: 404, .. } => DomainError::ProjectNotFound(project.to_string()),
        other => other,
    }
}

/// Outbound adapter for GitHub Issues REST API and GitHub Wikis.
pub struct GitHubAdapter {
    http: AuthedHttp,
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
        let auth_value = if token.is_empty() {
            String::new()
        } else {
            format!("Bearer {token}")
        };
        let secrets = if token.is_empty() {
            Vec::new()
        } else {
            vec![token.to_string(), auth_value.clone()]
        };
        Self {
            http: AuthedHttp::new(
                http::agent(use_system_certs),
                "Authorization",
                auth_value,
                secrets,
                error_message,
            ),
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

    /// Lazily initialized [`GitHubWiki`] manager for this repository.
    pub(crate) fn wiki(&self) -> &GitHubWiki {
        self.wiki
            .get_or_init(|| GitHubWiki::new(&self.base_url, &self.owner, &self.repo, &self.token))
    }

    fn is_configured_repo(&self, project_key: &str) -> bool {
        project_key.eq_ignore_ascii_case(&format!("{}/{}", self.owner, self.repo))
    }

    fn repo_matches(owner: &str, repo: &str, target_owner: &str, target_repo: &str) -> bool {
        owner.eq_ignore_ascii_case(target_owner) && repo.eq_ignore_ascii_case(target_repo)
    }

    fn resolve_repo_pair(&self, project_key: Option<&str>) -> (String, String) {
        match project_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(proj) => match proj.split_once('/') {
                Some((owner, repo)) if !owner.is_empty() && !repo.is_empty() => {
                    (owner.to_string(), repo.to_string())
                }
                _ => (self.owner.clone(), proj.to_string()),
            },
            None => (self.owner.clone(), self.repo.clone()),
        }
    }

    fn resolve_issue_number_for_repo(
        &self,
        key: &str,
        expected_owner: &str,
        expected_repo: &str,
    ) -> DomainResult<u64> {
        let (repo_opt, number) = parse_issue_key(key)?;
        if let Some((owner, repo)) = repo_opt
            && !Self::repo_matches(&owner, &repo, expected_owner, expected_repo)
        {
            return Err(DomainError::InvalidInput(format!(
                "Issue '{key}' belongs to '{owner}/{repo}', not target repository '{expected_owner}/{expected_repo}'"
            )));
        }
        Ok(number)
    }

    fn resolve_configured_issue_number(&self, key: &str) -> DomainResult<u64> {
        self.resolve_issue_number_for_repo(key, &self.owner, &self.repo)
    }

    fn repo_url_for(&self, owner: &str, repo: &str, path: &str) -> String {
        format!("{}/repos/{owner}/{repo}{path}", self.base_url)
    }

    fn repo_url(&self, path: &str) -> String {
        self.repo_url_for(&self.owner, &self.repo, path)
    }

    fn scoped_repo_url(&self, project_key: Option<&str>, path: &str) -> String {
        let (owner, repo) = self.resolve_repo_pair(project_key);
        self.repo_url_for(&owner, &repo, path)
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

    fn with_github_headers<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        self.http
            .authorized(request)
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
        self.http.check_response(response)
    }

    fn call(&self, request: RequestBuilder<WithoutBody>) -> DomainResult<Response> {
        let response = self
            .with_github_headers(request)
            .call()
            .map_err(|err| self.http.map_err(err))?;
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
            .map_err(|err| self.http.map_err(err))?;
        self.check_response(response)
    }

    fn delete_json(&self, url: &str, body: &impl Serialize) -> DomainResult<Response> {
        let response = self
            .with_github_headers(self.http.agent().delete(url))
            .header("Content-Type", "application/json")
            .force_send_body()
            .send_json(body)
            .map_err(|err| self.http.map_err(err))?;
        self.check_response(response)
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        self.http.read_json(self.call(self.http.agent().get(url))?)
    }

    fn get_json_with_etag<T: DeserializeOwned>(
        &self,
        url: &str,
    ) -> DomainResult<(T, Option<String>)> {
        let response = self.call(self.http.agent().get(url))?;
        let etag = extract_etag(&response);
        Ok((self.http.read_json(response)?, etag))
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

    fn fetch_issue_raw_in(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        key: &str,
    ) -> DomainResult<(GitHubIssue, Option<String>)> {
        self.get_json_with_etag(&self.repo_url_for(owner, repo, &format!("/issues/{number}")))
            .map_err(|err| map_item_not_found(err, key))
    }

    fn fetch_issue_raw(
        &self,
        number: u64,
        key: &str,
    ) -> DomainResult<(GitHubIssue, Option<String>)> {
        self.fetch_issue_raw_in(&self.owner, &self.repo, number, key)
    }

    fn create_issue_raw_in(
        &self,
        owner: &str,
        repo: &str,
        payload: &CreateGitHubIssue,
    ) -> DomainResult<(GitHubIssue, Option<String>)> {
        let project_key = format!("{owner}/{repo}");
        let response = self
            .send_json(
                self.http
                    .agent()
                    .post(&self.repo_url_for(owner, repo, "/issues")),
                payload,
            )
            .map_err(|err| map_project_not_found(err, &project_key))?;
        let etag = extract_etag(&response);
        Ok((self.http.read_json(response)?, etag))
    }

    fn update_issue_raw_in(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        payload: &UpdateGitHubIssue,
        key: &str,
    ) -> DomainResult<(GitHubIssue, Option<String>)> {
        let response = self
            .send_json(
                self.http.agent().patch(&self.repo_url_for(
                    owner,
                    repo,
                    &format!("/issues/{number}"),
                )),
                payload,
            )
            .map_err(|err| map_item_not_found(err, key))?;
        let etag = extract_etag(&response);
        Ok((self.http.read_json(response)?, etag))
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

    fn add_sub_issue_in(
        &self,
        owner: &str,
        repo: &str,
        parent_number: u64,
        child_id: u64,
        parent_key: &str,
    ) -> DomainResult<()> {
        let body = serde_json::json!({
            "sub_issue_id": child_id,
            "replace_parent": true,
        });
        self.send_json(
            self.http.agent().post(&self.repo_url_for(
                owner,
                repo,
                &format!("/issues/{parent_number}/sub_issues"),
            )),
            &body,
        )
        .map_err(|err| map_item_not_found(err, parent_key))?;
        Ok(())
    }

    fn remove_sub_issue_in(
        &self,
        owner: &str,
        repo: &str,
        parent_number: u64,
        child_id: u64,
    ) -> DomainResult<()> {
        let body = serde_json::json!({
            "sub_issue_id": child_id,
        });
        self.delete_json(
            &self.repo_url_for(owner, repo, &format!("/issues/{parent_number}/sub_issue")),
            &body,
        )?;
        Ok(())
    }

    fn update_fields(
        &self,
        key: &str,
        patch: &WorkItemPatch,
        transition: Option<&TransitionRequest>,
    ) -> DomainResult<WorkItem> {
        reject_unknown_attributes(patch.attributes.keys().map(String::as_str))?;

        self.issue_policy().check_patch(patch)?;
        let number = self.resolve_configured_issue_number(key)?;
        let parent = match &patch.parent_key {
            Patch::Set(parent_key) => {
                let parent_number = self.resolve_configured_issue_number(parent_key)?;
                if parent_number == number {
                    return Err(DomainError::InvalidInput(
                        "An issue cannot be its own parent".into(),
                    ));
                }
                Some((parent_key, parent_number))
            }
            _ => None,
        };
        let mut update = UpdateGitHubIssue::default();
        if let Some(req) = transition {
            if !req.transition_attributes.is_empty() {
                return Err(DomainError::Unsupported(
                    "GitHub does not support transition attributes".into(),
                ));
            }
            let (state, reason) = resolve_transition_target(&req.target)?;
            update.state = Some(state.into());
            update.state_reason = reason.map(str::to_owned);
        }
        // Always fetch first so pull requests are never mutated and expected_version is enforced.
        let (existing_issue, existing_etag) = self.fetch_issue_raw(number, key)?;
        if existing_issue.is_pull_request() {
            return Err(DomainError::ItemNotFound(key.to_string()));
        }
        let actual_version = existing_etag
            .as_deref()
            .or(Some(existing_issue.updated_at.as_str()));
        check_expected_version(patch.expected_version.as_deref(), actual_version, key)?;

        if let Some(req) = transition {
            check_expected_version(req.expected_version.as_deref(), actual_version, key)?;
        }
        update.title.clone_from(&patch.title);
        update.body = patch
            .body
            .apply(existing_issue.body.as_deref())
            .map(|opt| opt.unwrap_or_default());

        let existing_labels: Vec<String> = existing_issue
            .labels
            .iter()
            .map(|l| l.name.clone())
            .collect();
        update.labels = patch.labels.apply_to(&existing_labels);

        update.assignees = match &patch.assignees {
            Patch::Unchanged => None,
            Patch::Clear => Some(Vec::new()),
            Patch::Set(list) => Some(list.clone()),
        };

        update.milestone = match &patch.milestone {
            Patch::Unchanged => None,
            Patch::Clear => Some(None),
            Patch::Set(m) => Some(Some(self.resolve_milestone_number_in(
                &self.owner,
                &self.repo,
                m,
            )?)),
        };

        let (updated_issue, etag) = if !update.is_empty() {
            self.update_issue_raw_in(&self.owner, &self.repo, number, &update, key)?
        } else {
            (existing_issue, existing_etag)
        };

        let mut parent_override = None;
        if let Some((parent_key, parent_number)) = parent {
            self.add_sub_issue_in(
                &self.owner,
                &self.repo,
                parent_number,
                updated_issue.id,
                parent_key,
            )?;
            parent_override = Some(Some(format!(
                "{}/{}#{parent_number}",
                self.owner, self.repo
            )));
        } else if matches!(patch.parent_key, Patch::Clear) {
            if let Some(parent_url) = updated_issue.parent_issue_url.as_deref()
                && let Some(parent_key) = convert::parse_issue_key_from_api_url(parent_url)
                && let Ok((repo_opt, parent_number)) = parse_issue_key(&parent_key)
            {
                let (p_owner, p_repo) =
                    repo_opt.unwrap_or_else(|| (self.owner.clone(), self.repo.clone()));
                self.remove_sub_issue_in(&p_owner, &p_repo, parent_number, updated_issue.id)
                    .map_err(|err| map_item_not_found(err, &parent_key))?;
            }
            parent_override = Some(None);
        }

        if let Some(comment) = transition
            .and_then(|t| t.comment.as_deref())
            .filter(|s| !s.is_empty())
        {
            self.add_comment(key, comment)?;
        }

        let mut item = github_issue_to_work_item(updated_issue, &self.owner, &self.repo, etag);
        if let Some(override_parent) = parent_override {
            item.parent_key = override_parent;
        }
        Ok(item)
    }

    fn resolve_milestone_number_in(
        &self,
        owner: &str,
        repo: &str,
        milestone: &str,
    ) -> DomainResult<u64> {
        let trimmed = milestone.trim();
        if let Ok(number) = trimmed.parse::<u64>() {
            return Ok(number);
        }
        let milestones: Vec<GitHubMilestone> =
            self.get_all_pages(&self.repo_url_for(owner, repo, "/milestones?state=all"))?;
        milestones
            .into_iter()
            .find(|m| unicode_eq_ignore_case(&m.title, trimmed))
            .map(|m| m.number)
            .ok_or_else(|| {
                DomainError::InvalidInput(format!(
                    "Milestone '{milestone}' not found in '{owner}/{repo}'"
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

    fn wiki_attachment_to_domain(att: WikiAttachment) -> Attachment {
        Attachment {
            id: att.path,
            name: att.name,
            size: att.size,
            mime_type: att.mime_type,
            url: att.url,
            created_at: None,
            author: None,
            comment_id: None,
            markdown: Some(att.markdown),
        }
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
                    issues_count: None,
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
        let offset = parse_offset_cursor(page_req.cursor.as_deref())?;
        let parent_slugs: HashSet<String> = pages.iter().filter_map(|p| p.parent.clone()).collect();
        let page = Page::paginate_vec(pages, offset, page_req.limit);
        let items = page
            .items
            .into_iter()
            .map(|p| {
                let has_children = parent_slugs.contains(&p.slug);
                self.wiki_page_to_document(p, has_children)
            })
            .collect();
        Ok(Page {
            items,
            next_cursor: page.next_cursor,
            total: page.total,
        })
    }
}

// ============================================================================
// Port Implementations
// ============================================================================

/// On GitHub, v2 sorted all issues for `recent`, including closed ones.
pub(crate) fn template_overrides() -> Vec<WorkflowQueryDef> {
    let open = FilterSpec {
        stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
        ..Default::default()
    };
    vec![
        WorkflowQueryDef {
            name: "recent".into(),
            description: "All issues by last update".into(),
            query: QueryInput::Filter(Box::new(FilterSpec {
                sort: Some(SortOrder::UpdatedDesc),
                ..Default::default()
            })),
        },
        WorkflowQueryDef {
            name: "enhancements".into(),
            description: "Open issues labeled enhancement".into(),
            query: QueryInput::Filter(Box::new(FilterSpec {
                labels_all: vec!["enhancement".into()],
                ..open.clone()
            })),
        },
        WorkflowQueryDef {
            name: "no_assignee".into(),
            description: "Unassigned open issues".into(),
            query: QueryInput::Filter(Box::new(FilterSpec {
                assignee: Some(AssigneeFilter::Unassigned),
                ..open
            })),
        },
    ]
}

impl Backend for GitHubAdapter {
    fn template_overrides(&self) -> Vec<WorkflowQueryDef> {
        template_overrides()
    }

    fn issue_policy(&self) -> IssuePolicy {
        const UNSUPPORTED: &str =
            "The GitHub adapter cannot write issue types or priorities. Use --label instead.";
        IssuePolicy {
            assignees: AssigneePolicy::Multiple,
            aliases: &[("Assignee", IssueField::Assignee)],
            kind_read_only: Some(UNSUPPORTED),
            priority_read_only: Some(UNSUPPORTED),
            ..Default::default()
        }
    }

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

    fn as_doc_attachments(&self) -> Option<&dyn DocAttachmentPort> {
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
        let (repo_opt, number) = parse_issue_key(key)?;
        let repo_path = repo_opt.map(|(owner, repo)| format!("{owner}/{repo}"));
        Ok(self.issues_web_url(repo_path.as_deref(), Some(number)))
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
            .map_err(|err| map_project_not_found(err, key_or_id))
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
        let number = self.resolve_configured_issue_number(key)?;
        let (issue, etag) = self.fetch_issue_raw(number, key)?;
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
        paginate_numbered_pages(&page_req, 100, |page, per_page| {
            let result =
                self.search_issues_raw(&q, compiled.sort, compiled.order, per_page, page)?;
            let raw_len = result.items.len();
            let total = Some(result.total_count);
            let items: Vec<WorkItem> = result
                .items
                .into_iter()
                .filter(|i| !i.is_pull_request())
                .map(|gh_issue| {
                    let (item_owner, item_repo) = gh_issue
                        .extra
                        .get("repository_url")
                        .and_then(|v| v.as_str())
                        .and_then(parse_repo_from_api_url)
                        .and_then(|path| path.split_once('/'))
                        .unwrap_or((self.owner.as_str(), self.repo.as_str()));
                    let item_owner = item_owner.to_string();
                    let item_repo = item_repo.to_string();
                    github_issue_to_work_item(gh_issue, &item_owner, &item_repo, None)
                })
                .collect();
            Ok(NumberedPage {
                items,
                raw_len,
                total,
            })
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
        self.create_item_with_checkpoint(cmd, None, &mut |_| Ok(()))
    }

    fn create_item_with_checkpoint(
        &self,
        cmd: &CreateWorkItem,
        existing: Option<&str>,
        checkpoint: &mut dyn FnMut(&str) -> DomainResult<()>,
    ) -> DomainResult<WorkItem> {
        reject_unknown_attributes(cmd.attributes.keys().map(String::as_str))?;
        self.issue_policy().check_create(cmd)?;
        let (owner, repo) = self.resolve_repo_pair(Some(&cmd.project_key));
        let initial = cmd
            .initial_status
            .as_ref()
            .map(resolve_transition_target)
            .transpose()?;
        let parent = cmd
            .parent_key
            .as_deref()
            .map(|key| {
                self.resolve_issue_number_for_repo(key, &owner, &repo)
                    .map(|number| (key, number))
            })
            .transpose()?;
        let partial = |key: &str, step, err: DomainError| DomainError::PartialCreate {
            key: key.to_owned(),
            step,
            message: err.to_string(),
        };

        let (mut created, mut etag) = if let Some(key) = existing {
            let number = self.resolve_issue_number_for_repo(key, &owner, &repo)?;
            let (issue, etag) = self
                .fetch_issue_raw_in(&owner, &repo, number, key)
                .map_err(|err| partial(key, "read-back", err))?;
            if issue.is_pull_request() {
                return Err(DomainError::ItemNotFound(key.into()));
            }
            (issue, etag)
        } else {
            let milestone = cmd
                .milestone
                .as_deref()
                .map(|m| self.resolve_milestone_number_in(&owner, &repo, m))
                .transpose()?;
            self.create_issue_raw_in(&owner, &repo, &create_issue_payload(cmd, milestone))?
        };
        let key = format!("{owner}/{repo}#{}", created.number);
        if existing.is_none() {
            checkpoint(&key).map_err(|err| partial(&key, "checkpoint", err))?;
        }

        if let Some(("closed", reason)) = initial
            && (created.state != "closed" || created.state_reason.as_deref() != reason)
        {
            let update = UpdateGitHubIssue {
                state: Some("closed".into()),
                state_reason: reason.map(str::to_owned),
                ..Default::default()
            };
            (created, etag) = self
                .update_issue_raw_in(&owner, &repo, created.number, &update, &key)
                .map_err(|err| partial(&key, "initial transition", err))?;
        }

        let id = created.id;
        let mut item = github_issue_to_work_item(created, &owner, &repo, etag);
        if let Some((parent_key, number)) = parent {
            let target = format!("{owner}/{repo}#{number}");
            if !item
                .parent_key
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case(&target))
            {
                self.add_sub_issue_in(&owner, &repo, number, id, parent_key)
                    .map_err(|err| partial(&key, "parent link", err))?;
                item.parent_key = Some(target);
            }
        }
        Ok(item)
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        self.update_fields(key, patch, None)
    }

    fn patch_with_transition(
        &self,
        key: &str,
        patch: &WorkItemPatch,
        transition: &TransitionRequest,
    ) -> Option<DomainResult<WorkItem>> {
        Some(self.update_fields(key, patch, Some(transition)))
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        self.update_fields(key, &WorkItemPatch::default(), Some(req))
    }

    fn list_comments(&self, key: &str, page_req: PageReq) -> DomainResult<Page<Comment>> {
        let number = self.resolve_configured_issue_number(key)?;
        paginate_numbered_pages(&page_req, 100, |page, per_page| {
            let url = format!(
                "{}?per_page={per_page}&page={page}",
                self.repo_url(&format!("/issues/{number}/comments")),
            );
            let batch: Vec<GitHubComment> = self
                .get_json(&url)
                .map_err(|err| map_item_not_found(err, key))?;
            let raw_len = batch.len();
            let items = batch.into_iter().map(github_comment_to_domain).collect();
            Ok(NumberedPage {
                items,
                raw_len,
                total: None,
            })
        })
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let number = self.resolve_configured_issue_number(key)?;
        let payload = CreateGitHubComment {
            body: body.to_string(),
        };
        let response = self
            .send_json(
                self.http
                    .agent()
                    .post(&self.repo_url(&format!("/issues/{number}/comments"))),
                &payload,
            )
            .map_err(|err| map_item_not_found(err, key))?;
        let comment: GitHubComment = self.http.read_json(response)?;
        Ok(github_comment_to_domain(comment))
    }
}

impl GraphPort for GitHubAdapter {
    fn supports_custom_relations(&self) -> bool {
        false
    }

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
        let number = self.resolve_configured_issue_number(key)?;
        let sub_issues: Vec<GitHubSubIssue> = self
            .get_all_pages(&self.repo_url(&format!("/issues/{number}/sub_issues")))
            .map_err(|err| map_item_not_found(err, key))?;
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
                    "GitHub only supports parent_of/child_of sub-issue relations, not '{other}'"
                )));
            }
        };

        let parent_number = self.resolve_configured_issue_number(parent_key)?;
        let child_number = self.resolve_configured_issue_number(child_key)?;
        let (child_issue, _) = self.fetch_issue_raw(child_number, child_key)?;
        self.add_sub_issue_in(
            &self.owner,
            &self.repo,
            parent_number,
            child_issue.id,
            parent_key,
        )
    }

    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()> {
        let parent_number = self.resolve_configured_issue_number(from)?;
        if relation_id.contains('#') {
            let child_number = self.resolve_configured_issue_number(relation_id)?;
            let (child_issue, _) = self.fetch_issue_raw(child_number, relation_id)?;
            return self
                .remove_sub_issue_in(&self.owner, &self.repo, parent_number, child_issue.id)
                .map_err(|err| map_item_not_found(err, from));
        }

        let raw_num = relation_id.trim().parse::<u64>().map_err(|_| {
            DomainError::InvalidInput(format!(
                "Invalid GitHub sub-issue relation id '{relation_id}'; expected numeric sub_issue_id or issue key"
            ))
        })?;

        match self.remove_sub_issue_in(&self.owner, &self.repo, parent_number, raw_num) {
            Ok(()) => Ok(()),
            Err(DomainError::Api {
                status: 404 | 422, ..
            }) => {
                // Retry treating a bare numeric ID as an issue number resolved to its DB id.
                let (child_issue, _) = self.fetch_issue_raw(raw_num, relation_id)?;
                if child_issue.id == raw_num {
                    return Err(DomainError::ItemNotFound(relation_id.to_string()));
                }
                self.remove_sub_issue_in(&self.owner, &self.repo, parent_number, child_issue.id)
                    .map_err(|err| map_item_not_found(err, from))
            }
            Err(err) => Err(err),
        }
    }
}

impl KnowledgePort for GitHubAdapter {
    fn get_doc(&self, key: &str) -> DomainResult<Document> {
        let slug = self.normalize_doc_slug(key);
        let wiki = self.wiki();
        let page = wiki.get_page(slug)?;
        let has_children = wiki.has_child_pages(slug).unwrap_or(false);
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
            || !patch.labels.is_unchanged()
        {
            Some(wiki.get_page(slug)?)
        } else {
            None
        };

        let content_owned = patch
            .body
            .apply(existing.as_ref().map(|p| p.content.as_str()))
            .map(|opt| opt.unwrap_or_default());

        let existing_tags: &[String] = existing.as_ref().map(|p| p.tags.as_slice()).unwrap_or(&[]);
        let tags = patch.labels.apply_to(existing_tags);

        let page =
            wiki.update_page(slug, patch.title.as_deref(), content_owned.as_deref(), tags)?;
        let has_children = wiki.has_child_pages(slug).unwrap_or(false);
        Ok(self.wiki_page_to_document(page, has_children))
    }

    fn delete_doc(&self, key: &str) -> DomainResult<()> {
        self.wiki().delete_page(self.normalize_doc_slug(key))
    }

    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        let slug = self.normalize_doc_slug(parent_key);
        let wiki = self.wiki();
        let pages = wiki.get_child_pages(slug)?;
        Ok(pages
            .into_iter()
            .map(|p| {
                let has_children = wiki.has_child_pages(&p.slug).unwrap_or(false);
                self.wiki_page_to_document(p, has_children)
            })
            .collect())
    }

    fn move_doc(&self, key: &str, new_parent_key: Option<&str>) -> DomainResult<Document> {
        let slug = self.normalize_doc_slug(key);
        let parent_slug = new_parent_key.map(|p| self.normalize_doc_slug(p));
        let wiki = self.wiki();
        let page = wiki.move_page(slug, parent_slug)?;
        let has_children = wiki.has_child_pages(&page.slug).unwrap_or(false);
        Ok(self.wiki_page_to_document(page, has_children))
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

impl DocAttachmentPort for GitHubAdapter {
    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        let slug = self.normalize_doc_slug(doc_key);
        Ok(self
            .wiki()
            .list_attachments(slug)?
            .into_iter()
            .map(Self::wiki_attachment_to_domain)
            .collect())
    }

    fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        let slug = self.normalize_doc_slug(doc_key);
        Ok(self
            .wiki()
            .add_attachments(slug, upload)?
            .into_iter()
            .map(Self::wiki_attachment_to_domain)
            .collect())
    }
}

impl HistoryPort for GitHubAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        let number = self.resolve_configured_issue_number(key)?;
        let raw: Vec<Value> = self
            .get_all_pages(&self.repo_url(&format!("/issues/{number}/timeline")))
            .map_err(|err| map_item_not_found(err, key))?;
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
        let response =
            self.send_json(self.http.agent().post(&self.repo_url("/labels")), &payload)?;
        let label: GitHubLabel = self.http.read_json(response)?;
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
        let response = self.send_json(self.http.agent().patch(&url), &payload)?;
        let label: GitHubLabel = self.http.read_json(response)?;
        Ok(github_label_to_ref(label))
    }

    fn delete_label(&self, name: &str) -> DomainResult<()> {
        let url = self.repo_url(&format!("/labels/{}", urlencoding::encode(name)));
        self.call(self.http.agent().delete(&url))?;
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

/// Parse an issue key from `"42"`, `"#42"`, or `"owner/repo#42"`, returning
/// `(Option<(owner, repo)>, number)`. Rejects malformed prefixes such as `"garbage#42"`.
fn parse_issue_key(id: &str) -> DomainResult<(Option<(String, String)>, u64)> {
    let trimmed = id.trim();
    if let Ok(n) = trimmed.parse::<u64>() {
        return Ok((None, n));
    }
    if let Some((prefix, num_str)) = trimmed.rsplit_once('#')
        && let Ok(n) = num_str.parse::<u64>()
    {
        if prefix.is_empty() {
            return Ok((None, n));
        }
        if let Some((owner, repo)) = prefix.split_once('/')
            && !owner.is_empty()
            && !repo.is_empty()
            && !repo.contains('/')
            && !prefix.chars().any(char::is_whitespace)
        {
            return Ok((Some((owner.to_string(), repo.to_string())), n));
        }
    }
    Err(DomainError::InvalidInput(format!(
        "Invalid GitHub issue identifier: '{id}'. Expected a number or 'owner/repo#number' format."
    )))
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
