//! GitLab REST v4 (and Work Item GraphQL hierarchy) v3.0 adapter.

mod models;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Number, Value, json};
use ureq::typestate::WithBody;
use ureq::unversioned::multipart::Form;
use ureq::{Agent, RequestBuilder};

use crate::adapters::http::{self, RawPage, Response, fetch_pages_to_end, read_json};
use crate::domain::activity::{Comment, HistoryEvent, canonical_field_name};
use crate::domain::doc::{
    Attachment, AttachmentUpload, AttachmentUploadFile, CreateDoc, DocPatch, DocRef, Document,
};
use crate::domain::error::{DomainError, DomainResult};
use crate::domain::graph::{LinkTypeDef, LinkTypeMap, Relation, RelationKind};
use crate::domain::item::{
    ActorRef, AttributeValue, LabelRef, ProjectRef, StageCategory, UpsertLabel, WorkItem,
    WorkflowStatus,
};
use crate::domain::mutation::{
    BodyPatch, CreateWorkItem, LabelPatch, Patch, TransitionRequest, TransitionTarget,
    WorkItemPatch,
};
use crate::domain::query::{AssigneeFilter, FilterSpec, Page, PageReq, QueryInput, SortOrder};
use crate::domain::schema::{
    FieldSchemaDef, FieldValueType, Project, ProjectSchema, StatusSchemaDef,
};
use crate::domain::strings::{contains_ignore_case, unicode_eq_ignore_case};
use crate::ports::{
    AttachmentPort, Backend, Capabilities, CorePort, DeletablePort, FilterCaps, GraphPort,
    HistoryPort, KnowledgePort, LabelWritePort,
};

use models::*;

const MAX_PER_PAGE: usize = 100;
const MAX_REDIRECTS: usize = 5;
const ATTACHMENT_BLOCK_START: &str = "<!-- track:attachments:start -->";
const ATTACHMENT_BLOCK_END: &str = "<!-- track:attachments:end -->";

const LINK_TYPE_DEFAULTS: &[(&str, &str)] = &[
    ("relates", "relates_to"),
    ("relates_to", "relates_to"),
    ("depends", "blocks"),
    ("required", "is_blocked_by"),
    ("blocks", "blocks"),
    ("blocked_by", "is_blocked_by"),
    ("duplicates", "relates_to"),
    ("duplicated-by", "relates_to"),
    ("duplicated_by", "relates_to"),
];

fn gitlab_capabilities() -> &'static Capabilities {
    static CAPS: OnceLock<Capabilities> = OnceLock::new();
    CAPS.get_or_init(|| Capabilities {
        backend_kind: Cow::Borrowed("gitlab"),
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
        deletable_items: true,
        relation_kinds: BTreeSet::from([
            RelationKind::Blocks,
            RelationKind::BlockedBy,
            RelationKind::ParentOf,
            RelationKind::RelatesTo,
        ]),
        unlink: true,
        knowledge_base: true,
        knowledge_hierarchy: false,
        knowledge_comments: false,
        history: true,
        item_attachments: true,
        comment_attachments: false,
        atomic_batch: false,
        label_write: true,
        schema_ddl: false,
        optimistic_locking: false,
    })
}

/// GitLab REST v4 v3.0 adapter.
pub struct GitLabAdapter {
    agent: Agent,
    base_url: String,
    token: String,
    project_id: Option<String>,
    link_types: LinkTypeMap,
}

impl GitLabAdapter {
    pub fn new(
        base_url: &str,
        token: &str,
        project_id: Option<&str>,
        use_system_certs: bool,
    ) -> Self {
        Self {
            agent: http::agent(use_system_certs),
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            project_id: project_id.map(str::to_string),
            link_types: LinkTypeMap::new(LINK_TYPE_DEFAULTS, HashMap::new()),
        }
    }

    pub fn with_link_mappings(mut self, mappings: HashMap<String, String>) -> Self {
        self.link_types = LinkTypeMap::new(LINK_TYPE_DEFAULTS, mappings);
        self
    }

    fn project_id_str(&self) -> String {
        self.project_id
            .clone()
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn configured_project_id(&self) -> DomainResult<&str> {
        self.project_id.as_deref().ok_or_else(|| DomainError::Api {
            status: 0,
            message: "GitLab project_id is not configured. Set via 'track config set gitlab.project_id <ID>' or GITLAB_PROJECT_ID env var".to_string(),
        })
    }

    fn project_url(&self, path: &str) -> DomainResult<String> {
        Ok(format!(
            "{}/projects/{}{}",
            self.base_url,
            urlencoding::encode(self.configured_project_id()?),
            path
        ))
    }

    fn instance_web_url(&self) -> &str {
        self.base_url
            .strip_suffix("/api/v4")
            .unwrap_or(&self.base_url)
    }

    fn project_web_url(&self) -> DomainResult<String> {
        let project_id = self.configured_project_id()?;
        if !project_id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(format!(
                "{}/{}",
                self.instance_web_url(),
                project_id.trim_matches('/')
            ));
        }
        self.get_project_raw(project_id)?
            .web_url
            .ok_or_else(|| DomainError::Api {
                status: 0,
                message: format!("GitLab returned no web_url for project {project_id}"),
            })
    }

    fn graphql_url(&self) -> String {
        if let Some(prefix) = self.base_url.strip_suffix("/api/v4") {
            format!("{prefix}/api/graphql")
        } else {
            format!("{}/graphql", self.base_url)
        }
    }

