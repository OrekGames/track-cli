//! JetBrains YouTrack REST API adapter implementing all v3.0 ports including
//! Knowledge Base (Articles), Comment Attachments, Label Writes, and Schema DDL.

mod models;

use chrono::{DateTime, NaiveDate, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;
use ureq::Agent;

use self::models::*;
use crate::adapters::http::{self, RawPage, fetch_pages_to_end, map_ureq_err, read_json};
use crate::domain::*;
use crate::ports::*;

const DEFAULT_ISSUE_FIELDS: &str = "id,idReadable,summary,description,project(id,name,shortName),customFields(name,$type,value(name,login,isResolved,text,minutes,presentation,color(id))),tags(id,name),created,updated,resolved";
const DEFAULT_PROJECT_FIELDS: &str = "id,name,shortName,description";
const DEFAULT_ARTICLE_FIELDS: &str = "id,idReadable,summary,content,project(id,name,shortName),parentArticle(id,idReadable,summary),hasChildren,tags(id,name),created,updated,reporter(login,name)";
const USER_FIELDS: &str = "id,login,fullName";
const TAG_FIELDS: &str = "id,name,color(id,background,foreground)";
const COMMENT_FIELDS: &str = "id,text,author(login,name),created";
const ISSUE_ATTACHMENT_FIELDS: &str =
    "id,name,size,mimeType,url,created,author(login,name),comment(id)";
const ARTICLE_ATTACHMENT_FIELDS: &str = "id,name,size,mimeType,url,created,author(login,name)";
const CUSTOM_FIELD_FIELDS: &str = "id,name,fieldType(id,presentation)";
const BUNDLE_FIELDS: &str = "id,name,$type,values(id,name,description,isResolved,ordinal)";

/// Built-in YouTrack link type names, by canonical name.
const LINK_TYPE_DEFAULTS: &[(&str, &str)] = &[
    ("relates_to", "Relates"),
    ("relates", "Relates"),
    ("blocks", "Depend"),
    ("blocked_by", "Depend"),
    ("depends", "Depend"),
    ("required", "Depend"),
    ("duplicates", "Duplicate"),
    ("duplicated_by", "Duplicate"),
    ("duplicated-by", "Duplicate"),
    ("parent_of", "Subtask"),
    ("child_of", "Subtask"),
];

const BUNDLE_TYPES: &[(BundleType, &str, &str)] = &[
    (BundleType::Enum, "enum", "EnumBundle"),
    (BundleType::State, "state", "StateBundle"),
    (BundleType::OwnedField, "ownedField", "OwnedFieldBundle"),
    (BundleType::Version, "version", "VersionBundle"),
    (BundleType::Build, "build", "BuildBundle"),
];

/// Hexagonal adapter for JetBrains YouTrack REST API.
pub struct YouTrackAdapter {
    agent: Agent,
    base_url: String,
    auth_header: String,
    link_types: LinkTypeMap,
    capabilities: Capabilities,
    /// Maps lowercased project shortName -> internal YouTrack database ID (e.g. `"proj"` -> `"0-1"`).
    project_id_cache: Mutex<HashMap<String, String>>,
}

impl YouTrackAdapter {
    /// Create a new YouTrack adapter authenticated with a permanent Bearer token.
    pub fn new(base_url: &str, token: &str) -> Self {
        Self {
            agent: http::agent(false),
            base_url: base_url.trim_end_matches('/').to_string(),
            auth_header: format!("Bearer {}", token.trim()),
            link_types: LinkTypeMap::new(LINK_TYPE_DEFAULTS, HashMap::new()),
            capabilities: build_capabilities(),
            project_id_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Configure whether to trust OS / `SSL_CERT_FILE` certificate roots.
    pub fn with_system_certs(mut self, use_system_certs: bool) -> Self {
        self.agent = http::agent(use_system_certs);
        self
    }

    /// Override canonical -> native YouTrack link type mappings.
    pub fn with_link_mappings(mut self, mappings: HashMap<String, String>) -> Self {
        self.link_types = LinkTypeMap::new(LINK_TYPE_DEFAULTS, mappings);
        self
    }

    fn check_response(&self, response: http::Response) -> DomainResult<http::Response> {
        http::check_response(response, youtrack_error_message)
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        let response = self
            .agent
            .get(url)
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
            .call()
            .map_err(map_ureq_err)?;
        read_json(self.check_response(response)?)
    }

    fn get_json_opt<T: DeserializeOwned>(&self, url: &str) -> DomainResult<Option<T>> {
        match self.get_json(url) {
            Ok(v) => Ok(Some(v)),
            Err(DomainError::Api { status: 404, .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn post(&self, url: &str, body: &impl Serialize) -> DomainResult<http::Response> {
        let response = self
            .agent
            .post(url)
            .header("Authorization", &self.auth_header)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send_json(body)
            .map_err(map_ureq_err)?;
        self.check_response(response)
    }

    fn post_json<T: DeserializeOwned>(&self, url: &str, body: &impl Serialize) -> DomainResult<T> {
        read_json(self.post(url, body)?)
    }

    fn delete(&self, url: &str) -> DomainResult<()> {
        let response = self
            .agent
            .delete(url)
            .header("Authorization", &self.auth_header)
            .call()
            .map_err(map_ureq_err)?;
        self.check_response(response)?;
        Ok(())
    }

    fn post_attachment_form<T: DeserializeOwned>(
        &self,
        url: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<T>> {
        let mut url = url.to_string();
        if upload.silent {
            url.push_str("&muteUpdateNotifications=true");
        }
        let form = http::file_form("upload", &upload.files)?;
        let response = self
            .agent
            .post(&url)
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
            .send(form)
            .map_err(map_ureq_err)?;
        read_json(self.check_response(response)?)
    }

    fn get_raw_issue(&self, key: &str) -> DomainResult<YtIssue> {
        self.get_json(&format!(
            "{}/api/issues/{key}?fields={DEFAULT_ISSUE_FIELDS}",
            self.base_url
        ))
        .map_err(|err| match err {
            DomainError::Api { status: 404, .. } => DomainError::ItemNotFound(key.to_string()),
            other => other,
        })
    }

    fn apply_command(&self, issue_ids: &[&str], query: &str) -> DomainResult<()> {
        let url = format!("{}/api/commands", self.base_url);
        let body = json!({
            "query": query,
            "issues": issue_ids.iter().map(|id| json!({ "idReadable": id })).collect::<Vec<_>>(),
        });
        self.post(&url, &body)?;
        Ok(())
    }

    fn count_issues_with_retry(
        &self,
        query: &str,
        max_attempts: u32,
        retry_delay: Duration,
    ) -> DomainResult<Option<u64>> {
        let url = format!("{}/api/issuesGetter/count?fields=count", self.base_url);
        let body = json!({ "query": query });

        for attempt in 0..max_attempts {
            let resp: YtIssueCountResponse = self.post_json(&url, &body)?;
            if resp.count >= 0 {
                return Ok(Some(resp.count as u64));
            }
            if attempt + 1 < max_attempts && !retry_delay.is_zero() {
                std::thread::sleep(retry_delay);
            }
        }
        Ok(None)
    }

    fn resolve_project_id_internal(&self, identifier: &str) -> DomainResult<String> {
        if looks_like_youtrack_id(identifier) {
            return Ok(identifier.to_string());
        }
        let folded = case_key(identifier);
        {
            let cache = self
                .project_id_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(id) = cache.get(&folded) {
                return Ok(id.clone());
            }
        }
        let projects: Vec<YtProject> = self.get_json(&format!(
            "{}/api/admin/projects?fields={DEFAULT_PROJECT_FIELDS}",
            self.base_url
        ))?;
        let mut cache = self
            .project_id_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        for p in projects {
            let k = case_key(&p.short_name);
            if k == folded || p.id == identifier {
                found = Some(p.id.clone());
            }
            cache.insert(k, p.id);
        }
        found.ok_or_else(|| DomainError::ProjectNotFound(identifier.to_string()))
    }

    fn get_current_user(&self) -> DomainResult<YtUser> {
        self.get_json(&format!(
            "{}/api/users/me?fields={USER_FIELDS}",
            self.base_url
        ))
    }

    fn resolve_user_id(&self, identifier: &str) -> DomainResult<String> {
        let trimmed = identifier.trim();
        if trimmed.eq_ignore_ascii_case("me") {
            return self.get_current_user().map(|u| u.id);
        }

        let search_url = format!(
            "{}/api/users?query={}&fields={USER_FIELDS}&$top=50",
            self.base_url,
            urlencoding::encode(trimmed)
        );
        let users: Option<Vec<YtUser>> = self.get_json_opt(&search_url)?;
        if let Some(user) = users.as_ref().and_then(|found| {
            found
                .iter()
                .find(|u| unicode_eq_ignore_case(&u.login, trimmed) || u.id == trimmed)
        }) {
            return Ok(user.id.clone());
        }

        let direct_url = format!(
            "{}/api/users/{}?fields={USER_FIELDS}",
            self.base_url,
            urlencoding::encode(trimmed)
        );
        if let Some(user) = self.get_json_opt::<YtUser>(&direct_url)? {
            return Ok(user.id);
        }

        let candidates: Vec<String> = users
            .unwrap_or_default()
            .into_iter()
            .map(|u| u.login)
            .take(5)
            .collect();
        let message = if candidates.is_empty() {
            format!("Project leader '{identifier}' could not be resolved to a YouTrack user")
        } else {
            format!(
                "Project leader '{identifier}' could not be resolved to an exact user match. Candidate matches found: {}",
                candidates.join(", ")
            )
        };
        Err(DomainError::Api {
            status: 404,
            message,
        })
    }

    fn get_raw_issue_links(&self, issue_id: &str) -> DomainResult<Vec<YtIssueLink>> {
        self.get_json(&format!(
            "{}/api/issues/{issue_id}/links?fields=id,direction,linkType(id,name,sourceToTarget,targetToSource,directed),issues(id,idReadable,summary)",
            self.base_url
        ))
    }

    fn find_link_bucket(
        &self,
        issue_id: &str,
        link_type_name: &str,
        directions: &[&str],
    ) -> DomainResult<String> {
        let links = self.get_raw_issue_links(issue_id)?;
        for wanted_dir in directions {
            for link in &links {
                if unicode_eq_ignore_case(&link.link_type.name, link_type_name)
                    && link
                        .direction
                        .as_deref()
                        .is_some_and(|d| d.eq_ignore_ascii_case(wanted_dir))
                {
                    return Ok(link.id.clone());
                }
            }
        }
        let direction = directions.first().copied().unwrap_or("OUTWARD");
        Err(DomainError::Api {
            status: 404,
            message: format!(
                "Link type '{link_type_name}' with direction '{direction}' not found for issue '{issue_id}'"
            ),
        })
    }

    fn add_issue_to_link_bucket(
        &self,
        source_issue_id: &str,
        bucket_id: &str,
        target_issue_id: &str,
    ) -> DomainResult<()> {
        let url = format!(
            "{}/api/issues/{source_issue_id}/links/{bucket_id}/issues",
            self.base_url
        );
        self.post(&url, &json!({ "idReadable": target_issue_id }))?;
        Ok(())
    }

    fn link_subtask(&self, child: &str, parent: &str) -> DomainResult<()> {
        let bucket_id = self.find_link_bucket(child, "Subtask", &["INWARD"])?;
        self.add_issue_to_link_bucket(child, &bucket_id, parent)
    }

    fn issue_to_work_item(&self, issue: YtIssue) -> WorkItem {
        let mut status: Option<WorkflowStatus> = None;
        let mut priority: Option<Priority> = None;
        let mut kind: Option<String> = None;
        let mut assignees: Vec<ActorRef> = Vec::new();
        let mut attributes: BTreeMap<String, AttributeValue> = BTreeMap::new();

        for cf in issue.custom_fields {
            match cf {
                YtCustomField::State { name, value } => {
                    if status.is_none() {
                        if let Some(sv) = value {
                            let stage = infer_youtrack_stage(&sv.name, sv.is_resolved);
                            status = Some(WorkflowStatus {
                                name: sv.name,
                                stage,
                            });
                        }
                    } else if let Some(sv) = value {
                        attributes.insert(name, AttributeValue::Enum(sv.name));
                    }
                }
                YtCustomField::SingleEnum { name, value } => {
                    if priority.is_none() && unicode_eq_ignore_case(&name, "Priority") {
                        priority = value.map(|v| Priority {
                            level: infer_priority_level(&v.name),
                            name: v.name,
                        });
                    } else if kind.is_none() && unicode_eq_ignore_case(&name, "Type") {
                        kind = value.map(|v| v.name);
                    } else if let Some(v) = value {
                        attributes.insert(name, AttributeValue::Enum(v.name));
                    }
                }
                YtCustomField::SingleUser { name, value } => {
                    if assignees.is_empty() && unicode_eq_ignore_case(&name, "Assignee") {
                        if let Some(u) = value {
                            assignees.push(ActorRef {
                                id: None,
                                handle: u.login,
                                name: u.name,
                            });
                        }
                    } else if let Some(u) = value {
                        attributes.insert(
                            name,
                            AttributeValue::User(ActorRef {
                                id: None,
                                handle: u.login,
                                name: u.name,
                            }),
                        );
                    }
                }
                YtCustomField::Text { name, value } => {
                    if let Some(v) = value
                        && !v.text.is_empty()
                    {
                        attributes.insert(name, AttributeValue::Text(v.text));
                    }
                }
                YtCustomField::MultiEnum { name, value } => {
                    if !value.is_empty() {
                        attributes.insert(
                            name,
                            AttributeValue::MultiEnum(value.into_iter().map(|v| v.name).collect()),
                        );
                    }
                }
                YtCustomField::Period { name, value } => {
                    if let Some(v) = value {
                        let text = v
                            .presentation
                            .or_else(|| v.minutes.map(|m| format!("{m}m")));
                        if let Some(t) = text {
                            attributes.insert(name, AttributeValue::Period(t));
                        }
                    }
                }
                YtCustomField::Date { name, value } => {
                    if let Some(ms) = value
                        && let Some(dt) = DateTime::from_timestamp_millis(ms)
                    {
                        attributes.insert(name, AttributeValue::Date(dt.date_naive()));
                    }
                }
                YtCustomField::Simple { name, value } => {
                    if let Some(val) = value {
                        match val {
                            Value::Null => {}
                            Value::Number(n) => {
                                attributes.insert(name, AttributeValue::Number(n));
                            }
                            Value::Bool(b) => {
                                attributes.insert(name, AttributeValue::Bool(b));
                            }
                            Value::String(s) => {
                                attributes.insert(name, AttributeValue::Text(s));
                            }
                            other => {
                                attributes.insert(name, AttributeValue::Json(other));
                            }
                        }
                    }
                }
                YtCustomField::Unknown { name, value } => {
                    attributes.insert(name, AttributeValue::Json(value));
                }
            }
        }

        let status = status.unwrap_or_else(|| {
            if issue.resolved.is_some() {
                WorkflowStatus {
                    name: "Resolved".to_string(),
                    stage: StageCategory::Done,
                }
            } else {
                WorkflowStatus {
                    name: "Open".to_string(),
                    stage: StageCategory::Todo,
                }
            }
        });

        let project_key = issue
            .project
            .short_name
            .clone()
            .unwrap_or_else(|| issue.project.id.clone());
        let url = Some(format!("{}/issue/{}", self.base_url, issue.id_readable));

        WorkItem {
            id: issue.id,
            key: issue.id_readable,
            project: ProjectRef {
                id: issue.project.id,
                key: project_key,
                name: issue.project.name,
            },
            kind,
            milestone: None,
            title: issue.summary,
            body: issue.description,
            body_lossy: false,
            status,
            priority,
            assignees,
            labels: issue
                .tags
                .into_iter()
                .map(|t| LabelRef {
                    id: Some(t.id),
                    name: t.name,
                    color: None,
                    description: None,
                })
                .collect(),
            parent_key: None,
            attributes,
            url,
            version: Some(issue.updated.timestamp_millis().to_string()),
            created_at: issue.created,
            updated_at: issue.updated,
            resolved_at: issue.resolved,
        }
    }

    fn article_to_doc(&self, a: YtArticle) -> Document {
        let key = a.id_readable.unwrap_or_else(|| a.id.clone());
        let project = a
            .project
            .map(|p| {
                let pkey = p.short_name.clone().unwrap_or_else(|| p.id.clone());
                ProjectRef {
                    id: p.id,
                    key: pkey,
                    name: p.name,
                }
            })
            .unwrap_or_else(|| ProjectRef {
                id: String::new(),
                key: String::new(),
                name: None,
            });
        let now = Utc::now();
        let created_at = a.created.unwrap_or(now);
        let updated_at = a.updated.unwrap_or(created_at);
        let url = Some(format!("{}/articles/{key}", self.base_url));

        Document {
            id: a.id,
            key,
            project,
            title: a.summary,
            body: a.content,
            body_lossy: false,
            parent: a.parent_article.map(|p| DocRef {
                key: p.id_readable.unwrap_or_else(|| p.id.clone()),
                id: p.id,
                title: p.summary,
            }),
            has_children: a.has_children.unwrap_or(false),
            labels: a
                .tags
                .into_iter()
                .map(|t| LabelRef {
                    id: Some(t.id),
                    name: t.name,
                    color: None,
                    description: None,
                })
                .collect(),
            author: a.reporter.map(|r| ActorRef {
                id: None,
                handle: r.login,
                name: r.name,
            }),
            url,
            created_at,
            updated_at,
        }
    }
}

fn build_capabilities() -> Capabilities {
    Capabilities {
        backend_kind: Cow::Borrowed("youtrack"),
        filter: FilterCaps {
            stages: true,
            statuses: true,
            priorities: true,
            kinds: true,
            assignee: true,
            labels: true,
            milestone: false,
            parent_key: true,
            text: true,
            updated_since: true,
            ready_dag: false,
        },
        deletable_items: true,
        relation_kinds: BTreeSet::from([
            RelationKind::Blocks,
            RelationKind::BlockedBy,
            RelationKind::ParentOf,
            RelationKind::ChildOf,
            RelationKind::RelatesTo,
            RelationKind::Duplicates,
            RelationKind::DuplicatedBy,
        ]),
        unlink: true,
        knowledge_base: true,
        knowledge_hierarchy: true,
        knowledge_comments: true,
        history: true,
        item_attachments: true,
        comment_attachments: true,
        atomic_batch: false,
        label_write: true,
        schema_ddl: true,
        optimistic_locking: false,
    }
}

// ============================================================================
// Port Implementations
// ============================================================================

impl Backend for YouTrackAdapter {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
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

    fn as_schema_admin(&self) -> Option<&dyn SchemaAdminPort> {
        Some(self)
    }
}

impl CorePort for YouTrackAdapter {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        let user = self.get_current_user()?;
        Ok(Some(ActorRef {
            id: Some(user.id),
            handle: user.login,
            name: user.full_name,
        }))
    }

    fn web_url(&self, item_key: Option<&str>) -> DomainResult<String> {
        Ok(match item_key {
            Some(key) => format!("{}/issue/{key}", self.base_url),
            None => format!("{}/issues", self.base_url),
        })
    }

    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        let projects: Vec<YtProject> = self.get_json(&format!(
            "{}/api/admin/projects?fields={DEFAULT_PROJECT_FIELDS}",
            self.base_url
        ))?;
        Ok(projects
            .into_iter()
            .map(|p| Project {
                id: p.id,
                key: p.short_name,
                name: p.name,
                description: p.description,
            })
            .collect())
    }

    fn get_project(&self, key_or_id: &str) -> DomainResult<Project> {
        let id = self.resolve_project_id_internal(key_or_id)?;
        let p: YtProject = self
            .get_json(&format!(
                "{}/api/admin/projects/{id}?fields={DEFAULT_PROJECT_FIELDS}",
                self.base_url
            ))
            .map_err(|err| match err {
                DomainError::Api { status: 404, .. } => {
                    DomainError::ProjectNotFound(key_or_id.to_string())
                }
                other => other,
            })?;
        Ok(Project {
            id: p.id,
            key: p.short_name,
            name: p.name,
            description: p.description,
        })
    }

    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        let projects = self.list_projects()?;
        projects
            .into_iter()
            .find(|p| unicode_eq_ignore_case(&p.key, identifier) || p.id == identifier)
            .map(|p| p.key)
            .ok_or_else(|| DomainError::ProjectNotFound(identifier.to_string()))
    }

    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema> {
        let project_id = self.resolve_project_id_internal(project_key)?;
        let raw_fields: Vec<YtProjectCustomFieldExt> = self.get_json(&format!(
            "{}/api/admin/projects/{project_id}/customFields?fields=id,canBeEmpty,emptyFieldText,field(id,name,fieldType(id,presentation)),bundle(id,values(id,name,isResolved,ordinal))",
            self.base_url
        ))?;

        let mut status_field_name = "State".to_string();
        let mut states: Vec<StatusSchemaDef> = Vec::new();
        let mut priorities: Vec<Priority> = Vec::new();
        let mut kinds: Vec<KindSchemaDef> = Vec::new();
        let mut fields: Vec<FieldSchemaDef> = Vec::new();

        for rf in raw_fields {
            let ft_id = rf
                .field
                .field_type
                .as_ref()
                .map(|ft| ft.id.as_str())
                .unwrap_or("");
            let ft_pres = rf
                .field
                .field_type
                .as_ref()
                .and_then(|ft| ft.presentation.as_deref())
                .unwrap_or(ft_id);
            let bundle_values = rf.bundle.map(|b| b.values).unwrap_or_default();

            if ft_id.starts_with("state") || ft_pres.starts_with("state") {
                if states.is_empty() {
                    status_field_name = rf.field.name.clone();
                    states = bundle_values
                        .into_iter()
                        .enumerate()
                        .map(|(i, v)| {
                            let stage =
                                infer_youtrack_stage(&v.name, v.is_resolved.unwrap_or(false));
                            StatusSchemaDef {
                                name: v.name,
                                stage,
                                ordinal: v.ordinal.unwrap_or(i as i32),
                                is_default_for_stage: false,
                                allowed_from: None,
                                required_attributes: vec![],
                            }
                        })
                        .collect();
                    mark_default_stage_statuses(&mut states);
                    continue;
                }
            } else if unicode_eq_ignore_case(&rf.field.name, "Priority") && priorities.is_empty() {
                priorities = bundle_values
                    .into_iter()
                    .map(|v| Priority {
                        level: infer_priority_level(&v.name),
                        name: v.name,
                    })
                    .collect();
                continue;
            } else if unicode_eq_ignore_case(&rf.field.name, "Type") && kinds.is_empty() {
                kinds = bundle_values
                    .into_iter()
                    .map(|v| KindSchemaDef {
                        name: v.name,
                        states_override: None,
                        required_fields: vec![],
                        extra_fields: vec![],
                    })
                    .collect();
                continue;
            } else if unicode_eq_ignore_case(&rf.field.name, "Assignee") {
                continue;
            }

            let allowed_values: Vec<String> = bundle_values.into_iter().map(|v| v.name).collect();
            fields.push(FieldSchemaDef {
                id: rf.id,
                name: rf.field.name,
                aliases: vec![],
                value_type: youtrack_type_to_value_type(ft_id, ft_pres),
                required_on_create: !rf.can_be_empty,
                read_only_hint: None,
                values_exhaustive: !allowed_values.is_empty(),
                allowed_values,
            });
        }

        #[derive(Deserialize)]
        struct TeamResponse {
            #[serde(default)]
            users: Vec<YtUser>,
        }
        let assignable_users: Vec<ActorRef> = self
            .get_json::<TeamResponse>(&format!(
                "{}/api/admin/projects/{project_id}/team?fields=users(id,login,fullName)",
                self.base_url
            ))
            .map(|team| {
                team.users
                    .into_iter()
                    .map(|u| ActorRef {
                        id: Some(u.id),
                        handle: u.login,
                        name: u.full_name,
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(ProjectSchema {
            project_key: project_key.to_string(),
            is_project_independent: false,
            exhaustive_fields: true,
            status_field_name,
            states,
            priorities,
            kinds,
            fields,
            assignable_users,
            server_templates: Vec::new(),
        })
    }

    fn list_labels(&self, _project_key: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        let tags: Vec<YtIssueTag> = self.get_json(&format!(
            "{}/api/issueTags?fields={TAG_FIELDS}",
            self.base_url
        ))?;
        Ok(tags.into_iter().map(yt_tag_to_label).collect())
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        let raw = self.get_raw_issue(key)?;
        Ok(self.issue_to_work_item(raw))
    }

    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>> {
        let yt_query = match query {
            QueryInput::Filter(spec) => compile_filter_to_youtrack(spec)?,
            QueryInput::Native { query, project } => {
                let q = query.trim();
                match project.as_deref() {
                    Some(p) if !q.to_ascii_lowercase().contains("project:") => {
                        if q.is_empty() {
                            format!("project: {}", yt_value(p))
                        } else {
                            format!("project: {} {q}", yt_value(p))
                        }
                    }
                    _ => q.to_string(),
                }
            }
        };

        let limit = if page.limit == 0 { 50 } else { page.limit };
        let skip = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);

        let raw: Vec<YtIssue> = self.get_json(&format!(
            "{}/api/issues?query={}&fields={DEFAULT_ISSUE_FIELDS}&$top={limit}&$skip={skip}",
            self.base_url,
            urlencoding::encode(&yt_query),
        ))?;

        let count = raw.len();
        let items: Vec<WorkItem> = raw
            .into_iter()
            .map(|i| self.issue_to_work_item(i))
            .collect();

        let empty_after_skip = skip > 0 && count == 0;
        if count < limit && !empty_after_skip {
            return Ok(Page {
                items,
                next_cursor: None,
                total: Some((skip + count) as u64),
            });
        }

        let total = self
            .count_issues_with_retry(&yt_query, 1, Duration::ZERO)
            .ok()
            .flatten();
        let next_cursor = if count == limit {
            Some((skip + count).to_string())
        } else {
            None
        };

        Ok(Page {
            items,
            next_cursor,
            total,
        })
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        let yt_query = match query {
            QueryInput::Filter(spec) => compile_filter_to_youtrack(spec)?,
            QueryInput::Native { query, project } => match project.as_deref() {
                Some(p) if !query.to_ascii_lowercase().contains("project:") => {
                    format!("project: {} {}", yt_value(p), query.trim())
                }
                _ => query.clone(),
            },
        };
        self.count_issues_with_retry(&yt_query, 4, Duration::from_millis(400))
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        let project_id = self.resolve_project_id_internal(&cmd.project_key)?;
        let mut custom_fields: Vec<YtCustomFieldUpdate> = Vec::new();

        if let Some(ref priority) = cmd.priority {
            custom_fields.push(YtCustomFieldUpdate::SingleEnum {
                name: "Priority".to_string(),
                value: Some(YtNameInput {
                    name: priority.clone(),
                }),
            });
        }
        if let Some(ref kind) = cmd.kind {
            custom_fields.push(YtCustomFieldUpdate::SingleEnum {
                name: "Type".to_string(),
                value: Some(YtNameInput { name: kind.clone() }),
            });
        }
        if let Some(assignee) = cmd.assignees.first() {
            custom_fields.push(YtCustomFieldUpdate::SingleUser {
                name: "Assignee".to_string(),
                value: Some(YtLoginInput {
                    login: assignee.clone(),
                }),
            });
        }
        for (name, val) in &cmd.attributes {
            if let Some(cf) = attribute_to_yt_update(name, Some(val)) {
                custom_fields.push(cf);
            }
        }

        let create = YtCreateIssue {
            project: YtIdRef { id: project_id },
            summary: cmd.title.clone(),
            description: cmd.body.clone(),
            custom_fields,
            tags: cmd
                .labels
                .iter()
                .cloned()
                .map(YtTagIdentifier::from_name)
                .collect(),
        };

        let raw: YtIssue = self.post_json(
            &format!("{}/api/issues?fields={DEFAULT_ISSUE_FIELDS}", self.base_url),
            &create,
        )?;
        let mut item = self.issue_to_work_item(raw);

        if let Some(ref parent_key) = cmd.parent_key {
            self.link_subtask(&item.key, parent_key)?;
            item.parent_key = Some(parent_key.clone());
        }

        if let Some(ref initial_status) = cmd.initial_status {
            item = self.transition_item(
                &item.key,
                &TransitionRequest {
                    target: initial_status.clone(),
                    transition_attributes: BTreeMap::new(),
                    comment: None,
                    expected_version: None,
                },
            )?;
        }

        Ok(item)
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        if patch.is_empty() {
            return self.get_item(key);
        }

        let needs_existing = matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. })
            || patch.expected_version.is_some();

        let existing = if needs_existing {
            let raw = self.get_raw_issue(key)?;
            if let Some(ref expected) = patch.expected_version {
                let current_ver = raw.updated.timestamp_millis().to_string();
                if &current_ver != expected {
                    return Err(DomainError::Conflict(format!(
                        "work item '{key}' version mismatch (expected '{expected}', found '{current_ver}')"
                    )));
                }
            }
            Some(raw)
        } else {
            None
        };

        let mut update = YtUpdateIssue {
            summary: patch.title.clone(),
            ..Default::default()
        };

        match &patch.body {
            Patch::Unchanged => {}
            Patch::Clear => {
                update.description = Some(None);
            }
            Patch::Set(BodyPatch::Replace(md)) => {
                update.description = Some(Some(md.clone()));
            }
            Patch::Set(BodyPatch::Append(md)) => {
                let prev = existing
                    .as_ref()
                    .and_then(|e| e.description.as_deref())
                    .unwrap_or("");
                let combined = if prev.is_empty() {
                    md.clone()
                } else {
                    format!("{prev}{md}")
                };
                update.description = Some(Some(combined));
            }
        }

        match &patch.priority {
            Patch::Unchanged => {}
            Patch::Clear => update.custom_fields.push(YtCustomFieldUpdate::SingleEnum {
                name: "Priority".to_string(),
                value: None,
            }),
            Patch::Set(p) => update.custom_fields.push(YtCustomFieldUpdate::SingleEnum {
                name: "Priority".to_string(),
                value: Some(YtNameInput { name: p.clone() }),
            }),
        }

        match &patch.kind {
            Patch::Unchanged => {}
            Patch::Clear => update.custom_fields.push(YtCustomFieldUpdate::SingleEnum {
                name: "Type".to_string(),
                value: None,
            }),
            Patch::Set(k) => update.custom_fields.push(YtCustomFieldUpdate::SingleEnum {
                name: "Type".to_string(),
                value: Some(YtNameInput { name: k.clone() }),
            }),
        }

        match &patch.assignees {
            Patch::Unchanged => {}
            Patch::Clear => update.custom_fields.push(YtCustomFieldUpdate::SingleUser {
                name: "Assignee".to_string(),
                value: None,
            }),
            Patch::Set(list) => update.custom_fields.push(YtCustomFieldUpdate::SingleUser {
                name: "Assignee".to_string(),
                value: list.first().map(|login| YtLoginInput {
                    login: login.clone(),
                }),
            }),
        }

        match &patch.labels {
            LabelPatch::Unchanged => {}
            LabelPatch::Replace(labels) => {
                update.tags = Some(
                    labels
                        .iter()
                        .cloned()
                        .map(YtTagIdentifier::from_name)
                        .collect(),
                );
            }
            LabelPatch::Modify { add, remove } => {
                let mut current: Vec<String> = existing
                    .as_ref()
                    .map(|e| e.tags.iter().map(|t| t.name.clone()).collect())
                    .unwrap_or_default();
                current.retain(|existing_tag| {
                    !remove
                        .iter()
                        .any(|r| unicode_eq_ignore_case(r, existing_tag))
                });
                for tag in add {
                    if !current.iter().any(|c| unicode_eq_ignore_case(c, tag)) {
                        current.push(tag.clone());
                    }
                }
                update.tags = Some(
                    current
                        .into_iter()
                        .map(YtTagIdentifier::from_name)
                        .collect(),
                );
            }
        }

        for (name, val_opt) in &patch.attributes {
            if let Some(cf) = attribute_to_yt_update(name, val_opt.as_ref()) {
                update.custom_fields.push(cf);
            }
        }

        let has_post_body = update.summary.is_some()
            || update.description.is_some()
            || !update.custom_fields.is_empty()
            || update.tags.is_some();

        let mut item = if has_post_body {
            let raw: YtIssue = self.post_json(
                &format!(
                    "{}/api/issues/{key}?fields={DEFAULT_ISSUE_FIELDS}",
                    self.base_url
                ),
                &update,
            )?;
            self.issue_to_work_item(raw)
        } else {
            self.get_item(key)?
        };

        if let Patch::Set(ref parent_key) = patch.parent_key {
            self.link_subtask(key, parent_key)?;
            item.parent_key = Some(parent_key.clone());
        }

        Ok(item)
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let current = self.get_raw_issue(key)?;
        if let Some(ref expected) = req.expected_version {
            let current_ver = current.updated.timestamp_millis().to_string();
            if &current_ver != expected {
                return Err(DomainError::Conflict(format!(
                    "work item '{key}' version mismatch (expected '{expected}', found '{current_ver}')"
                )));
            }
        }

        let state_field_name = current
            .custom_fields
            .iter()
            .find_map(|cf| match cf {
                YtCustomField::State { name, .. } => Some(name.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "State".to_string());

        let target_state_name = match &req.target {
            TransitionTarget::StatusName(name) => name.clone(),
            TransitionTarget::Stage { stage } => {
                let project_id = current.project.id.clone();
                let schema = self.project_schema(&project_id)?;
                schema
                    .default_status_for_stage(*stage, None)
                    .map(|s| s.name.clone())
                    .ok_or_else(|| {
                        DomainError::InvalidInput(format!(
                            "no workflow state mapped to stage '{stage}' in project '{}'",
                            current
                                .project
                                .short_name
                                .as_deref()
                                .unwrap_or(&current.project.id)
                        ))
                    })?
            }
        };

        let command_query = format!("{state_field_name}: {target_state_name}");
        self.apply_command(&[key], &command_query)?;

        if !req.transition_attributes.is_empty() {
            let mut extra_update = YtUpdateIssue::default();
            for (name, val) in &req.transition_attributes {
                if let Some(cf) = attribute_to_yt_update(name, Some(val)) {
                    extra_update.custom_fields.push(cf);
                }
            }
            if !extra_update.custom_fields.is_empty() {
                let _: YtIssue = self.post_json(
                    &format!(
                        "{}/api/issues/{key}?fields={DEFAULT_ISSUE_FIELDS}",
                        self.base_url
                    ),
                    &extra_update,
                )?;
            }
        }

        if let Some(ref comment) = req.comment {
            self.add_comment(key, comment)?;
        }

        self.get_item(key)
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let limit = if page.limit == 0 { 100 } else { page.limit };
        let skip = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let raw: Vec<YtComment> = self.get_json(&format!(
            "{}/api/issues/{key}/comments?fields={COMMENT_FIELDS}&$top={limit}&$skip={skip}",
            self.base_url
        ))?;
        let count = raw.len();
        let next_cursor = if count == limit {
            Some((skip + count).to_string())
        } else {
            None
        };
        Ok(Page {
            items: raw.into_iter().map(yt_comment_to_domain).collect(),
            next_cursor,
            total: None,
        })
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let created: YtComment = self.post_json(
            &format!(
                "{}/api/issues/{key}/comments?fields={COMMENT_FIELDS}",
                self.base_url
            ),
            &json!({ "text": body }),
        )?;
        Ok(yt_comment_to_domain(created))
    }
}

impl DeletablePort for YouTrackAdapter {
    fn delete_item(&self, key: &str) -> DomainResult<()> {
        self.delete(&format!("{}/api/issues/{key}", self.base_url))
    }
}

impl GraphPort for YouTrackAdapter {
    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        let types: Vec<YtIssueLinkType> = self.get_json(&format!(
            "{}/api/issueLinkTypes?fields=id,name,sourceToTarget,targetToSource,directed",
            self.base_url
        ))?;
        Ok(types
            .into_iter()
            .map(|lt| LinkTypeDef {
                id: lt.id,
                name: lt.name,
                outward: lt.source_to_target,
                inward: lt.target_to_source,
                directed: lt.directed,
            })
            .collect())
    }

    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>> {
        let buckets = self.get_raw_issue_links(key)?;
        let mut relations = Vec::new();
        for bucket in buckets {
            let dir = bucket.direction.as_deref().unwrap_or("BOTH");
            let native_name = bucket.link_type.name.clone();
            let kind = infer_youtrack_relation_kind(&native_name, dir);
            for target in bucket.issues {
                let target_key = target.id_readable.unwrap_or_else(|| target.id.clone());
                relations.push(Relation {
                    id: format!("{}/{target_key}", bucket.id),
                    kind: kind.clone(),
                    direction: bucket.direction.as_ref().map(|d| d.to_ascii_lowercase()),
                    target_key,
                    target_id: Some(target.id),
                    target_title: target.summary,
                    native_type: Some(native_name.clone()),
                });
            }
        }
        Ok(relations)
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        match kind {
            RelationKind::ParentOf => self.link_subtask(to, from),
            RelationKind::ChildOf => self.link_subtask(from, to),
            _ => {
                let resolved_type = self.link_types.resolve(kind.as_str());
                let directions: &[&str] = match kind {
                    RelationKind::Blocks => &["INWARD"],
                    RelationKind::BlockedBy => &["OUTWARD"],
                    RelationKind::Duplicates => &["OUTWARD"],
                    RelationKind::DuplicatedBy => &["INWARD"],
                    RelationKind::RelatesTo => &["BOTH"],
                    RelationKind::Custom(_) => &["OUTWARD", "BOTH"],
                    RelationKind::ParentOf | RelationKind::ChildOf => unreachable!(),
                };
                let bucket_id = self.find_link_bucket(from, &resolved_type, directions)?;
                self.add_issue_to_link_bucket(from, &bucket_id, to)
            }
        }
    }

    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()> {
        let (bucket_id, target_id) = relation_id.split_once('/').ok_or_else(|| {
            DomainError::InvalidInput(format!(
                "Invalid YouTrack relation ID '{relation_id}': expected format 'bucket_id/TARGET_KEY'"
            ))
        })?;
        self.delete(&format!(
            "{}/api/issues/{from}/links/{bucket_id}/issues/{target_id}",
            self.base_url
        ))
    }
}

impl KnowledgePort for YouTrackAdapter {
    fn get_doc(&self, key: &str) -> DomainResult<Document> {
        let raw: YtArticle = self.get_json(&format!(
            "{}/api/articles/{key}?fields={DEFAULT_ARTICLE_FIELDS}",
            self.base_url
        ))?;
        Ok(self.article_to_doc(raw))
    }

    fn list_docs(&self, project_key: Option<&str>, page: PageReq) -> DomainResult<Page<Document>> {
        let limit = if page.limit == 0 { 50 } else { page.limit };
        let skip = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let url = match project_key {
            Some(proj) => {
                let q = format!("project: {}", yt_value(proj));
                format!(
                    "{}/api/articles?query={}&fields={DEFAULT_ARTICLE_FIELDS}&$top={limit}&$skip={skip}",
                    self.base_url,
                    urlencoding::encode(&q)
                )
            }
            None => format!(
                "{}/api/articles?fields={DEFAULT_ARTICLE_FIELDS}&$top={limit}&$skip={skip}",
                self.base_url
            ),
        };
        let raw: Vec<YtArticle> = self.get_json(&url)?;
        let count = raw.len();
        let next_cursor = if count == limit {
            Some((skip + count).to_string())
        } else {
            None
        };
        Ok(Page {
            items: raw.into_iter().map(|a| self.article_to_doc(a)).collect(),
            next_cursor,
            total: None,
        })
    }

    fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>> {
        let limit = if page.limit == 0 { 50 } else { page.limit };
        let skip = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let raw: Vec<YtArticle> = self.get_json(&format!(
            "{}/api/articles?query={}&fields={DEFAULT_ARTICLE_FIELDS}&$top={limit}&$skip={skip}",
            self.base_url,
            urlencoding::encode(query),
        ))?;
        let count = raw.len();
        let next_cursor = if count == limit {
            Some((skip + count).to_string())
        } else {
            None
        };
        Ok(Page {
            items: raw.into_iter().map(|a| self.article_to_doc(a)).collect(),
            next_cursor,
            total: None,
        })
    }

    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        let project_id = self.resolve_project_id_internal(&cmd.project_key)?;
        let req = YtCreateArticle {
            project: YtIdRef { id: project_id },
            summary: cmd.title.clone(),
            content: cmd.body.clone(),
            parent_article: cmd.parent_key.as_ref().map(|id| YtIdRef { id: id.clone() }),
            tags: cmd
                .labels
                .iter()
                .cloned()
                .map(YtTagIdentifier::from_name)
                .collect(),
        };
        let raw: YtArticle = self.post_json(
            &format!(
                "{}/api/articles?fields={DEFAULT_ARTICLE_FIELDS}",
                self.base_url
            ),
            &req,
        )?;
        Ok(self.article_to_doc(raw))
    }

    fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        let needs_existing = matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. });
        let existing = if needs_existing {
            Some(self.get_json::<YtArticle>(&format!(
                "{}/api/articles/{key}?fields={DEFAULT_ARTICLE_FIELDS}",
                self.base_url
            ))?)
        } else {
            None
        };

        let mut req = YtUpdateArticle {
            summary: patch.title.clone(),
            ..Default::default()
        };
        match &patch.body {
            Patch::Unchanged => {}
            Patch::Clear => req.content = Some(None),
            Patch::Set(BodyPatch::Replace(md)) => req.content = Some(Some(md.clone())),
            Patch::Set(BodyPatch::Append(md)) => {
                let prev = existing
                    .as_ref()
                    .and_then(|a| a.content.as_deref())
                    .unwrap_or("");
                let combined = if prev.is_empty() {
                    md.clone()
                } else {
                    format!("{prev}{md}")
                };
                req.content = Some(Some(combined));
            }
        }
        match &patch.labels {
            LabelPatch::Unchanged => {}
            LabelPatch::Replace(labels) => {
                req.tags = Some(
                    labels
                        .iter()
                        .cloned()
                        .map(YtTagIdentifier::from_name)
                        .collect(),
                );
            }
            LabelPatch::Modify { add, remove } => {
                let mut current: Vec<String> = existing
                    .as_ref()
                    .map(|a| a.tags.iter().map(|t| t.name.clone()).collect())
                    .unwrap_or_default();
                current.retain(|t| !remove.iter().any(|r| unicode_eq_ignore_case(r, t)));
                for tag in add {
                    if !current.iter().any(|c| unicode_eq_ignore_case(c, tag)) {
                        current.push(tag.clone());
                    }
                }
                req.tags = Some(
                    current
                        .into_iter()
                        .map(YtTagIdentifier::from_name)
                        .collect(),
                );
            }
        }

        let raw: YtArticle = self.post_json(
            &format!(
                "{}/api/articles/{key}?fields={DEFAULT_ARTICLE_FIELDS}",
                self.base_url
            ),
            &req,
        )?;
        Ok(self.article_to_doc(raw))
    }

    fn delete_doc(&self, key: &str) -> DomainResult<()> {
        self.delete(&format!("{}/api/articles/{key}", self.base_url))
    }

    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        let raw: Vec<YtArticle> = self.get_json(&format!(
            "{}/api/articles/{parent_key}/childArticles?fields={DEFAULT_ARTICLE_FIELDS}",
            self.base_url
        ))?;
        Ok(raw.into_iter().map(|a| self.article_to_doc(a)).collect())
    }

    fn move_doc(&self, key: &str, new_parent_key: Option<&str>) -> DomainResult<Document> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct MoveBody {
            parent_article: Option<YtIdRef>,
        }
        let body = MoveBody {
            parent_article: new_parent_key.map(|id| YtIdRef { id: id.to_string() }),
        };
        let raw: YtArticle = self.post_json(
            &format!(
                "{}/api/articles/{key}?fields={DEFAULT_ARTICLE_FIELDS}",
                self.base_url
            ),
            &body,
        )?;
        Ok(self.article_to_doc(raw))
    }

    fn list_doc_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let limit = if page.limit == 0 { 100 } else { page.limit };
        let skip = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let raw: Vec<YtComment> = self.get_json(&format!(
            "{}/api/articles/{key}/comments?fields={COMMENT_FIELDS}&$top={limit}&$skip={skip}",
            self.base_url
        ))?;
        let count = raw.len();
        let next_cursor = if count == limit {
            Some((skip + count).to_string())
        } else {
            None
        };
        Ok(Page {
            items: raw.into_iter().map(yt_comment_to_domain).collect(),
            next_cursor,
            total: None,
        })
    }

    fn add_doc_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let created: YtComment = self.post_json(
            &format!(
                "{}/api/articles/{key}/comments?fields={COMMENT_FIELDS}",
                self.base_url
            ),
            &json!({ "text": body }),
        )?;
        Ok(yt_comment_to_domain(created))
    }
}

