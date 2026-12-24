//! Jira Cloud/Server REST API v3 adapter (with optional embedded Confluence
//! knowledge base support).

mod adf;
mod confluence;
mod storage;

use chrono::{DateTime, NaiveDate, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use ureq::typestate::{WithBody, WithoutBody};
use ureq::{Agent, RequestBuilder};

use crate::adapters::http::{self, RawPage, fetch_pages_to_end, map_ureq_err, read_json};
use crate::domain::*;
use crate::ports::*;

/// Built-in Jira link type names, by canonical name (see [`LinkTypeMap`]).
const LINK_TYPE_DEFAULTS: &[(&str, &str)] = &[
    ("relates_to", "Relates"),
    ("relates", "Relates"),
    ("blocks", "Blocks"),
    ("blocked_by", "Blocks"),
    ("depends", "Blocks"),
    ("required", "Blocks"),
    ("duplicates", "Duplicate"),
    ("duplicated_by", "Duplicate"),
    ("duplicated-by", "Duplicate"),
];

/// System fields in Jira's flattened `fields` map that carry progress/vote/watch
/// bookkeeping noise rather than user-meaningful attributes.
const JIRA_NOISE_FIELDS: &[&str] = &[
    "aggregateprogress",
    "progress",
    "worklog",
    "votes",
    "watches",
    "workratio",
    "statuscategorychangedate",
    "lastViewed",
    "timespent",
    "aggregatetimespent",
    "aggregatetimeestimate",
    "aggregatetimeoriginalestimate",
    "statusCategory",
    "issuerestriction",
    "watchers",
];

/// Hexagonal adapter for Jira REST API v3 with optional Confluence knowledge base.
pub struct JiraAdapter {
    agent: Agent,
    base_url: String,
    email: String,
    api_token: String,
    auth_header: String,
    use_system_certs: bool,
    link_types: LinkTypeMap,
    confluence: Option<confluence::ConfluenceClient>,
    capabilities: Capabilities,
    field_cache: Mutex<Option<Vec<JiraField>>>,
    priority_cache: Mutex<Option<Vec<String>>>,
}

impl JiraAdapter {
    /// Create a new Jira adapter with Basic Auth and Confluence enabled at `{base_url}/wiki`.
    pub fn new(base_url: &str, email: &str, api_token: &str) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        let use_system_certs = false;
        let confluence = Some(confluence::ConfluenceClient::new(
            &base_url,
            email,
            api_token,
            use_system_certs,
        ));
        let capabilities = build_capabilities(confluence.is_some());
        Self {
            agent: http::agent(use_system_certs),
            base_url,
            email: email.to_string(),
            api_token: api_token.to_string(),
            auth_header: basic_auth_header(email, api_token),
            use_system_certs,
            link_types: LinkTypeMap::new(LINK_TYPE_DEFAULTS, HashMap::new()),
            confluence,
            capabilities,
            field_cache: Mutex::new(None),
            priority_cache: Mutex::new(None),
        }
    }

    /// Configure whether to trust OS / `SSL_CERT_FILE` certificate roots.
    pub fn with_system_certs(mut self, use_system_certs: bool) -> Self {
        self.use_system_certs = use_system_certs;
        self.agent = http::agent(use_system_certs);
        if let Some(conf) = self.confluence.as_mut() {
            conf.rebuild_agent(use_system_certs);
        }
        self
    }

    /// Override canonical -> native Jira link type mappings.
    pub fn with_link_mappings(mut self, mappings: HashMap<String, String>) -> Self {
        self.link_types = LinkTypeMap::new(LINK_TYPE_DEFAULTS, mappings);
        self
    }

    /// Disable Confluence knowledge base integration (`as_knowledge()` returns `None`
    /// and `capabilities().knowledge_base` becomes `false`).
    pub fn without_confluence(mut self) -> Self {
        self.confluence = None;
        self.capabilities = build_capabilities(false);
        self
    }

    /// Point Confluence knowledge base calls to a custom base URL using the same credentials.
    pub fn with_confluence_url(mut self, confluence_base_url: &str) -> Self {
        self.confluence = Some(confluence::ConfluenceClient::new(
            confluence_base_url,
            &self.email,
            &self.api_token,
            self.use_system_certs,
        ));
        self.capabilities = build_capabilities(true);
        self
    }

    /// Configure Confluence with dedicated URL and credentials.
    pub fn with_confluence_credentials(
        mut self,
        confluence_base_url: &str,
        email: &str,
        api_token: &str,
    ) -> Self {
        self.confluence = Some(confluence::ConfluenceClient::new(
            confluence_base_url,
            email,
            api_token,
            self.use_system_certs,
        ));
        self.capabilities = build_capabilities(true);
        self
    }

    fn api_url(&self, path: &str) -> String {
        format!("{}/rest/api/3{path}", self.base_url)
    }

    fn authorized<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        request
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
    }

    fn call(&self, request: RequestBuilder<WithoutBody>) -> DomainResult<http::Response> {
        let response = self.authorized(request).call().map_err(map_ureq_err)?;
        http::check_response(response, jira_error_message)
    }

    fn send_json(
        &self,
        request: RequestBuilder<WithBody>,
        body: &impl Serialize,
    ) -> DomainResult<http::Response> {
        let response = self
            .authorized(request)
            .header("Content-Type", "application/json")
            .send_json(body)
            .map_err(map_ureq_err)?;
        http::check_response(response, jira_error_message)
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        read_json(self.call(self.agent.get(url))?)
    }

    fn get_raw_issue(&self, key: &str) -> DomainResult<JiraIssue> {
        self.get_json(&self.api_url(&format!("/issue/{key}?fields=*all")))
            .map_err(|err| match err {
                DomainError::Api { status: 404, .. } => DomainError::ItemNotFound(key.to_string()),
                other => other,
            })
    }

    fn get_fields_cached(&self) -> Vec<JiraField> {
        let mut cache = self.field_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref fields) = *cache {
            return fields.clone();
        }
        match self.get_json::<Vec<JiraField>>(&self.api_url("/field")) {
            Ok(fields) => {
                *cache = Some(fields.clone());
                fields
            }
            Err(_) => Vec::new(),
        }
    }

    fn get_priorities_cached(&self) -> Vec<String> {
        let mut cache = self
            .priority_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref priorities) = *cache {
            return priorities.clone();
        }
        match self.get_json::<Vec<JiraPriority>>(&self.api_url("/priority")) {
            Ok(list) => {
                let names: Vec<String> = list.into_iter().map(|p| p.name).collect();
                *cache = Some(names.clone());
                names
            }
            Err(_) => Vec::new(),
        }
    }

    fn list_transitions(&self, key: &str) -> DomainResult<Vec<JiraTransition>> {
        let resp: JiraTransitionsResponse =
            self.get_json(&self.api_url(&format!("/issue/{key}/transitions")))?;
        Ok(resp.transitions)
    }

    fn require_confluence(&self) -> DomainResult<&confluence::ConfluenceClient> {
        self.confluence.as_ref().ok_or_else(|| {
            DomainError::Unsupported(
                "Confluence knowledge base is not configured on this Jira adapter".to_string(),
            )
        })
    }

    fn issue_to_work_item(&self, j: JiraIssue, jira_fields: &[JiraField]) -> WorkItem {
        let body = j
            .fields
            .description
            .as_ref()
            .map(adf::adf_to_text)
            .filter(|s| !s.is_empty());
        let body_lossy = j.fields.description.as_ref().is_some_and(adf::adf_is_lossy);

        let stage = jira_status_to_stage(&j.fields.status);
        let status = WorkflowStatus {
            name: j.fields.status.name.clone(),
            stage,
        };

        let priority = j.fields.priority.map(|p| Priority {
            level: infer_priority_level(&p.name),
            name: p.name,
        });

        let assignees: Vec<ActorRef> = j
            .fields
            .assignee
            .into_iter()
            .map(jira_user_to_actor)
            .collect();

        let labels: Vec<LabelRef> = j
            .fields
            .labels
            .into_iter()
            .map(|name| LabelRef {
                id: Some(name.clone()),
                name,
                color: None,
                description: None,
            })
            .collect();

        let parent_key = j.fields.parent.map(|p| p.key);

        // Extract milestone from fixVersions (first version name) or sprint if present.
        let milestone = extract_milestone(&j.fields.extra);

        let mut attributes = BTreeMap::new();
        if let Some(reporter) = j.fields.reporter {
            attributes.insert(
                "Reporter".to_string(),
                AttributeValue::User(jira_user_to_actor(reporter)),
            );
        }
        if !j.fields.components.is_empty() {
            attributes.insert(
                "Components".to_string(),
                AttributeValue::MultiEnum(
                    j.fields.components.into_iter().map(|c| c.name).collect(),
                ),
            );
        }

        let id_to_name: HashMap<&str, &str> = jira_fields
            .iter()
            .map(|f| (f.id.as_str(), f.name.as_str()))
            .collect();
        let id_to_schema: HashMap<&str, &JiraFieldSchema> = jira_fields
            .iter()
            .filter_map(|f| f.schema.as_ref().map(|s| (f.id.as_str(), s)))
            .collect();

        let mut emitted_estimates: HashSet<&str> = HashSet::new();
        if let Some(Value::Object(obj)) = j.fields.extra.get("timetracking") {
            if let Some(orig) = obj.get("originalEstimate")
                && let Some(val) = jira_json_to_attribute(orig, None, true)
            {
                emitted_estimates.insert("Original Estimate");
                attributes.insert("Original Estimate".to_string(), val);
            }
            if let Some(rem) = obj.get("remainingEstimate")
                && let Some(val) = jira_json_to_attribute(rem, None, true)
            {
                emitted_estimates.insert("Remaining Estimate");
                attributes.insert("Remaining Estimate".to_string(), val);
            }
        }

        for (key, value) in &j.fields.extra {
            if value.is_null()
                || JIRA_NOISE_FIELDS
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(key))
                || key == "timetracking"
            {
                continue;
            }
            if key == "timeoriginalestimate" {
                if !emitted_estimates.contains("Original Estimate")
                    && let Some(val) = jira_json_to_attribute(value, None, false)
                {
                    emitted_estimates.insert("Original Estimate");
                    attributes.insert("Original Estimate".to_string(), val);
                }
                continue;
            }
            if key == "timeestimate" {
                if !emitted_estimates.contains("Remaining Estimate")
                    && let Some(val) = jira_json_to_attribute(value, None, false)
                {
                    emitted_estimates.insert("Remaining Estimate");
                    attributes.insert("Remaining Estimate".to_string(), val);
                }
                continue;
            }
            let name = id_to_name
                .get(key.as_str())
                .map(|n| (*n).to_string())
                .unwrap_or_else(|| key.clone());
            let schema = id_to_schema.get(key.as_str()).copied();
            if let Some(attr) = jira_json_to_attribute(value, schema, false) {
                attributes.insert(name, attr);
            }
        }

        let created_at = parse_jira_datetime(&j.fields.created).unwrap_or_else(Utc::now);
        let updated_at = parse_jira_datetime(&j.fields.updated).unwrap_or(created_at);
        let resolved_at = parse_jira_datetime(&j.fields.resolution_date);
        let url = Some(format!("{}/browse/{}", self.base_url, j.key));

        WorkItem {
            id: j.id,
            key: j.key,
            project: ProjectRef {
                id: j.fields.project.id,
                key: j.fields.project.key,
                name: j.fields.project.name,
            },
            kind: Some(j.fields.issuetype.name),
            milestone,
            title: j.fields.summary,
            body,
            body_lossy,
            status,
            priority,
            assignees,
            labels,
            parent_key,
            attributes,
            url,
            version: j.fields.updated,
            created_at,
            updated_at,
            resolved_at,
        }
    }
}