    /// Prevent `PRIVATE-TOKEN` from being forwarded to cross-origin redirects.
    fn authorized<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        request
            .config()
            .max_redirects(0)
            .build()
            .header("PRIVATE-TOKEN", &self.token)
            .header("Accept", "application/json")
    }

    fn check_response(&self, response: Response) -> DomainResult<Response> {
        let status = response.status();
        if status.is_redirection()
            && let Some(location) = response.headers().get("location")
        {
            return Err(DomainError::Api {
                status: status.as_u16(),
                message: format!(
                    "GitLab redirected this request to {}. Only GET requests follow redirects, and only to the configured server, so that the token is not sent to another host. Check the GitLab URL.",
                    String::from_utf8_lossy(location.as_bytes())
                ),
            });
        }
        http::check_response(response, error_message)
    }

    fn get(&self, url: &str) -> DomainResult<Response> {
        let mut current = url.to_string();
        let mut redirects = 0;
        loop {
            let response = self
                .authorized(self.agent.get(&current))
                .call()
                .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
            match same_origin_redirect(&current, &response) {
                Some(target) if redirects < MAX_REDIRECTS => {
                    current = target;
                    redirects += 1;
                }
                _ => return self.check_response(response),
            }
        }
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        read_json(self.get(url)?)
    }

    fn get_all_pages<T: DeserializeOwned>(&self, path: &str) -> DomainResult<Vec<T>> {
        let mut page = 1usize;
        fetch_pages_to_end(&format!("GitLab GET {path}"), || {
            let url = self.project_url(&format!("{path}?per_page={MAX_PER_PAGE}&page={page}"))?;
            let batch: Vec<T> = self.get_json(&url)?;
            page += 1;
            let last = batch.len() < MAX_PER_PAGE;
            Ok(RawPage { items: batch, last })
        })
    }

    fn send_json(
        &self,
        request: RequestBuilder<WithBody>,
        body: &impl Serialize,
    ) -> DomainResult<Response> {
        let response = self
            .authorized(request)
            .header("Content-Type", "application/json")
            .send_json(body)
            .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
        self.check_response(response)
    }

    fn post_json<T: DeserializeOwned>(&self, url: &str, body: &impl Serialize) -> DomainResult<T> {
        read_json(self.send_json(self.agent.post(url), body)?)
    }

    fn put_json<T: DeserializeOwned>(&self, url: &str, body: &impl Serialize) -> DomainResult<T> {
        read_json(self.send_json(self.agent.put(url), body)?)
    }

    fn delete(&self, url: &str) -> DomainResult<()> {
        let response = self
            .authorized(self.agent.delete(url))
            .call()
            .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
        self.check_response(response)?;
        Ok(())
    }

    fn post_file<T: DeserializeOwned>(
        &self,
        url: &str,
        file: &AttachmentUploadFile,
    ) -> DomainResult<T> {
        let form = Form::new().part("file", http::file_part(file)?);
        let response = self
            .authorized(self.agent.post(url))
            .send(form)
            .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
        read_json(self.check_response(response)?)
    }

    fn get_project_raw(&self, id: &str) -> DomainResult<GitLabProject> {
        self.get_json(&format!(
            "{}/projects/{}",
            self.base_url,
            urlencoding::encode(id)
        ))
    }

    fn get_issue_raw(&self, iid: u64) -> DomainResult<GitLabIssue> {
        self.get_json(&self.project_url(&format!("/issues/{iid}"))?)
    }

    fn fetch_project_issues(
        &self,
        query: &GitLabQueryParams,
        per_page: usize,
        page: usize,
    ) -> DomainResult<(Vec<GitLabIssue>, Option<u64>)> {
        let mut url = self.project_url(&format!("/issues?per_page={per_page}&page={page}"))?;
        let params: [(&str, Option<&str>); 7] = [
            (
                "search",
                (!query.search.is_empty()).then_some(query.search.as_str()),
            ),
            ("state", query.state.as_deref()),
            ("labels", query.labels.as_deref()),
            ("milestone", query.milestone.as_deref()),
            ("updated_after", query.updated_after.as_deref()),
            ("order_by", query.order_by.as_deref()),
            ("sort", query.sort.as_deref()),
        ];
        for (key, value) in params {
            if let Some(value) = value {
                url.push_str(&format!("&{key}={}", urlencoding::encode(value)));
            }
        }
        if let Some(assignee) = query.assignee_username.as_deref().filter(|s| !s.is_empty()) {
            if assignee == "@me" || assignee.eq_ignore_ascii_case("me") {
                url.push_str("&scope=assigned_to_me");
            } else if assignee.eq_ignore_ascii_case("none") {
                url.push_str("&assignee_id=None");
            } else {
                let name = assignee.strip_prefix('@').unwrap_or(assignee);
                url.push_str(&format!(
                    "&assignee_username[]={}",
                    urlencoding::encode(name)
                ));
            }
        }

        let response = self.get(&url)?;
        let total = response
            .headers()
            .get("x-total")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let issues: Vec<GitLabIssue> = read_json(response)?;
        Ok((issues, total))
    }

    fn set_work_item_parent(
        &self,
        child_global_id: u64,
        parent_global_id: u64,
    ) -> DomainResult<()> {
        let query = format!(
            r#"mutation {{ workItemUpdate(input: {{ id: "gid://gitlab/Issue/{child_global_id}", hierarchyWidget: {{ parentId: "gid://gitlab/Issue/{parent_global_id}" }} }}) {{ workItem {{ id }} errors }} }}"#
        );
        let result: Value = self.post_json(&self.graphql_url(), &json!({ "query": query }))?;
        if let Some(arr) = result.get("errors").and_then(Value::as_array)
            && !arr.is_empty()
        {
            let msg = arr
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(DomainError::Api {
                status: 0,
                message: format!("GraphQL error: {msg}"),
            });
        }
        if let Some(arr) = result
            .get("data")
            .and_then(|d| d.get("workItemUpdate"))
            .and_then(|u| u.get("errors"))
            .and_then(Value::as_array)
            && !arr.is_empty()
        {
            let msg = arr
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(DomainError::Api {
                status: 0,
                message: format!("Failed to set parent: {msg}"),
            });
        }
        Ok(())
    }

    fn find_user_id(&self, username: &str) -> DomainResult<u64> {
        let username = username.strip_prefix('@').unwrap_or(username);
        if let Ok(id) = username.parse::<u64>() {
            let user: GitLabUser = self.get_json(&format!("{}/users/{id}", self.base_url))?;
            if user.id != id {
                return Err(DomainError::Api {
                    status: 404,
                    message: format!("GitLab user id '{id}' resolved to {}", user.id),
                });
            }
            return Ok(user.id);
        }
        let members: Vec<GitLabUser> =
            self.get_json(&self.project_url(&format!("/members/all?per_page={MAX_PER_PAGE}"))?)?;
        if let Some(m) = members
            .into_iter()
            .find(|u| unicode_eq_ignore_case(&u.username, username))
        {
            return Ok(m.id);
        }
        let users: Vec<GitLabUser> = self.get_json(&format!(
            "{}/users?username={}",
            self.base_url,
            urlencoding::encode(username)
        ))?;
        users
            .into_iter()
            .find(|u| unicode_eq_ignore_case(&u.username, username))
            .map(|u| u.id)
            .ok_or_else(|| DomainError::Api {
                status: 404,
                message: format!("GitLab user '{username}' not found"),
            })
    }

    fn resolve_assignee_ids(&self, assignees: &[String]) -> DomainResult<Vec<u64>> {
        match assignees {
            [] => Ok(Vec::new()),
            [s] if matches!(s.as_str(), "" | "0" | "@0") => Ok(Vec::new()),
            list => list.iter().map(|u| self.find_user_id(u)).collect(),
        }
    }

    fn find_label_id(&self, name: &str) -> DomainResult<u64> {
        let labels: Vec<GitLabLabel> = self.get_all_pages("/labels")?;
        labels
            .into_iter()
            .find(|l| l.name == name)
            .map(|l| l.id)
            .ok_or_else(|| DomainError::InvalidInput(format!("Label '{name}' not found")))
    }

    fn add_note_raw(&self, iid: u64, body: &str) -> DomainResult<GitLabNote> {
        self.post_json(
            &self.project_url(&format!("/issues/{iid}/notes"))?,
            &CreateGitLabNote {
                body: body.to_string(),
            },
        )
    }

    fn list_wiki_pages_raw(&self, with_content: bool) -> DomainResult<Vec<GitLabWikiPage>> {
        self.get_json(&self.project_url(&format!(
            "/wikis?with_content={}",
            if with_content { 1 } else { 0 }
        ))?)
    }

    fn get_wiki_page_raw(&self, slug: &str) -> DomainResult<GitLabWikiPage> {
        self.get_json(&self.project_url(&format!("/wikis/{}", urlencoding::encode(slug)))?)
    }

    fn update_wiki_page_raw(
        &self,
        slug: &str,
        update: &UpdateGitLabWikiPage,
    ) -> DomainResult<GitLabWikiPage> {
        self.put_json(
            &self.project_url(&format!("/wikis/{}", urlencoding::encode(slug)))?,
            update,
        )
    }
}

impl Backend for GitLabAdapter {
    fn capabilities(&self) -> &Capabilities {
        gitlab_capabilities()
    }

    fn as_deletable(&self) -> Option<&dyn DeletablePort> {
        Some(self)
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

    fn as_attachments(&self) -> Option<&dyn AttachmentPort> {
        Some(self)
    }

    fn as_label_write(&self) -> Option<&dyn LabelWritePort> {
        Some(self)
    }
}

impl CorePort for GitLabAdapter {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        let user: GitLabUser = self.get_json(&format!("{}/user", self.base_url))?;
        Ok(Some(gitlab_user_to_actor(&user)))
    }