impl HistoryPort for YouTrackAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        const PAGE: usize = 100;
        let mut skip = 0;
        let activities = fetch_pages_to_end(&format!("issue '{key}' activity timeline"), || {
            let page: Vec<YtActivity> = self.get_json(&format!(
                "{}/api/issues/{key}/activities?categories=CustomFieldCategory&fields=id,timestamp,author(login,name),field(name,presentation),added(name,text,login,presentation),removed(name,text,login,presentation)&$top={PAGE}&$skip={skip}",
                self.base_url
            ))?;
            skip += page.len();
            let last = page.len() < PAGE;
            Ok(RawPage { items: page, last })
        })?;

        let mut events = Vec::new();
        for activity in activities {
            let Some(ts) = activity.timestamp else {
                continue;
            };
            let Some(at) = DateTime::from_timestamp_millis(ts) else {
                continue;
            };
            let Some(raw_field) = activity.field.as_ref().and_then(|f| {
                f.name
                    .as_deref()
                    .or(f.presentation.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            }) else {
                continue;
            };
            events.push(HistoryEvent {
                at,
                author: activity.author.map(|a| ActorRef {
                    id: None,
                    handle: a.login,
                    name: a.name,
                }),
                field: canonical_field_name(raw_field),
                from: join_activity_values(&activity.removed),
                to: join_activity_values(&activity.added),
            });
        }
        events.sort_by(|a, b| b.at.cmp(&a.at));
        Ok(events)
    }
}