fn build_capabilities(has_confluence: bool) -> Capabilities {
    Capabilities {
        backend_kind: Cow::Borrowed("jira"),
        filter: FilterCaps {
            stages: true,
            statuses: true,
            priorities: true,
            kinds: true,
            assignee: true,
            labels: true,
            milestone: true,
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
        knowledge_base: has_confluence,
        knowledge_hierarchy: has_confluence,
        knowledge_comments: has_confluence,
        history: true,
        item_attachments: true,
        comment_attachments: false,
        atomic_batch: false,
        label_write: false,
        schema_ddl: false,
        optimistic_locking: false,
    }
}

// ============================================================================
// Port Implementations
// ============================================================================

impl Backend for JiraAdapter {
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
        self.confluence.as_ref().map(|_| self as &dyn KnowledgePort)
    }

    fn as_history(&self) -> Option<&dyn HistoryPort> {
        Some(self)
    }

    fn as_attachments(&self) -> Option<&dyn AttachmentPort> {
        Some(self)
    }
}

impl CorePort for JiraAdapter {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        let user: JiraUser = self.get_json(&self.api_url("/myself"))?;
        Ok(Some(jira_user_to_actor(user)))
    }

    fn web_url(&self, item_key: Option<&str>) -> DomainResult<String> {
        Ok(match item_key {
            Some(key) => format!("{}/browse/{key}", self.base_url),
            None => self.base_url.clone(),
        })
    }

    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        let projects: Vec<JiraProject> = self.get_json(&self.api_url("/project"))?;
        Ok(projects
            .into_iter()
            .map(|p| Project {
                id: p.id,
                key: p.key,
                name: p.name,
                description: p.description,
            })
            .collect())
    }

    fn get_project(&self, key_or_id: &str) -> DomainResult<Project> {
        let p: JiraProject = self
            .get_json(&self.api_url(&format!("/project/{key_or_id}")))
            .map_err(|err| match err {
                DomainError::Api { status: 404, .. } => {
                    DomainError::ProjectNotFound(key_or_id.to_string())
                }
                other => other,
            })?;
        Ok(Project {
            id: p.id,
            key: p.key,
            name: p.name,
            description: p.description,
        })
    }

    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        self.get_project(identifier).map(|p| p.key)
    }

    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema> {
        let mut states: Vec<StatusSchemaDef> = Vec::new();
        let mut kinds: Vec<KindSchemaDef> = Vec::new();

        if let Ok(groups) = self.get_json::<Vec<ProjectIssueTypeStatuses>>(
            &self.api_url(&format!("/project/{project_key}/statuses")),
        ) {
            let mut seen_status_ids = HashSet::new();
            let mut global_ord: i32 = 0;

            for group in groups {
                let mut kind_states = Vec::new();
                for (idx, st) in group.statuses.iter().enumerate() {
                    let stage = status_category_to_stage(
                        st.status_category.as_ref().map(|c| c.key.as_str()),
                        &st.name,
                    );
                    let def = StatusSchemaDef {
                        name: st.name.clone(),
                        stage,
                        ordinal: idx as i32,
                        is_default_for_stage: false,
                        allowed_from: None,
                        required_attributes: Vec::new(),
                    };
                    kind_states.push(def);

                    if seen_status_ids.insert(st.id.clone()) {
                        states.push(StatusSchemaDef {
                            name: st.name.clone(),
                            stage,
                            ordinal: global_ord,
                            is_default_for_stage: false,
                            allowed_from: None,
                            required_attributes: Vec::new(),
                        });
                        global_ord += 1;
                    }
                }
                mark_default_stage_statuses(&mut kind_states);
                kinds.push(KindSchemaDef {
                    name: group.name,
                    states_override: Some(kind_states),
                    required_fields: Vec::new(),
                    extra_fields: Vec::new(),
                });
            }
        }

        if states.is_empty() {
            states = vec![
                StatusSchemaDef {
                    name: "To Do".into(),
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "In Progress".into(),
                    stage: StageCategory::InProgress,
                    ordinal: 1,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "Done".into(),
                    stage: StageCategory::Done,
                    ordinal: 2,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
            ];
        } else {
            mark_default_stage_statuses(&mut states);
        }

        let priority_names = self.get_priorities_cached();
        let priorities: Vec<Priority> = if priority_names.is_empty() {
            ["Highest", "High", "Medium", "Low", "Lowest"]
                .into_iter()
                .map(|n| Priority {
                    name: n.to_string(),
                    level: infer_priority_level(n),
                })
                .collect()
        } else {
            priority_names
                .into_iter()
                .map(|n| Priority {
                    level: infer_priority_level(&n),
                    name: n,
                })
                .collect()
        };

        let mut fields: Vec<FieldSchemaDef> = Vec::new();
        let component_values: Vec<String> = self
            .get_json::<Vec<JiraComponent>>(
                &self.api_url(&format!("/project/{project_key}/components")),
            )
            .map(|c| c.into_iter().map(|comp| comp.name).collect())
            .unwrap_or_default();

        fields.push(FieldSchemaDef {
            id: "components".into(),
            name: "Components".into(),
            aliases: vec!["Component".into()],
            value_type: FieldValueType::MultiEnum,
            required_on_create: false,
            read_only_hint: None,
            values_exhaustive: !component_values.is_empty(),
            allowed_values: component_values,
        });
        fields.push(FieldSchemaDef {
            id: "timeoriginalestimate".into(),
            name: "Original Estimate".into(),
            aliases: vec![],
            value_type: FieldValueType::Period,
            required_on_create: false,
            read_only_hint: None,
            allowed_values: vec![],
            values_exhaustive: false,
        });
        fields.push(FieldSchemaDef {
            id: "timeestimate".into(),
            name: "Remaining Estimate".into(),
            aliases: vec![],
            value_type: FieldValueType::Period,
            required_on_create: false,
            read_only_hint: None,
            allowed_values: vec![],
            values_exhaustive: false,
        });
        fields.push(FieldSchemaDef {
            id: "timespent".into(),
            name: "Time Spent".into(),
            aliases: vec!["timetracking".into()],
            value_type: FieldValueType::Period,
            required_on_create: false,
            read_only_hint: Some(
                "Time Spent is read-only; log work instead or set 'Original Estimate' / 'Remaining Estimate'."
                    .into(),
            ),
            allowed_values: vec![],
            values_exhaustive: false,
        });

        for jf in self.get_fields_cached() {
            if !jf.custom {
                continue;
            }
            if fields
                .iter()
                .any(|existing| unicode_eq_ignore_case(&existing.name, &jf.name))
            {
                continue;
            }
            fields.push(FieldSchemaDef {
                id: jf.id,
                name: jf.name,
                aliases: vec![],
                value_type: jira_schema_to_value_type(jf.schema.as_ref()),
                required_on_create: false,
                read_only_hint: None,
                allowed_values: vec![],
                values_exhaustive: false,
            });
        }

        let assignable_users: Vec<ActorRef> = self
            .get_json::<Vec<JiraUser>>(&format!(
                "{}?project={}",
                self.api_url("/user/assignable/search"),
                urlencoding::encode(project_key)
            ))
            .map(|users| users.into_iter().map(jira_user_to_actor).collect())
            .unwrap_or_default();

        Ok(ProjectSchema {
            project_key: project_key.to_string(),
            is_project_independent: false,
            exhaustive_fields: false,
            status_field_name: "Status".to_string(),
            states,
            priorities,
            kinds,
            fields,
            assignable_users,
            server_templates: Vec::new(),
        })
    }

    fn list_labels(&self, _project_key: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        #[derive(Deserialize)]
        struct LabelResponse {
            #[serde(default)]
            values: Vec<String>,
        }
        let resp: LabelResponse = self.get_json(&self.api_url("/label"))?;
        Ok(resp
            .values
            .into_iter()
            .map(|name| LabelRef {
                id: Some(name.clone()),
                name,
                color: None,
                description: None,
            })
            .collect())
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        let raw = self.get_raw_issue(key)?;
        let fields = self.get_fields_cached();
        Ok(self.issue_to_work_item(raw, &fields))
    }

    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>> {
        let jql = match query {
            QueryInput::Filter(spec) => compile_filter_to_jql(spec)?,
            QueryInput::Native { query, project } => {
                let q = query.trim();
                match project.as_deref() {
                    Some(p) if !q.to_ascii_lowercase().contains("project") => {
                        if q.is_empty() {
                            format!("project = {}", jql_ident(p))
                        } else {
                            format!("project = {} AND ({q})", jql_ident(p))
                        }
                    }
                    _ => q.to_string(),
                }
            }
        };

        let max_results = if page.limit == 0 {
            50
        } else {
            page.limit.min(100)
        };
        let mut url = format!(
            "{}?jql={}&maxResults={max_results}&fields=*all",
            self.api_url("/search/jql"),
            urlencoding::encode(&jql),
        );
        if let Some(token) = page.cursor.as_deref() {
            url.push_str("&nextPageToken=");
            url.push_str(&urlencoding::encode(token));
        }

        let resp: JiraSearchResult = self.get_json(&url)?;
        let jira_fields = self.get_fields_cached();
        let next_cursor = if resp.is_last {
            None
        } else {
            resp.next_page_token
        };
        let items = resp
            .issues
            .into_iter()
            .map(|ji| self.issue_to_work_item(ji, &jira_fields))
            .collect();

        Ok(Page {
            items,
            next_cursor,
            total: None,
        })
    }

    fn count_items(&self, _query: &QueryInput) -> DomainResult<Option<u64>> {
        // Jira Cloud's `/rest/api/3/search/jql` does not report a total count.
        Ok(None)
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        let jira_fields = self.get_fields_cached();
        let mut fields = Map::new();
        fields.insert("project".into(), json!({ "key": cmd.project_key }));
        fields.insert("summary".into(), Value::String(cmd.title.clone()));
        fields.insert(
            "issuetype".into(),
            json!({ "name": cmd.kind.as_deref().unwrap_or("Task") }),
        );
        if let Some(ref body) = cmd.body {
            fields.insert("description".into(), adf::markdown_to_adf(body));
        }
        if let Some(ref priority) = cmd.priority {
            fields.insert("priority".into(), json!({ "name": priority }));
        }
        if let Some(assignee) = cmd.assignees.first() {
            fields.insert("assignee".into(), json!({ "accountId": assignee }));
        }
        if !cmd.labels.is_empty() {
            fields.insert("labels".into(), json!(cmd.labels));
        }
        if let Some(ref parent) = cmd.parent_key {
            fields.insert("parent".into(), json!({ "key": parent }));
        }
        if let Some(ref milestone) = cmd.milestone {
            fields.insert("fixVersions".into(), json!([{ "name": milestone }]));
        }

        for (attr_name, attr_val) in &cmd.attributes {
            insert_attribute_into_jira_fields(
                &mut fields,
                attr_name,
                Some(attr_val),
                &jira_fields,
            )?;
        }

        let response = self.send_json(
            self.agent.post(&self.api_url("/issue")),
            &json!({ "fields": fields }),
        )?;

        #[derive(Deserialize)]
        struct CreateResponse {
            key: String,
        }
        let created: CreateResponse = read_json(response)?;

        if let Some(ref target) = cmd.initial_status {
            return self.transition_item(
                &created.key,
                &TransitionRequest {
                    target: target.clone(),
                    transition_attributes: BTreeMap::new(),
                    comment: None,
                    expected_version: None,
                },
            );
        }

        let raw = self.get_raw_issue(&created.key)?;
        Ok(self.issue_to_work_item(raw, &jira_fields))
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        let jira_fields = self.get_fields_cached();
        if patch.is_empty() {
            let raw = self.get_raw_issue(key)?;
            return Ok(self.issue_to_work_item(raw, &jira_fields));
        }

        let needs_existing = matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. })
            || patch.expected_version.is_some();

        let existing = if needs_existing {
            let raw = self.get_raw_issue(key)?;
            if let Some(ref expected) = patch.expected_version
                && raw.fields.updated.as_deref() != Some(expected.as_str())
            {
                return Err(DomainError::Conflict(format!(
                    "work item '{key}' version mismatch (expected '{expected}', found '{}')",
                    raw.fields.updated.as_deref().unwrap_or("<none>")
                )));
            }
            Some(raw)
        } else {
            None
        };

        let mut fields = Map::new();
        if let Some(ref title) = patch.title {
            fields.insert("summary".into(), Value::String(title.clone()));
        }
        match &patch.body {
            Patch::Unchanged => {}
            Patch::Clear => {
                fields.insert("description".into(), Value::Null);
            }
            Patch::Set(BodyPatch::Replace(md)) => {
                fields.insert("description".into(), adf::markdown_to_adf(md));
            }
            Patch::Set(BodyPatch::Append(md)) => {
                let prev_adf = existing
                    .as_ref()
                    .and_then(|e| e.fields.description.as_ref());
                fields.insert(
                    "description".into(),
                    adf::append_markdown_to_adf(prev_adf, md),
                );
            }
        }
        match &patch.kind {
            Patch::Unchanged => {}
            Patch::Clear => {
                return Err(DomainError::InvalidInput(
                    "Jira cannot clear issue type; specify a valid issue type".to_string(),
                ));
            }
            Patch::Set(k) => {
                fields.insert("issuetype".into(), json!({ "name": k }));
            }
        }
        match &patch.milestone {
            Patch::Unchanged => {}
            Patch::Clear => {
                fields.insert("fixVersions".into(), Value::Array(Vec::new()));
            }
            Patch::Set(m) => {
                fields.insert("fixVersions".into(), json!([{ "name": m }]));
            }
        }
        match &patch.priority {
            Patch::Unchanged => {}
            Patch::Clear => {
                fields.insert("priority".into(), Value::Null);
            }
            Patch::Set(p) => {
                fields.insert("priority".into(), json!({ "name": p }));
            }
        }
        match &patch.assignees {
            Patch::Unchanged => {}
            Patch::Clear => {
                fields.insert("assignee".into(), Value::Null);
            }
            Patch::Set(list) => {
                if let Some(first) = list.first() {
                    fields.insert("assignee".into(), json!({ "accountId": first }));
                } else {
                    fields.insert("assignee".into(), Value::Null);
                }
            }
        }
        match &patch.labels {
            LabelPatch::Unchanged => {}
            LabelPatch::Replace(labels) => {
                fields.insert("labels".into(), json!(labels));
            }
            LabelPatch::Modify { add, remove } => {
                let mut current = existing
                    .as_ref()
                    .map(|e| e.fields.labels.clone())
                    .unwrap_or_default();
                current.retain(|existing_label| {
                    !remove
                        .iter()
                        .any(|r| unicode_eq_ignore_case(r, existing_label))
                });
                for label in add {
                    if !current.iter().any(|c| unicode_eq_ignore_case(c, label)) {
                        current.push(label.clone());
                    }
                }
                fields.insert("labels".into(), json!(current));
            }
        }
        match &patch.parent_key {
            Patch::Unchanged => {}
            Patch::Clear => {
                fields.insert("parent".into(), Value::Null);
            }
            Patch::Set(parent) => {
                fields.insert("parent".into(), json!({ "key": parent }));
            }
        }

        for (attr_name, attr_opt) in &patch.attributes {
            insert_attribute_into_jira_fields(
                &mut fields,
                attr_name,
                attr_opt.as_ref(),
                &jira_fields,
            )?;
        }

        if !fields.is_empty() {
            let url = self.api_url(&format!("/issue/{key}"));
            self.send_json(self.agent.put(&url), &json!({ "fields": fields }))?;
        }

        let updated = self.get_raw_issue(key)?;
        Ok(self.issue_to_work_item(updated, &jira_fields))
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let jira_fields = self.get_fields_cached();
        if let Some(ref expected) = req.expected_version {
            let current = self.get_raw_issue(key)?;
            if current.fields.updated.as_deref() != Some(expected.as_str()) {
                return Err(DomainError::Conflict(format!(
                    "work item '{key}' version mismatch (expected '{expected}', found '{}')",
                    current.fields.updated.as_deref().unwrap_or("<none>")
                )));
            }
        }

        let transitions = self.list_transitions(key)?;
        let transition_id = resolve_transition(&transitions, &req.target)?;

        let mut payload = Map::new();
        payload.insert("transition".into(), json!({ "id": transition_id }));

        if !req.transition_attributes.is_empty() {
            let mut fields = Map::new();
            for (name, val) in &req.transition_attributes {
                if unicode_eq_ignore_case(name, "resolution") {
                    if let Some(text) = val.display_text() {
                        fields.insert("resolution".into(), json!({ "name": text }));
                    }
                } else {
                    insert_attribute_into_jira_fields(&mut fields, name, Some(val), &jira_fields)?;
                }
            }
            if !fields.is_empty() {
                payload.insert("fields".into(), Value::Object(fields));
            }
        }

        if let Some(ref comment) = req.comment {
            payload.insert(
                "update".into(),
                json!({
                    "comment": [{
                        "add": {
                            "body": adf::markdown_to_adf(comment)
                        }
                    }]
                }),
            );
        }

        let url = self.api_url(&format!("/issue/{key}/transitions"));
        self.send_json(self.agent.post(&url), &Value::Object(payload))?;

        let updated = self.get_raw_issue(key)?;
        Ok(self.issue_to_work_item(updated, &jira_fields))
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let max_results = if page.limit == 0 { 100 } else { page.limit };
        let start_at = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let url = format!(
            "{}?startAt={start_at}&maxResults={max_results}",
            self.api_url(&format!("/issue/{key}/comment"))
        );
        let resp: JiraCommentsResponse = self.get_json(&url)?;
        let fetched = resp.comments.len();
        let next_cursor = if fetched > 0 && start_at + fetched < resp.total {
            Some((start_at + fetched).to_string())
        } else {
            None
        };
        let items = resp
            .comments
            .into_iter()
            .map(jira_comment_to_domain)
            .collect();
        Ok(Page {
            items,
            next_cursor,
            total: Some(resp.total as u64),
        })
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let url = self.api_url(&format!("/issue/{key}/comment"));
        let response = self.send_json(
            self.agent.post(&url),
            &json!({ "body": adf::markdown_to_adf(body) }),
        )?;
        let created: JiraComment = read_json(response)?;
        Ok(jira_comment_to_domain(created))
    }
}