    fn web_url(&self, item_key: Option<&str>) -> DomainResult<String> {
        let iid = item_key.map(parse_issue_iid).transpose()?;
        let issues_url = format!("{}/-/issues", self.project_web_url()?);
        Ok(match iid {
            Some(iid) => format!("{issues_url}/{iid}"),
            None => issues_url,
        })
    }

    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        let projects: Vec<GitLabProject> = self.get_json(&format!(
            "{}/projects?membership=true&per_page=100&order_by=updated_at",
            self.base_url
        ))?;
        Ok(projects.into_iter().map(gitlab_project_to_domain).collect())
    }

    fn get_project(&self, key_or_id: &str) -> DomainResult<Project> {
        Ok(gitlab_project_to_domain(self.get_project_raw(key_or_id)?))
    }

    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        Ok(identifier.to_string())
    }

    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema> {
        Ok(ProjectSchema {
            project_key: project_key.to_string(),
            is_project_independent: true,
            exhaustive_fields: true,
            status_field_name: "Status".to_string(),
            states: vec![
                StatusSchemaDef {
                    name: "Open".to_string(),
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: Vec::new(),
                },
                StatusSchemaDef {
                    name: "Closed".to_string(),
                    stage: StageCategory::Done,
                    ordinal: 1,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: Vec::new(),
                },
            ],
            priorities: Vec::new(),
            kinds: Vec::new(),
            fields: vec![
                FieldSchemaDef {
                    id: "weight".to_string(),
                    name: "Weight".to_string(),
                    aliases: Vec::new(),
                    value_type: FieldValueType::Number,
                    required_on_create: false,
                    read_only_hint: None,
                    allowed_values: Vec::new(),
                    values_exhaustive: false,
                },
                FieldSchemaDef {
                    id: "due_date".to_string(),
                    name: "Due Date".to_string(),
                    aliases: Vec::new(),
                    value_type: FieldValueType::Date,
                    required_on_create: false,
                    read_only_hint: None,
                    allowed_values: Vec::new(),
                    values_exhaustive: false,
                },
                FieldSchemaDef {
                    id: "confidential".to_string(),
                    name: "Confidential".to_string(),
                    aliases: Vec::new(),
                    value_type: FieldValueType::Bool,
                    required_on_create: false,
                    read_only_hint: None,
                    allowed_values: Vec::new(),
                    values_exhaustive: false,
                },
                FieldSchemaDef {
                    id: "milestone".to_string(),
                    name: "Milestone".to_string(),
                    aliases: Vec::new(),
                    value_type: FieldValueType::SingleEnum,
                    required_on_create: false,
                    read_only_hint: Some(
                        "Milestones are read-only in GitLab REST patch for now.".to_string(),
                    ),
                    allowed_values: Vec::new(),
                    values_exhaustive: false,
                },
            ],
            assignable_users: Vec::new(),
            server_templates: Vec::new(),
        })
    }

    fn list_labels(&self, _project_key: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        let labels: Vec<GitLabLabel> = self.get_all_pages("/labels")?;
        Ok(labels.into_iter().map(gitlab_label_to_ref).collect())
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        let iid = parse_issue_iid(key)?;
        Ok(gitlab_issue_to_item(
            self.get_issue_raw(iid)?,
            &self.project_id_str(),
        ))
    }

    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>> {
        if page.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let params = match query {
            QueryInput::Filter(spec) => match compile_filter_spec(spec)? {
                Some(p) => p,
                None => return Ok(Page::from_items(Vec::new())),
            },
            QueryInput::Native { query, .. } => convert_native_query_to_params(query),
        };
        let per_page = page.limit.clamp(1, MAX_PER_PAGE);
        let page_num: usize = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(1);
        let (issues, total) = self.fetch_project_issues(&params, per_page, page_num)?;
        let count = issues.len();
        let project_id = self.project_id_str();
        let items = issues
            .into_iter()
            .map(|i| gitlab_issue_to_item(i, &project_id))
            .collect();
        let next_cursor = (count == per_page).then(|| (page_num + 1).to_string());
        Ok(Page {
            items,
            next_cursor,
            total,
        })
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        let params = match query {
            QueryInput::Filter(spec) => match compile_filter_spec(spec)? {
                Some(p) => p,
                None => return Ok(Some(0)),
            },
            QueryInput::Native { query, .. } => convert_native_query_to_params(query),
        };
        Ok(self.fetch_project_issues(&params, 1, 1)?.1)
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        let labels = (!cmd.labels.is_empty()).then(|| cmd.labels.join(","));
        let assignee_ids = if cmd.assignees.is_empty() {
            None
        } else {
            Some(self.resolve_assignee_ids(&cmd.assignees)?)
        };
        let parent_global_id = cmd
            .parent_key
            .as_deref()
            .map(|parent| self.get_issue_raw(parse_issue_iid(parent)?).map(|i| i.id))
            .transpose()?;

        let body = CreateGitLabIssue {
            title: cmd.title.clone(),
            description: cmd.body.clone(),
            labels,
            assignee_ids,
            milestone_id: None,
            issue_type: parent_global_id.map(|_| "task".to_string()),
        };
        let created: GitLabIssue = self.post_json(&self.project_url("/issues")?, &body)?;
        if let Some(parent_id) = parent_global_id {
            self.set_work_item_parent(created.id, parent_id)?;
        }
        Ok(gitlab_issue_to_item(created, &self.project_id_str()))
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        let iid = parse_issue_iid(key)?;
        let need_existing = matches!(&patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(&patch.labels, LabelPatch::Modify { .. });
        let existing = if need_existing {
            Some(self.get_issue_raw(iid)?)
        } else {
            None
        };

        let mut update = UpdateGitLabIssue {
            title: patch.title.clone(),
            ..Default::default()
        };

        match &patch.body {
            Patch::Unchanged => {}
            Patch::Clear => update.description = Some(Some(String::new())),
            Patch::Set(BodyPatch::Replace(md)) => update.description = Some(Some(md.clone())),
            Patch::Set(BodyPatch::Append(md)) => {
                let prev = existing
                    .as_ref()
                    .and_then(|e| e.description.as_deref())
                    .unwrap_or("");
                let next = if prev.is_empty() {
                    md.clone()
                } else {
                    format!("{prev}{md}")
                };
                update.description = Some(Some(next));
            }
        }

        match &patch.labels {
            LabelPatch::Unchanged => {}
            LabelPatch::Replace(labels) => update.labels = Some(labels.join(",")),
            LabelPatch::Modify { add, remove } => {
                let mut current = existing
                    .as_ref()
                    .map(|e| e.labels.clone())
                    .unwrap_or_default();
                current.retain(|l| !remove.iter().any(|r| unicode_eq_ignore_case(l, r)));
                for name in add {
                    if !current.iter().any(|l| unicode_eq_ignore_case(l, name)) {
                        current.push(name.clone());
                    }
                }
                update.labels = Some(current.join(","));
            }
        }

        match &patch.assignees {
            Patch::Unchanged => {}
            Patch::Clear => update.assignee_ids = Some(Vec::new()),
            Patch::Set(list) => update.assignee_ids = Some(self.resolve_assignee_ids(list)?),
        }

        let parent_global_id = match &patch.parent_key {
            Patch::Unchanged => None,
            Patch::Clear => {
                return Err(DomainError::Unsupported(
                    "Clearing GitLab parent issue link is not supported via REST patch".to_string(),
                ));
            }
            Patch::Set(parent) => Some(self.get_issue_raw(parse_issue_iid(parent)?)?.id),
        };

        let has_rest_fields = update.title.is_some()
            || update.description.is_some()
            || update.labels.is_some()
            || update.state_event.is_some()
            || update.assignee_ids.is_some()
            || update.milestone_id.is_some();

        let updated = if has_rest_fields {
            self.put_json(&self.project_url(&format!("/issues/{iid}"))?, &update)?
        } else if let Some(ex) = existing {
            ex
        } else {
            self.get_issue_raw(iid)?
        };

        if let Some(parent_id) = parent_global_id {
            self.set_work_item_parent(updated.id, parent_id)?;
        }

        Ok(gitlab_issue_to_item(updated, &self.project_id_str()))
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let iid = parse_issue_iid(key)?;
        let state_event = match &req.target {
            TransitionTarget::Stage { stage } => match stage {
                StageCategory::Done | StageCategory::Canceled => "close",
                StageCategory::Triage
                | StageCategory::Todo
                | StageCategory::InProgress
                | StageCategory::Blocked
                | StageCategory::Review => "reopen",
            },
            TransitionTarget::StatusName(name) => state_event_for(name).ok_or_else(|| {
                DomainError::InvalidInput(format!(
                    "Invalid GitLab state '{name}'. Valid states: Open, Closed"
                ))
            })?,
        };
        let update = UpdateGitLabIssue {
            state_event: Some(state_event.to_string()),
            ..Default::default()
        };
        let updated: GitLabIssue =
            self.put_json(&self.project_url(&format!("/issues/{iid}"))?, &update)?;
        if let Some(comment) = req.comment.as_deref() {
            self.add_note_raw(iid, comment)?;
        }
        Ok(gitlab_issue_to_item(updated, &self.project_id_str()))
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        if page.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let iid = parse_issue_iid(key)?;
        let per_page = page.limit.clamp(1, MAX_PER_PAGE);
        let page_num: usize = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(1);
        let raw_notes: Vec<GitLabNote> = self.get_json(&self.project_url(&format!(
            "/issues/{iid}/notes?per_page={per_page}&page={page_num}"
        ))?)?;
        let raw_len = raw_notes.len();
        let items = raw_notes
            .into_iter()
            .filter(|n| !n.system)
            .map(gitlab_note_to_comment)
            .collect();
        let next_cursor = (raw_len == per_page).then(|| (page_num + 1).to_string());
        Ok(Page {
            items,
            next_cursor,
            total: None,
        })
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let iid = parse_issue_iid(key)?;
        Ok(gitlab_note_to_comment(self.add_note_raw(iid, body)?))
    }
}