impl AttachmentPort for YouTrackAdapter {
    fn list_item_attachments(&self, key: &str) -> DomainResult<Vec<Attachment>> {
        let raw: Vec<YtAttachment> = self.get_json(&format!(
            "{}/api/issues/{key}/attachments?fields={ISSUE_ATTACHMENT_FIELDS}",
            self.base_url
        ))?;
        Ok(raw.into_iter().map(yt_attachment_to_domain).collect())
    }

    fn upload_item_attachments(
        &self,
        key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        if upload.comment.is_some() {
            return Err(DomainError::InvalidInput(
                "YouTrack issue attachment upload does not support --comment".to_string(),
            ));
        }
        let url = format!(
            "{}/api/issues/{key}/attachments?fields={ISSUE_ATTACHMENT_FIELDS}",
            self.base_url
        );
        let raw: Vec<YtAttachment> = self.post_attachment_form(&url, upload)?;
        Ok(raw.into_iter().map(yt_attachment_to_domain).collect())
    }

    fn add_comment_with_attachments(
        &self,
        key: &str,
        body: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Comment> {
        if upload.comment.is_some() {
            return Err(DomainError::InvalidInput(
                "YouTrack issue comment attachment upload does not support --comment".to_string(),
            ));
        }
        let comment = self.add_comment(key, body)?;
        let url = format!(
            "{}/api/issues/{key}/comments/{}/attachments?fields={ISSUE_ATTACHMENT_FIELDS}",
            self.base_url, comment.id
        );
        let _: Vec<YtAttachment> = self.post_attachment_form(&url, upload)?;
        Ok(comment)
    }

    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        let raw: Vec<YtAttachment> = self.get_json(&format!(
            "{}/api/articles/{doc_key}/attachments?fields={ARTICLE_ATTACHMENT_FIELDS}",
            self.base_url
        ))?;
        Ok(raw.into_iter().map(yt_attachment_to_domain).collect())
    }

    fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        if upload.comment.is_some() {
            return Err(DomainError::InvalidInput(
                "YouTrack article attachment upload does not support --comment".to_string(),
            ));
        }
        if upload.minor_edit {
            return Err(DomainError::InvalidInput(
                "YouTrack article attachment upload does not support --minor-edit".to_string(),
            ));
        }
        let url = format!(
            "{}/api/articles/{doc_key}/attachments?fields={ARTICLE_ATTACHMENT_FIELDS}",
            self.base_url
        );
        let raw: Vec<YtAttachment> = self.post_attachment_form(&url, upload)?;
        Ok(raw.into_iter().map(yt_attachment_to_domain).collect())
    }
}

impl LabelWritePort for YouTrackAdapter {
    fn create_label(&self, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let req = YtUpsertTagRequest {
            name: cmd.name.clone(),
            color: cmd.color.as_ref().map(|hex| YtTagColorRequest {
                background: Some(hex.clone()),
            }),
        };
        let created: YtIssueTag = self.post_json(
            &format!("{}/api/issueTags?fields={TAG_FIELDS}", self.base_url),
            &req,
        )?;
        Ok(yt_tag_to_label(created))
    }

    fn update_label(&self, current_name: &str, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let tags: Vec<YtIssueTag> = self.get_json(&format!(
            "{}/api/issueTags?fields={TAG_FIELDS}",
            self.base_url
        ))?;
        let existing = tags
            .into_iter()
            .find(|t| t.name == current_name)
            .ok_or_else(|| DomainError::NotFound(format!("Label '{current_name}' not found")))?;
        let req = YtUpsertTagRequest {
            name: cmd.name.clone(),
            color: cmd.color.as_ref().map(|hex| YtTagColorRequest {
                background: Some(hex.clone()),
            }),
        };
        let updated: YtIssueTag = self.post_json(
            &format!(
                "{}/api/issueTags/{}?fields={TAG_FIELDS}",
                self.base_url, existing.id
            ),
            &req,
        )?;
        Ok(yt_tag_to_label(updated))
    }