impl DeletablePort for JiraAdapter {
    fn delete_item(&self, key: &str) -> DomainResult<()> {
        let url = self.api_url(&format!("/issue/{key}"));
        self.call(self.agent.delete(&url))?;
        Ok(())
    }
}

impl GraphPort for JiraAdapter {
    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct LinkTypesResponse {
            issue_link_types: Vec<JiraIssueLinkType>,
        }
        let resp: LinkTypesResponse = self.get_json(&self.api_url("/issueLinkType"))?;
        Ok(resp
            .issue_link_types
            .into_iter()
            .map(|lt| LinkTypeDef {
                id: lt.id.unwrap_or_default(),
                name: lt.name,
                outward: lt.outward,
                inward: lt.inward,
                directed: true,
            })
            .collect())
    }

    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>> {
        let issue = self.get_raw_issue(key)?;
        let mut relations = Vec::new();
        for link in issue.fields.issuelinks {
            let link_id = link.id.unwrap_or_default();
            let native_name = link.link_type.name.clone();
            if let Some(outward) = link.outward_issue {
                relations.push(Relation {
                    id: link_id.clone(),
                    kind: infer_relation_kind(&native_name, true),
                    direction: Some("outward".to_string()),
                    target_key: outward.key,
                    target_id: Some(outward.id),
                    target_title: outward.fields.and_then(|f| f.summary),
                    native_type: Some(native_name.clone()),
                });
            }
            if let Some(inward) = link.inward_issue {
                relations.push(Relation {
                    id: link_id,
                    kind: infer_relation_kind(&native_name, false),
                    direction: Some("inward".to_string()),
                    target_key: inward.key,
                    target_id: Some(inward.id),
                    target_title: inward.fields.and_then(|f| f.summary),
                    native_type: Some(native_name),
                });
            }
        }
        Ok(relations)
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        match kind {
            RelationKind::ParentOf => {
                // `from` is parent of `to` -> set `to.parent = from`
                let url = self.api_url(&format!("/issue/{to}"));
                self.send_json(
                    self.agent.put(&url),
                    &json!({ "fields": { "parent": { "key": from } } }),
                )?;
                Ok(())
            }
            RelationKind::ChildOf => {
                // `from` is child of `to` -> set `from.parent = to`
                let url = self.api_url(&format!("/issue/{from}"));
                self.send_json(
                    self.agent.put(&url),
                    &json!({ "fields": { "parent": { "key": to } } }),
                )?;
                Ok(())
            }
            _ => {
                let jira_link_type = self.link_types.resolve(kind.as_str());
                let (outward, inward) = match kind {
                    RelationKind::BlockedBy | RelationKind::DuplicatedBy => (to, from),
                    _ => (from, to),
                };
                self.send_json(
                    self.agent.post(&self.api_url("/issueLink")),
                    &json!({
                        "type": { "name": jira_link_type },
                        "outwardIssue": { "key": outward },
                        "inwardIssue": { "key": inward },
                    }),
                )?;
                Ok(())
            }
        }
    }

    fn remove_relation(&self, _from: &str, relation_id: &str) -> DomainResult<()> {
        let url = self.api_url(&format!("/issueLink/{relation_id}"));
        self.call(self.agent.delete(&url))?;
        Ok(())
    }
}

