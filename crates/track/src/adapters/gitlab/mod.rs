//! GitLab REST v4 (and Work Item GraphQL hierarchy) v3.0 adapter.

mod models;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Number, Value, json};
use ureq::RequestBuilder;
use ureq::typestate::WithBody;
use ureq::unversioned::multipart::Form;

use crate::adapters::http::{self, AuthedHttp, RawPage, Response, fetch_pages_to_end};
use crate::domain::activity::{Comment, HistoryEvent, canonical_field_name};
use crate::domain::doc::{
    Attachment, AttachmentUpload, AttachmentUploadFile, CreateDoc, DocPatch, DocRef, Document,
    ManagedAttachmentEntry, ManagedAttachments,
};
use crate::domain::error::{DomainError, DomainResult, FieldProblem, ValidationReport};
use crate::domain::graph::{LinkTypeDef, LinkTypeMap, Relation, RelationKind};
use crate::domain::item::{
    ActorRef, AttributeValue, LabelRef, ProjectRef, StageCategory, UpsertLabel, WorkItem,
    WorkflowStatus,
};
use crate::domain::mutation::{
    BodyPatch, CreateWorkItem, LabelPatch, Patch, TransitionRequest, TransitionTarget,
    WorkItemPatch, check_expected_version,
};
use crate::domain::query::{
    AssigneeFilter, FilterSpec, NumberedPage, Page, PageReq, QueryInput, SortOrder,
    WorkflowQueryDef, paginate_numbered_pages, parse_offset_cursor,
};
use crate::domain::schema::{
    FieldSchemaDef, FieldValueType, Project, ProjectSchema, StatusSchemaDef,
};
use crate::domain::strings::{contains_ignore_case, unicode_eq_ignore_case};
use crate::ports::{
    AttachmentPort, Backend, Capabilities, CorePort, DeletablePort, DocAttachmentPort, FilterCaps,
    GraphPort, HistoryPort, IssueField, IssuePolicy, KnowledgePort, LabelWritePort,
};

use models::*;

const MAX_PER_PAGE: usize = 100;
const MAX_REDIRECTS: usize = 5;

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
            priority_sort: false,
            ready_dag: false,
        },
        deletable_items: true,
        relation_kinds: BTreeSet::from([
            RelationKind::Blocks,
            RelationKind::BlockedBy,
            RelationKind::ParentOf,
            RelationKind::ChildOf,
            RelationKind::Duplicates,
            RelationKind::DuplicatedBy,
            RelationKind::RelatesTo,
        ]),
        unlink: true,
        knowledge_base: true,
        knowledge_hierarchy: false,
        knowledge_comments: false,
        history: true,
        item_attachments: true,
        comment_attachments: false,
        doc_attachments: true,
        atomic_batch: false,
        label_write: true,
        schema_ddl: false,
        optimistic_locking: true,
    })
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