    fn delete_label(&self, name: &str) -> DomainResult<()> {
        let tags: Vec<YtIssueTag> = self.get_json(&format!(
            "{}/api/issueTags?fields={TAG_FIELDS}",
            self.base_url
        ))?;
        let existing = tags
            .into_iter()
            .find(|t| t.name == name)
            .ok_or_else(|| DomainError::NotFound(format!("Label '{name}' not found")))?;
        self.delete(&format!("{}/api/issueTags/{}", self.base_url, existing.id))
    }
}

impl SchemaAdminPort for YouTrackAdapter {
    fn create_project(&self, cmd: &CreateProject) -> DomainResult<Project> {
        let leader_id = match cmd.leader.as_deref().map(str::trim) {
            Some("") => {
                return Err(DomainError::InvalidInput(
                    "Project leader must not be empty; omit it to default to the authenticated user"
                        .to_string(),
                ));
            }
            Some(leader) => self.resolve_user_id(leader)?,
            None => self.get_current_user()?.id,
        };

        let req = YtCreateProject {
            name: cmd.name.clone(),
            short_name: cmd.key.clone(),
            description: cmd.description.clone(),
            leader: Some(YtIdRef { id: leader_id }),
        };
        let created: YtProject = self.post_json(
            &format!(
                "{}/api/admin/projects?fields={DEFAULT_PROJECT_FIELDS}",
                self.base_url
            ),
            &req,
        )?;
        Ok(Project {
            id: created.id,
            key: created.short_name,
            name: created.name,
            description: created.description,
        })
    }

    fn list_field_definitions(&self) -> DomainResult<Vec<CustomFieldDefinition>> {
        let raw: Vec<YtCustomFieldResponse> = self.get_json(&format!(
            "{}/api/admin/customFieldSettings/customFields?fields={CUSTOM_FIELD_FIELDS}",
            self.base_url
        ))?;
        Ok(raw
            .into_iter()
            .map(|f| CustomFieldDefinition {
                id: f.id,
                name: f.name,
                field_type: f.field_type.id,
                instances_count: f.instances,
            })
            .collect())
    }