impl KnowledgePort for JiraAdapter {
    fn get_doc(&self, key: &str) -> DomainResult<Document> {
        self.require_confluence()?.get_doc(key)
    }

    fn list_docs(&self, project_key: Option<&str>, page: PageReq) -> DomainResult<Page<Document>> {
        self.require_confluence()?.list_docs(project_key, page)
    }

    fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>> {
        self.require_confluence()?.search_docs(query, page)
    }

    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        self.require_confluence()?.create_doc(cmd)
    }

    fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        self.require_confluence()?.patch_doc(key, patch)
    }

    fn delete_doc(&self, key: &str) -> DomainResult<()> {
        self.require_confluence()?.delete_doc(key)
    }

    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        self.require_confluence()?.list_child_docs(parent_key)
    }

    fn move_doc(&self, key: &str, new_parent_key: Option<&str>) -> DomainResult<Document> {
        self.require_confluence()?.move_doc(key, new_parent_key)
    }

    fn list_doc_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        self.require_confluence()?.list_doc_comments(key, page)
    }

    fn add_doc_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        self.require_confluence()?.add_doc_comment(key, body)
    }
}

impl HistoryPort for JiraAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        const PAGE_SIZE: usize = 100;
        let mut start_at = 0;
        let entries = fetch_pages_to_end(&format!("issue '{key}' changelog"), || {
            let url = format!(
                "{}?startAt={start_at}&maxResults={PAGE_SIZE}",
                self.api_url(&format!("/issue/{key}/changelog"))
            );
            let page: JiraChangelogPage = self.get_json(&url)?;
            let fetched = page.values.len();
            start_at += fetched;
            let last = page.is_last || fetched == 0 || (page.total > 0 && start_at >= page.total);
            Ok(RawPage {
                items: page.values,
                last,
            })
        })?;

        let mut events = Vec::new();
        for entry in entries {
            let Some(at) = parse_jira_datetime(&entry.created) else {
                continue;
            };
            let author = entry.author.map(jira_user_to_actor);
            for item in entry.items {
                events.push(HistoryEvent {
                    at,
                    author: author.clone(),
                    field: canonical_field_name(&item.field),
                    from: item.from_string,
                    to: item.to_string,
                });
            }
        }
        events.sort_by(|a, b| b.at.cmp(&a.at));
        Ok(events)
    }
}

impl AttachmentPort for JiraAdapter {
    fn list_item_attachments(&self, key: &str) -> DomainResult<Vec<Attachment>> {
        let issue = self.get_raw_issue(key)?;
        Ok(issue
            .fields
            .attachment
            .into_iter()
            .map(jira_attachment_to_domain)
            .collect())
    }

    fn upload_item_attachments(
        &self,
        key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        if upload.comment.is_some() {
            return Err(DomainError::InvalidInput(
                "Jira issue attachment upload does not support --comment".to_string(),
            ));
        }
        let url = self.api_url(&format!("/issue/{key}/attachments"));
        let form = http::file_form("file", &upload.files)?;
        let response = self
            .authorized(self.agent.post(&url))
            .header("X-Atlassian-Token", "no-check")
            .send(form)
            .map_err(map_ureq_err)?;
        let uploaded: Vec<JiraAttachment> =
            read_json(http::check_response(response, jira_error_message)?)?;
        Ok(uploaded
            .into_iter()
            .map(jira_attachment_to_domain)
            .collect())
    }

    fn add_comment_with_attachments(
        &self,
        _key: &str,
        _body: &str,
        _upload: &AttachmentUpload,
    ) -> DomainResult<Comment> {
        Err(DomainError::Unsupported(
            "Jira does not support uploading attachments directly to issue comments".to_string(),
        ))
    }

    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        self.require_confluence()?.list_doc_attachments(doc_key)
    }

    fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        self.require_confluence()?
            .upload_doc_attachments(doc_key, upload)
    }
}

// ============================================================================
// Filter Compilation (FilterSpec -> JQL) & Helpers
// ============================================================================

/// Compile a portable [`FilterSpec`] into a JQL query string.
pub(crate) fn compile_filter_to_jql(spec: &FilterSpec) -> DomainResult<String> {
    if spec.is_ready.is_some() {
        return Err(DomainError::UnsupportedFilter(
            "Jira does not natively support 'is_ready' dependency-DAG filtering".to_string(),
        ));
    }

    let mut clauses: Vec<String> = Vec::new();

    if let Some(ref project) = spec.project {
        clauses.push(format!("project = {}", jql_ident(project)));
    }

    if !spec.stages_in.is_empty() {
        let cats = stages_to_jql_categories(&spec.stages_in);
        if cats.len() == 1 {
            clauses.push(format!("statusCategory = {}", jql_string(cats[0])));
        } else if !cats.is_empty() {
            let list: Vec<String> = cats.into_iter().map(jql_string).collect();
            clauses.push(format!("statusCategory IN ({})", list.join(", ")));
        }
    }

    if !spec.stages_not_in.is_empty() {
        let cats = stages_to_jql_categories(&spec.stages_not_in);
        if cats.len() == 1 {
            clauses.push(format!("statusCategory != {}", jql_string(cats[0])));
        } else if !cats.is_empty() {
            let list: Vec<String> = cats.into_iter().map(jql_string).collect();
            clauses.push(format!("statusCategory NOT IN ({})", list.join(", ")));
        }
    }

    if !spec.statuses_in.is_empty() {
        if spec.statuses_in.len() == 1 {
            clauses.push(format!("status = {}", jql_string(&spec.statuses_in[0])));
        } else {
            let list: Vec<String> = spec.statuses_in.iter().map(|s| jql_string(s)).collect();
            clauses.push(format!("status IN ({})", list.join(", ")));
        }
    }

    if !spec.priorities_in.is_empty() {
        let mut names = Vec::new();
        for level in &spec.priorities_in {
            for &name in priority_level_to_jira_names(*level) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        if !names.is_empty() {
            let list: Vec<String> = names.into_iter().map(jql_string).collect();
            clauses.push(format!("priority IN ({})", list.join(", ")));
        }
    }

    if !spec.kinds_in.is_empty() {
        if spec.kinds_in.len() == 1 {
            clauses.push(format!("issuetype = {}", jql_string(&spec.kinds_in[0])));
        } else {
            let list: Vec<String> = spec.kinds_in.iter().map(|k| jql_string(k)).collect();
            clauses.push(format!("issuetype IN ({})", list.join(", ")));
        }
    }

    if let Some(ref assignee) = spec.assignee {
        match assignee {
            AssigneeFilter::Me => clauses.push("assignee = currentUser()".to_string()),
            AssigneeFilter::Unassigned => clauses.push("assignee IS EMPTY".to_string()),
            AssigneeFilter::User(u) => clauses.push(format!("assignee = {}", jql_string(u))),
        }
    }

    for label in &spec.labels_all {
        clauses.push(format!("labels = {}", jql_string(label)));
    }

    if !spec.labels_any.is_empty() {
        let list: Vec<String> = spec.labels_any.iter().map(|l| jql_string(l)).collect();
        clauses.push(format!("labels IN ({})", list.join(", ")));
    }

    if let Some(ref milestone) = spec.milestone {
        clauses.push(format!("fixVersion = {}", jql_string(milestone)));
    }

    if let Some(ref parent) = spec.parent_key {
        clauses.push(format!("parent = {}", jql_ident(parent)));
    }

    if let Some(ref text) = spec.text {
        clauses.push(format!("text ~ {}", jql_string(text)));
    }

    if let Some(since) = spec.updated_since {
        clauses.push(format!(
            "updated >= {}",
            jql_string(&since.format("%Y-%m-%d %H:%M").to_string())
        ));
    }

    let mut jql = clauses.join(" AND ");
    if let Some(sort) = spec.sort {
        let order = match sort {
            SortOrder::UpdatedDesc => "ORDER BY updated DESC",
            SortOrder::CreatedDesc => "ORDER BY created DESC",
            SortOrder::PriorityDesc => "ORDER BY priority DESC",
        };
        if !jql.is_empty() {
            jql.push(' ');
        }
        jql.push_str(order);
    }

    Ok(jql)
}

fn stages_to_jql_categories(stages: &[StageCategory]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for stage in stages {
        let cat = match stage {
            StageCategory::Triage | StageCategory::Todo => "To Do",
            StageCategory::InProgress | StageCategory::Blocked | StageCategory::Review => {
                "In Progress"
            }
            StageCategory::Done | StageCategory::Canceled => "Done",
        };
        if !out.contains(&cat) {
            out.push(cat);
        }
    }
    out
}

fn priority_level_to_jira_names(level: PriorityLevel) -> &'static [&'static str] {
    match level {
        PriorityLevel::Urgent => &["Highest", "Blocker", "Critical"],
        PriorityLevel::High => &["High", "Major"],
        PriorityLevel::Normal => &["Medium", "Normal"],
        PriorityLevel::Low => &["Low", "Minor"],
        PriorityLevel::None => &["Lowest", "Trivial"],
    }
}