impl DeletablePort for GitLabAdapter {
    fn delete_item(&self, key: &str) -> DomainResult<()> {
        let iid = parse_issue_iid(key)?;
        self.delete(&self.project_url(&format!("/issues/{iid}"))?)
    }
}

impl GraphPort for GitLabAdapter {
    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        Ok(vec![
            LinkTypeDef {
                id: "relates_to".to_string(),
                name: "Relates".to_string(),
                outward: Some("relates to".to_string()),
                inward: Some("relates to".to_string()),
                directed: false,
            },
            LinkTypeDef {
                id: "blocks".to_string(),
                name: "Blocks".to_string(),
                outward: Some("blocks".to_string()),
                inward: Some("is blocked by".to_string()),
                directed: true,
            },
            LinkTypeDef {
                id: "is_blocked_by".to_string(),
                name: "Is Blocked By".to_string(),
                outward: Some("is blocked by".to_string()),
                inward: Some("blocks".to_string()),
                directed: true,
            },
        ])
    }

    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>> {
        let iid = parse_issue_iid(key)?;
        let links: Vec<GitLabIssueLink> =
            self.get_json(&self.project_url(&format!("/issues/{iid}/links"))?)?;
        Ok(links.into_iter().map(gitlab_link_to_relation).collect())
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        match kind {
            RelationKind::ParentOf => {
                let parent_id = self.get_issue_raw(parse_issue_iid(from)?)?.id;
                let child_id = self.get_issue_raw(parse_issue_iid(to)?)?.id;
                return self.set_work_item_parent(child_id, parent_id);
            }
            RelationKind::ChildOf => {
                let child_id = self.get_issue_raw(parse_issue_iid(from)?)?.id;
                let parent_id = self.get_issue_raw(parse_issue_iid(to)?)?.id;
                return self.set_work_item_parent(child_id, parent_id);
            }
            _ => {}
        }
        let source_iid = parse_issue_iid(from)?;
        let target_iid = parse_issue_iid(to)?;
        let link_type = self.link_types.resolve(kind.as_str());
        let body = CreateGitLabIssueLink {
            target_project_id: self.project_id_str(),
            target_issue_iid: target_iid,
            link_type,
        };
        let url = self.project_url(&format!("/issues/{source_iid}/links"))?;
        self.send_json(self.agent.post(&url), &body)?;
        Ok(())
    }

    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()> {
        let iid = parse_issue_iid(from)?;
        let link_id: u64 = relation_id.parse().map_err(|_| {
            DomainError::InvalidInput(format!(
                "Invalid GitLab link ID '{relation_id}': must be a number"
            ))
        })?;
        self.delete(&self.project_url(&format!("/issues/{iid}/links/{link_id}"))?)
    }
}

impl HistoryPort for GitLabAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        let iid = parse_issue_iid(key)?;
        let state: Vec<GitLabStateEvent> =
            self.get_all_pages(&format!("/issues/{iid}/resource_state_events"))?;
        let label: Vec<GitLabLabelEvent> =
            self.get_all_pages(&format!("/issues/{iid}/resource_label_events"))?;
        let milestone: Vec<GitLabMilestoneEvent> =
            self.get_all_pages(&format!("/issues/{iid}/resource_milestone_events"))?;
        Ok(gitlab_events_to_history(state, label, milestone))
    }
}

impl LabelWritePort for GitLabAdapter {
    fn create_label(&self, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let body = CreateGitLabLabel {
            name: cmd.name.clone(),
            color: cmd.color.clone().unwrap_or_else(|| "#ededed".to_string()),
            description: cmd.description.clone(),
        };
        let label: GitLabLabel = self.post_json(&self.project_url("/labels")?, &body)?;
        Ok(gitlab_label_to_ref(label))
    }

    fn update_label(&self, current_name: &str, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let label_id = self.find_label_id(current_name)?;
        let body = UpdateGitLabLabel {
            new_name: Some(cmd.name.clone()),
            color: cmd.color.clone(),
            description: cmd.description.clone(),
        };
        let label: GitLabLabel =
            self.put_json(&self.project_url(&format!("/labels/{label_id}"))?, &body)?;
        Ok(gitlab_label_to_ref(label))
    }

    fn delete_label(&self, name: &str) -> DomainResult<()> {
        let label_id = self.find_label_id(name)?;
        self.delete(&self.project_url(&format!("/labels/{label_id}"))?)
    }
}

impl AttachmentPort for GitLabAdapter {
    fn list_item_attachments(&self, _key: &str) -> DomainResult<Vec<Attachment>> {
        Ok(Vec::new())
    }

    fn upload_item_attachments(
        &self,
        key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        let iid = parse_issue_iid(key)?;
        let mut uploaded = Vec::new();
        let mut lines = Vec::new();
        if let Some(comment) = upload.comment.as_deref() {
            lines.push(comment.to_string());
            lines.push(String::new());
        }
        for file in &upload.files {
            let res: GitLabUpload = self.post_file(&self.project_url("/uploads")?, file)?;
            lines.push(res.markdown.clone());
            uploaded.push((file, res));
        }
        let note = self.add_note_raw(iid, &lines.join("\n"))?;
        let created_at = parse_rfc3339(&note.created_at);
        let author = note.author.as_ref().map(gitlab_user_to_actor);
        Ok(uploaded
            .into_iter()
            .map(|(file, res)| Attachment {
                id: res.full_path.unwrap_or_else(|| res.url.clone()),
                name: file.name.clone().unwrap_or(res.alt),
                size: file.path.metadata().map(|m| m.len() as i64).unwrap_or(0),
                mime_type: file.mime_type.clone(),
                url: Some(res.url),
                created_at,
                author: author.clone(),
                comment_id: Some(note.id.to_string()),
                markdown: Some(res.markdown),
            })
            .collect())
    }

    fn add_comment_with_attachments(
        &self,
        key: &str,
        body: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Comment> {
        let iid = parse_issue_iid(key)?;
        let mut lines = vec![body.to_string(), String::new()];
        for file in &upload.files {
            let res: GitLabUpload = self.post_file(&self.project_url("/uploads")?, file)?;
            lines.push(res.markdown);
        }
        Ok(gitlab_note_to_comment(
            self.add_note_raw(iid, &lines.join("\n"))?,
        ))
    }

    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        let page = self.get_wiki_page_raw(doc_key)?;
        Ok(
            parse_managed_attachment_block(page.content.as_deref().unwrap_or_default())
                .into_iter()
                .map(|(name, markdown, url)| Attachment {
                    id: markdown.clone(),
                    name,
                    size: 0,
                    mime_type: None,
                    url: Some(url),
                    created_at: None,
                    author: None,
                    comment_id: None,
                    markdown: Some(markdown),
                })
                .collect(),
        )
    }

    fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        if upload.comment.is_some() {
            return Err(DomainError::InvalidInput(
                "GitLab wiki attachment upload does not support --comment".to_string(),
            ));
        }
        let page = self.get_wiki_page_raw(doc_key)?;
        let mut entries =
            parse_managed_attachment_block(page.content.as_deref().unwrap_or_default());
        let mut uploaded = Vec::new();
        for file in &upload.files {
            let res: GitLabWikiAttachment =
                self.post_file(&self.project_url("/wikis/attachments")?, file)?;
            entries.retain(|(_, _, url)| url != &res.link.url);
            entries.push((
                res.file_name.clone(),
                res.link.markdown.clone(),
                res.link.url.clone(),
            ));
            uploaded.push(Attachment {
                id: res.file_path,
                name: res.file_name,
                size: 0,
                mime_type: None,
                url: Some(res.link.url),
                created_at: None,
                author: None,
                comment_id: None,
                markdown: Some(res.link.markdown),
            });
        }
        let content =
            replace_managed_attachment_block(page.content.as_deref().unwrap_or_default(), &entries);
        self.update_wiki_page_raw(
            doc_key,
            &UpdateGitLabWikiPage {
                title: None,
                content: Some(content),
                format: Some("markdown".to_string()),
            },
        )?;
        Ok(uploaded)
    }
}

impl KnowledgePort for GitLabAdapter {
    fn get_doc(&self, key: &str) -> DomainResult<Document> {
        Ok(gitlab_wiki_to_doc(
            self.get_wiki_page_raw(key)?,
            &self.project_id_str(),
        ))
    }

    fn list_docs(&self, project_key: Option<&str>, page: PageReq) -> DomainResult<Page<Document>> {
        if let Some(p) = project_key
            && p != self.project_id_str()
        {
            return Ok(Page::from_items(Vec::new()));
        }
        if page.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let all = self.list_wiki_pages_raw(true)?;
        let offset = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let total = all.len() as u64;
        let project_id = self.project_id_str();
        let items: Vec<Document> = all
            .into_iter()
            .skip(offset)
            .take(page.limit)
            .map(|p| gitlab_wiki_to_doc(p, &project_id))
            .collect();
        let next_offset = offset + items.len();
        let next_cursor = ((next_offset as u64) < total).then(|| next_offset.to_string());
        Ok(Page {
            items,
            next_cursor,
            total: Some(total),
        })
    }

    fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>> {
        if page.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let q = query.to_lowercase();
        let matched: Vec<GitLabWikiPage> = self
            .list_wiki_pages_raw(true)?
            .into_iter()
            .filter(|p| {
                contains_ignore_case(&p.title, &q)
                    || contains_ignore_case(p.content.as_deref().unwrap_or_default(), &q)
            })
            .collect();
        let offset = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let total = matched.len() as u64;
        let project_id = self.project_id_str();
        let items: Vec<Document> = matched
            .into_iter()
            .skip(offset)
            .take(page.limit)
            .map(|p| gitlab_wiki_to_doc(p, &project_id))
            .collect();
        let next_offset = offset + items.len();
        let next_cursor = ((next_offset as u64) < total).then(|| next_offset.to_string());
        Ok(Page {
            items,
            next_cursor,
            total: Some(total),
        })
    }

    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        let title = if let Some(parent) = &cmd.parent_key {
            format!("{}/{}", parent.trim_end_matches('/'), cmd.title)
        } else {
            cmd.title.clone()
        };
        let body = CreateGitLabWikiPage {
            title,
            content: cmd.body.clone().unwrap_or_default(),
            format: Some("markdown".to_string()),
        };
        let created: GitLabWikiPage = self.post_json(&self.project_url("/wikis")?, &body)?;
        Ok(gitlab_wiki_to_doc(created, &self.project_id_str()))
    }

    fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        let content = match &patch.body {
            Patch::Unchanged => None,
            Patch::Clear => Some(String::new()),
            Patch::Set(BodyPatch::Replace(md)) => Some(md.clone()),
            Patch::Set(BodyPatch::Append(md)) => {
                let existing = self.get_wiki_page_raw(key)?;
                let prev = existing.content.unwrap_or_default();
                Some(if prev.is_empty() {
                    md.clone()
                } else {
                    format!("{prev}{md}")
                })
            }
        };
        let update = UpdateGitLabWikiPage {
            title: patch.title.clone(),
            content,
            format: Some("markdown".to_string()),
        };
        Ok(gitlab_wiki_to_doc(
            self.update_wiki_page_raw(key, &update)?,
            &self.project_id_str(),
        ))
    }

    fn delete_doc(&self, key: &str) -> DomainResult<()> {
        self.delete(&self.project_url(&format!("/wikis/{}", urlencoding::encode(key)))?)
    }

    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        let parent_key = parent_key.trim_end_matches('/');
        let project_id = self.project_id_str();
        Ok(self
            .list_wiki_pages_raw(true)?
            .into_iter()
            .filter(|p| {
                p.slug
                    .rsplit_once('/')
                    .is_some_and(|(parent, _)| parent == parent_key)
            })
            .map(|p| gitlab_wiki_to_doc(p, &project_id))
            .collect())
    }

    fn move_doc(&self, _key: &str, _new_parent_key: Option<&str>) -> DomainResult<Document> {
        Err(DomainError::Unsupported(
            "Moving GitLab wiki pages is not supported by this backend".to_string(),
        ))
    }

    fn list_doc_comments(&self, _key: &str, _page: PageReq) -> DomainResult<Page<Comment>> {
        Ok(Page::from_items(Vec::new()))
    }

    fn add_doc_comment(&self, _key: &str, _body: &str) -> DomainResult<Comment> {
        Err(DomainError::Unsupported(
            "GitLab wiki pages do not support comments".to_string(),
        ))
    }
}

// ==================== Conversions & Helpers ====================

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct GitLabQueryParams {
    search: String,
    state: Option<String>,
    labels: Option<String>,
    milestone: Option<String>,
    assignee_username: Option<String>,
    updated_after: Option<String>,
    order_by: Option<String>,
    sort: Option<String>,
}