    fn create_field_definition(
        &self,
        cmd: &CreateCustomField,
    ) -> DomainResult<CustomFieldDefinition> {
        let req = YtCreateCustomFieldRequest {
            name: cmd.name.clone(),
            field_type: YtIdRef {
                id: field_type_wire_names(cmd.field_type).0.to_string(),
            },
        };
        let created: YtCustomFieldResponse = self.post_json(
            &format!(
                "{}/api/admin/customFieldSettings/customFields?fields={CUSTOM_FIELD_FIELDS}",
                self.base_url
            ),
            &req,
        )?;
        Ok(CustomFieldDefinition {
            id: created.id,
            name: created.name,
            field_type: created.field_type.id,
            instances_count: created.instances,
        })
    }

    fn list_bundles(&self, kind: BundleType) -> DomainResult<Vec<BundleDefinition>> {
        let path = bundle_wire_names(kind).0;
        let raw: Vec<YtBundleResponse> = self.get_json(&format!(
            "{}/api/admin/customFieldSettings/bundles/{path}?fields={BUNDLE_FIELDS}",
            self.base_url
        ))?;
        Ok(raw.into_iter().map(yt_bundle_to_domain).collect())
    }

    fn create_bundle(&self, cmd: &CreateBundle) -> DomainResult<BundleDefinition> {
        let path = bundle_wire_names(cmd.bundle_type).0;
        let req = YtCreateBundleRequest {
            name: cmd.name.clone(),
            values: cmd.values.iter().map(bundle_value_request).collect(),
        };
        let created: YtBundleResponse = self.post_json(
            &format!(
                "{}/api/admin/customFieldSettings/bundles/{path}?fields={BUNDLE_FIELDS}",
                self.base_url
            ),
            &req,
        )?;
        Ok(yt_bundle_to_domain(created))
    }

    fn add_bundle_values(
        &self,
        bundle_id: &str,
        kind: BundleType,
        values: &[CreateBundleValue],
    ) -> DomainResult<Vec<BundleValueDefinition>> {
        let path = bundle_wire_names(kind).0;
        let mut results = Vec::with_capacity(values.len());
        for value in values {
            let created: YtBundleValueResponse = self.post_json(
                &format!(
                    "{}/api/admin/customFieldSettings/bundles/{path}/{bundle_id}/values?fields=id,name,description,isResolved,ordinal",
                    self.base_url
                ),
                &bundle_value_request(value),
            )?;
            results.push(yt_bundle_value_to_domain(created));
        }
        Ok(results)
    }

    fn attach_field_to_project(
        &self,
        project_key: &str,
        cmd: &AttachFieldToProject,
    ) -> DomainResult<FieldSchemaDef> {
        let project_id = self.resolve_project_id_internal(project_key)?;
        let type_name = cmd
            .field_type
            .map_or("EnumProjectCustomField", |ft| field_type_wire_names(ft).1)
            .to_string();
        let bundle = cmd.bundle_id.clone().map(|id| YtBundleRef {
            type_name: cmd
                .bundle_type
                .map_or("EnumBundle", |bt| bundle_wire_names(bt).1)
                .to_string(),
            id,
        });
        let req = YtAttachFieldRequest {
            type_name,
            field: YtIdRef {
                id: cmd.field_id.clone(),
            },
            bundle,
            can_be_empty: cmd.can_be_empty,
            empty_field_text: cmd.empty_field_text.clone(),
        };
        let attached: YtProjectCustomFieldExt = self.post_json(
            &format!(
                "{}/api/admin/projects/{project_id}/customFields?fields=id,field(id,name,fieldType(id,presentation)),bundle(id,values(id,name,isResolved,ordinal)),canBeEmpty,emptyFieldText",
                self.base_url
            ),
            &req,
        )?;
        let ft_id = attached
            .field
            .field_type
            .as_ref()
            .map(|ft| ft.id.as_str())
            .unwrap_or("");
        let ft_pres = attached
            .field
            .field_type
            .as_ref()
            .and_then(|ft| ft.presentation.as_deref())
            .unwrap_or(ft_id);
        let allowed_values: Vec<String> = attached
            .bundle
            .map(|b| b.values.into_iter().map(|v| v.name).collect())
            .unwrap_or_default();

        Ok(FieldSchemaDef {
            id: attached.id,
            name: attached.field.name,
            aliases: vec![],
            value_type: youtrack_type_to_value_type(ft_id, ft_pres),
            required_on_create: !attached.can_be_empty,
            read_only_hint: None,
            values_exhaustive: !allowed_values.is_empty(),
            allowed_values,
        })
    }
}

// ============================================================================
// Filter Compilation & Conversion Helpers
// ============================================================================

/// Compile a portable [`FilterSpec`] into YouTrack query syntax.
pub(crate) fn compile_filter_to_youtrack(spec: &FilterSpec) -> DomainResult<String> {
    if spec.is_ready.is_some() {
        return Err(DomainError::UnsupportedFilter(
            "YouTrack does not natively support 'is_ready' dependency-DAG filtering".to_string(),
        ));
    }
    if spec.milestone.is_some() {
        return Err(DomainError::UnsupportedFilter(
            "YouTrack does not have a built-in milestone filter; use a native query or custom field"
                .to_string(),
        ));
    }

    let mut parts: Vec<String> = Vec::new();

    if let Some(ref project) = spec.project {
        parts.push(format!("project: {}", yt_value(project)));
    }

    if !spec.stages_not_in.is_empty()
        && spec
            .stages_not_in
            .iter()
            .any(|s| matches!(s, StageCategory::Done | StageCategory::Canceled))
    {
        parts.push("#Unresolved".to_string());
    }

    if !spec.stages_in.is_empty() {
        let all_terminal = spec.stages_in.iter().all(|s| s.is_terminal());
        let all_open = spec.stages_in.iter().all(|s| !s.is_terminal());
        if all_terminal {
            parts.push("#Resolved".to_string());
        } else if spec.stages_in == [StageCategory::InProgress] {
            parts.push("State: {In Progress}".to_string());
        } else if all_open {
            parts.push("#Unresolved".to_string());
        }
    }

    if !spec.statuses_in.is_empty() {
        let vals: Vec<String> = spec.statuses_in.iter().map(|s| yt_value(s)).collect();
        parts.push(format!("State: {}", vals.join(", ")));
    }

    if !spec.priorities_in.is_empty() {
        let mut names = Vec::new();
        for level in &spec.priorities_in {
            for &name in priority_level_to_yt_names(*level) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let vals: Vec<String> = names.into_iter().map(yt_value).collect();
        parts.push(format!("Priority: {}", vals.join(", ")));
    }

    if !spec.kinds_in.is_empty() {
        let vals: Vec<String> = spec.kinds_in.iter().map(|k| yt_value(k)).collect();
        parts.push(format!("Type: {}", vals.join(", ")));
    }

    if let Some(ref assignee) = spec.assignee {
        match assignee {
            AssigneeFilter::Me => parts.push("for: me".to_string()),
            AssigneeFilter::Unassigned => parts.push("#Unassigned".to_string()),
            AssigneeFilter::User(u) => parts.push(format!("for: {}", yt_value(u))),
        }
    }

    for label in &spec.labels_all {
        parts.push(format!("tag: {}", yt_value(label)));
    }

    if !spec.labels_any.is_empty() {
        let vals: Vec<String> = spec.labels_any.iter().map(|l| yt_value(l)).collect();
        parts.push(format!("tag: {}", vals.join(", ")));
    }

    if let Some(ref parent) = spec.parent_key {
        parts.push(format!("Subtask of: {}", yt_value(parent)));
    }

    if let Some(since) = spec.updated_since {
        parts.push(format!("updated: {} .. *", since.format("%Y-%m-%d")));
    }

    if let Some(ref text) = spec.text {
        parts.push(format!("\"{}\"", text.replace('"', "\\\"")));
    }

    if let Some(sort) = spec.sort {
        match sort {
            SortOrder::UpdatedDesc => parts.push("sort by: updated desc".to_string()),
            SortOrder::CreatedDesc => parts.push("sort by: created desc".to_string()),
            SortOrder::PriorityDesc => parts.push("sort by: Priority desc".to_string()),
        }
    }

    Ok(parts.join(" "))
}

fn yt_value(s: &str) -> String {
    if s.chars().any(char::is_whitespace) {
        format!("{{{s}}}")
    } else {
        s.to_string()
    }
}

fn priority_level_to_yt_names(level: PriorityLevel) -> &'static [&'static str] {
    match level {
        PriorityLevel::Urgent => &["Show-stopper", "Critical"],
        PriorityLevel::High => &["Major", "High"],
        PriorityLevel::Normal => &["Normal"],
        PriorityLevel::Low => &["Minor", "Low"],
        PriorityLevel::None => &["Trivial"],
    }
}