fn jql_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn jql_ident(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        value.to_string()
    } else {
        jql_string(value)
    }
}

fn resolve_transition(
    transitions: &[JiraTransition],
    target: &TransitionTarget,
) -> DomainResult<String> {
    match target {
        TransitionTarget::StatusName(name) => {
            let trimmed = name.trim();
            if let Some(t) = transitions
                .iter()
                .find(|t| unicode_eq_ignore_case(&t.to.name, trimmed))
            {
                return Ok(t.id.clone());
            }
            if let Some(t) = transitions
                .iter()
                .find(|t| unicode_eq_ignore_case(&t.name, trimmed))
            {
                return Ok(t.id.clone());
            }
            let available: Vec<String> = transitions.iter().map(|t| t.to.name.clone()).collect();
            Err(DomainError::InvalidInput(format!(
                "status '{}' is not reachable. available: [{}]",
                name,
                available.join(", ")
            )))
        }
        TransitionTarget::Stage { stage } => {
            let matches: Vec<&JiraTransition> = transitions
                .iter()
                .filter(|t| {
                    status_category_to_stage(
                        t.to.status_category.as_ref().map(|c| c.key.as_str()),
                        &t.to.name,
                    ) == *stage
                })
                .collect();

            if let Some(preferred) = preferred_stage_name(*stage)
                && let Some(t) = matches
                    .iter()
                    .find(|t| unicode_eq_ignore_case(&t.to.name, preferred))
            {
                return Ok(t.id.clone());
            }
            if let Some(first) = matches.first() {
                return Ok(first.id.clone());
            }
            let available: Vec<String> = transitions.iter().map(|t| t.to.name.clone()).collect();
            Err(DomainError::InvalidInput(format!(
                "no transition to stage '{stage}' is reachable from current status. available: [{}]",
                available.join(", ")
            )))
        }
    }
}

fn preferred_stage_name(stage: StageCategory) -> Option<&'static str> {
    match stage {
        StageCategory::Todo => Some("To Do"),
        StageCategory::InProgress => Some("In Progress"),
        StageCategory::Done => Some("Done"),
        StageCategory::Review => Some("In Review"),
        StageCategory::Blocked => Some("Blocked"),
        StageCategory::Canceled => Some("Canceled"),
        StageCategory::Triage => Some("Triage"),
    }
}

fn mark_default_stage_statuses(states: &mut [StatusSchemaDef]) {
    for stage in StageCategory::ALL {
        let mut chosen: Option<usize> = None;
        if let Some(pref) = preferred_stage_name(stage) {
            chosen = states
                .iter()
                .position(|s| s.stage == stage && unicode_eq_ignore_case(&s.name, pref));
        }
        if chosen.is_none() {
            chosen = states
                .iter()
                .enumerate()
                .filter(|(_, s)| s.stage == stage)
                .min_by_key(|(_, s)| s.ordinal)
                .map(|(idx, _)| idx);
        }
        if let Some(idx) = chosen {
            states[idx].is_default_for_stage = true;
        }
    }
}

fn jira_status_to_stage(status: &JiraStatus) -> StageCategory {
    status_category_to_stage(
        status.status_category.as_ref().map(|c| c.key.as_str()),
        &status.name,
    )
}

fn status_category_to_stage(category_key: Option<&str>, status_name: &str) -> StageCategory {
    let lower = status_name.to_ascii_lowercase();
    match category_key.map(|k| k.to_ascii_lowercase()).as_deref() {
        Some("done") => {
            if lower.contains("cancel")
                || lower.contains("won't")
                || lower.contains("wont")
                || lower.contains("declined")
                || lower.contains("rejected")
            {
                StageCategory::Canceled
            } else {
                StageCategory::Done
            }
        }
        Some("indeterminate") => {
            if lower.contains("block") || lower.contains("hold") {
                StageCategory::Blocked
            } else if lower.contains("review") || lower.contains("qa") {
                StageCategory::Review
            } else {
                StageCategory::InProgress
            }
        }
        Some("new") => {
            if lower.contains("triage") {
                StageCategory::Triage
            } else {
                StageCategory::Todo
            }
        }
        _ => {
            if lower.contains("done") || lower.contains("closed") || lower.contains("resolved") {
                StageCategory::Done
            } else if lower.contains("cancel") {
                StageCategory::Canceled
            } else if lower.contains("progress") || lower.contains("active") {
                StageCategory::InProgress
            } else if lower.contains("review") {
                StageCategory::Review
            } else if lower.contains("block") {
                StageCategory::Blocked
            } else {
                StageCategory::Todo
            }
        }
    }
}

fn infer_priority_level(name: &str) -> PriorityLevel {
    match name.trim().to_ascii_lowercase().as_str() {
        "highest" | "blocker" | "critical" | "urgent" | "p0" | "show-stopper" => {
            PriorityLevel::Urgent
        }
        "high" | "major" | "p1" => PriorityLevel::High,
        "medium" | "normal" | "p2" => PriorityLevel::Normal,
        "low" | "minor" | "p3" => PriorityLevel::Low,
        "lowest" | "trivial" | "none" | "p4" => PriorityLevel::None,
        _ => PriorityLevel::Normal,
    }
}

fn infer_relation_kind(native_name: &str, outward: bool) -> RelationKind {
    let lower = native_name.trim().to_ascii_lowercase();
    if lower.contains("block") || lower.contains("depend") {
        if outward {
            RelationKind::Blocks
        } else {
            RelationKind::BlockedBy
        }
    } else if lower.contains("duplicate") {
        if outward {
            RelationKind::Duplicates
        } else {
            RelationKind::DuplicatedBy
        }
    } else if lower.contains("subtask") || lower.contains("parent") {
        if outward {
            RelationKind::ParentOf
        } else {
            RelationKind::ChildOf
        }
    } else if lower.contains("relate") {
        RelationKind::RelatesTo
    } else {
        RelationKind::Custom(native_name.to_string())
    }
}

fn jira_schema_to_value_type(schema: Option<&JiraFieldSchema>) -> FieldValueType {
    match schema.map(|s| s.field_type.as_str()) {
        Some("number") => FieldValueType::Number,
        Some("date") | Some("datetime") => FieldValueType::Date,
        Some("user") => FieldValueType::User,
        Some("option") => FieldValueType::SingleEnum,
        Some("array") => FieldValueType::MultiEnum,
        Some("timetracking") => FieldValueType::Period,
        _ => FieldValueType::Text,
    }
}

fn extract_milestone(extra: &HashMap<String, Value>) -> Option<String> {
    if let Some(Value::Array(versions)) = extra.get("fixVersions")
        && let Some(name) = versions
            .first()
            .and_then(|v| v.get("name"))
            .and_then(Value::as_str)
    {
        return Some(name.to_string());
    }
    if let Some(Value::Object(sprint)) = extra.get("sprint")
        && let Some(name) = sprint.get("name").and_then(Value::as_str)
    {
        return Some(name.to_string());
    }
    None
}