/// GitLab REST v4 v3.0 adapter.
pub struct GitLabAdapter {
    http: AuthedHttp,
    base_url: String,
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
        let secrets = if token.is_empty() {
            Vec::new()
        } else {
            vec![token.to_string()]
        };
        Self {
            http: AuthedHttp::new(
                http::agent(use_system_certs),
                "PRIVATE-TOKEN",
                token,
                secrets,
                error_message,
            ),
            base_url: base_url.trim_end_matches('/').to_string(),
            project_id: project_id.map(str::to_string),
            link_types: LinkTypeMap::new(LINK_TYPE_DEFAULTS, HashMap::new()),
        }
    }

    pub fn with_link_mappings(mut self, mut mappings: HashMap<String, String>) -> Self {
        // The CLI canonicalizes v2 aliases before calling the graph port.
        for (alias, canonical) in [
            ("depends", "blocks"),
            ("required", "blocked_by"),
            ("duplicated-by", "duplicated_by"),
            ("relates", "relates_to"),
        ] {
            if let Some(value) = mappings.get(alias).cloned() {
                mappings.entry(canonical.to_owned()).or_insert(value);
            }
        }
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

    fn project_url_for(&self, project_key: Option<&str>, path: &str) -> DomainResult<String> {
        let id = match project_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => p,
            None => self.configured_project_id()?,
        };
        Ok(format!(
            "{}/projects/{}{}",
            self.base_url,
            urlencoding::encode(id),
            path
        ))
    }

    fn project_url(&self, path: &str) -> DomainResult<String> {
        self.project_url_for(None, path)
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
        self.http
            .authorized(request.config().max_redirects(0).build())
            .header("Accept", "application/json")
    }

    fn check_response(&self, response: Response) -> DomainResult<Response> {
        let status = response.status();
        if status.is_redirection()
            && let Some(location) = response.headers().get("location")
        {
            let loc = self
                .http
                .redact(&String::from_utf8_lossy(location.as_bytes()));
            return Err(DomainError::Api {
                status: status.as_u16(),
                message: format!(
                    "GitLab redirected this request to {loc}. Only GET requests follow redirects, and only to the configured server, so that the token is not sent to another host. Check the GitLab URL."
                ),
            });
        }
        self.http.check_response(response)
    }

    fn get(&self, url: &str) -> DomainResult<Response> {
        let mut current = url.to_string();
        let mut redirects = 0;
        loop {
            let response = self
                .authorized(self.http.agent().get(&current))
                .call()
                .map_err(|err| self.http.map_err(err))?;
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
        self.http.read_json(self.get(url)?)
    }

    fn get_all_pages<T: DeserializeOwned>(&self, path: &str) -> DomainResult<Vec<T>> {
        self.get_all_pages_in(None, path)
    }

    fn get_all_pages_in<T: DeserializeOwned>(
        &self,
        project: Option<&str>,
        path: &str,
    ) -> DomainResult<Vec<T>> {
        let mut page = 1usize;
        fetch_pages_to_end(&format!("GitLab GET {path}"), || {
            let sep = if path.contains('?') { '&' } else { '?' };
            let url = self.project_url_for(
                project,
                &format!("{path}{sep}per_page={MAX_PER_PAGE}&page={page}"),
            )?;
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
            .map_err(|err| self.http.map_err(err))?;
        self.check_response(response)
    }

    fn post_json<T: DeserializeOwned>(&self, url: &str, body: &impl Serialize) -> DomainResult<T> {
        self.http
            .read_json(self.send_json(self.http.agent().post(url), body)?)
    }

    fn put_json<T: DeserializeOwned>(&self, url: &str, body: &impl Serialize) -> DomainResult<T> {
        self.http
            .read_json(self.send_json(self.http.agent().put(url), body)?)
    }

    fn delete(&self, url: &str) -> DomainResult<()> {
        let response = self
            .authorized(self.http.agent().delete(url))
            .call()
            .map_err(|err| self.http.map_err(err))?;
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
            .authorized(self.http.agent().post(url))
            .send(form)
            .map_err(|err| self.http.map_err(err))?;
        self.http.read_json(self.check_response(response)?)
    }

    fn get_project_raw(&self, id: &str) -> DomainResult<GitLabProject> {
        self.get_json(&format!(
            "{}/projects/{}",
            self.base_url,
            urlencoding::encode(id)
        ))
        .map_err(|err| map_project_not_found(err, id))
    }

    fn get_issue_raw(&self, iid: u64) -> DomainResult<GitLabIssue> {
        self.get_issue_in(None, iid)
    }

    fn get_issue_in(&self, project: Option<&str>, iid: u64) -> DomainResult<GitLabIssue> {
        let key = format!("#{iid}");
        self.get_json(&self.project_url_for(project, &format!("/issues/{iid}"))?)
            .map_err(|err| map_item_not_found(err, &key))
    }

    fn fetch_project_issues(
        &self,
        project_override: Option<&str>,
        query: &GitLabQueryParams,
        per_page: usize,
        page: usize,
    ) -> DomainResult<(Vec<GitLabIssue>, Option<u64>)> {
        let mut url = self.project_url_for(
            project_override,
            &format!("/issues?per_page={per_page}&page={page}"),
        )?;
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

        let response = self.get(&url).map_err(|err| {
            let proj = project_override
                .or(self.project_id.as_deref())
                .unwrap_or("unknown");
            map_project_not_found(err, proj)
        })?;
        let total = response
            .headers()
            .get("x-total")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let issues: Vec<GitLabIssue> = self.http.read_json(response)?;
        Ok((issues, total))
    }

    fn set_work_item_parent(
        &self,
        child_global_id: u64,
        parent_global_id: Option<u64>,
    ) -> DomainResult<()> {
        let parent_literal = match parent_global_id {
            Some(id) => format!(r#""gid://gitlab/Issue/{id}""#),
            None => "null".to_string(),
        };
        let query = format!(
            r#"mutation {{ workItemUpdate(input: {{ id: "gid://gitlab/Issue/{child_global_id}", hierarchyWidget: {{ parentId: {parent_literal} }} }}) {{ workItem {{ id }} errors }} }}"#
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
                message: self.http.redact(&format!("GraphQL error: {msg}")),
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
                message: self.http.redact(&format!("Failed to set parent: {msg}")),
            });
        }
        if result
            .pointer("/data/workItemUpdate/workItem/id")
            .and_then(Value::as_str)
            .is_none()
        {
            return Err(DomainError::Api {
                status: 0,
                message: "GitLab did not confirm the work item hierarchy update".into(),
            });
        }
        Ok(())
    }

    fn fetch_work_item_hierarchy(&self, global_id: u64) -> Vec<Relation> {
        let query = format!(
            r#"query {{ workItem(id: "gid://gitlab/Issue/{global_id}") {{ widgets {{ ... on WorkItemWidgetHierarchy {{ parent {{ id iid title }} children {{ nodes {{ id iid title }} }} }} }} }} }}"#
        );
        let Ok(result): DomainResult<Value> =
            self.post_json(&self.graphql_url(), &json!({ "query": query }))
        else {
            return Vec::new();
        };
        let Some(widgets) = result
            .get("data")
            .and_then(|d| d.get("workItem"))
            .and_then(|w| w.get("widgets"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };

        let mut relations = Vec::new();
        for widget in widgets {
            if let Some(parent) = widget.get("parent").filter(|p| !p.is_null())
                && let Some(rel) =
                    graphql_hierarchy_node_to_relation(parent, RelationKind::ChildOf, "INWARD")
            {
                relations.push(rel);
            }
            if let Some(nodes) = widget
                .get("children")
                .and_then(|c| c.get("nodes"))
                .and_then(Value::as_array)
            {
                for child in nodes {
                    if let Some(rel) =
                        graphql_hierarchy_node_to_relation(child, RelationKind::ParentOf, "OUTWARD")
                    {
                        relations.push(rel);
                    }
                }
            }
        }
        relations
    }

    fn update_fields(
        &self,
        key: &str,
        patch: &WorkItemPatch,
        transition: Option<&TransitionRequest>,
    ) -> DomainResult<WorkItem> {
        self.issue_policy()
            .check_writable(!patch.kind.is_unchanged(), !patch.priority.is_unchanged())?;
        if transition.is_some_and(|req| !req.transition_attributes.is_empty()) {
            return Err(DomainError::Unsupported(
                "GitLab does not support transition attributes".to_string(),
            ));
        }
        let state_event = transition
            .map(|req| resolve_transition_event(&req.target))
            .transpose()?;
        let transition_version = transition.and_then(|req| req.expected_version.as_deref());
        let iid = parse_issue_iid(key)?;
        let need_existing = patch.expected_version.is_some()
            || transition_version.is_some()
            || matches!(&patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(&patch.parent_key, Patch::Clear);
        let existing = if need_existing {
            let issue = self.get_issue_raw(iid)?;
            let version = gitlab_issue_version(&issue);
            check_expected_version(patch.expected_version.as_deref(), version.as_deref(), key)?;
            check_expected_version(transition_version, version.as_deref(), key)?;
            Some(issue)
        } else {
            None
        };

        let mut update = UpdateGitLabIssue {
            title: patch.title.clone(),
            state_event: state_event.map(str::to_owned),
            ..Default::default()
        };

        if let Some(next_body) = patch
            .body
            .apply(existing.as_ref().and_then(|e| e.description.as_deref()))
        {
            update.description = Some(Some(next_body.unwrap_or_default()));
        }

        match &patch.labels {
            LabelPatch::Unchanged => {}
            LabelPatch::Replace(labels) => {
                validate_no_commas_in_labels(labels)?;
                update.labels = Some(labels.join(","));
            }
            LabelPatch::Modify { add, remove } => {
                validate_no_commas_in_labels(add)?;
                validate_no_commas_in_labels(remove)?;
                if !add.is_empty() {
                    update.add_labels = Some(add.join(","));
                }
                if !remove.is_empty() {
                    update.remove_labels = Some(remove.join(","));
                }
            }
        }

        match &patch.assignees {
            Patch::Unchanged => {}
            Patch::Clear => update.assignee_ids = Some(Vec::new()),
            Patch::Set(list) => update.assignee_ids = Some(self.resolve_assignee_ids(None, list)?),
        }

        match &patch.milestone {
            Patch::Unchanged => {}
            Patch::Clear => update.milestone_id = Some(0),
            Patch::Set(m) => update.milestone_id = Some(self.resolve_milestone_id(None, m)?),
        }

        for (name, val) in &patch.attributes {
            apply_gitlab_patch_attr(name, val.as_ref(), &mut update, |m| {
                self.resolve_milestone_id(None, m)
            })?;
        }

        let parent_op = match &patch.parent_key {
            Patch::Unchanged => None,
            Patch::Clear => Some((None, None)),
            Patch::Set(parent) => {
                let p_iid = parse_issue_iid(parent)?;
                if p_iid == iid {
                    return Err(DomainError::InvalidInput(
                        "An issue cannot be its own parent".into(),
                    ));
                }
                let p_id = self.get_issue_raw(p_iid)?.id;
                Some((Some(p_id), Some(format!("#{p_iid}"))))
            }
        };

        let has_rest_fields = update.title.is_some()
            || update.description.is_some()
            || update.labels.is_some()
            || update.add_labels.is_some()
            || update.remove_labels.is_some()
            || update.state_event.is_some()
            || update.assignee_ids.is_some()
            || update.milestone_id.is_some()
            || update.weight.is_some()
            || update.due_date.is_some()
            || update.confidential.is_some();

        let updated = if has_rest_fields {
            self.put_json(&self.project_url(&format!("/issues/{iid}"))?, &update)
                .map_err(|err| map_item_not_found(err, key))?
        } else if let Some(ex) = existing {
            ex
        } else {
            self.get_issue_raw(iid)?
        };

        let mut parent_override = None;
        if let Some((parent_id_opt, parent_key_opt)) = parent_op {
            self.set_work_item_parent(updated.id, parent_id_opt)?;
            parent_override = Some(parent_key_opt);
        }

        if let Some(comment) = transition.and_then(|req| req.comment.as_deref())
            && !comment.is_empty()
        {
            self.add_note_raw(iid, comment)?;
        }

        let mut item = gitlab_issue_to_item(updated, &self.project_id_str());
        if let Some(p_override) = parent_override {
            item.parent_key = p_override;
        }
        Ok(item)
    }

    fn resolve_milestone_id(&self, project: Option<&str>, milestone: &str) -> DomainResult<u64> {
        let trimmed = milestone.trim();
        if let Ok(id) = trimmed.parse::<u64>() {
            return Ok(id);
        }
        let url = self.project_url_for(
            project,
            &format!(
                "/milestones?title={}&per_page={MAX_PER_PAGE}",
                urlencoding::encode(trimmed)
            ),
        )?;
        let milestones: Vec<GitLabMilestone> = self.get_json(&url)?;
        milestones
            .into_iter()
            .find(|m| unicode_eq_ignore_case(&m.title, trimmed))
            .map(|m| m.id)
            .ok_or_else(|| {
                DomainError::InvalidInput(format!(
                    "Milestone '{milestone}' not found in GitLab project '{}'",
                    project.or(self.project_id.as_deref()).unwrap_or("unknown")
                ))
            })
    }

    fn fetch_assignable_users(&self, project_key: &str) -> DomainResult<Vec<ActorRef>> {
        let proj = (!project_key.trim().is_empty()).then_some(project_key);
        let users_url = self.project_url_for(proj, &format!("/users?per_page={MAX_PER_PAGE}"))?;
        let raw_users: Vec<GitLabUser> = match self.get_json(&users_url) {
            Ok(users) => users,
            Err(DomainError::Unauthorized) => return Err(DomainError::Unauthorized),
            Err(_) => {
                let members_url =
                    self.project_url_for(proj, &format!("/members/all?per_page={MAX_PER_PAGE}"))?;
                match self.get_json(&members_url) {
                    Ok(members) => members,
                    Err(DomainError::Unauthorized) => return Err(DomainError::Unauthorized),
                    Err(_) => Vec::new(),
                }
            }
        };
        Ok(raw_users.iter().map(gitlab_user_to_actor).collect())
    }

    fn find_user_id(&self, project: Option<&str>, username: &str) -> DomainResult<u64> {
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
        let members: Vec<GitLabUser> = self.get_json(
            &self.project_url_for(project, &format!("/members/all?per_page={MAX_PER_PAGE}"))?,
        )?;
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

    fn resolve_assignee_ids(
        &self,
        project: Option<&str>,
        assignees: &[String],
    ) -> DomainResult<Vec<u64>> {
        match assignees {
            [] => Ok(Vec::new()),
            [s] if matches!(s.as_str(), "" | "0" | "@0") => Ok(Vec::new()),
            list => list.iter().map(|u| self.find_user_id(project, u)).collect(),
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
        let key = format!("#{iid}");
        self.post_json(
            &self.project_url(&format!("/issues/{iid}/notes"))?,
            &CreateGitLabNote {
                body: body.to_string(),
            },
        )
        .map_err(|err| map_item_not_found(err, &key))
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

/// Preserve v2 semantics. Priority is a label and recent orders *all* open
/// issues by update time without a seven-day cutoff.
pub(crate) fn template_overrides() -> Vec<WorkflowQueryDef> {
    let open = |name: &str, description: &str, spec: FilterSpec| WorkflowQueryDef {
        name: name.into(),
        description: description.into(),
        query: QueryInput::Filter(Box::new(FilterSpec {
            stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
            ..spec
        })),
    };
    vec![
        open(
            "recent",
            "Open issues by last update",
            FilterSpec {
                sort: Some(SortOrder::UpdatedDesc),
                ..Default::default()
            },
        ),
        open(
            "high_priority",
            "Open issues labeled priority::high",
            FilterSpec {
                labels_all: vec!["priority::high".into()],
                ..Default::default()
            },
        ),
        open(
            "no_assignee",
            "Unassigned open issues",
            FilterSpec {
                assignee: Some(AssigneeFilter::Unassigned),
                ..Default::default()
            },
        ),
    ]
}

impl Backend for GitLabAdapter {
    fn issue_policy(&self) -> IssuePolicy {
        const UNSUPPORTED: &str =
            "The GitLab adapter cannot write issue types or priorities. Use --label instead.";
        IssuePolicy {
            aliases: &[("Assignee", IssueField::Assignee)],
            kind_read_only: Some(UNSUPPORTED),
            priority_read_only: Some(UNSUPPORTED),
            ..Default::default()
        }
    }

    fn template_overrides(&self) -> Vec<WorkflowQueryDef> {
        template_overrides()
    }

    fn native_query_warnings(&self, query: &str) -> Vec<String> {
        let mut warnings = Vec::new();
        parse_native_query(query, |key| {
            warnings.push(format!(
                "Ignoring unsupported filter '{}'",
                key.escape_debug()
            ));
        });
        warnings
    }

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

    fn as_doc_attachments(&self) -> Option<&dyn DocAttachmentPort> {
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
        let assignable_users = if self.project_id.is_some() || !project_key.trim().is_empty() {
            self.fetch_assignable_users(project_key)?
        } else {
            Vec::new()
        };
        Ok(ProjectSchema {
            project_key: project_key.to_string(),
            is_project_independent: true,
            exhaustive_fields: true,
            status_field_name: "Status".to_string(),
            states: vec![
                StatusSchemaDef {
                    name: "Open".to_string(),
                    aliases: vec![
                        "open".to_string(),
                        "opened".to_string(),
                        "develop".to_string(),
                        "reopen".to_string(),
                        "reopened".to_string(),
                        "in progress".to_string(),
                    ],
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: Vec::new(),
                },
                StatusSchemaDef {
                    name: "Closed".to_string(),
                    aliases: vec![
                        "close".to_string(),
                        "done".to_string(),
                        "completed".to_string(),
                        "resolved".to_string(),
                        "canceled".to_string(),
                        "cancelled".to_string(),
                    ],
                    stage: StageCategory::Done,
                    ordinal: 1,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: Vec::new(),
                },
            ],
            priorities: Vec::new(),
            kinds: Vec::new(),
            fields: [
                ("Weight", FieldValueType::Number, None),
                ("Due Date", FieldValueType::Date, None),
                ("Confidential", FieldValueType::Bool, None),
                ("Milestone", FieldValueType::SingleEnum, None),
                (
                    "Assignee",
                    FieldValueType::User,
                    Some("Use --assignee <username>."),
                ),
                (
                    "Labels",
                    FieldValueType::MultiEnum,
                    Some("Use --tag <label> (repeatable)."),
                ),
            ]
            .into_iter()
            .map(|(name, value_type, hint)| FieldSchemaDef {
                id: name.to_ascii_lowercase().replace(' ', "_"),
                name: name.into(),
                aliases: Vec::new(),
                value_type,
                required_on_create: false,
                read_only_hint: hint.map(str::to_owned),
                allowed_values: Vec::new(),
                values_exhaustive: false,
            })
            .collect(),
            assignable_users,
            server_templates: Vec::new(),
        })
    }

    fn validate_assignments(
        &self,
        project: &str,
        assignees: &[String],
        labels: &[String],
    ) -> DomainResult<()> {
        validate_no_commas_in_labels(labels)?;
        self.resolve_assignee_ids(Some(project), assignees)?;
        Ok(())
    }

    fn list_labels(&self, project_key: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        let labels: Vec<GitLabLabel> = self.get_all_pages_in(project_key, "/labels")?;
        Ok(labels.into_iter().map(gitlab_label_to_ref).collect())
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        let iid = parse_issue_iid(key)?;
        Ok(gitlab_issue_to_item(
            self.get_issue_raw(iid)?,
            &self.project_id_str(),
        ))
    }

    fn search_items(&self, query: &QueryInput, page_req: PageReq) -> DomainResult<Page<WorkItem>> {
        let (project_override, params) = match query {
            QueryInput::Filter(spec) => match compile_filter_spec(spec)? {
                Some(p) => (
                    spec.project
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    p,
                ),
                None => return Ok(Page::with_total(Vec::new(), 0)),
            },
            QueryInput::Native { query, project } => (
                project.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                convert_native_query_to_params(query),
            ),
        };
        let target_project = project_override
            .map(str::to_string)
            .unwrap_or_else(|| self.project_id_str());

        paginate_numbered_pages(&page_req, MAX_PER_PAGE, |page_num, per_page| {
            let (issues, total) =
                self.fetch_project_issues(project_override, &params, per_page, page_num)?;
            let raw_len = issues.len();
            let items = issues
                .into_iter()
                .map(|i| gitlab_issue_to_item(i, &target_project))
                .collect();
            Ok(NumberedPage {
                items,
                raw_len,
                total,
            })
        })
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        let (project_override, params) = match query {
            QueryInput::Filter(spec) => match compile_filter_spec(spec)? {
                Some(p) => (
                    spec.project
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    p,
                ),
                None => return Ok(Some(0)),
            },
            QueryInput::Native { query, project } => (
                project.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                convert_native_query_to_params(query),
            ),
        };
        Ok(self
            .fetch_project_issues(project_override, &params, 1, 1)?
            .1)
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
        self.issue_policy()
            .check_writable(cmd.kind.is_some(), cmd.priority.is_some())?;
        validate_no_commas_in_labels(&cmd.labels)?;
        let initial_event = cmd
            .initial_status
            .as_ref()
            .map(resolve_transition_event)
            .transpose()?;

        let target_project =
            (!cmd.project_key.trim().is_empty()).then_some(cmd.project_key.as_str());
        let project_label = target_project
            .map(str::to_string)
            .unwrap_or_else(|| self.project_id_str());

        let parent_info = cmd
            .parent_key
            .as_deref()
            .map(|parent| {
                let iid = parse_issue_iid(parent)?;
                let id = self.get_issue_in(target_project, iid)?.id;
                Ok::<_, DomainError>((id, format!("#{iid}")))
            })
            .transpose()?;

        let partial = |key: &str, step, err: DomainError| DomainError::PartialCreate {
            key: key.to_owned(),
            step,
            message: err.to_string(),
        };
        let mut created: GitLabIssue = if let Some(key) = existing {
            self.get_issue_in(target_project, parse_issue_iid(key)?)
                .map_err(|err| partial(key, "read-back", err))?
        } else {
            let mut weight = None;
            let mut due_date = None;
            let mut confidential = None;
            let mut milestone_from_attr = None;
            for (name, val) in &cmd.attributes {
                apply_gitlab_create_attr(
                    name,
                    val,
                    &mut weight,
                    &mut due_date,
                    &mut confidential,
                    &mut milestone_from_attr,
                )?;
            }

            let milestone_id = match cmd.milestone.as_deref().or(milestone_from_attr.as_deref()) {
                Some(m) => Some(self.resolve_milestone_id(target_project, m)?),
                None => None,
            };

            let labels = (!cmd.labels.is_empty()).then(|| cmd.labels.join(","));
            let assignee_ids = if cmd.assignees.is_empty() {
                None
            } else {
                Some(self.resolve_assignee_ids(target_project, &cmd.assignees)?)
            };
            let body = CreateGitLabIssue {
                title: cmd.title.clone(),
                description: cmd.body.clone(),
                labels,
                assignee_ids,
                milestone_id,
                issue_type: parent_info.as_ref().map(|_| "task".to_string()),
                weight,
                due_date,
                confidential,
            };
            self.post_json(&self.project_url_for(target_project, "/issues")?, &body)
                .map_err(|err| map_project_not_found(err, &project_label))?
        };
        let key = format!("#{}", created.iid);
        if existing.is_none() {
            checkpoint(&key).map_err(|err| partial(&key, "checkpoint", err))?;
        }

        if let Some((parent_id, _)) = parent_info {
            let already_linked = existing.is_some()
                && self.fetch_work_item_hierarchy(created.id).iter().any(|r| {
                    r.kind == RelationKind::ChildOf
                        && r.target_id.as_deref().and_then(work_item_global_id) == Some(parent_id)
                });
            if !already_linked {
                self.set_work_item_parent(created.id, Some(parent_id))
                    .map_err(|err| partial(&key, "parent link", err))?;
            }
        }
        if initial_event == Some("close") && created.state != "closed" {
            let update = UpdateGitLabIssue {
                state_event: Some("close".to_string()),
                ..Default::default()
            };
            created = self
                .put_json(
                    &self.project_url_for(target_project, &format!("/issues/{}", created.iid))?,
                    &update,
                )
                .map_err(|err| partial(&key, "initial transition", err))?;
        }

        let mut item = gitlab_issue_to_item(created, &project_label);
        if let Some((_, parent_key)) = parent_info {
            item.parent_key = Some(parent_key);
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
        let iid = parse_issue_iid(key)?;
        paginate_numbered_pages(&page_req, MAX_PER_PAGE, |page_num, per_page| {
            let raw_notes: Vec<GitLabNote> = self
                .get_json(&self.project_url(&format!(
                    "/issues/{iid}/notes?per_page={per_page}&page={page_num}"
                ))?)
                .map_err(|err| map_item_not_found(err, key))?;
            let raw_len = raw_notes.len();
            let items = raw_notes
                .into_iter()
                .filter(|n| !n.system)
                .map(gitlab_note_to_comment)
                .collect();
            Ok(NumberedPage {
                items,
                raw_len,
                total: None,
            })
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
            .map_err(|err| map_item_not_found(err, key))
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
        let links: Vec<GitLabIssueLink> = self
            .get_json(&self.project_url(&format!("/issues/{iid}/links"))?)
            .map_err(|err| map_item_not_found(err, key))?;
        let mut relations: Vec<Relation> = links.into_iter().map(gitlab_link_to_relation).collect();
        if let Ok(issue) = self.get_issue_raw(iid) {
            relations.extend(self.fetch_work_item_hierarchy(issue.id));
        }
        Ok(relations)
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        match kind {
            RelationKind::ParentOf => {
                let parent_id = self.get_issue_raw(parse_issue_iid(from)?)?.id;
                let child_id = self.get_issue_raw(parse_issue_iid(to)?)?.id;
                return self.set_work_item_parent(child_id, Some(parent_id));
            }
            RelationKind::ChildOf => {
                let child_id = self.get_issue_raw(parse_issue_iid(from)?)?.id;
                let parent_id = self.get_issue_raw(parse_issue_iid(to)?)?.id;
                return self.set_work_item_parent(child_id, Some(parent_id));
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
        self.send_json(self.http.agent().post(&url), &body)
            .map_err(|err| map_item_not_found(err, from))?;
        Ok(())
    }

    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()> {
        let iid = parse_issue_iid(from)?;
        if relation_id.starts_with("hierarchy:") {
            // Only detach an actual edge returned for this source. The target IID
            // in a display key is project-local, not a GraphQL global ID.
            let source = self.get_issue_raw(iid)?;
            let mut edges = self
                .fetch_work_item_hierarchy(source.id)
                .into_iter()
                .filter(|r| r.id == relation_id);
            let edge = edges
                .next()
                .filter(|_| edges.next().is_none())
                .ok_or_else(|| {
                    DomainError::InvalidInput(format!(
                        "Missing or ambiguous hierarchy link '{relation_id}' on {from}"
                    ))
                })?;
            let child_id = if edge.kind == RelationKind::ChildOf {
                source.id
            } else {
                edge.target_id
                    .as_deref()
                    .and_then(work_item_global_id)
                    .ok_or_else(|| {
                        DomainError::InvalidInput("Missing GitLab child global ID".into())
                    })?
            };
            return self.set_work_item_parent(child_id, None);
        }
        let link_id: u64 = relation_id.parse().map_err(|_| {
            DomainError::InvalidInput(format!(
                "Invalid GitLab link ID '{relation_id}': must be a number"
            ))
        })?;
        self.delete(&self.project_url(&format!("/issues/{iid}/links/{link_id}"))?)
            .map_err(|err| map_item_not_found(err, from))
    }
}

impl HistoryPort for GitLabAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        let iid = parse_issue_iid(key)?;
        let state: Vec<GitLabStateEvent> = self
            .get_all_pages(&format!("/issues/{iid}/resource_state_events"))
            .map_err(|err| map_item_not_found(err, key))?;
        let label: Vec<GitLabLabelEvent> = self
            .get_all_pages(&format!("/issues/{iid}/resource_label_events"))
            .map_err(|err| map_item_not_found(err, key))?;
        let milestone: Vec<GitLabMilestoneEvent> = self
            .get_all_pages(&format!("/issues/{iid}/resource_milestone_events"))
            .map_err(|err| map_item_not_found(err, key))?;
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
            new_name: (cmd.name != current_name).then(|| cmd.name.clone()),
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
}

impl DocAttachmentPort for GitLabAdapter {
    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        let page = self.get_wiki_page_raw(doc_key)?;
        Ok(
            ManagedAttachments::parse(page.content.as_deref().unwrap_or_default())
                .into_iter()
                .map(|entry| Attachment {
                    id: entry.markdown.clone(),
                    name: entry.name,
                    size: 0,
                    mime_type: None,
                    url: Some(entry.url),
                    created_at: None,
                    author: None,
                    comment_id: None,
                    markdown: Some(entry.markdown),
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
        let mut entries = ManagedAttachments::parse(page.content.as_deref().unwrap_or_default());
        let mut uploaded = Vec::new();
        for file in &upload.files {
            let res: GitLabWikiAttachment =
                self.post_file(&self.project_url("/wikis/attachments")?, file)?;
            entries.retain(|e| e.url != res.link.url);
            entries.push(ManagedAttachmentEntry {
                name: res.file_name.clone(),
                url: res.link.url.clone(),
                markdown: res.link.markdown.clone(),
            });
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
            ManagedAttachments::replace(page.content.as_deref().unwrap_or_default(), &entries);
        self.update_wiki_page_raw(
            doc_key,
            &UpdateGitLabWikiPage {
                title: None,
                content: Some(content),
                format: None,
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
        let offset = parse_offset_cursor(page.cursor.as_deref())?;
        let all = self.list_wiki_pages_raw(true)?;
        let paged = Page::paginate_vec(all, offset, page.limit);
        let project_id = self.project_id_str();
        Ok(Page {
            items: paged
                .items
                .into_iter()
                .map(|p| gitlab_wiki_to_doc(p, &project_id))
                .collect(),
            next_cursor: paged.next_cursor,
            total: paged.total,
        })
    }

    fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>> {
        if page.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let offset = parse_offset_cursor(page.cursor.as_deref())?;
        let q = query.to_lowercase();
        let matched: Vec<GitLabWikiPage> = self
            .list_wiki_pages_raw(true)?
            .into_iter()
            .filter(|p| {
                contains_ignore_case(&p.title, &q)
                    || contains_ignore_case(p.content.as_deref().unwrap_or_default(), &q)
            })
            .collect();
        let paged = Page::paginate_vec(matched, offset, page.limit);
        let project_id = self.project_id_str();
        Ok(Page {
            items: paged
                .items
                .into_iter()
                .map(|p| gitlab_wiki_to_doc(p, &project_id))
                .collect(),
            next_cursor: paged.next_cursor,
            total: paged.total,
        })
    }

    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        let title = if let Some(parent) = &cmd.parent_key {
            format!("{}/{}", parent.trim_end_matches('/'), cmd.title)
        } else {
            cmd.title.clone()
        };
        let target_project =
            (!cmd.project_key.trim().is_empty()).then_some(cmd.project_key.as_str());
        let project_label = target_project
            .map(str::to_string)
            .unwrap_or_else(|| self.project_id_str());
        let body = CreateGitLabWikiPage {
            title,
            content: cmd.body.clone().unwrap_or_default(),
            format: Some("markdown".to_string()),
        };
        let created: GitLabWikiPage = self
            .post_json(&self.project_url_for(target_project, "/wikis")?, &body)
            .map_err(|err| map_project_not_found(err, &project_label))?;
        Ok(gitlab_wiki_to_doc(created, &project_label))
    }

    fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        let existing = if matches!(patch.body, Patch::Set(BodyPatch::Append(_))) {
            Some(self.get_wiki_page_raw(key)?)
        } else {
            None
        };
        let content = patch
            .body
            .apply(existing.as_ref().and_then(|p| p.content.as_deref()))
            .map(|opt| opt.unwrap_or_default());
        let update = UpdateGitLabWikiPage {
            title: patch.title.clone(),
            content,
            format: None,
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
    validate_no_commas_in_labels(&spec.labels_all)?;
    validate_no_commas_in_labels(&spec.labels_any)?;

    let mut params = GitLabQueryParams::default();
    match spec.sort {
        Some(SortOrder::UpdatedDesc) => {
            params.order_by = Some("updated_at".to_string());
            params.sort = Some("desc".to_string());
        }
        Some(SortOrder::CreatedDesc) => {
            params.order_by = Some("created_at".to_string());
            params.sort = Some("desc".to_string());
        }
        Some(SortOrder::PriorityDesc) => {
            return Err(DomainError::UnsupportedFilter(
                "GitLab does not support priority sorting".into(),
            ));
        }
        None => {}
    }

    let mut allow_open = true;
    let mut allow_closed = true;
    if !spec.stages_in.is_empty() {
        allow_open = spec.stages_in.iter().any(|s| !s.is_terminal());
        allow_closed = spec.stages_in.iter().any(|s| s.is_terminal());
    }
    // GitLab only models Open (Todo) and Closed (Done): excluding Blocked/Review/InProgress
    // must NOT collapse to state=closed, and excluding Canceled must NOT collapse to state=opened.
    for s in &spec.stages_not_in {
        match s {
            StageCategory::Todo => allow_open = false,
            StageCategory::Done => allow_closed = false,
            StageCategory::Triage
            | StageCategory::InProgress
            | StageCategory::Blocked
            | StageCategory::Review
            | StageCategory::Canceled => {}
        }
    }
    if !spec.statuses_in.is_empty() {
        let mut wants_open = false;
        let mut wants_closed = false;
        for s in &spec.statuses_in {
            match state_event_for(s) {
                Some("reopen") => wants_open = true,
                Some("close") => wants_closed = true,
                _ => {
                    return Err(DomainError::InvalidInput(format!(
                        "Unknown GitLab issue status '{s}'; expected 'Open' or 'Closed'"
                    )));
                }
            }
        }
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
    Ok(Some(params))
}

fn validate_no_commas_in_labels(labels: &[String]) -> DomainResult<()> {
    if let Some(bad) = labels.iter().find(|l| l.contains(',')) {
        return Err(DomainError::InvalidInput(format!(
            "GitLab REST v4 cannot express label '{bad}' containing a comma"
        )));
    }
    Ok(())
}

fn parse_gitlab_weight(name: &str, val: &AttributeValue) -> DomainResult<i64> {
    match val {
        AttributeValue::Number(n) => n.as_i64().ok_or_else(|| {
            DomainError::InvalidInput(format!("Field '{name}' must be an integer, got '{n}'"))
        }),
        AttributeValue::Text(s) => s.trim().parse::<i64>().map_err(|_| {
            DomainError::InvalidInput(format!("Field '{name}' must be an integer, got '{s}'"))
        }),
        other => Err(DomainError::InvalidInput(format!(
            "Field '{name}' must be an integer, got {other:?}"
        ))),
    }
}

fn parse_gitlab_due_date(name: &str, val: &AttributeValue) -> DomainResult<String> {
    match val {
        AttributeValue::Date(d) => Ok(d.format("%Y-%m-%d").to_string()),
        AttributeValue::Text(s) => {
            let trimmed = s.trim();
            let d = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").map_err(|_| {
                DomainError::InvalidInput(format!(
                    "Field '{name}' must be YYYY-MM-DD, got '{trimmed}'"
                ))
            })?;
            Ok(d.format("%Y-%m-%d").to_string())
        }
        other => Err(DomainError::InvalidInput(format!(
            "Field '{name}' must be a YYYY-MM-DD date, got {other:?}"
        ))),
    }
}

fn parse_gitlab_bool(name: &str, val: &AttributeValue) -> DomainResult<bool> {
    match val {
        AttributeValue::Bool(b) => Ok(*b),
        AttributeValue::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(true),
            "false" | "0" | "no" => Ok(false),
            _ => Err(DomainError::InvalidInput(format!(
                "Field '{name}' must be a boolean, got '{s}'"
            ))),
        },
        other => Err(DomainError::InvalidInput(format!(
            "Field '{name}' must be a boolean, got {other:?}"
        ))),
    }
}

fn parse_gitlab_milestone_text(name: &str, val: &AttributeValue) -> DomainResult<String> {
    match val {
        AttributeValue::Text(s) | AttributeValue::Enum(s) => Ok(s.clone()),
        AttributeValue::Number(n) => Ok(n.to_string()),
        other => Err(DomainError::InvalidInput(format!(
            "Field '{name}' must be a milestone title or ID, got {other:?}"
        ))),
    }
}

fn apply_gitlab_create_attr(
    name: &str,
    val: &AttributeValue,
    weight: &mut Option<i64>,
    due_date: &mut Option<String>,
    confidential: &mut Option<bool>,
    milestone: &mut Option<String>,
) -> DomainResult<()> {
    match name.trim().to_ascii_lowercase().as_str() {
        "weight" => *weight = Some(parse_gitlab_weight(name, val)?),
        "due date" | "due_date" => *due_date = Some(parse_gitlab_due_date(name, val)?),
        "confidential" => *confidential = Some(parse_gitlab_bool(name, val)?),
        "milestone" => *milestone = Some(parse_gitlab_milestone_text(name, val)?),
        _ => {
            return Err(DomainError::Validation(ValidationReport {
                errors: vec![FieldProblem::unknown_field(
                    name,
                    vec![
                        "Weight".to_string(),
                        "Due Date".to_string(),
                        "Confidential".to_string(),
                        "Milestone".to_string(),
                    ],
                )],
                warnings: Vec::new(),
            }));
        }
    }
    Ok(())
}

fn apply_gitlab_patch_attr<F>(
    name: &str,
    val: Option<&AttributeValue>,
    update: &mut UpdateGitLabIssue,
    mut resolve_milestone: F,
) -> DomainResult<()>
where
    F: FnMut(&str) -> DomainResult<u64>,
{
    match name.trim().to_ascii_lowercase().as_str() {
        "weight" => {
            update.weight = Some(match val {
                None => None,
                Some(v) => Some(parse_gitlab_weight(name, v)?),
            });
        }
        "due date" | "due_date" => {
            update.due_date = Some(match val {
                None => None,
                Some(v) => Some(parse_gitlab_due_date(name, v)?),
            });
        }
        "confidential" => match val {
            None => {
                return Err(DomainError::InvalidInput(
                    "Field 'Confidential' cannot be cleared; pass false".to_string(),
                ));
            }
            Some(v) => update.confidential = Some(parse_gitlab_bool(name, v)?),
        },
        "milestone" => {
            update.milestone_id = Some(match val {
                None => 0,
                Some(v) => resolve_milestone(&parse_gitlab_milestone_text(name, v)?)?,
            });
        }
        _ => {
            return Err(DomainError::Validation(ValidationReport {
                errors: vec![FieldProblem::unknown_field(
                    name,
                    vec![
                        "Weight".to_string(),
                        "Due Date".to_string(),
                        "Confidential".to_string(),
                        "Milestone".to_string(),
                    ],
                )],
                warnings: Vec::new(),
            }));
        }
    }
    Ok(())
}

fn resolve_transition_event(target: &TransitionTarget) -> DomainResult<&'static str> {
    match target {
        TransitionTarget::Stage { stage } => Ok(match stage {
            StageCategory::Done | StageCategory::Canceled => "close",
            StageCategory::Triage
            | StageCategory::Todo
            | StageCategory::InProgress
            | StageCategory::Blocked
            | StageCategory::Review => "reopen",
        }),
        TransitionTarget::StatusName(name) => state_event_for(name).ok_or_else(|| {
            DomainError::Validation(ValidationReport {
                errors: vec![FieldProblem::invalid_state(
                    name,
                    vec!["Open".to_string(), "Closed".to_string()],
                )],
                warnings: Vec::new(),
            })
        }),
    }
}

fn convert_native_query_to_params(query: &str) -> GitLabQueryParams {
    parse_native_query(query, |_| {})
}

fn parse_native_query(query: &str, mut unsupported: impl FnMut(&str)) -> GitLabQueryParams {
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
                "search" | "assignee_username" | "assignee_username[]" | "order_by" | "sort"
                    if decoded.is_empty() =>
                {
                    continue;
                }
                "search" => {
                    if !params.search.is_empty() {
                        params.search.push(' ');
                    }
                    params.search.push_str(&decoded);
                }
                "state" => params.state = Some(decoded),
                "labels" => params.labels = Some(decoded),
                "milestone" => params.milestone = Some(decoded),
                "assignee_username" | "assignee_username[]" => {
                    params.assignee_username = Some(decoded);
                }
                "assignee_id" if decoded.eq_ignore_ascii_case("none") => {
                    params.assignee_username = Some("none".into());
                }
                "updated_after" => params.updated_after = Some(decoded),
                "order_by" => params.order_by = Some(decoded),
                "sort" => params.sort = Some(decoded),
                _ => unsupported(k),
            }
        }
        return params;
    }

    let mut search_words = Vec::new();
    let mut labels = Vec::new();
    for token in trimmed.split_whitespace() {
        if let Some(tag) = token.strip_prefix('#') {
            match tag.to_ascii_lowercase().as_str() {
                "open" | "opened" | "unresolved" => params.state = Some("opened".to_string()),
                "closed" | "resolved" => params.state = Some("closed".to_string()),
                _ => search_words.push(token.to_string()),
            }
        } else if let Some((k, v)) = token.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "project" => {} // Project is already scoped by the request URL.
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
        "closed" | "close" | "resolved" | "done" | "completed" | "canceled" | "cancelled" => {
            Some("close")
        }
        "open" | "opened" | "reopen" | "reopened" | "in progress" | "develop" => Some("reopen"),
        _ => None,
    }
}

fn parse_rfc3339(dt: &Option<String>) -> Option<DateTime<Utc>> {
    dt.as_ref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
}

fn gitlab_issue_version(issue: &GitLabIssue) -> Option<String> {
    parse_rfc3339(&issue.updated_at)
        .or_else(|| parse_rfc3339(&issue.created_at))
        .map(|dt| dt.to_rfc3339())
        .or_else(|| issue.updated_at.clone())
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
        issues_count: None,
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
        "duplicates" => (RelationKind::Duplicates, "OUTWARD"),
        "duplicated_by" | "duplicated-by" => (RelationKind::DuplicatedBy, "INWARD"),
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

fn work_item_global_id(gid: &str) -> Option<u64> {
    gid.strip_prefix("gid://gitlab/Issue/")
        .or_else(|| gid.strip_prefix("gid://gitlab/WorkItem/"))?
        .parse()
        .ok()
}

fn graphql_hierarchy_node_to_relation(
    node: &Value,
    kind: RelationKind,
    direction: &str,
) -> Option<Relation> {
    let iid = node.get("iid").and_then(|v| {
        v.as_str()
            .map(str::to_string)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    })?;
    let raw_id = node
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(&iid)
        .to_string();
    let title = node
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(Relation {
        id: format!("hierarchy:{}:{}", kind.as_str(), iid),
        kind,
        direction: Some(direction.to_string()),
        target_key: format!("#{iid}"),
        target_id: Some(raw_id),
        target_title: title,
        native_type: Some("work_item_hierarchy".to_string()),
    })
}

// Preserve user-facing GitLab fields that have no dedicated WorkItem slot.
// Only flatten references with a single display value. Rich objects stay intact.
fn extra_attribute(value: Value) -> Option<AttributeValue> {
    Some(match value {
        Value::Null => return None,
        Value::String(text) => AttributeValue::Text(text),
        Value::Bool(b) => AttributeValue::Bool(b),
        Value::Number(n) => AttributeValue::Number(n),
        Value::Object(obj) => {
            if let Some(username) = obj.get("username").and_then(Value::as_str) {
                AttributeValue::User(ActorRef {
                    id: obj
                        .get("id")
                        .and_then(Value::as_u64)
                        .map(|id| id.to_string()),
                    handle: username.to_owned(),
                    name: obj.get("name").and_then(Value::as_str).map(str::to_owned),
                })
            } else if obj.len() == 1
                && let Some(display) = obj
                    .get("name")
                    .or_else(|| obj.get("title"))
                    .and_then(Value::as_str)
            {
                AttributeValue::Enum(display.to_owned())
            } else {
                AttributeValue::Json(Value::Object(obj))
            }
        }
        Value::Array(ref values) if !values.is_empty() && values.iter().all(Value::is_string) => {
            AttributeValue::MultiEnum(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            )
        }
        other => AttributeValue::Json(other),
    })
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
            issues_count: None,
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
    let kind = issue
        .extra
        .get("issue_type")
        .and_then(Value::as_str)
        .map(str::to_owned);
    for (name, value) in issue.extra {
        if matches!(
            name.as_str(),
            "_links"
                | "references"
                | "task_completion_status"
                | "epic_iid"
                | "subscribed"
                | "user_notes_count"
                | "blocking_issues_count"
                | "upvotes"
                | "downvotes"
                | "merge_requests_count"
                | "moved_to_id"
                | "service_desk_reply_to"
                | "imported"
                | "imported_from"
        ) {
            continue;
        }
        if name == "time_stats" && !value.is_null() {
            attributes.insert("Time Stats".into(), AttributeValue::Json(value));
        } else if let Some(attr) = extra_attribute(value) {
            attributes
                .entry(canonical_field_name(&name))
                .or_insert(attr);
        }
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
        kind,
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

fn starts_with_http_scheme(s: &str) -> bool {
    (s.len() >= 7 && s[..7].eq_ignore_ascii_case("http://"))
        || (s.len() >= 8 && s[..8].eq_ignore_ascii_case("https://"))
}

fn normalize_url_path(path: &str) -> String {
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    let mut out = String::from("/");
    out.push_str(&stack.join("/"));
    if trailing_slash && out.len() > 1 {
        out.push('/');
    }
    out
}

/// Split an absolute URL into `(origin_part, path, suffix_with_query_or_fragment)`.
fn split_url_origin_path(url: &str) -> Option<(&str, &str)> {
    let scheme_end = url.find("://")? + 3;
    let rest = &url[scheme_end..];
    let path_rel = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin_end = scheme_end + path_rel;
    Some((&url[..origin_end], &url[origin_end..]))
}

/// Zero-dependency same-origin redirect resolver (keeps `PRIVATE-TOKEN` on the
/// configured scheme/host/port, rejects `@` userinfo, resolves `?query` and
/// `#fragment` safely, and normalizes `.`/`..` path segments).
fn same_origin_redirect(current_url: &str, response: &Response) -> Option<String> {
    if !response.status().is_redirection() {
        return None;
    }
    let location = response.headers().get("location")?.to_str().ok()?.trim();
    let (scheme, host, port) = parse_origin(current_url)?;
    let raw_target = if starts_with_http_scheme(location) {
        location.to_string()
    } else if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else {
        let (origin, cur_rest) = split_url_origin_path(current_url)?;
        let cur_path_query = cur_rest.split_once('#').map_or(cur_rest, |(pq, _)| pq);
        let cur_path = cur_path_query
            .split_once('?')
            .map_or(cur_path_query, |(p, _)| p);
        if location.starts_with('/') {
            format!("{origin}{location}")
        } else if location.starts_with('?') {
            let base_path = if cur_path.is_empty() { "/" } else { cur_path };
            format!("{origin}{base_path}{location}")
        } else if location.starts_with('#') {
            format!("{origin}{cur_path_query}{location}")
        } else if cur_path.is_empty() {
            format!("{origin}/{location}")
        } else {
            let dir = cur_path.rfind('/').map_or("/", |idx| &cur_path[..=idx]);
            format!("{origin}{dir}{location}")
        }
    };

    let (t_scheme, t_host, t_port) = parse_origin(&raw_target)?;
    let default_port = |s: &str| match s {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    };
    let eff_port = port.or_else(|| default_port(&scheme));
    let eff_t_port = t_port.or_else(|| default_port(&t_scheme));
    if scheme != t_scheme || host != t_host || eff_port != eff_t_port {
        return None;
    }

    let port_part = t_port.map(|p| format!(":{p}")).unwrap_or_default();
    let (_, t_rest) = split_url_origin_path(&raw_target)?;
    let (t_path_query, t_frag) = match t_rest.split_once('#') {
        Some((pq, f)) => (pq, Some(f)),
        None => (t_rest, None),
    };
    let (t_path, t_query) = match t_path_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (t_path_query, None),
    };
    let mut normalized = format!(
        "{t_scheme}://{t_host}{port_part}{}",
        normalize_url_path(t_path)
    );
    if let Some(q) = t_query {
        normalized.push('?');
        normalized.push_str(q);
    }
    if let Some(f) = t_frag {
        normalized.push('#');
        normalized.push_str(f);
    }
    Some(normalized)
}

fn parse_origin(url: &str) -> Option<(String, String, Option<u16>)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let (ipv6, tail) = after_open.split_once(']')?;
        let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        (format!("[{}]", ipv6.to_ascii_lowercase()), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().ok()?;
        (h.to_ascii_lowercase(), Some(port))
    } else {
        (authority.to_ascii_lowercase(), None)
    };
    (!host.is_empty()).then_some((scheme, host, port))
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
        assert!(caps.doc_attachments);
        assert!(caps.label_write);
        assert!(caps.optimistic_locking);
        assert!(!caps.schema_ddl);
        assert!(caps.relation_kinds.contains(&RelationKind::ChildOf));
        assert!(caps.relation_kinds.contains(&RelationKind::Duplicates));
        assert!(caps.relation_kinds.contains(&RelationKind::DuplicatedBy));
        assert!(adapter.as_schema_admin().is_none());
        assert!(adapter.as_batch().is_none());
        assert!(adapter.as_knowledge().is_some());
        assert!(adapter.as_attachments().is_some());
        assert!(adapter.as_doc_attachments().is_some());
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
    fn same_origin_redirect_handles_case_userinfo_query_fragment_origin_only_and_dot_segments() {
        let redir = |loc: &str| {
            ureq::http::Response::builder()
                .status(302)
                .header("Location", loc)
                .body(ureq::Body::builder().data(""))
                .unwrap()
        };
        assert_eq!(
            same_origin_redirect(
                "https://gitlab.example.com/api/v4/issues",
                &redir("HTTPS://gitlab.example.com/api/v4/a/../b/./c")
            )
            .as_deref(),
            Some("https://gitlab.example.com/api/v4/b/c")
        );
        assert_eq!(
            same_origin_redirect(
                "https://gitlab.example.com/api/v4/issues?page=1#top",
                &redir("?page=2")
            )
            .as_deref(),
            Some("https://gitlab.example.com/api/v4/issues?page=2")
        );
        assert_eq!(
            same_origin_redirect("https://gitlab.example.com", &redir("api/v4/user")).as_deref(),
            Some("https://gitlab.example.com/api/v4/user")
        );
        assert_eq!(
            same_origin_redirect(
                "https://gitlab.example.com/api/v4/issues#a/b",
                &redir("next")
            )
            .as_deref(),
            Some("https://gitlab.example.com/api/v4/next")
        );
        assert_eq!(
            same_origin_redirect(
                "https://gitlab.example.com/api/v4/issues",
                &redir("https://user:pass@gitlab.example.com/api/v4/issues")
            ),
            None
        );
    }

    #[test]
    fn per_page_pinned_cursor_windowing_and_malformed_cursor_error() {
        let page1 = json!([
            sample_issue_json(1, 1, "opened"),
            sample_issue_json(2, 2, "opened"),
            sample_issue_json(3, 3, "opened"),
            sample_issue_json(4, 4, "opened")
        ])
        .to_string();
        let server = MockHttp::responses([
            MockResponse::ok(page1.clone()).with_header("X-Total", "5"),
            MockResponse::ok(page1).with_header("X-Total", "5"),
            MockResponse::ok(json!([sample_issue_json(5, 5, "opened")]).to_string())
                .with_header("X-Total", "5"),
        ]);
        let adapter = GitLabAdapter::new(
            &format!("{}/api/v4", server.url()),
            "tok",
            Some("grp/proj"),
            false,
        );
        let q = QueryInput::Filter(Box::default());
        let p1 = adapter.search_items(&q, PageReq::new(3)).unwrap();
        assert_eq!(p1.items.len(), 3);
        assert_eq!(p1.next_cursor.as_deref(), Some("1:3:3"));

        // Follow cursor with a different limit: per_page stays pinned at 3.
        let p2 = adapter
            .search_items(&q, PageReq::new(1).with_cursor(p1.next_cursor))
            .unwrap();
        assert_eq!(p2.items.len(), 1);
        assert_eq!(p2.items[0].key, "#4");
        assert_eq!(p2.next_cursor.as_deref(), Some("2:0:3"));

        let p3 = adapter
            .search_items(&q, PageReq::new(2).with_cursor(p2.next_cursor))
            .unwrap();
        assert_eq!(p3.items.len(), 1);
        assert_eq!(p3.items[0].key, "#5");
        assert_eq!(p3.next_cursor, None);

        assert!(matches!(
            adapter.search_items(&q, PageReq::new(5).with_cursor(Some("bogus".into()))),
            Err(DomainError::InvalidInput(_))
        ));
        let reqs = server.join();
        assert_eq!(reqs[0].query_param("per_page"), Some("3"));
        assert_eq!(reqs[0].query_param("page"), Some("1"));
        assert_eq!(reqs[1].query_param("per_page"), Some("3"));
        assert_eq!(reqs[1].query_param("page"), Some("1"));
        assert_eq!(reqs[2].query_param("per_page"), Some("3"));
        assert_eq!(reqs[2].query_param("page"), Some("2"));
    }

    #[test]
    fn list_comments_refills_across_system_notes() {
        let server = MockHttp::responses([
            MockResponse::ok(
                json!([
                    { "id": 1, "body": "sys1", "system": true },
                    { "id": 2, "body": "real1", "system": false }
                ])
                .to_string(),
            ),
            MockResponse::ok(json!([{ "id": 3, "body": "real2", "system": false }]).to_string()),
        ]);
        let adapter = GitLabAdapter::new(
            &format!("{}/api/v4", server.url()),
            "tok",
            Some("grp/proj"),
            false,
        );
        let page = adapter.list_comments("#7", PageReq::new(2)).unwrap();
        let bodies: Vec<&str> = page.items.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(bodies, vec!["real1", "real2"]);
        assert_eq!(page.next_cursor, None);
        let _ = server.join();
    }

    #[test]
    fn create_and_patch_attributes_milestones_atomic_labels_and_redaction() {
        let mut closed = sample_issue_json(100, 7, "closed");
        closed["updated_at"] = json!("2026-05-03T12:00:00Z");
        let server = MockHttp::responses([
            MockResponse::ok(json!([{ "id": 9, "iid": 3, "title": "v3.0" }]).to_string()),
            MockResponse::status(201, sample_issue_json(100, 7, "opened").to_string()),
            MockResponse::ok(closed.to_string()),
            MockResponse::ok(json!([{ "id": 11, "iid": 4, "title": "v3.1" }]).to_string()),
            MockResponse::ok(sample_issue_json(100, 7, "opened").to_string()),
            MockResponse::status(500, r#"{"message":"echoed supersecret"}"#),
        ]);
        let adapter = GitLabAdapter::new(
            &format!("{}/api/v4", server.url()),
            "supersecret",
            Some("grp/proj"),
            false,
        );
        let mut attrs = BTreeMap::new();
        attrs.insert("Weight".into(), AttributeValue::Number(Number::from(5)));
        attrs.insert("Due Date".into(), AttributeValue::Text("2026-06-15".into()));
        attrs.insert("Confidential".into(), AttributeValue::Bool(true));
        let created = adapter
            .create_item(&CreateWorkItem {
                project_key: "grp/proj".into(),
                kind: None,
                milestone: Some("v3.0".into()),
                title: "With attrs".into(),
                body: None,
                initial_status: Some(TransitionTarget::Stage {
                    stage: StageCategory::Canceled,
                }),
                priority: None,
                assignees: vec![],
                labels: vec!["bug".into()],
                parent_key: None,
                attributes: attrs,
            })
            .unwrap();
        assert_eq!(created.status.stage, StageCategory::Done);

        let mut p_attrs = BTreeMap::new();
        p_attrs.insert("Weight".into(), None);
        p_attrs.insert("Due Date".into(), None);
        let _ = adapter
            .patch_item(
                "#7",
                &WorkItemPatch {
                    labels: LabelPatch::Modify {
                        add: vec!["urgent".into()],
                        remove: vec!["old".into()],
                    },
                    milestone: Patch::Set("v3.1".into()),
                    attributes: p_attrs,
                    ..Default::default()
                },
            )
            .unwrap();

        let err = adapter.get_item("#7").unwrap_err();
        assert!(
            matches!(err, DomainError::Api { status: 500, ref message } if message == "echoed <redacted>"),
            "{err:?}"
        );

        let reqs = server.join();
        assert_eq!(reqs[1].body_json()["weight"], 5);
        assert_eq!(reqs[1].body_json()["due_date"], "2026-06-15");
        assert_eq!(reqs[1].body_json()["confidential"], true);
        assert_eq!(reqs[1].body_json()["milestone_id"], 9);
        assert_eq!(reqs[2].body_json()["state_event"], "close");
        assert_eq!(reqs[4].body_json()["add_labels"], "urgent");
        assert_eq!(reqs[4].body_json()["remove_labels"], "old");
        assert_eq!(reqs[4].body_json()["milestone_id"], 11);
        assert_eq!(reqs[4].body_json()["weight"], Value::Null);
        assert_eq!(reqs[4].body_json()["due_date"], Value::Null);
    }

    #[test]
    fn stages_not_in_does_not_over_exclude_and_commas_in_labels_error() {
        let params = compile_filter_spec(&FilterSpec {
            stages_not_in: vec![StageCategory::Blocked],
            ..Default::default()
        })
        .unwrap()
        .unwrap();
        assert_eq!(params.state, None);

        let params = compile_filter_spec(&FilterSpec {
            stages_not_in: vec![StageCategory::Canceled],
            ..Default::default()
        })
        .unwrap()
        .unwrap();
        assert_eq!(params.state, None);

        assert!(matches!(
            compile_filter_spec(&FilterSpec {
                labels_all: vec!["a,b".into()],
                ..Default::default()
            }),
            Err(DomainError::InvalidInput(_))
        ));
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
        assert!(matches!(
            compile_filter_spec(&FilterSpec {
                sort: Some(SortOrder::PriorityDesc),
                ..Default::default()
            }),
            Err(DomainError::UnsupportedFilter(_))
        ));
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
