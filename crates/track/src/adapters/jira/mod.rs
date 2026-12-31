//! Jira Cloud/Server REST API v3 adapter (with optional embedded Confluence
//! knowledge base support).

mod adf;
mod confluence;
mod storage;

use chrono::{DateTime, NaiveDate, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use ureq::RequestBuilder;
use ureq::typestate::WithBody;

use crate::adapters::http::{self, AuthedHttp, RawPage, fetch_pages_to_end};
use crate::domain::doc::base64_encode;
use crate::domain::query::{MAX_PAGES, parse_offset_cursor};
use crate::domain::*;
use crate::ports::*;

const DEFAULT_PRIORITIES: [&str; 5] = ["Highest", "High", "Medium", "Low", "Lowest"];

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
    "fixVersions",
];

fn map_item_404(key: &str, err: DomainError) -> DomainError {
    match err {
        DomainError::Api { status: 404, .. } => DomainError::ItemNotFound(key.to_string()),
        other => other,
    }
}

/// Hexagonal adapter for Jira REST API v3 with optional Confluence knowledge base.
pub struct JiraAdapter {
    http: AuthedHttp,
    base_url: String,
    email: String,
    api_token: String,
    auth_header: String,
    use_system_certs: bool,
    link_types: LinkTypeMap,
    link_overrides: HashMap<String, String>,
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
        let (auth_header, secrets) = basic_auth_secrets(email, api_token);
        let confluence = Some(confluence::ConfluenceClient::new(
            &base_url,
            email,
            api_token,
            use_system_certs,
        ));
        let capabilities = build_capabilities(confluence.is_some());
        Self {
            http: AuthedHttp::new(
                http::agent(use_system_certs),
                "Authorization",
                auth_header.clone(),
                secrets,
                jira_error_message,
            ),
            base_url,
            email: email.to_string(),
            api_token: api_token.to_string(),
            auth_header,
            use_system_certs,
            link_types: LinkTypeMap::new(LINK_TYPE_DEFAULTS, HashMap::new()),
            link_overrides: HashMap::new(),
            confluence,
            capabilities,
            field_cache: Mutex::new(None),
            priority_cache: Mutex::new(None),
        }
    }

    /// Configure whether to trust OS / `SSL_CERT_FILE` certificate roots.
    pub fn with_system_certs(mut self, use_system_certs: bool) -> Self {
        self.use_system_certs = use_system_certs;
        self.http = AuthedHttp::new(
            http::agent(use_system_certs),
            "Authorization",
            self.auth_header.clone(),
            self.http.secrets().to_vec(),
            jira_error_message,
        );
        if let Some(conf) = self.confluence.as_mut() {
            conf.rebuild_agent(use_system_certs);
        }
        self
    }

    /// Override canonical -> native Jira link type mappings.
    pub fn with_link_mappings(mut self, mut mappings: HashMap<String, String>) -> Self {
        for (alias, canonical) in [("depends", "blocks"), ("required", "blocked_by")] {
            if let Some(value) = mappings.remove(alias) {
                mappings.entry(canonical.to_string()).or_insert(value);
            }
        }
        self.link_overrides = mappings.clone();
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

    fn send_json(
        &self,
        request: RequestBuilder<WithBody>,
        body: &impl Serialize,
    ) -> DomainResult<http::Response> {
        self.http
            .send_json(request.header("Accept", "application/json"), body)
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        let response = self.http.call(
            self.http
                .agent()
                .get(url)
                .header("Accept", "application/json"),
        )?;
        self.http.read_json(response)
    }

    fn get_raw_issue(&self, key: &str) -> DomainResult<JiraIssue> {
        let enc_key = urlencoding::encode(key);
        self.get_json(&self.api_url(&format!("/issue/{enc_key}?fields=*all")))
            .map_err(|err| map_item_404(key, err))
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

    fn priority_names(&self) -> Vec<String> {
        let names = self.get_priorities_cached();
        if names.is_empty() {
            // Keep the schema and JQL consistent when metadata is inaccessible.
            DEFAULT_PRIORITIES.into_iter().map(String::from).collect()
        } else {
            names
        }
    }

    fn project_statuses(
        &self,
        project_key: &str,
    ) -> DomainResult<(Vec<StatusSchemaDef>, Vec<KindSchemaDef>)> {
        let enc_project = urlencoding::encode(project_key);
        let groups: Vec<ProjectIssueTypeStatuses> = self
            .get_json(&self.api_url(&format!("/project/{enc_project}/statuses")))
            .map_err(|err| match err {
                DomainError::Api { status: 404, .. } => {
                    DomainError::ProjectNotFound(project_key.to_string())
                }
                other => other,
            })?;

        let mut states: Vec<StatusSchemaDef> = Vec::new();
        let mut kinds: Vec<KindSchemaDef> = Vec::new();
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
                    aliases: Vec::new(),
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
                        aliases: Vec::new(),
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

        Ok((states, kinds))
    }

    fn compile_query_input(&self, query: &QueryInput) -> DomainResult<Option<String>> {
        let jql = match query {
            QueryInput::Filter(spec) => {
                let needs_statuses = spec.project.is_some()
                    && (!is_category_exact(&spec.stages_in)
                        || !is_category_exact(&spec.stages_not_in));
                let states = if needs_statuses && let Some(ref project) = spec.project {
                    Some(self.project_statuses(project)?.0)
                } else {
                    None
                };
                let priorities = if spec.priorities_in.is_empty() {
                    Vec::new()
                } else {
                    matching_priority_names(spec, self.priority_names())
                };
                let jql = compile_filter_to_jql_with_schema(spec, states.as_deref(), &priorities)?;
                if !spec.priorities_in.is_empty() && priorities.is_empty() {
                    return Ok(None);
                }
                jql
            }
            QueryInput::Native { query, project } => {
                let q = query.trim();
                match project.as_deref() {
                    Some(p) if !contains_unquoted_jql_project_clause(q) => {
                        let proj_clause = format!("project = {}", jql_ident(p));
                        let (predicate, order_by) = split_jql_order_by(q);
                        let scoped = if predicate.is_empty() {
                            proj_clause
                        } else {
                            format!("{proj_clause} AND ({predicate})")
                        };
                        match order_by {
                            Some(order) => format!("{scoped} {order}"),
                            None => scoped,
                        }
                    }
                    _ => q.to_string(),
                }
            }
        };

        if !has_jql_predicate(&jql) {
            return Err(DomainError::InvalidInput(
                "Jira JQL query cannot be empty or unbounded; add a filter clause such as project = KEY"
                    .to_string(),
            ));
        }

        Ok(Some(jql))
    }

    fn post_item(&self, cmd: &CreateWorkItem) -> DomainResult<String> {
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
            self.http.agent().post(&self.api_url("/issue")),
            &json!({ "fields": fields }),
        )?;

        #[derive(Deserialize)]
        struct CreateResponse {
            key: String,
        }
        let created: CreateResponse = self.http.read_json(response)?;
        Ok(created.key)
    }

    fn list_transitions(&self, key: &str) -> DomainResult<Vec<JiraTransition>> {
        let enc_key = urlencoding::encode(key);
        let resp: JiraTransitionsResponse = self
            .get_json(&self.api_url(&format!("/issue/{enc_key}/transitions")))
            .map_err(|err| map_item_404(key, err))?;
        Ok(resp.transitions)
    }

    fn require_confluence(&self) -> DomainResult<&confluence::ConfluenceClient> {
        self.confluence.as_ref().ok_or_else(|| {
            DomainError::Unsupported(
                "Confluence knowledge base is not configured on this Jira adapter".to_string(),
            )
        })
    }

    fn infer_relation_kind(&self, native_name: &str, outward: bool) -> RelationKind {
        if let Some(kind) = invert_link_override(&self.link_overrides, native_name, outward) {
            return kind;
        }
        infer_relation_kind_default(native_name, outward)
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
                issues_count: None,
                id: Some(name.clone()),
                name,
                color: None,
                description: None,
            })
            .collect();

        let parent_key = j.fields.parent.map(|p| p.key);

        // Extract milestone from fixVersions (first version name).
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
            priority_sort: true,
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
        doc_attachments: has_confluence,
        atomic_batch: false,
        label_write: false,
        schema_ddl: false,
        // Pre-GET check_expected_version is enforced, but Jira has no atomic server-side CAS.
        optimistic_locking: false,
    }
}