fn jira_json_to_attribute(
    value: &Value,
    schema: Option<&JiraFieldSchema>,
    as_period: bool,
) -> Option<AttributeValue> {
    if value.is_null() {
        return None;
    }

    if let Value::Object(obj) = value
        && obj.get("type").and_then(Value::as_str) == Some("doc")
    {
        let txt = adf::adf_to_text(value);
        return if txt.is_empty() {
            Some(AttributeValue::Json(value.clone()))
        } else {
            Some(AttributeValue::Text(txt))
        };
    }

    if as_period && let Value::String(s) = value {
        return Some(AttributeValue::Period(s.clone()));
    }

    match (schema.map(|s| s.field_type.as_str()), value) {
        (Some("number"), Value::Number(n)) => Some(AttributeValue::Number(n.clone())),
        (Some("date"), Value::String(s)) => NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map(AttributeValue::Date)
            .ok()
            .or_else(|| Some(AttributeValue::Text(s.clone()))),
        (Some("string"), Value::String(s)) => Some(AttributeValue::Text(s.clone())),
        (Some("option"), Value::Object(obj)) => obj
            .get("value")
            .and_then(Value::as_str)
            .map(|v| AttributeValue::Enum(v.to_string())),
        (Some("user"), Value::Object(obj)) => Some(AttributeValue::User(ActorRef {
            id: obj
                .get("accountId")
                .and_then(Value::as_str)
                .map(String::from),
            handle: obj
                .get("accountId")
                .or_else(|| obj.get("displayName"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            name: obj
                .get("displayName")
                .and_then(Value::as_str)
                .map(String::from),
        })),
        (Some("array"), Value::Array(arr)) => convert_jira_array_attribute(arr),

        (None, Value::Number(n)) => Some(AttributeValue::Number(n.clone())),
        (None, Value::String(s)) => Some(AttributeValue::Text(s.clone())),
        (None, Value::Bool(b)) => Some(AttributeValue::Bool(*b)),
        (None, Value::Object(obj)) => {
            if let Some(v) = obj.get("value").and_then(Value::as_str) {
                Some(AttributeValue::Enum(v.to_string()))
            } else if let Some(dn) = obj.get("displayName").and_then(Value::as_str) {
                let id = obj
                    .get("accountId")
                    .and_then(Value::as_str)
                    .map(String::from);
                Some(AttributeValue::User(ActorRef {
                    handle: id.clone().unwrap_or_else(|| dn.to_string()),
                    id,
                    name: Some(dn.to_string()),
                }))
            } else if let Some(n) = obj.get("name").and_then(Value::as_str) {
                Some(AttributeValue::Enum(n.to_string()))
            } else {
                Some(AttributeValue::Json(value.clone()))
            }
        }
        (None, Value::Array(arr)) => convert_jira_array_attribute(arr),
        _ => Some(AttributeValue::Json(value.clone())),
    }
}

fn convert_jira_array_attribute(arr: &[Value]) -> Option<AttributeValue> {
    if arr.is_empty() {
        return None;
    }
    const DISPLAY_KEYS: &[&str] = &["value", "name", "displayName", "id", "self"];
    let has_rich_object = arr.iter().any(|item| match item {
        Value::Object(obj) => {
            obj.len() > 1 || obj.keys().any(|k| !DISPLAY_KEYS.contains(&k.as_str()))
        }
        _ => false,
    });
    if has_rich_object {
        return Some(AttributeValue::Json(Value::Array(arr.to_vec())));
    }

    let values: Vec<String> = arr
        .iter()
        .filter_map(|item| match item {
            Value::String(s) => Some(s.clone()),
            Value::Object(obj) => obj
                .get("value")
                .and_then(Value::as_str)
                .or_else(|| obj.get("name").and_then(Value::as_str))
                .or_else(|| obj.get("displayName").and_then(Value::as_str))
                .map(String::from),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect();

    (!values.is_empty()).then_some(AttributeValue::MultiEnum(values))
}

fn insert_attribute_into_jira_fields(
    fields: &mut Map<String, Value>,
    attr_name: &str,
    attr_val: Option<&AttributeValue>,
    jira_fields: &[JiraField],
) -> DomainResult<()> {
    // Check read-only time tracking fields first
    if unicode_eq_ignore_case(attr_name, "timespent")
        || unicode_eq_ignore_case(attr_name, "time spent")
        || unicode_eq_ignore_case(attr_name, "timetracking")
    {
        return Err(DomainError::InvalidInput(
            "Time Spent and Time Tracking are read-only via attributes; set 'Original Estimate' or 'Remaining Estimate' instead."
                .to_string(),
        ));
    }

    if unicode_eq_ignore_case(attr_name, "original estimate")
        || unicode_eq_ignore_case(attr_name, "timeoriginalestimate")
    {
        let entry = fields
            .entry("timetracking".to_string())
            .or_insert_with(|| json!({}));
        if let Some(map) = entry.as_object_mut() {
            let v = attr_val
                .and_then(AttributeValue::display_text)
                .map(Value::String)
                .unwrap_or(Value::Null);
            map.insert("originalEstimate".into(), v);
        }
        return Ok(());
    }

    if unicode_eq_ignore_case(attr_name, "remaining estimate")
        || unicode_eq_ignore_case(attr_name, "timeestimate")
    {
        let entry = fields
            .entry("timetracking".to_string())
            .or_insert_with(|| json!({}));
        if let Some(map) = entry.as_object_mut() {
            let v = attr_val
                .and_then(AttributeValue::display_text)
                .map(Value::String)
                .unwrap_or(Value::Null);
            map.insert("remainingEstimate".into(), v);
        }
        return Ok(());
    }

    if unicode_eq_ignore_case(attr_name, "components")
        || unicode_eq_ignore_case(attr_name, "component")
    {
        let value = match attr_val {
            None => Value::Array(Vec::new()),
            Some(AttributeValue::MultiEnum(items)) => {
                Value::Array(items.iter().map(|name| json!({ "name": name })).collect())
            }
            Some(AttributeValue::Enum(s) | AttributeValue::Text(s)) => {
                Value::Array(vec![json!({ "name": s })])
            }
            Some(other) => attribute_value_to_jira_json("components", other, None),
        };
        fields.insert("components".to_string(), value);
        return Ok(());
    }

    // Resolve against instance field metadata by name or exact ID.
    let (field_id, schema) = jira_fields
        .iter()
        .find(|f| unicode_eq_ignore_case(&f.name, attr_name) || f.id == attr_name)
        .map(|f| (f.id.as_str(), f.schema.as_ref()))
        .unwrap_or((attr_name, None));

    let value = match attr_val {
        None => match schema.map(|s| s.field_type.as_str()) {
            Some("array") => Value::Array(Vec::new()),
            _ => Value::Null,
        },
        Some(v) => attribute_value_to_jira_json(field_id, v, schema),
    };
    fields.insert(field_id.to_string(), value);
    Ok(())
}

fn attribute_value_to_jira_json(
    _field_id: &str,
    value: &AttributeValue,
    schema: Option<&JiraFieldSchema>,
) -> Value {
    match value {
        AttributeValue::Number(n) => Value::Number(n.clone()),
        AttributeValue::Bool(b) => Value::Bool(*b),
        AttributeValue::Date(d) => Value::String(d.format("%Y-%m-%d").to_string()),
        AttributeValue::Period(p) => Value::String(p.clone()),
        AttributeValue::User(u) => json!({ "accountId": u.id.as_deref().unwrap_or(&u.handle) }),
        AttributeValue::Json(raw) => raw.clone(),
        AttributeValue::Enum(s) | AttributeValue::Text(s) => {
            match schema.map(|sc| sc.field_type.as_str()) {
                Some("option") => json!({ "value": s }),
                Some("user") => json!({ "accountId": s }),
                Some("array") => {
                    let item_ty = schema.and_then(|sc| sc.items.as_deref());
                    let items: Vec<Value> = s
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(|v| format_array_item(v, item_ty))
                        .collect();
                    Value::Array(items)
                }
                _ => Value::String(s.clone()),
            }
        }
        AttributeValue::MultiEnum(items) => {
            let item_ty = schema.and_then(|sc| sc.items.as_deref());
            Value::Array(
                items
                    .iter()
                    .map(|v| format_array_item(v, item_ty))
                    .collect(),
            )
        }
    }
}

fn format_array_item(val: &str, item_type: Option<&str>) -> Value {
    match item_type {
        Some("option") => json!({ "value": val }),
        Some("group") | Some("component") | Some("version") => json!({ "name": val }),
        Some("user") => json!({ "accountId": val }),
        _ => Value::String(val.to_string()),
    }
}

fn jira_user_to_actor(u: JiraUser) -> ActorRef {
    let handle = u
        .account_id
        .clone()
        .or_else(|| u.email_address.clone())
        .or_else(|| u.display_name.clone())
        .unwrap_or_else(|| "unknown".to_string());
    ActorRef {
        id: u.account_id,
        handle,
        name: u.display_name,
    }
}

fn jira_comment_to_domain(c: JiraComment) -> Comment {
    Comment {
        id: c.id,
        body: adf::adf_to_text(&c.body),
        author: c.author.map(jira_user_to_actor),
        created_at: parse_jira_datetime(&c.created),
    }
}

fn jira_attachment_to_domain(att: JiraAttachment) -> Attachment {
    Attachment {
        id: att.id,
        name: att.filename,
        size: att.size,
        mime_type: att.mime_type,
        url: att.content,
        created_at: parse_jira_datetime(&att.created),
        author: att.author.map(jira_user_to_actor),
        comment_id: None,
        markdown: None,
    }
}

pub(crate) fn parse_jira_datetime(dt: &Option<String>) -> Option<DateTime<Utc>> {
    dt.as_ref().and_then(|s| {
        DateTime::parse_from_rfc3339(s)
            .or_else(|_| DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z"))
            .ok()
            .map(|d| d.with_timezone(&Utc))
    })
}

fn jira_error_message(json: &Value) -> Option<String> {
    let mut messages = Vec::new();
    if let Some(errors) = json.get("errorMessages").and_then(Value::as_array) {
        for e in errors {
            if let Some(s) = e.as_str() {
                messages.push(s.to_string());
            }
        }
    }
    if let Some(errors) = json.get("errors").and_then(Value::as_object) {
        for (field, msg) in errors {
            if let Some(s) = msg.as_str() {
                messages.push(format!("{field}: {s}"));
            }
        }
    }
    (!messages.is_empty()).then(|| messages.join("; "))
}

pub(crate) fn basic_auth_header(email: &str, api_token: &str) -> String {
    let credentials = format!("{}:{}", email.trim(), api_token.trim());
    format!("Basic {}", base64_encode(credentials.as_bytes()))
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        result.push(ALPHABET[b0 >> 2] as char);
        result.push(ALPHABET[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            result.push(ALPHABET[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(ALPHABET[b2 & 0x3f] as char);
        } else {
            result.push('=');
        }
    }
    result
}

// ============================================================================
// Private Jira Wire Models
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraIssue {
    id: String,
    key: String,
    fields: JiraIssueFields,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraIssueFields {
    summary: String,
    description: Option<Value>,
    status: JiraStatus,
    priority: Option<JiraPriority>,
    issuetype: JiraIssueType,
    project: JiraProjectRef,
    assignee: Option<JiraUser>,
    reporter: Option<JiraUser>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    components: Vec<JiraComponent>,
    created: Option<String>,
    updated: Option<String>,
    #[serde(rename = "resolutiondate", default)]
    resolution_date: Option<String>,
    parent: Option<JiraIssueRef>,
    #[serde(default)]
    issuelinks: Vec<JiraIssueLink>,
    #[serde(default)]
    attachment: Vec<JiraAttachment>,
    #[serde(flatten)]
    extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraAttachment {
    id: String,
    filename: String,
    #[serde(default)]
    size: i64,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    created: Option<String>,
    #[serde(default)]
    author: Option<JiraUser>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraIssueRef {
    id: String,
    key: String,
    fields: Option<JiraIssueRefFields>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraIssueRefFields {
    summary: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraStatus {
    name: String,
    status_category: Option<JiraStatusCategory>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraStatusCategory {
    key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraPriority {
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraComponent {
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraIssueType {
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraIssueLink {
    id: Option<String>,
    #[serde(rename = "type")]
    link_type: JiraIssueLinkType,
    inward_issue: Option<JiraIssueRef>,
    outward_issue: Option<JiraIssueRef>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraIssueLinkType {
    id: Option<String>,
    name: String,
    inward: Option<String>,
    outward: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraSearchResult {
    #[serde(default)]
    issues: Vec<JiraIssue>,
    #[serde(default)]
    next_page_token: Option<String>,
    #[serde(default)]
    is_last: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraProject {
    id: String,
    key: String,
    name: String,
    description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraProjectRef {
    id: String,
    key: String,
    name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraUser {
    account_id: Option<String>,
    display_name: Option<String>,
    email_address: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraField {
    id: String,
    name: String,
    #[serde(default)]
    custom: bool,
    schema: Option<JiraFieldSchema>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraFieldSchema {
    #[serde(rename = "type")]
    field_type: String,
    items: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraComment {
    id: String,
    body: Value,
    author: Option<JiraUser>,
    created: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraCommentsResponse {
    comments: Vec<JiraComment>,
    #[serde(default)]
    total: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraChangelogPage {
    #[serde(default)]
    total: usize,
    #[serde(default)]
    is_last: bool,
    #[serde(default)]
    values: Vec<JiraChangelogEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraChangelogEntry {
    author: Option<JiraUser>,
    created: Option<String>,
    #[serde(default)]
    items: Vec<JiraChangelogItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraChangelogItem {
    #[serde(default)]
    field: String,
    from_string: Option<String>,
    to_string: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JiraTransitionsResponse {
    transitions: Vec<JiraTransition>,
}

#[derive(Debug, Deserialize)]
struct JiraTransition {
    id: String,
    name: String,
    to: JiraTransitionTarget,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JiraTransitionTarget {
    name: String,
    #[serde(default)]
    status_category: Option<JiraStatusCategory>,
}

#[derive(Debug, Deserialize)]
struct ProjectIssueTypeStatuses {
    name: String,
    statuses: Vec<ProjectStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectStatus {
    id: String,
    name: String,
    status_category: Option<JiraStatusCategory>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_http::{MockHttp, Response as MockResponse};
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn sample_jira_issue_json(
        key: &str,
        status_name: &str,
        category: &str,
        rich_adf: bool,
    ) -> Value {
        let description = if rich_adf {
            json!({
                "type": "doc",
                "version": 1,
                "content": [{
                    "type": "panel",
                    "attrs": { "panelType": "info" },
                    "content": [{
                        "type": "paragraph",
                        "content": [{ "type": "text", "text": "Important panel" }]
                    }]
                }]
            })
        } else {
            json!({
                "type": "doc",
                "version": 1,
                "content": [{
                    "type": "paragraph",
                    "content": [{ "type": "text", "text": "Plain description" }]
                }]
            })
        };

        json!({
            "id": "10001",
            "key": key,
            "fields": {
                "summary": "Fix timeout",
                "description": description,
                "status": {
                    "name": status_name,
                    "statusCategory": { "key": category }
                },
                "priority": { "name": "High" },
                "issuetype": { "name": "Bug" },
                "project": { "id": "10000", "key": "PROJ", "name": "Core" },
                "assignee": { "accountId": "acc-1", "displayName": "Jane Doe" },
                "labels": ["backend", "tls"],
                "components": [{ "name": "Networking" }],
                "parent": { "id": "10000", "key": "PROJ-100" },
                "fixVersions": [{ "name": "v3.0" }],
                "created": "2026-05-01T10:00:00.000+0000",
                "updated": "2026-05-02T12:30:00.000+0000",
                "resolutiondate": null,
                "customfield_10016": 5
            }
        })
    }

    #[test]
    fn capabilities_reflect_confluence_configuration() {
        let with_conf = JiraAdapter::new("https://example.atlassian.net", "a@b.com", "tok");
        assert!(with_conf.capabilities().knowledge_base);
        assert!(with_conf.as_knowledge().is_some());
        assert!(with_conf.as_label_write().is_none());
        assert!(with_conf.as_schema_admin().is_none());

        let without_conf = with_conf.without_confluence();
        assert!(!without_conf.capabilities().knowledge_base);
        assert!(!without_conf.capabilities().knowledge_hierarchy);
        assert!(!without_conf.capabilities().knowledge_comments);
        assert!(without_conf.as_knowledge().is_none());
    }

    #[test]
    fn get_item_projects_v3_work_item_and_lossy_flag() {
        let issue_json = sample_jira_issue_json("PROJ-42", "In Progress", "indeterminate", true);
        let fields_json = json!([
            { "id": "customfield_10016", "name": "Story Points", "custom": true, "schema": { "type": "number" } }
        ]);

        let server = MockHttp::start(2, move |req| match req.path() {
            "/rest/api/3/issue/PROJ-42" => MockResponse::ok(issue_json.to_string()),
            "/rest/api/3/field" => MockResponse::ok(fields_json.to_string()),
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "user@example.com", "secret");
        let item = adapter.get_item("PROJ-42").unwrap();

        assert_eq!(item.key, "PROJ-42");
        assert_eq!(item.kind.as_deref(), Some("Bug"));
        assert_eq!(item.milestone.as_deref(), Some("v3.0"));
        assert_eq!(item.body.as_deref(), Some("Important panel"));
        assert!(item.body_lossy);
        assert_eq!(item.status.stage, StageCategory::InProgress);
        assert_eq!(item.priority.as_ref().unwrap().level, PriorityLevel::High);
        assert_eq!(item.parent_key.as_deref(), Some("PROJ-100"));
        assert_eq!(
            item.attributes.get("Story Points"),
            Some(&AttributeValue::int(5))
        );
        assert_eq!(
            item.attributes.get("Components"),
            Some(&AttributeValue::MultiEnum(vec!["Networking".into()]))
        );
        assert_eq!(
            item.url.as_deref(),
            Some(format!("{}/browse/PROJ-42", server.url()).as_str())
        );
        assert_eq!(
            adapter.web_url(Some("PROJ-42")).unwrap(),
            format!("{}/browse/PROJ-42", server.url())
        );
    }

    #[test]
    fn filter_spec_compiles_to_jql_and_rejects_ready_dag() {
        let spec = FilterSpec {
            project: Some("PROJ".into()),
            stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
            assignee: Some(AssigneeFilter::Me),
            labels_all: vec!["bug".into()],
            milestone: Some("v3.0".into()),
            text: Some("proxy \"timeout\"".into()),
            sort: Some(SortOrder::UpdatedDesc),
            ..Default::default()
        };
        let jql = compile_filter_to_jql(&spec).unwrap();
        assert_eq!(
            jql,
            r#"project = PROJ AND statusCategory != "Done" AND assignee = currentUser() AND labels = "bug" AND fixVersion = "v3.0" AND text ~ "proxy \"timeout\"" ORDER BY updated DESC"#
        );

        let unsupported = FilterSpec {
            is_ready: Some(true),
            ..Default::default()
        };
        assert!(matches!(
            compile_filter_to_jql(&unsupported),
            Err(DomainError::UnsupportedFilter(_))
        ));
    }

    #[test]
    fn search_items_uses_cursor_pagination() {
        let page1 = json!({
            "issues": [sample_jira_issue_json("PROJ-1", "To Do", "new", false)],
            "nextPageToken": "tok-page-2",
            "isLast": false
        });
        let page2 = json!({
            "issues": [sample_jira_issue_json("PROJ-2", "Done", "done", false)],
            "isLast": true
        });
        let fields_json = json!([]);

        let server = MockHttp::start(3, move |req| match req.path() {
            "/rest/api/3/field" => MockResponse::ok(fields_json.to_string()),
            "/rest/api/3/search/jql" => {
                if req.query_param("nextPageToken") == Some("tok-page-2") {
                    MockResponse::ok(page2.to_string())
                } else {
                    MockResponse::ok(page1.to_string())
                }
            }
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        let q = QueryInput::Filter(Box::new(FilterSpec {
            project: Some("PROJ".into()),
            ..Default::default()
        }));

        let p1 = adapter.search_items(&q, PageReq::new(1)).unwrap();
        assert_eq!(p1.items.len(), 1);
        assert_eq!(p1.items[0].key, "PROJ-1");
        assert_eq!(p1.next_cursor.as_deref(), Some("tok-page-2"));

        let p2 = adapter
            .search_items(&q, PageReq::new(1).with_cursor(p1.next_cursor))
            .unwrap();
        assert_eq!(p2.items.len(), 1);
        assert_eq!(p2.items[0].key, "PROJ-2");
        assert!(p2.next_cursor.is_none());
    }

    #[test]
    fn patch_item_append_body_preserves_existing_adf_panel() {
        let existing = sample_jira_issue_json("PROJ-42", "In Progress", "indeterminate", true);
        let updated = sample_jira_issue_json("PROJ-42", "In Progress", "indeterminate", true);
        let fields_json = json!([]);

        let server = MockHttp::start(4, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/rest/api/3/field") => MockResponse::ok(fields_json.to_string()),
            ("GET", "/rest/api/3/issue/PROJ-42") => MockResponse::ok(existing.to_string()),
            ("PUT", "/rest/api/3/issue/PROJ-42") => MockResponse::status(204, ""),
            _ => MockResponse::ok(updated.to_string()),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        let patch = WorkItemPatch {
            body: Patch::Set(BodyPatch::Append("Appended line".into())),
            labels: LabelPatch::Modify {
                add: vec!["urgent".into()],
                remove: vec!["tls".into()],
            },
            ..Default::default()
        };
        adapter.patch_item("PROJ-42", &patch).unwrap();

        let reqs = server.requests();
        let put_req = reqs.iter().find(|r| r.method == "PUT").unwrap();
        let put_body = put_req.body_json();
        let blocks = put_body["fields"]["description"]["content"]
            .as_array()
            .unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "panel");
        assert_eq!(blocks[1]["type"], "paragraph");
        assert_eq!(blocks[1]["content"][0]["text"], "Appended line");
        assert_eq!(put_body["fields"]["labels"], json!(["backend", "urgent"]));
    }

    #[test]
    fn transition_item_resolves_stage_and_sends_resolution_and_comment() {
        let transitions_json = json!({
            "transitions": [
                {
                    "id": "21",
                    "name": "Start Work",
                    "to": { "id": "3", "name": "In Progress", "statusCategory": { "key": "indeterminate" } }
                },
                {
                    "id": "31",
                    "name": "Complete",
                    "to": { "id": "4", "name": "Done", "statusCategory": { "key": "done" } }
                }
            ]
        });
        let done_issue = sample_jira_issue_json("PROJ-42", "Done", "done", false);
        let fields_json = json!([]);

        let server = MockHttp::start(4, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/rest/api/3/field") => MockResponse::ok(fields_json.to_string()),
            ("GET", "/rest/api/3/issue/PROJ-42/transitions") => {
                MockResponse::ok(transitions_json.to_string())
            }
            ("POST", "/rest/api/3/issue/PROJ-42/transitions") => MockResponse::status(204, ""),
            ("GET", "/rest/api/3/issue/PROJ-42") => MockResponse::ok(done_issue.to_string()),
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        let item = adapter
            .transition_item(
                "PROJ-42",
                &TransitionRequest {
                    target: TransitionTarget::Stage {
                        stage: StageCategory::Done,
                    },
                    transition_attributes: BTreeMap::from([(
                        "Resolution".into(),
                        AttributeValue::Enum("Fixed".into()),
                    )]),
                    comment: Some("Shipped in v3.0".into()),
                    expected_version: None,
                },
            )
            .unwrap();

        assert_eq!(item.status.stage, StageCategory::Done);
        let reqs = server.requests();
        let post_req = reqs.iter().find(|r| r.method == "POST").unwrap();
        let body = post_req.body_json();
        assert_eq!(body["transition"]["id"], "31");
        assert_eq!(body["fields"]["resolution"]["name"], "Fixed");
        assert_eq!(
            body["update"]["comment"][0]["add"]["body"]["content"][0]["content"][0]["text"],
            "Shipped in v3.0"
        );
    }

    #[test]
    fn project_schema_builds_kind_overrides_and_defaults() {
        let statuses_json = json!([
            {
                "id": "10001",
                "name": "Bug",
                "statuses": [
                    { "id": "1", "name": "Open", "statusCategory": { "key": "new" } },
                    { "id": "2", "name": "In Dev", "statusCategory": { "key": "indeterminate" } },
                    { "id": "3", "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
                    { "id": "4", "name": "Done", "statusCategory": { "key": "done" } }
                ]
            },
            {
                "id": "10002",
                "name": "Epic",
                "statuses": [
                    { "id": "10", "name": "Backlog", "statusCategory": { "key": "new" } },
                    { "id": "4", "name": "Done", "statusCategory": { "key": "done" } }
                ]
            }
        ]);
        let priorities_json = json!([{ "name": "High" }, { "name": "Low" }]);
        let components_json = json!([{ "name": "CLI" }]);
        let fields_json = json!([
            { "id": "customfield_10016", "name": "Story Points", "custom": true, "schema": { "type": "number" } }
        ]);
        let users_json = json!([{ "accountId": "acc-1", "displayName": "Jane" }]);

        let server = MockHttp::start(5, move |req| match req.path() {
            "/rest/api/3/project/PROJ/statuses" => MockResponse::ok(statuses_json.to_string()),
            "/rest/api/3/priority" => MockResponse::ok(priorities_json.to_string()),
            "/rest/api/3/project/PROJ/components" => MockResponse::ok(components_json.to_string()),
            "/rest/api/3/field" => MockResponse::ok(fields_json.to_string()),
            "/rest/api/3/user/assignable/search" => MockResponse::ok(users_json.to_string()),
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        let schema = adapter.project_schema("PROJ").unwrap();

        assert_eq!(schema.status_field_name, "Status");
        assert_eq!(
            schema
                .default_status_for_stage(StageCategory::InProgress, Some("Bug"))
                .unwrap()
                .name,
            "In Progress"
        );
        assert_eq!(schema.states_for_kind(Some("Epic")).len(), 2);
        assert_eq!(schema.priorities.len(), 2);
        assert_eq!(
            schema
                .find_field("Components", None)
                .unwrap()
                .allowed_values,
            vec!["CLI"]
        );
        assert_eq!(
            schema.find_field("Story Points", None).unwrap().value_type,
            FieldValueType::Number
        );
        assert_eq!(schema.assignable_users.len(), 1);
    }

    #[test]
    fn confluence_patch_doc_append_preserves_macros() {
        let existing_page = json!({
            "id": "999",
            "title": "Runbook",
            "status": "current",
            "spaceId": "ENG",
            "version": { "number": 3, "createdAt": "2026-05-01T10:00:00Z" },
            "body": {
                "storage": {
                    "value": "<ac:structured-macro ac:name=\"info\"><ac:rich-text-body><p>Existing</p></ac:rich-text-body></ac:structured-macro>"
                }
            }
        });
        let updated_page = json!({
            "id": "999",
            "title": "Runbook",
            "status": "current",
            "spaceId": "ENG",
            "version": { "number": 4, "createdAt": "2026-05-02T10:00:00Z" },
            "body": {
                "storage": {
                    "value": "<ac:structured-macro ac:name=\"info\"><ac:rich-text-body><p>Existing</p></ac:rich-text-body></ac:structured-macro><p>Added</p>"
                }
            }
        });

        let server = MockHttp::start(2, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/wiki/api/v2/pages/999") => MockResponse::ok(existing_page.to_string()),
            ("PUT", "/wiki/api/v2/pages/999") => MockResponse::ok(updated_page.to_string()),
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        let doc = adapter
            .patch_doc(
                "999",
                &DocPatch {
                    body: Patch::Set(BodyPatch::Append("Added".into())),
                    ..Default::default()
                },
            )
            .unwrap();

        assert!(doc.body_lossy);
        let reqs = server.requests();
        let put_body = reqs[1].body_json();
        assert_eq!(put_body["version"]["number"], 4);
        let sent_storage = put_body["body"]["value"].as_str().unwrap();
        assert!(sent_storage.contains("<ac:structured-macro ac:name=\"info\">"));
        assert!(sent_storage.ends_with("<p>Added</p>"));
    }

    #[test]
    fn graph_history_and_attachment_ports_work() {
        let mut tmp = NamedTempFile::new().unwrap();
        writeln!(tmp, "hello attachment").unwrap();

        let changelog = json!({
            "startAt": 0,
            "maxResults": 100,
            "total": 1,
            "isLast": true,
            "values": [{
                "created": "2026-05-02T10:00:00.000+0000",
                "author": { "accountId": "acc-1", "displayName": "Jane" },
                "items": [{ "field": "Status", "fromString": "To Do", "toString": "Done" }]
            }]
        });
        let uploaded = json!([{
            "id": "att-1",
            "filename": "note.txt",
            "size": 17,
            "mimeType": "text/plain",
            "created": "2026-05-02T10:00:00.000+0000"
        }]);

        let server = MockHttp::start(4, move |req| match (req.method.as_str(), req.path()) {
            ("POST", "/rest/api/3/issueLink") => MockResponse::status(201, ""),
            ("DELETE", "/rest/api/3/issueLink/55") => MockResponse::status(204, ""),
            ("GET", "/rest/api/3/issue/PROJ-1/changelog") => {
                MockResponse::ok(changelog.to_string())
            }
            ("POST", "/rest/api/3/issue/PROJ-1/attachments") => {
                assert_eq!(req.header("X-Atlassian-Token"), Some("no-check"));
                MockResponse::ok(uploaded.to_string())
            }
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        adapter
            .add_relation("PROJ-1", &RelationKind::Blocks, "PROJ-2")
            .unwrap();
        adapter.remove_relation("PROJ-1", "55").unwrap();

        let history = adapter.list_history("PROJ-1").unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].field, "status");
        assert_eq!(history[0].to.as_deref(), Some("Done"));

        let atts = adapter
            .upload_item_attachments(
                "PROJ-1",
                &AttachmentUpload {
                    files: vec![AttachmentUploadFile {
                        path: tmp.path().to_path_buf(),
                        name: Some("note.txt".into()),
                        mime_type: Some("text/plain".into()),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].name, "note.txt");

        // Verify Blocks link placed outward=PROJ-1, inward=PROJ-2
        let reqs = server.requests();
        let link_body = reqs[0].body_json();
        assert_eq!(link_body["type"]["name"], "Blocks");
        assert_eq!(link_body["outwardIssue"]["key"], "PROJ-1");
        assert_eq!(link_body["inwardIssue"]["key"], "PROJ-2");
    }
}