fn looks_like_youtrack_id(s: &str) -> bool {
    s.contains('-') && s.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn attribute_to_yt_update(name: &str, val: Option<&AttributeValue>) -> Option<YtCustomFieldUpdate> {
    match val {
        None => Some(YtCustomFieldUpdate::SingleEnum {
            name: name.to_string(),
            value: None,
        }),
        Some(AttributeValue::Enum(v)) => Some(YtCustomFieldUpdate::SingleEnum {
            name: name.to_string(),
            value: Some(YtNameInput { name: v.clone() }),
        }),
        Some(AttributeValue::MultiEnum(vs)) => Some(YtCustomFieldUpdate::MultiEnum {
            name: name.to_string(),
            value: vs.iter().map(|v| YtNameInput { name: v.clone() }).collect(),
        }),
        Some(AttributeValue::User(u)) => Some(YtCustomFieldUpdate::SingleUser {
            name: name.to_string(),
            value: Some(YtLoginInput {
                login: u.handle.clone(),
            }),
        }),
        Some(AttributeValue::Text(t)) => Some(YtCustomFieldUpdate::Text {
            name: name.to_string(),
            value: Some(YtTextInput { text: t.clone() }),
        }),
        Some(AttributeValue::Period(p)) => Some(YtCustomFieldUpdate::Period {
            name: name.to_string(),
            value: Some(YtPeriodInput {
                presentation: p.clone(),
            }),
        }),
        Some(AttributeValue::Date(d)) => {
            let ms = naive_date_to_utc_millis(*d);
            Some(YtCustomFieldUpdate::Date {
                name: name.to_string(),
                value: Some(ms),
            })
        }
        Some(AttributeValue::Number(n)) => Some(YtCustomFieldUpdate::Simple {
            name: name.to_string(),
            value: Some(Value::Number(n.clone())),
        }),
        Some(AttributeValue::Bool(b)) => Some(YtCustomFieldUpdate::Simple {
            name: name.to_string(),
            value: Some(Value::Bool(*b)),
        }),
        Some(AttributeValue::Json(v)) => Some(YtCustomFieldUpdate::Simple {
            name: name.to_string(),
            value: Some(v.clone()),
        }),
    }
}

fn naive_date_to_utc_millis(d: NaiveDate) -> i64 {
    d.and_hms_opt(0, 0, 0)
        .map(|dt| dt.and_utc().timestamp_millis())
        .unwrap_or(0)
}

fn infer_youtrack_stage(name: &str, is_resolved: bool) -> StageCategory {
    let lower = name.trim().to_ascii_lowercase();
    if is_resolved {
        if lower.contains("cancel")
            || lower.contains("won't")
            || lower.contains("wont")
            || lower.contains("duplicate")
            || lower.contains("obsolete")
            || lower.contains("incomplete")
            || lower.contains("can't reproduce")
        {
            StageCategory::Canceled
        } else {
            StageCategory::Done
        }
    } else if lower.contains("block") || lower.contains("wait") {
        StageCategory::Blocked
    } else if lower.contains("review") || lower.contains("qa") || lower.contains("verify") {
        StageCategory::Review
    } else if lower.contains("progress")
        || lower.contains("develop")
        || lower.contains("active")
        || lower.contains("doing")
    {
        StageCategory::InProgress
    } else if lower.contains("triage") || lower.contains("submitted") {
        StageCategory::Triage
    } else {
        StageCategory::Todo
    }
}

fn mark_default_stage_statuses(states: &mut [StatusSchemaDef]) {
    for stage in StageCategory::ALL {
        let preferred: Option<&str> = match stage {
            StageCategory::InProgress => Some("In Progress"),
            StageCategory::Done => Some("Done"),
            StageCategory::Todo => Some("Open"),
            _ => None,
        };
        let chosen = preferred
            .and_then(|pref| {
                states
                    .iter()
                    .position(|s| s.stage == stage && unicode_eq_ignore_case(&s.name, pref))
            })
            .or_else(|| {
                states
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.stage == stage)
                    .min_by_key(|(_, s)| s.ordinal)
                    .map(|(i, _)| i)
            });
        if let Some(idx) = chosen {
            states[idx].is_default_for_stage = true;
        }
    }
}

fn infer_priority_level(name: &str) -> PriorityLevel {
    match name.trim().to_ascii_lowercase().as_str() {
        "show-stopper" | "critical" | "urgent" | "highest" | "blocker" => PriorityLevel::Urgent,
        "major" | "high" => PriorityLevel::High,
        "normal" | "medium" => PriorityLevel::Normal,
        "minor" | "low" => PriorityLevel::Low,
        "trivial" | "lowest" | "none" => PriorityLevel::None,
        _ => PriorityLevel::Normal,
    }
}

fn infer_youtrack_relation_kind(native_name: &str, direction: &str) -> RelationKind {
    let lower = native_name.trim().to_ascii_lowercase();
    let is_inward = direction.eq_ignore_ascii_case("INWARD");
    if lower.contains("depend") || lower.contains("block") {
        // In YouTrack, Depend INWARD = "is required for" (blocks); OUTWARD = "depends on" (blocked_by)
        if is_inward {
            RelationKind::Blocks
        } else {
            RelationKind::BlockedBy
        }
    } else if lower.contains("subtask") || lower.contains("parent") {
        // In YouTrack, Subtask OUTWARD = "parent for"; INWARD = "subtask of"
        if is_inward {
            RelationKind::ChildOf
        } else {
            RelationKind::ParentOf
        }
    } else if lower.contains("duplicate") {
        if is_inward {
            RelationKind::DuplicatedBy
        } else {
            RelationKind::Duplicates
        }
    } else if lower.contains("relate") {
        RelationKind::RelatesTo
    } else {
        RelationKind::Custom(native_name.to_string())
    }
}

fn youtrack_type_to_value_type(id: &str, presentation: &str) -> FieldValueType {
    let lower = format!("{id} {presentation}").to_ascii_lowercase();
    if lower.contains("enum[*]") || lower.contains("multi") {
        FieldValueType::MultiEnum
    } else if lower.contains("enum")
        || lower.contains("state")
        || lower.contains("version")
        || lower.contains("build")
    {
        FieldValueType::SingleEnum
    } else if lower.contains("user") {
        FieldValueType::User
    } else if lower.contains("integer") || lower.contains("float") {
        FieldValueType::Number
    } else if lower.contains("date") {
        FieldValueType::Date
    } else if lower.contains("period") {
        FieldValueType::Period
    } else {
        FieldValueType::Text
    }
}

fn yt_tag_to_label(t: YtIssueTag) -> LabelRef {
    LabelRef {
        id: Some(t.id),
        name: t.name,
        color: t.color.and_then(|c| c.background),
        description: None,
    }
}

fn yt_comment_to_domain(c: YtComment) -> Comment {
    Comment {
        id: c.id,
        body: c.text,
        author: c.author.map(|a| ActorRef {
            id: None,
            handle: a.login,
            name: a.name,
        }),
        created_at: c.created,
    }
}

fn yt_attachment_to_domain(a: YtAttachment) -> Attachment {
    Attachment {
        id: a.id,
        name: a.name,
        size: a.size,
        mime_type: a.mime_type,
        url: a.url,
        created_at: a.created,
        author: a.author.map(|au| ActorRef {
            id: None,
            handle: au.login,
            name: au.name,
        }),
        comment_id: a.comment.map(|c| c.id),
        markdown: None,
    }
}