/// Returns `Ok(None)` when the filter is unsatisfiable (e.g. matches neither open nor closed).
fn compile_filter_spec(spec: &FilterSpec) -> DomainResult<Option<GitLabQueryParams>> {
    if spec.is_ready.is_some() {
        return Err(DomainError::UnsupportedFilter(
            "GitLab does not support ready_dag filtering".to_string(),
        ));
    }
    if !spec.priorities_in.is_empty() {
        return Err(DomainError::UnsupportedFilter(
            "GitLab does not support priorities_in filtering".to_string(),
        ));
    }
    if !spec.kinds_in.is_empty() {
        return Err(DomainError::UnsupportedFilter(
            "GitLab does not support kinds_in filtering".to_string(),
        ));
    }
    if spec.parent_key.is_some() {
        return Err(DomainError::UnsupportedFilter(
            "GitLab REST v4 does not support parent_key filtering".to_string(),
        ));
    }
    if spec.labels_any.len() > 1 {
        return Err(DomainError::UnsupportedFilter(
            "GitLab REST v4 does not support OR-matching multiple labels_any".to_string(),
        ));
    }

    let mut params = GitLabQueryParams::default();
    let mut allow_open = true;
    let mut allow_closed = true;
    if !spec.stages_in.is_empty() {
        allow_open = spec.stages_in.iter().any(|s| !s.is_terminal());
        allow_closed = spec.stages_in.iter().any(|s| s.is_terminal());
    }
    for s in &spec.stages_not_in {
        if s.is_terminal() {
            allow_closed = false;
        } else {
            allow_open = false;
        }
    }
    if !spec.statuses_in.is_empty() {
        let wants_open = spec
            .statuses_in
            .iter()
            .any(|s| matches!(s.to_ascii_lowercase().as_str(), "open" | "opened"));
        let wants_closed = spec
            .statuses_in
            .iter()
            .any(|s| s.eq_ignore_ascii_case("closed"));
        allow_open = allow_open && wants_open;
        allow_closed = allow_closed && wants_closed;
    }
    match (allow_open, allow_closed) {
        (false, false) => return Ok(None),
        (true, false) => params.state = Some("opened".to_string()),
        (false, true) => params.state = Some("closed".to_string()),
        (true, true) => {}
    }

    if let Some(assignee) = &spec.assignee {
        params.assignee_username = Some(match assignee {
            AssigneeFilter::Me => "@me".to_string(),
            AssigneeFilter::Unassigned => "none".to_string(),
            AssigneeFilter::User(u) => u.clone(),
        });
    }

    let mut labels = spec.labels_all.clone();
    if let Some(single) = spec.labels_any.first() {
        labels.push(single.clone());
    }
    if !labels.is_empty() {
        params.labels = Some(labels.join(","));
    }

    params.milestone = spec.milestone.clone();
    if let Some(text) = spec.text.as_deref() {
        params.search = text.to_string();
    }
    params.updated_after = spec.updated_since.map(|d| d.to_rfc3339());
    match spec.sort {
        Some(SortOrder::UpdatedDesc) => {
            params.order_by = Some("updated_at".to_string());
            params.sort = Some("desc".to_string());
        }
        Some(SortOrder::CreatedDesc) => {
            params.order_by = Some("created_at".to_string());
            params.sort = Some("desc".to_string());
        }
        Some(SortOrder::PriorityDesc) | None => {}
    }

    Ok(Some(params))
}

fn convert_native_query_to_params(query: &str) -> GitLabQueryParams {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return GitLabQueryParams::default();
    }
    let first_eq = trimmed.find('=');
    let first_ws = trimmed.find(char::is_whitespace);
    let is_url_param = match (first_eq, first_ws) {
        (Some(eq_pos), Some(ws_pos)) => eq_pos < ws_pos,
        (Some(_), None) => true,
        _ => false,
    };
    let mut params = GitLabQueryParams::default();
    if is_url_param {
        for pair in trimmed.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let decoded = urlencoding::decode(v)
                .map(Cow::into_owned)
                .unwrap_or_else(|_| v.to_string());
            match k {
                "search" => params.search = decoded,
                "state" => params.state = Some(decoded),
                "labels" => params.labels = Some(decoded),
                "milestone" => params.milestone = Some(decoded),
                "assignee_username" | "assignee_username[]" => {
                    params.assignee_username = Some(decoded);
                }
                "updated_after" => params.updated_after = Some(decoded),
                "order_by" => params.order_by = Some(decoded),
                "sort" => params.sort = Some(decoded),
                _ => {}
            }
        }
        return params;
    }

    let mut search_words = Vec::new();
    let mut labels = Vec::new();
    for token in trimmed.split_whitespace() {
        if let Some(tag) = token.strip_prefix('#') {
            match tag.to_ascii_lowercase().as_str() {
                "open" | "unresolved" => params.state = Some("opened".to_string()),
                "closed" | "resolved" => params.state = Some("closed".to_string()),
                other => labels.push(other.to_string()),
            }
        } else if let Some((k, v)) = token.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "state" | "status" => params.state = Some(v.to_string()),
                "label" | "labels" | "tag" => labels.push(v.to_string()),
                "milestone" => params.milestone = Some(v.to_string()),
                "assignee" => params.assignee_username = Some(v.to_string()),
                _ => search_words.push(token.to_string()),
            }
        } else {
            search_words.push(token.to_string());
        }
    }
    if !labels.is_empty() {
        params.labels = Some(labels.join(","));
    }
    params.search = search_words.join(" ");
    params
}

fn parse_issue_iid(id: &str) -> DomainResult<u64> {
    let stripped = id.strip_prefix('#').unwrap_or(id);
    stripped.parse::<u64>().map_err(|_| {
        DomainError::InvalidInput(format!(
            "Invalid GitLab issue IID '{id}': must be a number (optionally prefixed with #)"
        ))
    })
}

fn state_event_for(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "closed" | "resolved" | "done" | "completed" => Some("close"),
        "open" | "opened" | "reopen" | "reopened" | "in progress" | "develop" => Some("reopen"),
        _ => None,
    }
}

fn parse_rfc3339(dt: &Option<String>) -> Option<DateTime<Utc>> {
    dt.as_ref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
}

fn gitlab_user_to_actor(user: &GitLabUser) -> ActorRef {
    ActorRef {
        id: Some(user.id.to_string()),
        handle: user.username.clone(),
        name: (!user.name.is_empty()).then(|| user.name.clone()),
    }
}

fn gitlab_project_to_domain(p: GitLabProject) -> Project {
    Project {
        id: p.id.to_string(),
        key: p
            .path_with_namespace
            .unwrap_or_else(|| p.path.unwrap_or_default()),
        name: p.name,
        description: p.description,
    }
}

fn gitlab_label_to_ref(l: GitLabLabel) -> LabelRef {
    LabelRef {
        id: Some(l.id.to_string()),
        name: l.name,
        color: Some(l.color),
        description: l.description,
    }
}

fn gitlab_note_to_comment(n: GitLabNote) -> Comment {
    Comment {
        id: n.id.to_string(),
        body: n.body,
        author: n.author.as_ref().map(gitlab_user_to_actor),
        created_at: parse_rfc3339(&n.created_at),
    }
}

fn gitlab_link_to_relation(link: GitLabIssueLink) -> Relation {
    let (kind, direction) = match link.link_type.as_str() {
        "blocks" => (RelationKind::Blocks, "OUTWARD"),
        "is_blocked_by" => (RelationKind::BlockedBy, "INWARD"),
        _ => (RelationKind::RelatesTo, "BOTH"),
    };
    Relation {
        id: link.issue_link_id.to_string(),
        kind,
        direction: Some(direction.to_string()),
        target_key: format!("#{}", link.iid),
        target_id: Some(link.id.to_string()),
        target_title: Some(link.title),
        native_type: Some(link.link_type),
    }
}

fn gitlab_issue_to_item(issue: GitLabIssue, project_id: &str) -> WorkItem {
    let status = if issue.state == "closed" {
        WorkflowStatus {
            name: "Closed".to_string(),
            stage: StageCategory::Done,
        }
    } else {
        WorkflowStatus {
            name: "Open".to_string(),
            stage: StageCategory::Todo,
        }
    };

    let assignees: Vec<ActorRef> = if !issue.assignees.is_empty() {
        issue.assignees.iter().map(gitlab_user_to_actor).collect()
    } else {
        issue
            .assignee
            .as_ref()
            .map(|u| vec![gitlab_user_to_actor(u)])
            .unwrap_or_default()
    };

    let labels: Vec<LabelRef> = issue
        .labels
        .into_iter()
        .map(|name| LabelRef {
            id: None,
            name,
            color: None,
            description: None,
        })
        .collect();

    let mut attributes = BTreeMap::new();
    if let Some(w) = issue.weight {
        attributes.insert(
            "Weight".to_string(),
            AttributeValue::Number(Number::from(w)),
        );
    }
    if let Some(d) = issue.due_date.filter(|s| !s.is_empty()) {
        let val = NaiveDate::parse_from_str(&d, "%Y-%m-%d")
            .map(AttributeValue::Date)
            .unwrap_or(AttributeValue::Text(d));
        attributes.insert("Due Date".to_string(), val);
    }
    attributes.insert(
        "Confidential".to_string(),
        AttributeValue::Bool(issue.confidential),
    );
    if let Some(author) = &issue.author {
        attributes.insert(
            "Author".to_string(),
            AttributeValue::User(gitlab_user_to_actor(author)),
        );
    }
    if let Some(ts) = issue.extra.get("time_stats")
        && !ts.is_null()
    {
        attributes.insert("Time Stats".to_string(), AttributeValue::Json(ts.clone()));
    }

    let created_at = parse_rfc3339(&issue.created_at).unwrap_or_else(Utc::now);
    let updated_at = parse_rfc3339(&issue.updated_at).unwrap_or(created_at);
    let resolved_at = parse_rfc3339(&issue.closed_at);

    WorkItem {
        id: issue.id.to_string(),
        key: format!("#{}", issue.iid),
        project: ProjectRef {
            id: project_id.to_string(),
            key: project_id.to_string(),
            name: None,
        },
        kind: None,
        milestone: issue.milestone.map(|m| m.title),
        title: issue.title,
        body: issue.description.filter(|s| !s.is_empty()),
        body_lossy: false,
        status,
        priority: None,
        assignees,
        labels,
        parent_key: None,
        attributes,
        url: issue.web_url,
        version: Some(updated_at.to_rfc3339()),
        created_at,
        updated_at,
        resolved_at,
    }
}