// ============================================================================
// Port Implementations
// ============================================================================

impl Backend for JiraAdapter {
    fn validate_patch_target(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<()> {
        if let Patch::Set(milestone) = &patch.milestone {
            check_fix_versions(key, Some(&self.get_raw_issue(key)?), milestone)?;
        }
        Ok(())
    }

    fn issue_policy(&self) -> IssuePolicy {
        IssuePolicy {
            assignees: AssigneePolicy::Single,
            kind_clear_error: Some("Jira cannot clear issue type. Specify a valid issue type."),
            aliases: &[
                ("Assignee", IssueField::Assignee),
                ("Labels", IssueField::Labels),
                ("Priority", IssueField::Priority),
                ("Type", IssueField::Kind),
                ("issuetype", IssueField::Kind),
                ("Issue Type", IssueField::Kind),
                ("Stage", IssueField::StatusUnlessCustom),
            ],
            ..Default::default()
        }
    }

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

    fn as_doc_attachments(&self) -> Option<&dyn DocAttachmentPort> {
        self.confluence
            .as_ref()
            .map(|_| self as &dyn DocAttachmentPort)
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
        let enc = urlencoding::encode(key_or_id);
        let p: JiraProject = self
            .get_json(&self.api_url(&format!("/project/{enc}")))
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
        let enc_project = urlencoding::encode(project_key);
        let (mut states, kinds) = self.project_statuses(project_key)?;

        if states.is_empty() {
            states = vec![
                StatusSchemaDef {
                    name: "To Do".into(),
                    aliases: vec![],
                    stage: StageCategory::Todo,
                    ordinal: 0,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "In Progress".into(),
                    aliases: vec![],
                    stage: StageCategory::InProgress,
                    ordinal: 1,
                    is_default_for_stage: true,
                    allowed_from: None,
                    required_attributes: vec![],
                },
                StatusSchemaDef {
                    name: "Done".into(),
                    aliases: vec![],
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

        let priorities = self
            .priority_names()
            .into_iter()
            .map(|name| Priority {
                level: infer_priority_level(&name),
                name,
            })
            .collect();

        let mut fields: Vec<FieldSchemaDef> = Vec::new();
        let component_values: Vec<String> = match self.get_json::<Vec<JiraComponent>>(
            &self.api_url(&format!("/project/{enc_project}/components")),
        ) {
            Ok(c) => c.into_iter().map(|comp| comp.name).collect(),
            Err(DomainError::Api { status: 403, .. }) => Vec::new(),
            Err(err) => return Err(err),
        };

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
                aliases: vec![jf.id.clone()],
                id: jf.id,
                name: jf.name,
                value_type: jira_schema_to_value_type(jf.schema.as_ref()),
                required_on_create: false,
                read_only_hint: None,
                allowed_values: vec![],
                values_exhaustive: false,
            });
        }

        let assignable_users: Vec<ActorRef> = match self.get_json::<Vec<JiraUser>>(&format!(
            "{}?project={enc_project}&maxResults=1000",
            self.api_url("/user/assignable/search"),
        )) {
            Ok(users) => users.into_iter().map(jira_user_to_actor).collect(),
            Err(DomainError::Api { status: 403, .. }) => Vec::new(),
            Err(err) => return Err(err),
        };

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
        #[serde(rename_all = "camelCase")]
        struct LabelResponse {
            #[serde(default)]
            values: Vec<String>,
            #[serde(default)]
            total: usize,
            #[serde(default)]
            max_results: usize,
            #[serde(default)]
            is_last: bool,
        }
        const PAGE_SIZE: usize = 1000;
        let mut start_at = 0usize;
        let names = fetch_pages_to_end("Jira labels", || {
            let url = format!(
                "{}?startAt={start_at}&maxResults={PAGE_SIZE}",
                self.api_url("/label")
            );
            let resp: LabelResponse = self.get_json(&url)?;
            let fetched = resp.values.len();
            start_at += fetched;
            let last = resp.is_last
                || fetched == 0
                || (resp.total > 0 && start_at >= resp.total)
                || (resp.max_results > 0 && fetched < resp.max_results)
                || (resp.max_results == 0 && resp.total == 0);
            Ok(RawPage {
                items: resp.values,
                last,
            })
        })?;
        Ok(names
            .into_iter()
            .map(|name| LabelRef {
                issues_count: None,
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
        let Some(jql) = self.compile_query_input(query)? else {
            return Ok(Page {
                items: Vec::new(),
                total: Some(0),
                next_cursor: None,
            });
        };
        let target_limit = if page.limit == 0 { 50 } else { page.limit };

        let mut raw_issues: Vec<JiraIssue> = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut seen_tokens: HashSet<String> = HashSet::new();
        let mut token: Option<String> = page.cursor.clone();
        if let Some(ref initial) = token {
            seen_tokens.insert(initial.clone());
        }
        let mut next_cursor: Option<String> = None;

        for _ in 0..MAX_PAGES {
            let need = target_limit.saturating_sub(raw_issues.len());
            if need == 0 {
                break;
            }
            let max_results = need.min(100);
            let mut url = format!(
                "{}?jql={}&maxResults={max_results}&fields=*all",
                self.api_url("/search/jql"),
                urlencoding::encode(&jql),
            );
            if let Some(ref tok) = token {
                url.push_str("&nextPageToken=");
                url.push_str(&urlencoding::encode(tok));
            }

            let resp: JiraSearchResult = self.get_json(&url)?;
            let page_next = if resp.is_last {
                None
            } else {
                resp.next_page_token.filter(|t| !t.is_empty())
            };
            let page_empty = resp.issues.is_empty();
            for ji in resp.issues {
                if seen_keys.insert(ji.key.clone()) {
                    raw_issues.push(ji);
                }
            }

            if raw_issues.len() >= target_limit {
                next_cursor = page_next;
                break;
            }
            match page_next {
                None => {
                    next_cursor = None;
                    break;
                }
                Some(next_tok) => {
                    if !seen_tokens.insert(next_tok.clone()) {
                        return Err(DomainError::PaginationStalled(format!(
                            "Jira search cursor '{next_tok}' repeated"
                        )));
                    }
                    token = Some(next_tok.clone());
                    next_cursor = Some(next_tok);
                    if page_empty {
                        continue;
                    }
                }
            }
        }

        let items = if raw_issues.is_empty() {
            Vec::new()
        } else {
            let jira_fields = self.get_fields_cached();
            raw_issues
                .into_iter()
                .map(|ji| self.issue_to_work_item(ji, &jira_fields))
                .collect()
        };

        Ok(Page {
            items,
            next_cursor,
            total: None,
        })
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        let Some(jql) = self.compile_query_input(query)? else {
            return Ok(Some(0));
        };
        #[derive(Deserialize)]
        struct ApproxCountResponse {
            count: u64,
        }
        let response = self.send_json(
            self.http
                .agent()
                .post(&self.api_url("/search/approximate-count")),
            &json!({ "jql": jql }),
        )?;
        let resp: ApproxCountResponse = self.http.read_json(response)?;
        Ok(Some(resp.count))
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
        self.issue_policy().check_create(cmd)?;
        let key = match existing {
            Some(key) => key.to_owned(),
            None => self.post_item(cmd)?,
        };
        let partial = |step, err: DomainError| DomainError::PartialCreate {
            key: key.clone(),
            step,
            message: err.to_string(),
        };
        // Jira returns only the key on creation. Both read-back and transition
        // can fail after the issue exists, including on a lost response.
        if existing.is_none() {
            checkpoint(&key).map_err(|err| partial("checkpoint", err))?;
        }
        let item = self
            .get_item(&key)
            .map_err(|err| partial("read-back", err))?;
        if existing.is_some()
            && !unicode_eq_ignore_case(&item.project.key, &cmd.project_key)
            && item.project.id != cmd.project_key
        {
            return Err(partial(
                "resume",
                DomainError::Conflict("project changed".into()),
            ));
        }
        let Some(target) = &cmd.initial_status else {
            return Ok(item);
        };
        let satisfied = match target {
            TransitionTarget::StatusName(name) => unicode_eq_ignore_case(&item.status.name, name),
            TransitionTarget::Stage { stage } => item.status.stage == *stage,
        };
        if satisfied {
            return Ok(item);
        }
        self.transition_item(
            &key,
            &TransitionRequest {
                target: target.clone(),
                transition_attributes: BTreeMap::new(),
                comment: None,
                expected_version: None,
            },
        )
        .map_err(|err| partial("initial transition", err))
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        self.issue_policy().check_patch(patch)?;
        let jira_fields = self.get_fields_cached();
        if patch.is_empty() {
            let raw = self.get_raw_issue(key)?;
            return Ok(self.issue_to_work_item(raw, &jira_fields));
        }

        let needs_existing = matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. })
            || matches!(patch.milestone, Patch::Set(_))
            || patch.expected_version.is_some();

        let existing = if needs_existing {
            let raw = self.get_raw_issue(key)?;
            check_expected_version(
                patch.expected_version.as_deref(),
                raw.fields.updated.as_deref(),
                key,
            )?;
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
                if check_fix_versions(key, existing.as_ref(), m)? {
                    fields.insert("fixVersions".into(), json!([{ "name": m }]));
                }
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
        let existing_labels = existing
            .as_ref()
            .map(|e| e.fields.labels.as_slice())
            .unwrap_or(&[]);
        if let Some(next_labels) = patch.labels.apply_to(existing_labels) {
            fields.insert("labels".into(), json!(next_labels));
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
            let enc_key = urlencoding::encode(key);
            let url = self.api_url(&format!("/issue/{enc_key}"));
            self.send_json(self.http.agent().put(&url), &json!({ "fields": fields }))
                .map_err(|err| map_item_404(key, err))?;
        }

        let updated = self.get_raw_issue(key)?;
        Ok(self.issue_to_work_item(updated, &jira_fields))
    }

    fn transition_destination(&self, key: &str, name: &str) -> DomainResult<Option<String>> {
        Ok(self
            .list_transitions(key)?
            .into_iter()
            .find(|t| unicode_eq_ignore_case(&t.name, name.trim()))
            .map(|t| t.to.name))
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let jira_fields = self.get_fields_cached();
        if req.expected_version.is_some() {
            let current = self.get_raw_issue(key)?;
            check_expected_version(
                req.expected_version.as_deref(),
                current.fields.updated.as_deref(),
                key,
            )?;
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

        let enc_key = urlencoding::encode(key);
        let url = self.api_url(&format!("/issue/{enc_key}/transitions"));
        self.send_json(self.http.agent().post(&url), &Value::Object(payload))
            .map_err(|err| map_item_404(key, err))?;

        let updated = self.get_raw_issue(key)?;
        Ok(self.issue_to_work_item(updated, &jira_fields))
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let max_results = if page.limit == 0 { 100 } else { page.limit };
        let start_at = parse_offset_cursor(page.cursor.as_deref())?;
        let enc_key = urlencoding::encode(key);
        let url = format!(
            "{}?startAt={start_at}&maxResults={max_results}",
            self.api_url(&format!("/issue/{enc_key}/comment"))
        );
        let resp: JiraCommentsResponse =
            self.get_json(&url).map_err(|err| map_item_404(key, err))?;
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
        let enc_key = urlencoding::encode(key);
        let url = self.api_url(&format!("/issue/{enc_key}/comment"));
        let response = self
            .send_json(
                self.http.agent().post(&url),
                &json!({ "body": adf::markdown_to_adf(body) }),
            )
            .map_err(|err| map_item_404(key, err))?;
        let created: JiraComment = self.http.read_json(response)?;
        Ok(jira_comment_to_domain(created))
    }
}

impl DeletablePort for JiraAdapter {
    fn delete_item(&self, key: &str) -> DomainResult<()> {
        let enc_key = urlencoding::encode(key);
        let url = self.api_url(&format!("/issue/{enc_key}"));
        self.http
            .call(
                self.http
                    .agent()
                    .delete(&url)
                    .header("Accept", "application/json"),
            )
            .map_err(|err| map_item_404(key, err))?;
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
        if let Some(parent) = issue.fields.parent {
            relations.push(Relation {
                id: format!("parent:{}", parent.key),
                kind: RelationKind::ChildOf,
                direction: Some("inward".to_string()),
                target_key: parent.key,
                target_id: Some(parent.id),
                target_title: parent.fields.and_then(|f| f.summary),
                native_type: Some("Parent".to_string()),
            });
        }
        for subtask in issue.fields.subtasks {
            relations.push(Relation {
                id: format!("subtask:{}", subtask.key),
                kind: RelationKind::ParentOf,
                direction: Some("outward".to_string()),
                target_key: subtask.key,
                target_id: Some(subtask.id),
                target_title: subtask.fields.and_then(|f| f.summary),
                native_type: Some("Subtask".to_string()),
            });
        }
        for link in issue.fields.issuelinks {
            let link_id = link.id.unwrap_or_default();
            let native_name = link.link_type.name.clone();
            if let Some(outward) = link.outward_issue {
                relations.push(Relation {
                    id: link_id.clone(),
                    kind: self.infer_relation_kind(&native_name, true),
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
                    kind: self.infer_relation_kind(&native_name, false),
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
                let enc_to = urlencoding::encode(to);
                let url = self.api_url(&format!("/issue/{enc_to}"));
                self.send_json(
                    self.http.agent().put(&url),
                    &json!({ "fields": { "parent": { "key": from } } }),
                )
                .map_err(|err| map_item_404(to, err))?;
                Ok(())
            }
            RelationKind::ChildOf => {
                // `from` is child of `to` -> set `from.parent = to`
                let enc_from = urlencoding::encode(from);
                let url = self.api_url(&format!("/issue/{enc_from}"));
                self.send_json(
                    self.http.agent().put(&url),
                    &json!({ "fields": { "parent": { "key": to } } }),
                )
                .map_err(|err| map_item_404(from, err))?;
                Ok(())
            }
            _ => {
                let jira_link_type = self.link_types.resolve(kind.as_str());
                // From the source issue Jira shows outwardIssue as the *other*
                // issue for a forward link, e.g. A blocks B has outwardIssue B.
                let (outward, inward) = match kind {
                    RelationKind::BlockedBy | RelationKind::DuplicatedBy => (from, to),
                    RelationKind::Custom(s)
                        if matches!(
                            s.trim().to_ascii_lowercase().as_str(),
                            "required"
                                | "blocked-by"
                                | "blocked_by"
                                | "duplicated-by"
                                | "duplicated_by"
                        ) =>
                    {
                        (from, to)
                    }
                    _ => (to, from),
                };
                self.send_json(
                    self.http.agent().post(&self.api_url("/issueLink")),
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
        let enc_id = urlencoding::encode(relation_id);
        let url = self.api_url(&format!("/issueLink/{enc_id}"));
        self.http.call(
            self.http
                .agent()
                .delete(&url)
                .header("Accept", "application/json"),
        )?;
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
        let enc_key = urlencoding::encode(key);
        let mut start_at = 0;
        let entries = fetch_pages_to_end(&format!("issue '{key}' changelog"), || {
            let url = format!(
                "{}?startAt={start_at}&maxResults={PAGE_SIZE}",
                self.api_url(&format!("/issue/{enc_key}/changelog"))
            );
            let page: JiraChangelogPage =
                self.get_json(&url).map_err(|err| map_item_404(key, err))?;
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
        let enc_key = urlencoding::encode(key);
        let url = self.api_url(&format!("/issue/{enc_key}/attachments"));
        let form = http::file_form("file", &upload.files)?;
        let response = self
            .http
            .authorized(
                self.http
                    .agent()
                    .post(&url)
                    .header("Accept", "application/json")
                    .header("X-Atlassian-Token", "no-check"),
            )
            .send(form)
            .map_err(|err| self.http.map_err(err))?;
        let uploaded: Vec<JiraAttachment> = self.http.read_json(
            self.http
                .check_response(response)
                .map_err(|err| map_item_404(key, err))?,
        )?;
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
}

impl DocAttachmentPort for JiraAdapter {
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

fn matching_priority_names(spec: &FilterSpec, names: Vec<String>) -> Vec<String> {
    names
        .into_iter()
        .filter(|name| spec.priorities_in.contains(&infer_priority_level(name)))
        .collect()
}

/// Compile a portable [`FilterSpec`] into a JQL query string without project status context.
#[cfg(test)]
pub(crate) fn compile_filter_to_jql(spec: &FilterSpec) -> DomainResult<String> {
    let priorities = matching_priority_names(
        spec,
        DEFAULT_PRIORITIES.into_iter().map(String::from).collect(),
    );
    compile_filter_to_jql_with_schema(spec, None, &priorities)
}

fn jql_stage_category(stage: StageCategory) -> &'static str {
    match stage {
        StageCategory::Triage | StageCategory::Todo => "To Do",
        StageCategory::InProgress | StageCategory::Blocked | StageCategory::Review => "In Progress",
        StageCategory::Done | StageCategory::Canceled => "Done",
    }
}

fn is_category_exact(stages: &[StageCategory]) -> bool {
    const GROUPS: &[&[StageCategory]] = &[
        &[StageCategory::Triage, StageCategory::Todo],
        &[
            StageCategory::InProgress,
            StageCategory::Blocked,
            StageCategory::Review,
        ],
        &[StageCategory::Done, StageCategory::Canceled],
    ];
    GROUPS.iter().all(|group| {
        let count = group.iter().filter(|s| stages.contains(s)).count();
        count == 0 || count == group.len()
    })
}

fn compile_filter_to_jql_with_schema(
    spec: &FilterSpec,
    states: Option<&[StatusSchemaDef]>,
    priority_names: &[String],
) -> DomainResult<String> {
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
        if is_category_exact(&spec.stages_in) {
            let cats = stages_to_jql_categories(&spec.stages_in);
            if cats.len() == 1 {
                clauses.push(format!("statusCategory = {}", jql_string(cats[0])));
            } else if cats.len() < 3 && !cats.is_empty() {
                let list: Vec<String> = cats.into_iter().map(jql_string).collect();
                clauses.push(format!("statusCategory IN ({})", list.join(", ")));
            }
        } else if let Some(states) = states
            && !states.is_empty()
        {
            let mut names: Vec<&str> = Vec::new();
            for st in states {
                if spec.stages_in.contains(&st.stage) && !names.contains(&st.name.as_str()) {
                    names.push(&st.name);
                }
            }
            if names.is_empty() {
                return Err(DomainError::InvalidInput(
                    "Stage filter matches no statuses in this Jira project".to_string(),
                ));
            } else if names.len() == 1 {
                clauses.push(format!("status = {}", jql_string(names[0])));
            } else {
                let list: Vec<String> = names.into_iter().map(jql_string).collect();
                clauses.push(format!("status IN ({})", list.join(", ")));
            }
        } else {
            return Err(DomainError::UnsupportedFilter(
                "Fine-grained stages_in requires a project scope to resolve concrete Jira statuses"
                    .to_string(),
            ));
        }
    }

    if !spec.stages_not_in.is_empty() {
        if is_category_exact(&spec.stages_not_in) {
            let cats = stages_to_jql_categories(&spec.stages_not_in);
            if cats.len() >= 3 {
                return Err(DomainError::InvalidInput(
                    "stages_not_in excludes every Jira status category".to_string(),
                ));
            } else if cats.len() == 1 {
                clauses.push(format!("statusCategory != {}", jql_string(cats[0])));
            } else if !cats.is_empty() {
                let list: Vec<String> = cats.into_iter().map(jql_string).collect();
                clauses.push(format!("statusCategory NOT IN ({})", list.join(", ")));
            }
        } else if let Some(states) = states
            && !states.is_empty()
        {
            let mut excluded: Vec<&str> = Vec::new();
            let mut kept_any = false;
            for st in states {
                if spec.stages_not_in.contains(&st.stage) {
                    if !excluded.contains(&st.name.as_str()) {
                        excluded.push(&st.name);
                    }
                } else {
                    kept_any = true;
                }
            }
            if !kept_any {
                return Err(DomainError::InvalidInput(
                    "stages_not_in excludes every status in this Jira project".to_string(),
                ));
            }
            if excluded.len() == 1 {
                clauses.push(format!("status != {}", jql_string(excluded[0])));
            } else if !excluded.is_empty() {
                let list: Vec<String> = excluded.into_iter().map(jql_string).collect();
                clauses.push(format!("status NOT IN ({})", list.join(", ")));
            }
        } else {
            return Err(DomainError::UnsupportedFilter(
                "Fine-grained stages_not_in requires a project scope to resolve concrete Jira statuses"
                    .to_string(),
            ));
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

    if !priority_names.is_empty() {
        let list: Vec<_> = priority_names.iter().map(|name| jql_string(name)).collect();
        clauses.push(format!("priority IN ({})", list.join(", ")));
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
        let cat = jql_stage_category(*stage);
        if !out.contains(&cat) {
            out.push(cat);
        }
    }
    out
}

fn jql_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn is_jql_reserved_word(value: &str) -> bool {
    matches!(
        value.to_ascii_uppercase().as_str(),
        "IN" | "IS"
            | "OR"
            | "ON"
            | "TO"
            | "AS"
            | "IF"
            | "BY"
            | "CF"
            | "AND"
            | "NOT"
            | "NULL"
            | "EMPTY"
            | "WAS"
            | "ORDER"
            | "ASC"
            | "DESC"
    )
}

fn is_issue_key_shape(value: &str) -> bool {
    matches!(
        value.split_once('-'),
        Some((proj, num))
            if !proj.is_empty()
                && !num.is_empty()
                && proj.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && num.bytes().all(|b| b.is_ascii_digit())
    )
}

fn jql_ident(value: &str) -> String {
    if value.is_empty() || is_jql_reserved_word(value) {
        return jql_string(value);
    }
    let plain_word = value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if plain_word || is_issue_key_shape(value) {
        value.to_string()
    } else {
        jql_string(value)
    }
}

fn contains_unquoted_jql_project_clause(jql: &str) -> bool {
    let bytes = jql.as_bytes();
    let needle = b"project";
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if i + needle.len() <= bytes.len()
            && bytes[i..i + needle.len()].eq_ignore_ascii_case(needle)
        {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after_idx = i + needle.len();
            let after_ok = after_idx == bytes.len()
                || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn split_jql_order_by(jql: &str) -> (&str, Option<&str>) {
    let bytes = jql.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0
                && i + 5 <= bytes.len()
                && bytes[i..i + 5].eq_ignore_ascii_case(b"order") =>
            {
                let before_ok =
                    i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                let mut j = i + 5;
                let mut saw_ws = false;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    saw_ws = true;
                    j += 1;
                }
                if before_ok
                    && saw_ws
                    && j + 2 <= bytes.len()
                    && bytes[j..j + 2].eq_ignore_ascii_case(b"by")
                {
                    let after_by = j + 2;
                    let after_ok = after_by == bytes.len()
                        || bytes[after_by].is_ascii_whitespace()
                        || bytes[after_by] == b'(';
                    if after_ok {
                        return (jql[..i].trim(), Some(jql[i..].trim()));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    (jql.trim(), None)
}

fn has_jql_predicate(jql: &str) -> bool {
    !split_jql_order_by(jql).0.trim().is_empty()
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
    PriorityLevel::infer_from_name(name).unwrap_or(PriorityLevel::Normal)
}

fn invert_link_override(
    overrides: &HashMap<String, String>,
    native_name: &str,
    outward: bool,
) -> Option<RelationKind> {
    let (canonical, _) = overrides
        .iter()
        .find(|(_, native)| unicode_eq_ignore_case(native, native_name))?;
    let parsed = canonical.parse::<RelationKind>().ok()?;
    Some(match parsed {
        RelationKind::Blocks => {
            if outward {
                RelationKind::Blocks
            } else {
                RelationKind::BlockedBy
            }
        }
        RelationKind::BlockedBy => {
            if outward {
                RelationKind::BlockedBy
            } else {
                RelationKind::Blocks
            }
        }
        RelationKind::Duplicates => {
            if outward {
                RelationKind::Duplicates
            } else {
                RelationKind::DuplicatedBy
            }
        }
        RelationKind::DuplicatedBy => {
            if outward {
                RelationKind::DuplicatedBy
            } else {
                RelationKind::Duplicates
            }
        }
        RelationKind::ParentOf => {
            if outward {
                RelationKind::ParentOf
            } else {
                RelationKind::ChildOf
            }
        }
        RelationKind::ChildOf => {
            if outward {
                RelationKind::ChildOf
            } else {
                RelationKind::ParentOf
            }
        }
        other => other,
    })
}

fn infer_relation_kind_default(native_name: &str, outward: bool) -> RelationKind {
    let lower = native_name.trim().to_ascii_lowercase();
    if lower.contains("depend") {
        // Outward "depends on" means the source is blocked by the target.
        if outward {
            RelationKind::BlockedBy
        } else {
            RelationKind::Blocks
        }
    } else if lower.contains("block") {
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

/// Setting an already-present version is a no-op when the issue has
/// several. A different value would discard information on the server.
fn check_fix_versions(
    key: &str,
    existing: Option<&JiraIssue>,
    milestone: &str,
) -> DomainResult<bool> {
    let versions: Vec<_> = existing
        .and_then(|issue| issue.fields.extra.get("fixVersions"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.get("name").and_then(Value::as_str))
        .collect();
    if versions.len() <= 1 {
        return Ok(true);
    }
    if versions
        .iter()
        .any(|v| unicode_eq_ignore_case(v, milestone))
    {
        return Ok(false);
    }
    Err(DomainError::InvalidInput(format!(
        "Work item '{key}' has multiple fixVersions ({}). Cannot replace them with the single milestone '{milestone}'",
        versions.join(", ")
    )))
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
                Some("number") => s
                    .trim()
                    .parse::<Number>()
                    .map(Value::Number)
                    .unwrap_or_else(|_| Value::String(s.clone())),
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

pub(crate) fn basic_auth_secrets(email: &str, api_token: &str) -> (String, Vec<String>) {
    let trimmed = api_token.trim();
    let credentials = format!("{}:{trimmed}", email.trim());
    let encoded = base64_encode(credentials.as_bytes());
    let header = format!("Basic {encoded}");
    let mut secrets = Vec::new();
    if !api_token.is_empty() {
        secrets.push(api_token.to_string());
    }
    if !trimmed.is_empty() && trimmed != api_token {
        secrets.push(trimmed.to_string());
    }
    if !encoded.is_empty() {
        secrets.push(encoded);
    }
    secrets.push(header.clone());
    (header, secrets)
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
    subtasks: Vec<JiraIssueRef>,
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
    fn priority_sort_is_advertised_and_compiled() {
        assert!(build_capabilities(false).filter.priority_sort);
        let query = compile_filter_to_jql(&FilterSpec {
            project: Some("PROJ".into()),
            sort: Some(SortOrder::PriorityDesc),
            ..Default::default()
        })
        .unwrap();
        assert!(query.ends_with("ORDER BY priority DESC"), "{query}");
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

        // The outward issue is the one blocked by PROJ-1.
        let reqs = server.requests();
        let link_body = reqs[0].body_json();
        assert_eq!(link_body["type"]["name"], "Blocks");
        assert_eq!(link_body["outwardIssue"]["key"], "PROJ-2");
        assert_eq!(link_body["inwardIssue"]["key"], "PROJ-1");
    }

    #[test]
    fn redacts_secrets_and_maps_item_404s() {
        let server = MockHttp::responses([
            MockResponse::status(500, r#"{"errorMessages":["leaked tok+secret"]}"#),
            MockResponse::status(404, r#"{"errorMessages":["Issue does not exist"]}"#),
        ]);
        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "tok+secret");

        let err = adapter.get_item("PROJ-1").unwrap_err();
        assert!(matches!(
            err,
            DomainError::Api { status: 500, ref message } if !message.contains("tok+secret") && message.contains("<redacted>")
        ));

        let not_found = adapter.delete_item("PROJ-404").unwrap_err();
        assert!(matches!(not_found, DomainError::ItemNotFound(ref k) if k == "PROJ-404"));
    }

    #[test]
    fn project_schema_propagates_401_and_404_and_tolerates_403_auxiliary() {
        let unauth_server = MockHttp::once(MockResponse::status(401, "{}"));
        let adapter = JiraAdapter::new(&unauth_server.url(), "u@e.com", "t");
        assert!(matches!(
            adapter.project_schema("PROJ"),
            Err(DomainError::Unauthorized)
        ));

        let not_found_server = MockHttp::once(MockResponse::status(404, "{}"));
        let adapter = JiraAdapter::new(&not_found_server.url(), "u@e.com", "t");
        assert!(matches!(
            adapter.project_schema("NOPE"),
            Err(DomainError::ProjectNotFound(ref k)) if k == "NOPE"
        ));

        let statuses = json!([{
            "id": "10001",
            "name": "Task",
            "statuses": [
                { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                { "id": "2", "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
                { "id": "3", "name": "Blocked", "statusCategory": { "key": "indeterminate" } },
                { "id": "4", "name": "Done", "statusCategory": { "key": "done" } },
                { "id": "5", "name": "Canceled", "statusCategory": { "key": "done" } }
            ]
        }]);
        let server = MockHttp::start(5, move |req| match req.path() {
            "/rest/api/3/project/PROJ/statuses" => MockResponse::ok(statuses.to_string()),
            "/rest/api/3/priority" => MockResponse::ok("[]"),
            "/rest/api/3/project/PROJ/components" => MockResponse::ok("[]"),
            "/rest/api/3/field" => MockResponse::ok("[]"),
            "/rest/api/3/user/assignable/search" => {
                assert_eq!(req.query_param("maxResults"), Some("1000"));
                MockResponse::status(403, "{}")
            }
            _ => MockResponse::not_found(),
        });
        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        let schema = adapter.project_schema("PROJ").unwrap();
        assert!(schema.assignable_users.is_empty());
        assert_eq!(schema.states.len(), 5);
    }

    #[test]
    fn jql_ident_order_by_stage_resolution_and_unbounded_rejection() {
        assert_eq!(jql_ident("PROJ"), "PROJ");
        assert_eq!(jql_ident("PROJ-123"), "PROJ-123");
        assert_eq!(jql_ident("MY-PROJ"), r#""MY-PROJ""#);
        for word in ["IN", "IS", "OR", "ON", "TO", "AS", "IF", "BY", "CF", "or"] {
            assert_eq!(jql_ident(word), format!(r#""{word}""#));
        }

        let statuses = json!([{
            "id": "10001",
            "name": "Task",
            "statuses": [
                { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                { "id": "2", "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
                { "id": "3", "name": "Blocked", "statusCategory": { "key": "indeterminate" } },
                { "id": "4", "name": "Done", "statusCategory": { "key": "done" } },
                { "id": "5", "name": "Canceled", "statusCategory": { "key": "done" } }
            ]
        }]);
        let search_page1 = json!({
            "issues": [],
            "nextPageToken": "p2",
            "isLast": false
        });
        let search_page2 = json!({
            "issues": [sample_jira_issue_json("PROJ-1", "Done", "done", false)],
            "nextPageToken": "p3",
            "isLast": false
        });
        let search_page3 = json!({
            "issues": [
                sample_jira_issue_json("PROJ-1", "Done", "done", false),
                {
                    "id": "10002",
                    "key": "PROJ-2",
                    "fields": {
                        "summary": "Second",
                        "status": { "name": "To Do", "statusCategory": { "key": "new" } },
                        "issuetype": { "name": "Task" },
                        "project": { "id": "10000", "key": "PROJ" }
                    }
                }
            ],
            "isLast": true
        });

        let server = MockHttp::start(7, move |req| match req.path() {
            "/rest/api/3/project/PROJ/statuses" => MockResponse::ok(statuses.to_string()),
            "/rest/api/3/field" => MockResponse::ok("[]"),
            "/rest/api/3/search/jql" => match req.query_param("nextPageToken") {
                None => MockResponse::ok(search_page1.to_string()),
                Some("p2") => MockResponse::ok(search_page2.to_string()),
                Some("p3") => MockResponse::ok(search_page3.to_string()),
                _ => MockResponse::not_found(),
            },
            "/rest/api/3/search/approximate-count" => MockResponse::ok(r#"{"count":42}"#),
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        assert!(matches!(
            adapter.search_items(
                &QueryInput::Native {
                    query: "ORDER BY updated DESC".into(),
                    project: None,
                },
                PageReq::new(10),
            ),
            Err(DomainError::InvalidInput(_))
        ));

        let scoped = adapter
            .compile_query_input(&QueryInput::Native {
                query: r#"summary ~ "project status" ORDER BY updated DESC"#.into(),
                project: Some("MY-PROJ".into()),
            })
            .unwrap();
        assert_eq!(
            scoped.unwrap(),
            r#"project = "MY-PROJ" AND (summary ~ "project status") ORDER BY updated DESC"#
        );

        let no_canceled = adapter
            .compile_query_input(&QueryInput::Filter(Box::new(FilterSpec {
                project: Some("PROJ".into()),
                stages_not_in: vec![StageCategory::Canceled],
                ..Default::default()
            })))
            .unwrap();
        assert_eq!(
            no_canceled.unwrap(),
            r#"project = PROJ AND status != "Canceled""#
        );

        let page = adapter
            .search_items(
                &QueryInput::Filter(Box::new(FilterSpec {
                    project: Some("PROJ".into()),
                    stages_not_in: vec![StageCategory::Blocked],
                    ..Default::default()
                })),
                PageReq::new(2),
            )
            .unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].key, "PROJ-1");
        assert_eq!(page.items[1].key, "PROJ-2");
        assert!(page.next_cursor.is_none());

        let count = adapter
            .count_items(&QueryInput::Filter(Box::new(FilterSpec {
                project: Some("PROJ".into()),
                ..Default::default()
            })))
            .unwrap();
        assert_eq!(count, Some(42));
    }

    #[test]
    fn list_relations_emits_parent_subtasks_inverts_overrides_and_fixes_depend() {
        let issue = json!({
            "id": "10",
            "key": "PROJ-10",
            "fields": {
                "summary": "Mid",
                "status": { "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "name": "Story" },
                "project": { "id": "1", "key": "PROJ" },
                "parent": { "id": "1", "key": "PROJ-1", "fields": { "summary": "Epic" } },
                "subtasks": [{ "id": "11", "key": "PROJ-11", "fields": { "summary": "Sub" } }],
                "issuelinks": [
                    {
                        "id": "l1",
                        "type": { "name": "Depend" },
                        "outwardIssue": { "id": "20", "key": "PROJ-20" }
                    },
                    {
                        "id": "l2",
                        "type": { "name": "Impedes" },
                        "inwardIssue": { "id": "21", "key": "PROJ-21" }
                    }
                ]
            }
        });
        let server = MockHttp::start(3, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/rest/api/3/issue/PROJ-10") => MockResponse::ok(issue.to_string()),
            ("POST", "/rest/api/3/issueLink") => MockResponse::status(201, ""),
            _ => MockResponse::not_found(),
        });
        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t").with_link_mappings(
            HashMap::from([("blocks".to_string(), "Impedes".to_string())]),
        );

        let rels = adapter.list_relations("PROJ-10").unwrap();
        assert_eq!(rels.len(), 4);
        assert_eq!(rels[0].kind, RelationKind::ChildOf);
        assert_eq!(rels[0].target_key, "PROJ-1");
        assert_eq!(rels[1].kind, RelationKind::ParentOf);
        assert_eq!(rels[1].target_key, "PROJ-11");
        assert_eq!(rels[2].kind, RelationKind::BlockedBy);
        assert_eq!(rels[2].target_key, "PROJ-20");
        assert_eq!(rels[3].kind, RelationKind::BlockedBy);
        assert_eq!(rels[3].target_key, "PROJ-21");

        adapter
            .add_relation(
                "PROJ-10",
                &RelationKind::Custom("depends".into()),
                "PROJ-30",
            )
            .unwrap();
        adapter
            .add_relation(
                "PROJ-10",
                &RelationKind::Custom("duplicated-by".into()),
                "PROJ-31",
            )
            .unwrap();
        let reqs = server.requests();
        assert_eq!(reqs[1].body_json()["outwardIssue"]["key"], "PROJ-30");
        assert_eq!(reqs[1].body_json()["inwardIssue"]["key"], "PROJ-10");
        assert_eq!(reqs[2].body_json()["outwardIssue"]["key"], "PROJ-10");
        assert_eq!(reqs[2].body_json()["inwardIssue"]["key"], "PROJ-31");
    }

    #[test]
    fn numeric_coercion_noise_fields_and_milestone_rules() {
        let num_schema = JiraFieldSchema {
            field_type: "number".into(),
            items: None,
        };
        assert_eq!(
            attribute_value_to_jira_json(
                "cf_1",
                &AttributeValue::Text("5".into()),
                Some(&num_schema)
            ),
            json!(5)
        );
        assert_eq!(
            attribute_value_to_jira_json(
                "cf_1",
                &AttributeValue::Enum("3.5".into()),
                Some(&num_schema)
            ),
            json!(3.5)
        );
        assert!(JIRA_NOISE_FIELDS.contains(&"fixVersions"));
        let extra = HashMap::from([("sprint".to_string(), json!({ "name": "Sprint 1" }))]);
        assert_eq!(extract_milestone(&extra), None);
    }

    #[test]
    fn confluence_space_id_cql_escape_labels_move_and_urls() {
        let spaces_resp = json!({ "results": [{ "id": "42001", "key": "ENG" }] });
        let page_resp = json!({
            "id": "100",
            "title": "Guide",
            "status": "current",
            "spaceId": "42001",
            "version": { "number": 2, "createdAt": "2026-05-01T10:00:00Z" },
            "body": { "storage": { "value": "<p>Body</p>" } }
        });
        let search_resp = json!({
            "results": [{
                "content": {
                    "id": "100",
                    "title": "Guide",
                    "space": { "id": 42001, "key": "ENG" },
                    "_links": { "webui": "https://other.example/page/100" }
                }
            }],
            "totalSize": 1
        });
        let labels_resp = json!({ "results": [{ "name": "old" }] });
        let atts_resp = json!({
            "results": [{
                "id": "a1",
                "title": "doc.pdf",
                "_links": { "download": "/download/attachments/100/doc.pdf" }
            }]
        });
        let comment_resp = json!({
            "id": "cm1",
            "body": { "storage": { "value": "<p>hi</p>" } }
        });

        let server = MockHttp::start(11, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/wiki/api/v2/spaces") => MockResponse::ok(spaces_resp.to_string()),
            ("GET", "/wiki/api/v2/pages") => {
                assert_eq!(req.query_param("space-id"), Some("42001"));
                MockResponse::ok(json!({ "results": [page_resp] }).to_string())
            }
            ("GET", "/wiki/rest/api/search") => {
                let cql = urlencoding::decode(req.query_param("cql").unwrap()).unwrap();
                assert_eq!(cql, r#"type=page AND text~"a\\b \"c\"""#);
                MockResponse::ok(search_resp.to_string())
            }
            ("GET", "/wiki/rest/api/content/100/label") => {
                MockResponse::ok(labels_resp.to_string())
            }
            ("POST", "/wiki/rest/api/content/100/label") => MockResponse::ok("{}"),
            ("DELETE", "/wiki/rest/api/content/100/label") => MockResponse::status(204, ""),
            ("GET", "/wiki/api/v2/pages/100") => MockResponse::ok(page_resp.to_string()),
            ("PUT", "/wiki/api/v2/pages/100") => MockResponse::ok(page_resp.to_string()),
            ("GET", "/wiki/api/v2/pages/100/attachments") => {
                MockResponse::ok(atts_resp.to_string())
            }
            ("POST", "/wiki/api/v2/footer-comments") => MockResponse::ok(comment_resp.to_string()),
            _ => MockResponse::not_found(),
        });

        let adapter = JiraAdapter::new(&server.url(), "u@e.com", "t");
        let docs = adapter.list_docs(Some("ENG"), PageReq::new(10)).unwrap();
        assert_eq!(docs.items.len(), 1);
        let hits = adapter.search_docs(r#"a\b "c""#, PageReq::new(10)).unwrap();
        assert_eq!(
            hits.items[0].url.as_deref(),
            Some("https://other.example/page/100")
        );

        let patched = adapter
            .patch_doc(
                "100",
                &DocPatch {
                    labels: LabelPatch::Modify {
                        add: vec!["new".into()],
                        remove: vec!["old".into()],
                    },
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(patched.labels.len(), 1);
        assert_eq!(patched.labels[0].name, "new");

        // Label-only patch must NOT send PUT /pages/100
        assert!(
            !server
                .requests()
                .iter()
                .any(|r| r.method == "PUT" && r.path() == "/wiki/api/v2/pages/100")
        );

        adapter.move_doc("100", Some("200")).unwrap();
        let put_req = server
            .requests()
            .into_iter()
            .find(|r| r.method == "PUT" && r.path() == "/wiki/api/v2/pages/100")
            .unwrap();
        assert_eq!(put_req.body_json()["parentId"], "200");

        let atts = adapter.list_doc_attachments("100").unwrap();
        assert_eq!(
            atts[0].url.as_deref(),
            Some(format!("{}/wiki/download/attachments/100/doc.pdf", server.url()).as_str())
        );

        adapter.add_doc_comment("100", "**bold**").unwrap();
        let comment_req = server
            .requests()
            .into_iter()
            .find(|r| r.path() == "/wiki/api/v2/footer-comments")
            .unwrap();
        assert_eq!(
            comment_req.body_json()["body"]["value"],
            "<p><strong>bold</strong></p>"
        );
    }
}