fn join_activity_values(values: &[YtActivityValue]) -> Option<String> {
    let parts: Vec<String> = values
        .iter()
        .filter_map(|v| {
            [
                v.name.as_deref(),
                v.text.as_deref(),
                v.login.as_deref(),
                v.presentation.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(str::to_string)
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn bundle_wire_names(kind: BundleType) -> (&'static str, &'static str) {
    BUNDLE_TYPES
        .iter()
        .find(|(t, ..)| *t == kind)
        .map(|&(_, path, ty)| (path, ty))
        .expect("every BundleType is in BUNDLE_TYPES")
}

fn field_type_wire_names(ft: CustomFieldType) -> (&'static str, &'static str) {
    match ft {
        CustomFieldType::SingleEnum => ("enum[1]", "EnumProjectCustomField"),
        CustomFieldType::MultiEnum => ("enum[*]", "EnumProjectCustomField"),
        CustomFieldType::State => ("state[1]", "StateProjectCustomField"),
        CustomFieldType::Text => ("text[1]", "TextProjectCustomField"),
        CustomFieldType::Date => ("date", "DateProjectCustomField"),
        CustomFieldType::Integer => ("integer", "SimpleProjectCustomField"),
        CustomFieldType::Float => ("float", "SimpleProjectCustomField"),
        CustomFieldType::Period => ("period", "PeriodProjectCustomField"),
    }
}

fn bundle_value_request(v: &CreateBundleValue) -> YtCreateBundleValueRequest {
    YtCreateBundleValueRequest {
        name: v.name.clone(),
        description: v.description.clone(),
        is_resolved: v.is_resolved,
        ordinal: v.ordinal,
    }
}

fn yt_bundle_value_to_domain(v: YtBundleValueResponse) -> BundleValueDefinition {
    BundleValueDefinition {
        id: v.id,
        name: v.name,
        description: v.description,
        is_resolved: v.is_resolved,
        ordinal: v.ordinal,
    }
}

fn yt_bundle_to_domain(b: YtBundleResponse) -> BundleDefinition {
    let bundle_type = BUNDLE_TYPES
        .iter()
        .find(|(.., ty)| *ty == b.bundle_type)
        .map_or(b.bundle_type.clone(), |(_, path, _)| (*path).to_string());
    BundleDefinition {
        id: b.id,
        name: b.name,
        bundle_type,
        values: b
            .values
            .into_iter()
            .map(yt_bundle_value_to_domain)
            .collect(),
    }
}

fn youtrack_error_message(json: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for key in ["error", "error_description", "error_message"] {
        if let Some(s) = json.get(key).and_then(Value::as_str) {
            parts.push(s.to_string());
        }
    }
    (!parts.is_empty()).then(|| parts.join(": "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_http::{MockHttp, Response as MockResponse};
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn sample_yt_issue(key: &str, state_name: &str, is_resolved: bool) -> Value {
        json!({
            "id": "2-10",
            "idReadable": key,
            "summary": "Implement v3 adapter",
            "description": "Details in markdown",
            "project": { "id": "0-1", "name": "Core", "shortName": "PROJ" },
            "customFields": [
                {
                    "$type": "StateIssueCustomField",
                    "name": "Stage",
                    "value": { "name": state_name, "isResolved": is_resolved }
                },
                {
                    "$type": "SingleEnumIssueCustomField",
                    "name": "Priority",
                    "value": { "name": "Major" }
                },
                {
                    "$type": "SingleEnumIssueCustomField",
                    "name": "Type",
                    "value": { "name": "Feature" }
                },
                {
                    "$type": "SingleUserIssueCustomField",
                    "name": "Assignee",
                    "value": { "login": "jdoe", "name": "Jane Doe" }
                },
                {
                    "$type": "MultiEnumIssueCustomField",
                    "name": "Platforms",
                    "value": [{ "name": "Linux" }, { "name": "macOS" }]
                },
                {
                    "$type": "SimpleIssueCustomField",
                    "name": "Story Points",
                    "value": 8
                }
            ],
            "tags": [{ "id": "6-1", "name": "v3" }],
            "created": 1714557600000i64,
            "updated": 1714644000000i64,
            "resolved": null
        })
    }

    #[test]
    fn capabilities_and_all_ports_wired() {
        let adapter = YouTrackAdapter::new("https://yt.example.com", "perm:abc");
        let caps = adapter.capabilities();
        assert_eq!(caps.backend_kind, "youtrack");
        assert!(caps.schema_ddl);
        assert!(caps.label_write);
        assert!(caps.comment_attachments);
        assert!(caps.knowledge_base);
        assert!(adapter.as_schema_admin().is_some());
        assert!(adapter.as_label_write().is_some());
        assert!(adapter.as_knowledge().is_some());
        assert!(adapter.as_attachments().is_some());
        assert!(adapter.as_batch().is_none());
        assert_eq!(
            adapter.web_url(Some("PROJ-7")).unwrap(),
            "https://yt.example.com/issue/PROJ-7"
        );
        assert_eq!(
            adapter.web_url(None).unwrap(),
            "https://yt.example.com/issues"
        );
    }

    #[test]
    fn get_item_projects_custom_fields_to_canonical_work_item() {
        let issue = sample_yt_issue("PROJ-10", "In Progress", false);
        let server = MockHttp::start(1, move |req| {
            assert_eq!(req.header("Authorization"), Some("Bearer perm:tok"));
            MockResponse::ok(issue.to_string())
        });

        let adapter = YouTrackAdapter::new(&server.url(), "perm:tok");
        let item = adapter.get_item("PROJ-10").unwrap();

        assert_eq!(item.key, "PROJ-10");
        assert_eq!(item.kind.as_deref(), Some("Feature"));
        assert_eq!(item.status.name, "In Progress");
        assert_eq!(item.status.stage, StageCategory::InProgress);
        assert_eq!(item.priority.as_ref().unwrap().level, PriorityLevel::High);
        assert_eq!(item.assignees[0].handle, "jdoe");
        assert_eq!(item.labels[0].name, "v3");
        assert_eq!(
            item.attributes.get("Platforms"),
            Some(&AttributeValue::MultiEnum(vec![
                "Linux".into(),
                "macOS".into()
            ]))
        );
        assert_eq!(
            item.attributes.get("Story Points"),
            Some(&AttributeValue::int(8))
        );
        assert!(!item.body_lossy);
    }

    #[test]
    fn filter_spec_compiles_to_youtrack_query_and_rejects_unsupported() {
        let spec = FilterSpec {
            project: Some("PROJ".into()),
            stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
            assignee: Some(AssigneeFilter::Me),
            labels_all: vec!["bug".into(), "needs triage".into()],
            parent_key: Some("PROJ-1".into()),
            text: Some("proxy timeout".into()),
            sort: Some(SortOrder::UpdatedDesc),
            ..Default::default()
        };
        let q = compile_filter_to_youtrack(&spec).unwrap();
        assert_eq!(
            q,
            r#"project: PROJ #Unresolved for: me tag: bug tag: {needs triage} Subtask of: PROJ-1 "proxy timeout" sort by: updated desc"#
        );

        assert!(matches!(
            compile_filter_to_youtrack(&FilterSpec {
                milestone: Some("v3".into()),
                ..Default::default()
            }),
            Err(DomainError::UnsupportedFilter(_))
        ));
    }

    #[test]
    fn transition_item_uses_commands_api_with_actual_state_field_name() {
        let before = sample_yt_issue("PROJ-10", "Open", false);
        let after = sample_yt_issue("PROJ-10", "Done", true);
        let fields_resp = json!([
            {
                "id": "82-1",
                "canBeEmpty": false,
                "field": { "id": "58-1", "name": "Stage", "fieldType": { "id": "state[1]", "presentation": "state[1]" } },
                "bundle": {
                    "id": "90-1",
                    "values": [
                        { "id": "1", "name": "Open", "isResolved": false, "ordinal": 0 },
                        { "id": "2", "name": "Done", "isResolved": true, "ordinal": 1 }
                    ]
                }
            }
        ]);
        let team_resp = json!({ "users": [] });

        let mut get_count = 0usize;
        let server = MockHttp::start(5, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/api/issues/PROJ-10") => {
                get_count += 1;
                if get_count == 1 {
                    MockResponse::ok(before.to_string())
                } else {
                    MockResponse::ok(after.to_string())
                }
            }
            ("GET", "/api/admin/projects/0-1/customFields") => {
                MockResponse::ok(fields_resp.to_string())
            }
            ("GET", "/api/admin/projects/0-1/team") => MockResponse::ok(team_resp.to_string()),
            ("POST", "/api/commands") => MockResponse::ok("{}"),
            _ => MockResponse::not_found(),
        });

        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let updated = adapter
            .transition_item(
                "PROJ-10",
                &TransitionRequest {
                    target: TransitionTarget::Stage {
                        stage: StageCategory::Done,
                    },
                    transition_attributes: BTreeMap::new(),
                    comment: None,
                    expected_version: None,
                },
            )
            .unwrap();

        assert_eq!(updated.status.stage, StageCategory::Done);
        let reqs = server.requests();
        let cmd_req = reqs.iter().find(|r| r.path() == "/api/commands").unwrap();
        let cmd_body = cmd_req.body_json();
        assert_eq!(cmd_body["query"], "Stage: Done");
        assert_eq!(cmd_body["issues"][0]["idReadable"], "PROJ-10");
    }

    #[test]
    fn schema_admin_port_creates_field_bundle_and_attaches_to_project() {
        let field_resp = json!({
            "id": "58-9",
            "name": "Component",
            "fieldType": { "id": "enum[1]", "presentation": "enum[1]" },
            "instances": 0
        });
        let bundle_resp = json!({
            "id": "90-5",
            "name": "Components",
            "$type": "EnumBundle",
            "values": [{ "id": "v-1", "name": "CLI" }]
        });
        let attach_resp = json!({
            "id": "82-9",
            "canBeEmpty": true,
            "field": { "id": "58-9", "name": "Component", "fieldType": { "id": "enum[1]", "presentation": "enum[1]" } },
            "bundle": { "id": "90-5", "values": [{ "id": "v-1", "name": "CLI" }] }
        });

        let server = MockHttp::start(3, move |req| match (req.method.as_str(), req.path()) {
            ("POST", "/api/admin/customFieldSettings/customFields") => {
                MockResponse::ok(field_resp.to_string())
            }
            ("POST", "/api/admin/customFieldSettings/bundles/enum") => {
                MockResponse::ok(bundle_resp.to_string())
            }
            ("POST", "/api/admin/projects/0-1/customFields") => {
                MockResponse::ok(attach_resp.to_string())
            }
            _ => MockResponse::not_found(),
        });

        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let f = adapter
            .create_field_definition(&CreateCustomField {
                name: "Component".into(),
                field_type: CustomFieldType::SingleEnum,
            })
            .unwrap();
        assert_eq!(f.id, "58-9");

        let b = adapter
            .create_bundle(&CreateBundle {
                name: "Components".into(),
                bundle_type: BundleType::Enum,
                values: vec![CreateBundleValue {
                    name: "CLI".into(),
                    description: None,
                    is_resolved: None,
                    ordinal: None,
                }],
            })
            .unwrap();
        assert_eq!(b.bundle_type, "enum");
        assert_eq!(b.values.len(), 1);

        let attached = adapter
            .attach_field_to_project(
                "0-1",
                &AttachFieldToProject {
                    field_id: "58-9".into(),
                    bundle_id: Some("90-5".into()),
                    can_be_empty: true,
                    empty_field_text: Some("No component".into()),
                    field_type: Some(CustomFieldType::SingleEnum),
                    bundle_type: Some(BundleType::Enum),
                },
            )
            .unwrap();
        assert_eq!(attached.name, "Component");
        assert_eq!(attached.allowed_values, vec!["CLI"]);
    }

    #[test]
    fn comment_with_attachments_and_knowledge_and_history_work() {
        let mut tmp = NamedTempFile::new().unwrap();
        writeln!(tmp, "trace output").unwrap();

        let comment_resp = json!({
            "id": "c-1",
            "text": "See attached trace",
            "author": { "login": "jdoe", "name": "Jane" },
            "created": 1714644000000i64
        });
        let att_resp = json!([{
            "id": "a-1",
            "name": "trace.log",
            "size": 13,
            "mimeType": "text/plain",
            "comment": { "id": "c-1" }
        }]);
        let article_resp = json!({
            "id": "226-1",
            "idReadable": "PROJ-A-1",
            "summary": "Architecture",
            "content": "# Hexagonal",
            "project": { "id": "0-1", "shortName": "PROJ" },
            "hasChildren": false,
            "tags": [],
            "created": 1714557600000i64,
            "updated": 1714644000000i64
        });
        let activities_resp = json!([{
            "timestamp": 1714644000000i64,
            "author": { "login": "jdoe", "name": "Jane" },
            "field": { "name": "State" },
            "removed": [{ "name": "Open" }],
            "added": [{ "name": "Done" }]
        }]);

        let server = MockHttp::start(4, move |req| match (req.method.as_str(), req.path()) {
            ("POST", "/api/issues/PROJ-1/comments") => MockResponse::ok(comment_resp.to_string()),
            ("POST", "/api/issues/PROJ-1/comments/c-1/attachments") => {
                MockResponse::ok(att_resp.to_string())
            }
            ("GET", "/api/articles/PROJ-A-1") => MockResponse::ok(article_resp.to_string()),
            ("GET", "/api/issues/PROJ-1/activities") => {
                MockResponse::ok(activities_resp.to_string())
            }
            _ => MockResponse::not_found(),
        });

        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let comment = adapter
            .add_comment_with_attachments(
                "PROJ-1",
                "See attached trace",
                &AttachmentUpload {
                    files: vec![AttachmentUploadFile {
                        path: tmp.path().to_path_buf(),
                        name: Some("trace.log".into()),
                        mime_type: Some("text/plain".into()),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(comment.id, "c-1");

        let doc = adapter.get_doc("PROJ-A-1").unwrap();
        assert_eq!(doc.key, "PROJ-A-1");
        assert_eq!(doc.body.as_deref(), Some("# Hexagonal"));

        let history = adapter.list_history("PROJ-1").unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].field, "status");
        assert_eq!(history[0].from.as_deref(), Some("Open"));
        assert_eq!(history[0].to.as_deref(), Some("Done"));
    }

    #[test]
    fn graph_port_flattens_links_and_unlinks_by_composite_id() {
        let links_resp = json!([
            {
                "id": "142-3s",
                "direction": "INWARD",
                "linkType": { "id": "142-3", "name": "Depend", "directed": true },
                "issues": [{ "id": "2-2", "idReadable": "PROJ-2", "summary": "Blocked task" }]
            }
        ]);

        let server = MockHttp::start(2, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/api/issues/PROJ-1/links") => MockResponse::ok(links_resp.to_string()),
            ("DELETE", "/api/issues/PROJ-1/links/142-3s/issues/PROJ-2") => {
                MockResponse::status(200, "")
            }
            _ => MockResponse::not_found(),
        });

        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let rels = adapter.list_relations("PROJ-1").unwrap();
        assert_eq!(rels.len(), 1);
        assert_eq!(rels[0].id, "142-3s/PROJ-2");
        assert_eq!(rels[0].kind, RelationKind::Blocks);
        assert_eq!(rels[0].target_key, "PROJ-2");

        adapter.remove_relation("PROJ-1", "142-3s/PROJ-2").unwrap();
    }
}