fn gitlab_wiki_to_doc(page: GitLabWikiPage, project_id: &str) -> Document {
    let parent = page.slug.rsplit_once('/').map(|(p, _)| DocRef {
        id: p.to_string(),
        key: p.to_string(),
        title: Some(p.replace('-', " ")),
    });
    let now = Utc::now();
    Document {
        id: page.slug.clone(),
        key: page.slug,
        project: ProjectRef {
            id: project_id.to_string(),
            key: project_id.to_string(),
            name: None,
        },
        title: page.title,
        body: page.content,
        body_lossy: false,
        parent,
        has_children: false,
        labels: Vec::new(),
        author: None,
        url: None,
        created_at: now,
        updated_at: now,
    }
}

fn gitlab_events_to_history(
    mut state: Vec<GitLabStateEvent>,
    label: Vec<GitLabLabelEvent>,
    milestone: Vec<GitLabMilestoneEvent>,
) -> Vec<HistoryEvent> {
    let mut out = Vec::new();
    state.sort_by(|a, b| parse_rfc3339(&a.created_at).cmp(&parse_rfc3339(&b.created_at)));

    let mut running = "opened".to_string();
    for event in state {
        let Some(at) = parse_rfc3339(&event.created_at) else {
            continue;
        };
        let Some(to) = event.state else {
            continue;
        };
        out.push(HistoryEvent {
            at,
            author: event.user.as_ref().map(gitlab_user_to_actor),
            field: canonical_field_name("state"),
            from: Some(running.clone()),
            to: Some(to.clone()),
        });
        running = to;
    }

    for event in label {
        let Some(at) = parse_rfc3339(&event.created_at) else {
            continue;
        };
        let name = event.label.map(|l| l.name);
        let (from, to) = match event.action.as_deref() {
            Some("remove") => (name, None),
            _ => (None, name),
        };
        out.push(HistoryEvent {
            at,
            author: event.user.as_ref().map(gitlab_user_to_actor),
            field: "labels".to_string(),
            from,
            to,
        });
    }

    for event in milestone {
        let Some(at) = parse_rfc3339(&event.created_at) else {
            continue;
        };
        let title = event.milestone.map(|m| m.title);
        let (from, to) = match event.action.as_deref() {
            Some("remove") => (title, None),
            _ => (None, title),
        };
        out.push(HistoryEvent {
            at,
            author: event.user.as_ref().map(gitlab_user_to_actor),
            field: "milestone".to_string(),
            from,
            to,
        });
    }

    out.sort_by(|a, b| b.at.cmp(&a.at));
    out
}

fn error_message(json: &Value) -> Option<String> {
    ["message", "error", "error_description"]
        .into_iter()
        .find_map(|key| json.get(key)?.as_str().map(str::to_string))
}

/// Zero-dependency same-origin redirect resolver (keeps `PRIVATE-TOKEN` on the
/// configured scheme/host/port).
fn same_origin_redirect(current_url: &str, response: &Response) -> Option<String> {
    if !response.status().is_redirection() {
        return None;
    }
    let location = response.headers().get("location")?.to_str().ok()?.trim();
    let (scheme, host, port) = parse_origin(current_url)?;
    let target = if location.starts_with("http://") || location.starts_with("https://") {
        location.to_string()
    } else if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        let port_part = port.map(|p| format!(":{p}")).unwrap_or_default();
        format!("{scheme}://{host}{port_part}{location}")
    } else {
        let base_dir = current_url.split_once('?').map_or(current_url, |(p, _)| p);
        let parent = base_dir
            .rfind('/')
            .map_or(base_dir, |idx| &base_dir[..=idx]);
        format!("{parent}{location}")
    };
    let (t_scheme, t_host, t_port) = parse_origin(&target)?;
    let default_port = |s: &str| match s {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    };
    let eff_port = port.or_else(|| default_port(&scheme));
    let eff_t_port = t_port.or_else(|| default_port(&t_scheme));
    (scheme == t_scheme && host == t_host && eff_port == eff_t_port).then_some(target)
}

fn parse_origin(url: &str) -> Option<(String, String, Option<u16>)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let (host, port) = if let Some(after_open) = host_port.strip_prefix('[') {
        let (ipv6, tail) = after_open.split_once(']')?;
        let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        (format!("[{}]", ipv6.to_ascii_lowercase()), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        let port = p.parse::<u16>().ok()?;
        (h.to_ascii_lowercase(), Some(port))
    } else {
        (host_port.to_ascii_lowercase(), None)
    };
    (!host.is_empty()).then_some((scheme, host, port))
}

fn parse_managed_attachment_block(content: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == ATTACHMENT_BLOCK_START {
            in_block = true;
            continue;
        }
        if trimmed == ATTACHMENT_BLOCK_END {
            break;
        }
        if !in_block {
            continue;
        }
        let md = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let rest = md.strip_prefix("![").or_else(|| md.strip_prefix('['));
        if let Some((name, after)) = rest.and_then(|r| r.split_once("]("))
            && let Some(url) = after.strip_suffix(')')
        {
            out.push((name.to_string(), md.to_string(), url.to_string()));
        }
    }
    out
}

fn replace_managed_attachment_block(
    content: &str,
    attachments: &[(String, String, String)],
) -> String {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut replaced = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == ATTACHMENT_BLOCK_START {
            if !replaced {
                push_block(&mut out, attachments);
                replaced = true;
            }
            in_block = true;
            continue;
        }
        if trimmed == ATTACHMENT_BLOCK_END {
            in_block = false;
            continue;
        }
        if !in_block {
            out.push(line.to_string());
        }
    }
    if !replaced {
        if !out.is_empty() && out.last().is_some_and(|l| !l.is_empty()) {
            out.push(String::new());
        }
        push_block(&mut out, attachments);
    }
    out.join("\n")
}

fn push_block(out: &mut Vec<String>, attachments: &[(String, String, String)]) {
    out.push(ATTACHMENT_BLOCK_START.to_string());
    out.push("## Attachments".to_string());
    for (_, markdown, _) in attachments {
        out.push(format!("- {markdown}"));
    }
    out.push(ATTACHMENT_BLOCK_END.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_http::{MockHttp, Response as MockResponse};

    fn sample_issue_json(id: u64, iid: u64, state: &str) -> Value {
        json!({
            "id": id,
            "iid": iid,
            "project_id": 42,
            "title": "Fix CI caching",
            "description": "Cache misses on rustc",
            "state": state,
            "labels": ["ci", "bug"],
            "assignee": { "id": 1, "username": "alice", "name": "Alice" },
            "assignees": [
                { "id": 1, "username": "alice", "name": "Alice" },
                { "id": 2, "username": "bob", "name": "Bob" }
            ],
            "milestone": { "id": 9, "iid": 3, "title": "v3.0" },
            "author": { "id": 3, "username": "carol", "name": "Carol" },
            "web_url": format!("https://gitlab.example.com/grp/proj/-/issues/{iid}"),
            "created_at": "2026-05-01T10:00:00Z",
            "updated_at": "2026-05-02T12:00:00Z",
            "closed_at": if state == "closed" { json!("2026-05-03T09:00:00Z") } else { json!(null) },
            "confidential": true,
            "due_date": "2026-06-15",
            "weight": 5,
            "time_stats": { "time_estimate": 3600, "total_time_spent": 0 }
        })
    }

    #[test]
    fn capabilities_match_gitlab_contract() {
        let adapter = GitLabAdapter::new(
            "https://gitlab.example.com/api/v4",
            "tok",
            Some("grp/proj"),
            false,
        );
        let caps = adapter.capabilities();
        assert_eq!(caps.backend_kind, "gitlab");
        assert!(caps.deletable_items);
        assert!(caps.knowledge_base);
        assert!(caps.item_attachments);
        assert!(caps.label_write);
        assert!(!caps.schema_ddl);
        assert!(adapter.as_schema_admin().is_none());
        assert!(adapter.as_batch().is_none());
        assert!(adapter.as_knowledge().is_some());
        assert!(adapter.as_attachments().is_some());
    }

    #[test]
    fn get_item_maps_all_assignees_milestone_url_and_attributes() {
        let server = MockHttp::once(MockResponse::ok(
            sample_issue_json(100, 7, "opened").to_string(),
        ));
        let adapter = GitLabAdapter::new(
            &format!("{}/api/v4", server.url()),
            "tok",
            Some("grp/proj"),
            false,
        );
        let item = adapter.get_item("#7").unwrap();

        assert_eq!(item.id, "100");
        assert_eq!(item.key, "#7");
        assert_eq!(item.status.name, "Open");
        assert_eq!(item.status.stage, StageCategory::Todo);
        assert_eq!(item.assignees.len(), 2);
        assert_eq!(item.assignees[0].handle, "alice");
        assert_eq!(item.assignees[1].handle, "bob");
        assert_eq!(item.milestone.as_deref(), Some("v3.0"));
        assert_eq!(item.labels.len(), 2);
        assert_eq!(
            item.url.as_deref(),
            Some("https://gitlab.example.com/grp/proj/-/issues/7")
        );
        assert_eq!(
            item.attributes.get("Weight"),
            Some(&AttributeValue::Number(Number::from(5)))
        );
        assert_eq!(
            item.attributes.get("Confidential"),
            Some(&AttributeValue::Bool(true))
        );
        assert_eq!(
            item.attributes.get("Due Date"),
            Some(&AttributeValue::Date(
                NaiveDate::from_ymd_opt(2026, 6, 15).unwrap()
            ))
        );
        assert!(item.attributes.contains_key("Time Stats"));

        let reqs = server.join();
        assert_eq!(reqs[0].header("private-token"), Some("tok"));
        assert_eq!(reqs[0].path(), "/api/v4/projects/grp%2Fproj/issues/7");
    }

    #[test]
    fn search_items_compiles_filter_spec_and_reads_x_total() {
        let server = MockHttp::once(
            MockResponse::ok(json!([sample_issue_json(100, 7, "opened")]).to_string())
                .with_header("X-Total", "25"),
        );
        let adapter = GitLabAdapter::new(
            &format!("{}/api/v4", server.url()),
            "tok",
            Some("grp/proj"),
            false,
        );
        let page = adapter
            .search_items(
                &QueryInput::Filter(Box::new(FilterSpec {
                    stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
                    assignee: Some(AssigneeFilter::Me),
                    labels_all: vec!["ci".into(), "bug".into()],
                    milestone: Some("v3.0".into()),
                    text: Some("caching".into()),
                    sort: Some(SortOrder::UpdatedDesc),
                    ..Default::default()
                })),
                PageReq::new(10),
            )
            .unwrap();

        assert_eq!(page.items.len(), 1);
        assert_eq!(page.total, Some(25));
        assert!(page.next_cursor.is_none());

        let reqs = server.join();
        let q = reqs[0].query().unwrap();
        assert!(q.contains("state=opened"));
        assert!(q.contains("scope=assigned_to_me"));
        assert!(q.contains("labels=ci%2Cbug"));
        assert!(q.contains("milestone=v3.0"));
        assert!(q.contains("search=caching"));
        assert!(q.contains("order_by=updated_at"));
    }

    #[test]
    fn redirect_guard_follows_same_origin_and_blocks_cross_origin() {
        let server = MockHttp::responses([
            MockResponse::status(302, "")
                .with_header("Location", "/api/v4/projects/grp%2Fproj/issues/7"),
            MockResponse::ok(sample_issue_json(100, 7, "opened").to_string()),
            MockResponse::status(302, "").with_header("Location", "https://evil.example.com/steal"),
        ]);
        let adapter = GitLabAdapter::new(
            &format!("{}/api/v4", server.url()),
            "secret",
            Some("grp/proj"),
            false,
        );
        assert!(adapter.get_item("7").is_ok());

        let err = adapter.get_item("7").unwrap_err();
        assert!(
            matches!(err, DomainError::Api { status: 302, ref message } if message.contains("evil.example.com"))
        );
        let _ = server.join();
    }

    #[test]
    fn history_merges_state_label_and_milestone_events() {
        let server = MockHttp::responses([
            MockResponse::ok(
                json!([
                    { "id": 1, "created_at": "2026-05-01T12:00:00Z", "state": "closed", "user": { "id": 1, "username": "alice", "name": "Alice" } },
                    { "id": 2, "created_at": "2026-05-02T12:00:00Z", "state": "reopened", "user": { "id": 2, "username": "bob", "name": "Bob" } }
                ])
                .to_string(),
            ),
            MockResponse::ok(
                json!([
                    { "id": 3, "created_at": "2026-05-03T12:00:00Z", "action": "add", "label": { "name": "bug" } }
                ])
                .to_string(),
            ),
            MockResponse::ok(
                json!([
                    { "id": 4, "created_at": "2026-05-04T12:00:00Z", "action": "remove", "milestone": { "title": "v2.0" } }
                ])
                .to_string(),
            ),
        ]);
        let adapter = GitLabAdapter::new(
            &format!("{}/api/v4", server.url()),
            "tok",
            Some("grp/proj"),
            false,
        );
        let events = adapter.list_history("7").unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].field, "milestone");
        assert_eq!(events[0].from.as_deref(), Some("v2.0"));
        assert_eq!(events[1].field, "labels");
        assert_eq!(events[1].to.as_deref(), Some("bug"));
        assert_eq!(events[2].field, "status");
        assert_eq!(events[2].from.as_deref(), Some("closed"));
        assert_eq!(events[2].to.as_deref(), Some("reopened"));
        assert_eq!(events[3].field, "status");
        assert_eq!(events[3].from.as_deref(), Some("opened"));
        assert_eq!(events[3].to.as_deref(), Some("closed"));
        let _ = server.join();
    }

    #[test]
    fn web_url_handles_path_and_item_key() {
        let adapter = GitLabAdapter::new(
            "https://gitlab.example.com/api/v4",
            "tok",
            Some("grp/proj"),
            false,
        );
        assert_eq!(
            adapter.web_url(None).unwrap(),
            "https://gitlab.example.com/grp/proj/-/issues"
        );
        assert_eq!(
            adapter.web_url(Some("#42")).unwrap(),
            "https://gitlab.example.com/grp/proj/-/issues/42"
        );
    }

    #[test]
    fn unsupported_filter_rejected() {
        let adapter = GitLabAdapter::new(
            "https://gitlab.example.com/api/v4",
            "tok",
            Some("grp/proj"),
            false,
        );
        let err = adapter
            .search_items(
                &QueryInput::Filter(Box::new(FilterSpec {
                    priorities_in: vec![crate::domain::item::PriorityLevel::High],
                    ..Default::default()
                })),
                PageReq::new(10),
            )
            .unwrap_err();
        assert!(matches!(err, DomainError::UnsupportedFilter(_)));
    }
}
