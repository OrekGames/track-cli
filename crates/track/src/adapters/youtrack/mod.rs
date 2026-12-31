//! JetBrains YouTrack REST API adapter implementing all v3.0 ports including
//! Knowledge Base (Articles), Comment Attachments, Label Writes, and Schema DDL.

mod models;

use chrono::{DateTime, NaiveDate, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ureq::unversioned::multipart::Form;

use self::models::*;
use crate::adapters::http::{self, AuthedHttp, RawPage, fetch_pages_to_end};
use crate::domain::query::parse_offset_cursor;
use crate::domain::*;
use crate::ports::*;

const DEFAULT_ISSUE_FIELDS: &str = "id,idReadable,summary,description,project(id,name,shortName),customFields(name,$type,value(name,login,isResolved,text,minutes,presentation,color(id))),tags(id,name),created,updated,resolved,parent(issues(idReadable))";
const DEFAULT_PROJECT_FIELDS: &str = "id,name,shortName,description";
const DEFAULT_ARTICLE_FIELDS: &str = "id,idReadable,summary,content,project(id,name,shortName),parentArticle(id,idReadable,summary),hasChildren,tags(id,name),created,updated,reporter(login,name)";
const USER_FIELDS: &str = "id,login,fullName";
const TAG_FIELDS: &str = "id,name,color(id,background,foreground)";
const COMMENT_FIELDS: &str = "id,text,author(login,name),created";
const ISSUE_ATTACHMENT_FIELDS: &str =
    "id,name,size,mimeType,url,created,author(login,name),comment(id)";
const ARTICLE_ATTACHMENT_FIELDS: &str = "id,name,size,mimeType,url,created,author(login,name)";
const CUSTOM_FIELD_FIELDS: &str = "id,name,fieldType(id,presentation),instances(id)";
const BUNDLE_FIELDS: &str = "id,name,$type,values(id,name,description,isResolved,ordinal)";
const PROJECT_CUSTOM_FIELD_FIELDS: &str = "id,canBeEmpty,defaultValues(id),emptyFieldText,field(id,name,fieldType(id,presentation)),bundle(id,values(id,name,isResolved,ordinal))";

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

fn bearer_auth_secrets(token: &str) -> (String, Vec<String>) {
    let trimmed = token.trim();
    let header = format!("Bearer {trimmed}");
    let mut secrets = Vec::new();
    if !token.is_empty() {
        secrets.push(token.to_string());
    }
    if !trimmed.is_empty() && trimmed != token {
        secrets.push(trimmed.to_string());
    }
    if !trimmed.is_empty() {
        secrets.push(header.clone());
    }
    (header, secrets)
}

fn map_item_404(key: &str, err: DomainError) -> DomainError {
    match err {
        DomainError::Api { status: 404, .. } => DomainError::ItemNotFound(key.to_string()),
        other => other,
    }
}

/// Hexagonal adapter for JetBrains YouTrack REST API.
pub struct YouTrackAdapter {
    http: AuthedHttp,
    base_url: String,
    auth_header: String,
    link_types: LinkTypeMap,
    capabilities: Capabilities,
    /// Maps lowercased project shortName -> `(canonical_short_name, internal_id)`.
    project_id_cache: Mutex<HashMap<String, (String, String)>>,
    /// Native field types are more specific than the portable schema. Keep only
    /// names and types for each project seen during this invocation.
    field_kinds: Mutex<HashMap<String, Arc<ProjectFieldKinds>>>,
}

impl YouTrackAdapter {
    /// Create a new YouTrack adapter authenticated with a permanent Bearer token.
    pub fn new(base_url: &str, token: &str) -> Self {
        let (auth_header, secrets) = bearer_auth_secrets(token);
        Self {
            http: AuthedHttp::new(
                http::agent(false),
                "Authorization",
                auth_header.clone(),
                secrets,
                youtrack_error_message,
            ),
            base_url: base_url.trim_end_matches('/').to_string(),
            auth_header,
            link_types: LinkTypeMap::new(LINK_TYPE_DEFAULTS, HashMap::new()),
            capabilities: build_capabilities(),
            project_id_cache: Mutex::new(HashMap::new()),
            field_kinds: Mutex::new(HashMap::new()),
        }
    }

    /// Configure whether to trust OS / `SSL_CERT_FILE` certificate roots.
    pub fn with_system_certs(mut self, use_system_certs: bool) -> Self {
        self.http = AuthedHttp::new(
            http::agent(use_system_certs),
            "Authorization",
            self.auth_header.clone(),
            self.http.secrets().to_vec(),
            youtrack_error_message,
        );
        self
    }

    /// Override canonical -> native YouTrack link type mappings.
    pub fn with_link_mappings(mut self, mappings: HashMap<String, String>) -> Self {
        let mappings = LinkTypeMap::normalize_overrides(mappings, self.relation_aliases());
        self.link_types = LinkTypeMap::new(LINK_TYPE_DEFAULTS, mappings);
        self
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

    fn get_json_opt<T: DeserializeOwned>(&self, url: &str) -> DomainResult<Option<T>> {
        match self.get_json(url) {
            Ok(v) => Ok(Some(v)),
            Err(DomainError::Api { status: 404, .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn post(&self, url: &str, body: &impl Serialize) -> DomainResult<http::Response> {
        self.http.send_json(
            self.http
                .agent()
                .post(url)
                .header("Accept", "application/json"),
            body,
        )
    }

    fn post_json<T: DeserializeOwned>(&self, url: &str, body: &impl Serialize) -> DomainResult<T> {
        let response = self.post(url, body)?;
        self.http.read_json(response)
    }

    fn delete(&self, url: &str) -> DomainResult<()> {
        self.http.delete(url)
    }

    fn get_all_pages<T: DeserializeOwned>(
        &self,
        what: &str,
        url_base: &str,
    ) -> DomainResult<Vec<T>> {
        const PAGE: usize = 100;
        let sep = if url_base.contains('?') { '&' } else { '?' };
        let mut skip = 0;
        fetch_pages_to_end(what, || {
            let page: Vec<T> =
                self.get_json(&format!("{url_base}{sep}$top={PAGE}&$skip={skip}"))?;
            let len = page.len();
            skip += len;
            Ok(RawPage {
                items: page,
                last: len < PAGE,
            })
        })
    }

    fn post_built_attachment_form<T: DeserializeOwned>(
        &self,
        url: &str,
        form: Form<'_>,
        silent: bool,
    ) -> DomainResult<Vec<T>> {
        let mut url = url.to_string();
        if silent {
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push_str(&format!("{sep}muteUpdateNotifications=true"));
        }
        let response = self
            .http
            .authorized(
                self.http
                    .agent()
                    .post(&url)
                    .header("Accept", "application/json"),
            )
            .send(form)
            .map_err(|err| self.http.map_err(err))?;
        self.http.read_json(self.http.check_response(response)?)
    }

    fn post_attachment_form<T: DeserializeOwned>(
        &self,
        url: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<T>> {
        let form = http::file_form("upload", &upload.files)?;
        self.post_built_attachment_form(url, form, upload.silent)
    }

    fn get_raw_issue(&self, key: &str) -> DomainResult<YtIssue> {
        let enc_key = urlencoding::encode(key);
        self.get_json(&format!(
            "{}/api/issues/{enc_key}?fields={DEFAULT_ISSUE_FIELDS}",
            self.base_url
        ))
        .map_err(|err| map_item_404(key, err))
    }

    fn list_raw_tags(&self) -> DomainResult<Vec<YtIssueTag>> {
        self.get_all_pages(
            "YouTrack tags",
            &format!(
                "{}/api/issueTags?fields={TAG_FIELDS},issues(id)",
                self.base_url
            ),
        )
    }

    fn load_project_fields(
        &self,
        project_id: &str,
    ) -> DomainResult<(Vec<YtProjectCustomFieldExt>, Arc<ProjectFieldKinds>)> {
        let enc_id = urlencoding::encode(project_id);
        let fields = self.get_all_pages(
            &format!("project '{project_id}' custom fields"),
            &format!(
                "{}/api/admin/projects/{enc_id}/customFields?fields={PROJECT_CUSTOM_FIELD_FIELDS}",
                self.base_url
            ),
        )?;
        let kinds = Arc::new(ProjectFieldKinds::from_fields(&fields)?);
        self.field_kinds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(project_id.to_owned(), Arc::clone(&kinds));
        Ok((fields, kinds))
    }

    fn cached_field_kinds(&self, project_id: &str) -> Option<Arc<ProjectFieldKinds>> {
        self.field_kinds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(project_id)
            .cloned()
    }

    fn project_field_kinds(&self, project_id: &str) -> DomainResult<Arc<ProjectFieldKinds>> {
        match self.cached_field_kinds(project_id) {
            Some(kinds) => Ok(kinds),
            None => Ok(self.load_project_fields(project_id)?.1),
        }
    }

    /// Issue field order can differ from project order. Use the schema's
    /// primary workflow whenever the issue alone cannot identify it.
    fn primary_state_name(&self, issue: &YtIssue) -> DomainResult<Option<String>> {
        let state_names = || {
            issue.custom_fields.iter().filter_map(|cf| match cf {
                YtCustomField::State { name, .. } => Some(name.as_str()),
                _ => None,
            })
        };
        let mut names = state_names();
        let Some(first) = names.next() else {
            return Ok(None);
        };
        let id = &issue.project.id;
        let primary = if names.next().is_some() {
            self.project_field_kinds(id)?.primary_state.clone()
        } else {
            self.cached_field_kinds(id)
                .and_then(|kinds| kinds.primary_state.clone())
                .or_else(|| Some(first.to_string()))
        };
        if let Some(name) = primary
            && state_names()
                .filter(|candidate| unicode_eq_ignore_case(candidate, &name))
                .count()
                == 1
        {
            return Ok(Some(name));
        }
        Err(DomainError::Conflict(format!(
            "Cannot identify the primary YouTrack workflow for '{}'",
            issue.id_readable
        )))
    }

    fn list_raw_projects(&self) -> DomainResult<Vec<YtProject>> {
        self.get_all_pages(
            "YouTrack projects",
            &format!(
                "{}/api/admin/projects?fields={DEFAULT_PROJECT_FIELDS}",
                self.base_url
            ),
        )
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

    fn resolve_project_entry(&self, identifier: &str) -> DomainResult<(String, String)> {
        let folded = case_key(identifier);
        {
            let cache = self
                .project_id_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get(&folded) {
                return Ok(entry.clone());
            }
            if let Some(entry) = cache.values().find(|(_, id)| id == identifier) {
                return Ok(entry.clone());
            }
        }
        let projects = self.list_raw_projects()?;
        let mut cache = self
            .project_id_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        for p in projects {
            let k = case_key(&p.short_name);
            let entry = (p.short_name, p.id);
            if k == folded || entry.1 == identifier {
                found = Some(entry.clone());
            }
            cache.insert(k, entry);
        }
        found.ok_or_else(|| DomainError::ProjectNotFound(identifier.to_string()))
    }

    fn resolve_project_id_internal(&self, identifier: &str) -> DomainResult<String> {
        if looks_like_youtrack_id(identifier) {
            return Ok(identifier.to_string());
        }
        self.resolve_project_entry(identifier).map(|(_, id)| id)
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
        let enc_id = urlencoding::encode(issue_id);
        self.get_all_pages(
            &format!("issue '{issue_id}' links"),
            &format!(
                "{}/api/issues/{enc_id}/links?fields=id,direction,linkType(id,name,sourceToTarget,targetToSource,directed),issues(id,idReadable,summary)",
                self.base_url
            ),
        )
        .map_err(|err| map_item_404(issue_id, err))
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
        let enc_source = urlencoding::encode(source_issue_id);
        let enc_bucket = urlencoding::encode(bucket_id);
        let url = format!(
            "{}/api/issues/{enc_source}/links/{enc_bucket}/issues",
            self.base_url
        );
        self.post(&url, &json!({ "idReadable": target_issue_id }))
            .map_err(|err| map_item_404(source_issue_id, err))?;
        Ok(())
    }

    fn post_item(&self, cmd: &CreateWorkItem) -> DomainResult<YtIssue> {
        if cmd.milestone.is_some() {
            return Err(DomainError::Unsupported(
                "YouTrack does not support a built-in milestone field".to_string(),
            ));
        }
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
        if !cmd.assignees.is_empty() || !cmd.attributes.is_empty() {
            let kinds = self.project_field_kinds(&project_id)?;
            if !cmd.assignees.is_empty() {
                custom_fields.push(assignee_update(kinds.assignee(), &cmd.assignees)?);
            }
            for (name, val) in &cmd.attributes {
                let kind = kinds.get(name);
                if kind.is_none()
                    && matches!(
                        val,
                        AttributeValue::Enum(_)
                            | AttributeValue::MultiEnum(_)
                            | AttributeValue::User(_)
                    )
                {
                    return Err(DomainError::Conflict(format!(
                        "Cannot determine the native YouTrack type for field '{name}'"
                    )));
                }
                if let Some(cf) = attribute_to_yt_update(name, Some(val), kind) {
                    custom_fields.push(cf);
                }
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

        self.post_json(
            &format!("{}/api/issues?fields={DEFAULT_ISSUE_FIELDS}", self.base_url),
            &create,
        )
    }

    fn link_subtask(&self, child: &str, parent: &str) -> DomainResult<()> {
        let bucket_id = self.find_link_bucket(child, "Subtask", &["INWARD"])?;
        self.add_issue_to_link_bucket(child, &bucket_id, parent)
    }

    fn unlink_existing_parents(
        &self,
        key: &str,
        keep_parent: Option<&str>,
    ) -> DomainResult<(Option<String>, bool)> {
        let links = self.get_raw_issue_links(key)?;
        let enc_key = urlencoding::encode(key);
        let mut bucket_id = None;
        let mut already_linked = false;
        for link in links {
            if unicode_eq_ignore_case(&link.link_type.name, "Subtask")
                && link
                    .direction
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case("INWARD"))
            {
                if bucket_id.is_none() {
                    bucket_id = Some(link.id.clone());
                }
                let enc_bucket = urlencoding::encode(&link.id);
                for target in link.issues {
                    let target_key = target.id_readable.as_deref().unwrap_or(&target.id);
                    if keep_parent.is_some_and(|kp| target_key == kp || target.id == kp) {
                        already_linked = true;
                        continue;
                    }
                    let enc_target = urlencoding::encode(&target.id);
                    self.delete(&format!(
                        "{}/api/issues/{enc_key}/links/{enc_bucket}/issues/{enc_target}",
                        self.base_url
                    ))?;
                }
            }
        }
        Ok((bucket_id, already_linked))
    }

    /// None means that no configured priority can satisfy the filter.
    fn compile_query_input(&self, query: &QueryInput) -> DomainResult<Option<String>> {
        let compiled = match query {
            QueryInput::Filter(spec) => {
                let needs_schema = spec.project.is_some()
                    && (!spec.stages_in.is_empty()
                        || !spec.stages_not_in.is_empty()
                        || !spec.statuses_in.is_empty()
                        || !spec.priorities_in.is_empty());
                let mut priorities = BTreeSet::new();
                let mut collect_priorities = |fields: &[YtProjectCustomFieldExt]| {
                    for field in fields
                        .iter()
                        .filter(|f| unicode_eq_ignore_case(&f.field.name, "Priority"))
                    {
                        if let Some(bundle) = &field.bundle {
                            for value in &bundle.values {
                                if spec
                                    .priorities_in
                                    .contains(&infer_priority_level(&value.name))
                                {
                                    priorities.insert(value.name.clone());
                                }
                            }
                        }
                    }
                };
                let schema = if needs_schema && let Some(ref project) = spec.project {
                    let project_id = self.resolve_project_id_internal(project)?;
                    let (raw_fields, _) = self.load_project_fields(&project_id)?;
                    collect_priorities(&raw_fields);
                    Some(extract_state_schema(&raw_fields))
                } else {
                    if !spec.priorities_in.is_empty() {
                        // Different projects can use different names for the same level.
                        #[derive(Deserialize)]
                        struct ProjectFields {
                            #[serde(rename = "customFields")]
                            fields: Vec<YtProjectCustomFieldExt>,
                        }
                        let projects: Vec<ProjectFields> = self.get_all_pages("YouTrack project priorities",
                            &format!("{}/api/admin/projects?fields=id,customFields(id,field(name),bundle(values(name)))", self.base_url))?;
                        for project in projects {
                            collect_priorities(&project.fields);
                        }
                    }
                    None
                };
                let compiled =
                    compile_filter_to_youtrack_with_schema(spec, schema.as_ref(), &priorities)?;
                if !spec.priorities_in.is_empty() && priorities.is_empty() {
                    return Ok(None);
                }
                Ok(compiled)
            }
            QueryInput::Native { query, project } => {
                let q = query.trim();
                match project.as_deref() {
                    Some(p) if !contains_unquoted_yt_project(q) => {
                        let proj_clause = format!("project: {}", yt_value(p)?);
                        if q.is_empty() {
                            Ok(proj_clause)
                        } else {
                            let (filter_part, sort_part) = split_yt_sort_by(q);
                            let wrapped = if contains_unquoted_yt_or(filter_part) {
                                format!("({filter_part})")
                            } else {
                                filter_part.to_string()
                            };
                            if let Some(sort) = sort_part {
                                if wrapped.is_empty() {
                                    Ok(format!("{proj_clause} {sort}"))
                                } else {
                                    Ok(format!("{proj_clause} {wrapped} {sort}"))
                                }
                            } else {
                                Ok(format!("{proj_clause} {wrapped}"))
                            }
                        }
                    }
                    _ => Ok(q.to_string()),
                }
            }
        };
        compiled.map(Some)
    }

    fn issue_to_work_item(&self, issue: YtIssue) -> DomainResult<WorkItem> {
        let primary = self.primary_state_name(&issue)?;
        let mut status: Option<WorkflowStatus> = None;
        let mut priority: Option<Priority> = None;
        let mut kind: Option<String> = None;
        let mut assignees: Vec<ActorRef> = Vec::new();
        let mut attributes: BTreeMap<String, AttributeValue> = BTreeMap::new();

        for cf in issue.custom_fields {
            // Keep known, unset attributes selectable. Core fields have dedicated slots.
            let core = match &cf {
                YtCustomField::State { name, .. } => primary
                    .as_deref()
                    .is_some_and(|p| unicode_eq_ignore_case(name, p)),
                YtCustomField::SingleEnum { name, .. } => {
                    unicode_eq_ignore_case(name, "Priority") || unicode_eq_ignore_case(name, "Type")
                }
                YtCustomField::SingleUser { name, .. } | YtCustomField::MultiUser { name, .. } => {
                    unicode_eq_ignore_case(name, "Assignee")
                }
                _ => false,
            };
            if !core {
                attributes.insert(cf.name().to_owned(), AttributeValue::Json(Value::Null));
            }
            match cf {
                YtCustomField::State { name, value } => {
                    if core {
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
                YtCustomField::SingleOwned { name, value }
                | YtCustomField::SingleVersion { name, value }
                | YtCustomField::SingleBuild { name, value } => {
                    if let Some(v) = value {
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
                YtCustomField::MultiUser { name, value } => {
                    if assignees.is_empty() && unicode_eq_ignore_case(&name, "Assignee") {
                        assignees.extend(value.into_iter().map(|u| ActorRef {
                            id: None,
                            handle: u.login,
                            name: u.name,
                        }));
                    } else {
                        attributes.insert(
                            name,
                            AttributeValue::MultiEnum(value.into_iter().map(|u| u.login).collect()),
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
                YtCustomField::MultiEnum { name, value }
                | YtCustomField::MultiOwned { name, value }
                | YtCustomField::MultiVersion { name, value }
                | YtCustomField::MultiBuild { name, value } => {
                    attributes.insert(
                        name,
                        AttributeValue::MultiEnum(value.into_iter().map(|v| v.name).collect()),
                    );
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
        let parent_key = issue
            .parent
            .and_then(|p| p.issues.into_iter().find_map(|i| i.id_readable));
        let url = Some(format!("{}/issue/{}", self.base_url, issue.id_readable));

        Ok(WorkItem {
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
                    issues_count: None,
                    id: Some(t.id),
                    name: t.name,
                    color: None,
                    description: None,
                })
                .collect(),
            parent_key,
            attributes,
            url,
            version: Some(issue.updated.timestamp_millis().to_string()),
            created_at: issue.created,
            updated_at: issue.updated,
            resolved_at: issue.resolved,
        })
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
                    issues_count: None,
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
        knowledge_base: true,
        knowledge_hierarchy: true,
        knowledge_comments: true,
        history: true,
        item_attachments: true,
        comment_attachments: true,
        doc_attachments: true,
        atomic_batch: false,
        label_write: true,
        schema_ddl: true,
        // Pre-GET check_expected_version is enforced, but YouTrack has no atomic server-side CAS.
        optimistic_locking: false,
    }
}

// ============================================================================
// Port Implementations
// ============================================================================

impl Backend for YouTrackAdapter {
    fn issue_policy(&self) -> IssuePolicy {
        IssuePolicy {
            aliases: &[
                ("Assignee", IssueField::Assignee),
                ("Priority", IssueField::Priority),
                ("Type", IssueField::Kind),
            ],
            named_state_fields: true,
            milestone_read_only: Some("YouTrack does not support a built-in milestone field"),
            ..Default::default()
        }
    }

    fn check_assignee_count(&self, project: &str, count: usize) -> DomainResult<()> {
        if count > 1 {
            let id = self.resolve_project_id_internal(project)?;
            validate_assignee_count(self.project_field_kinds(&id)?.assignee(), count)?;
        }
        Ok(())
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
        let projects = self.list_raw_projects()?;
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
        let enc_id = urlencoding::encode(&id);
        let p: YtProject = self
            .get_json(&format!(
                "{}/api/admin/projects/{enc_id}?fields={DEFAULT_PROJECT_FIELDS}",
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
        self.resolve_project_entry(identifier).map(|(key, _)| key)
    }

    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema> {
        let project_id = self.resolve_project_id_internal(project_key)?;
        let enc_id = urlencoding::encode(&project_id);
        let (raw_fields, _) = self.load_project_fields(&project_id)?;

        let (status_field_name, states) = extract_state_schema(&raw_fields);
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
            let is_state = native_field_kind(&rf) == Some(YtFieldKind::State);
            let bundle_values = rf.bundle.map(|b| b.values).unwrap_or_default();

            if is_state {
                if unicode_eq_ignore_case(&rf.field.name, &status_field_name) {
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
                required_on_create: !rf.can_be_empty && rf.default_count.unwrap_or_default() == 0,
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
                "{}/api/admin/projects/{enc_id}/team?fields=users(id,login,fullName)",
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
        let tags = self.list_raw_tags()?;
        Ok(tags.into_iter().map(yt_tag_to_label).collect())
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        let raw = self.get_raw_issue(key)?;
        self.issue_to_work_item(raw)
    }

    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>> {
        let Some(yt_query) = self.compile_query_input(query)? else {
            return Ok(Page {
                items: Vec::new(),
                next_cursor: None,
                total: Some(0),
            });
        };

        let limit = if page.limit == 0 { 50 } else { page.limit };
        let skip = parse_offset_cursor(page.cursor.as_deref())?;

        let raw: Vec<YtIssue> = self.get_json(&format!(
            "{}/api/issues?query={}&fields={DEFAULT_ISSUE_FIELDS}&$top={limit}&$skip={skip}",
            self.base_url,
            urlencoding::encode(&yt_query),
        ))?;

        let count = raw.len();
        let items: Vec<WorkItem> = raw
            .into_iter()
            .map(|i| self.issue_to_work_item(i))
            .collect::<DomainResult<_>>()?;

        if count < limit {
            let total = if skip > 0 && count == 0 {
                None
            } else {
                Some((skip + count) as u64)
            };
            return Ok(Page {
                items,
                next_cursor: None,
                total,
            });
        }

        // Only issue the best-effort count call on the first full page so
        // pagination hints show totals without multiplying requests on `--all` walks.
        let total = if skip == 0 {
            self.count_issues_with_retry(&yt_query, 1, Duration::ZERO)
                .ok()
                .flatten()
        } else {
            None
        };
        let next_cursor = if total.is_none_or(|t| ((skip + count) as u64) < t) {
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
        let Some(yt_query) = self.compile_query_input(query)? else {
            return Ok(Some(0));
        };
        self.count_issues_with_retry(&yt_query, 4, Duration::from_millis(400))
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
        let partial = |key: &str, step, err: DomainError| DomainError::PartialCreate {
            key: key.to_string(),
            step,
            message: err.to_string(),
        };
        let mut item = if let Some(key) = existing {
            let item = self
                .get_item(key)
                .map_err(|err| partial(key, "resume", err))?;
            if !unicode_eq_ignore_case(&item.project.key, &cmd.project_key)
                && item.project.id != cmd.project_key
            {
                return Err(partial(
                    key,
                    "resume",
                    DomainError::Conflict("project changed".into()),
                ));
            }
            item
        } else {
            let raw = self.post_item(cmd)?;
            let key = raw.id_readable.clone();
            checkpoint(&key).map_err(|err| partial(&key, "checkpoint", err))?;
            self.issue_to_work_item(raw)
                .map_err(|err| partial(&key, "created issue metadata", err))?
        };

        if let Some(ref parent_key) = cmd.parent_key
            && item.parent_key.as_ref() != Some(parent_key)
        {
            self.link_subtask(&item.key, parent_key)
                .map_err(|err| partial(&item.key, "parent link", err))?;
            item.parent_key = Some(parent_key.clone());
        }

        if let Some(ref initial_status) = cmd.initial_status
            && !match initial_status {
                TransitionTarget::StatusName(name) => {
                    unicode_eq_ignore_case(&item.status.name, name)
                }
                TransitionTarget::Stage { stage } => item.status.stage == *stage,
            }
        {
            item = self
                .transition_item(
                    &item.key,
                    &TransitionRequest {
                        target: initial_status.clone(),
                        transition_attributes: BTreeMap::new(),
                        comment: None,
                        expected_version: None,
                    },
                )
                .map_err(|err| partial(&item.key, "initial transition", err))?;
        }

        Ok(item)
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        if !matches!(patch.milestone, Patch::Unchanged) {
            return Err(DomainError::Unsupported(
                "YouTrack does not support a built-in milestone field".to_string(),
            ));
        }
        if patch.is_empty() {
            return self.get_item(key);
        }

        let needs_existing = matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. })
            || patch.expected_version.is_some()
            || !matches!(patch.assignees, Patch::Unchanged)
            || !patch.attributes.is_empty();

        let existing = if needs_existing {
            let raw = self.get_raw_issue(key)?;
            let current_ver = raw.updated.timestamp_millis().to_string();
            check_expected_version(
                patch.expected_version.as_deref(),
                Some(current_ver.as_str()),
                key,
            )?;
            Some(raw)
        } else {
            None
        };

        let resolve_field_kind = |name: &str| -> DomainResult<Option<YtFieldKind>> {
            if let Some(ref raw) = existing
                && let Some(cf) = raw
                    .custom_fields
                    .iter()
                    .find(|f| unicode_eq_ignore_case(f.name(), name))
                && let Some(kind) = cf.field_kind()
            {
                return Ok(Some(kind));
            }
            if let Some(ref raw) = existing {
                return Ok(self.project_field_kinds(&raw.project.id)?.get(name));
            }
            Ok(None)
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

        if !patch.assignees.is_unchanged() {
            let kind = resolve_field_kind("Assignee")?.unwrap_or(YtFieldKind::SingleUser);
            let logins = patch
                .assignees
                .as_set()
                .map(Vec::as_slice)
                .unwrap_or_default();
            update.custom_fields.push(assignee_update(kind, logins)?);
        }

        let current_tags: Vec<String> = existing
            .as_ref()
            .map(|e| e.tags.iter().map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        if let Some(next_tags) = patch.labels.apply_to(&current_tags) {
            update.tags = Some(
                next_tags
                    .into_iter()
                    .map(YtTagIdentifier::from_name)
                    .collect(),
            );
        }

        for (name, val_opt) in &patch.attributes {
            let kind = resolve_field_kind(name)?;
            if let Some(cf) = attribute_to_yt_update(name, val_opt.as_ref(), kind) {
                update.custom_fields.push(cf);
            }
        }

        let has_post_body = update.summary.is_some()
            || update.description.is_some()
            || !update.custom_fields.is_empty()
            || update.tags.is_some();

        let enc_key = urlencoding::encode(key);
        let mut item = if has_post_body {
            let raw: YtIssue = self
                .post_json(
                    &format!(
                        "{}/api/issues/{enc_key}?fields={DEFAULT_ISSUE_FIELDS}",
                        self.base_url
                    ),
                    &update,
                )
                .map_err(|err| map_item_404(key, err))?;
            self.issue_to_work_item(raw).map_err(|err| {
                DomainError::Conflict(format!(
                    "YouTrack updated '{key}' but could not resolve its workflow: {err}"
                ))
            })?
        } else {
            self.get_item(key)?
        };

        match &patch.parent_key {
            Patch::Unchanged => {}
            Patch::Clear => {
                self.unlink_existing_parents(key, None)?;
                item.parent_key = None;
            }
            Patch::Set(parent_key) => {
                let (bucket_id, already_linked) =
                    self.unlink_existing_parents(key, Some(parent_key))?;
                if !already_linked {
                    let bucket = match bucket_id {
                        Some(id) => id,
                        None => self.find_link_bucket(key, "Subtask", &["INWARD"])?,
                    };
                    self.add_issue_to_link_bucket(key, &bucket, parent_key)?;
                }
                item.parent_key = Some(parent_key.clone());
            }
        }

        Ok(item)
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let current = self.get_raw_issue(key)?;
        let current_ver = current.updated.timestamp_millis().to_string();
        check_expected_version(
            req.expected_version.as_deref(),
            Some(current_ver.as_str()),
            key,
        )?;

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

        let state_field_name = self.primary_state_name(&current)?.ok_or_else(|| {
            DomainError::Conflict(format!("No YouTrack workflow field found on '{key}'"))
        })?;
        if [&state_field_name, &target_state_name]
            .iter()
            .any(|s| s.trim().is_empty() || s.contains(['{', '}']) || s.contains(char::is_control))
        {
            return Err(DomainError::InvalidInput(
                "YouTrack state field and status must be non-empty and cannot contain '{' or '}' or control characters".to_string(),
            ));
        }
        let command_query = format!("{state_field_name}: {target_state_name}");
        self.apply_command(&[key], &command_query)
            .map_err(|err| map_item_404(key, err))?;

        if !req.transition_attributes.is_empty() {
            let mut extra_update = YtUpdateIssue::default();
            for (name, val) in &req.transition_attributes {
                let kind = current
                    .custom_fields
                    .iter()
                    .find(|f| unicode_eq_ignore_case(f.name(), name))
                    .and_then(YtCustomField::field_kind);
                if let Some(cf) = attribute_to_yt_update(name, Some(val), kind) {
                    extra_update.custom_fields.push(cf);
                }
            }
            if !extra_update.custom_fields.is_empty() {
                let enc_key = urlencoding::encode(key);
                let _: YtIssue = self
                    .post_json(
                        &format!(
                            "{}/api/issues/{enc_key}?fields={DEFAULT_ISSUE_FIELDS}",
                            self.base_url
                        ),
                        &extra_update,
                    )
                    .map_err(|err| map_item_404(key, err))?;
            }
        }

        if let Some(ref comment) = req.comment {
            self.add_comment(key, comment)?;
        }

        self.get_item(key)
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let limit = if page.limit == 0 { 100 } else { page.limit };
        let skip = parse_offset_cursor(page.cursor.as_deref())?;
        let enc_key = urlencoding::encode(key);
        let raw: Vec<YtComment> = self
            .get_json(&format!(
                "{}/api/issues/{enc_key}/comments?fields={COMMENT_FIELDS}&$top={limit}&$skip={skip}",
                self.base_url
            ))
            .map_err(|err| map_item_404(key, err))?;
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
        let enc_key = urlencoding::encode(key);
        let created: YtComment = self
            .post_json(
                &format!(
                    "{}/api/issues/{enc_key}/comments?fields={COMMENT_FIELDS}",
                    self.base_url
                ),
                &json!({ "text": body }),
            )
            .map_err(|err| map_item_404(key, err))?;
        Ok(yt_comment_to_domain(created))
    }
}

impl DeletablePort for YouTrackAdapter {
    fn delete_item(&self, key: &str) -> DomainResult<()> {
        let enc_key = urlencoding::encode(key);
        self.delete(&format!("{}/api/issues/{enc_key}", self.base_url))
            .map_err(|err| map_item_404(key, err))
    }
}

impl GraphPort for YouTrackAdapter {
    fn relation_aliases(&self) -> &[(&str, RelationKind)] {
        super::SOURCE_DEPENDENCY_ALIASES
    }

    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        let types: Vec<YtIssueLinkType> = self.get_all_pages(
            "YouTrack issue link types",
            &format!(
                "{}/api/issueLinkTypes?fields=id,name,sourceToTarget,targetToSource,directed",
                self.base_url
            ),
        )?;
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
            let inward = dir.eq_ignore_ascii_case("INWARD");
            let kind = match self.link_types.configured_family(&native_name) {
                Some(RelationKind::Blocks) if !inward => RelationKind::BlockedBy,
                Some(RelationKind::Duplicates) if inward => RelationKind::DuplicatedBy,
                Some(RelationKind::ParentOf) if inward => RelationKind::ChildOf,
                Some(kind) => kind,
                None => infer_youtrack_relation_kind(&native_name, dir),
            };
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
                    RelationKind::Custom(_) => &["BOTH", "OUTWARD"],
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
        if bucket_id.is_empty()
            || target_id.is_empty()
            || bucket_id.contains('/')
            || target_id.contains('/')
        {
            return Err(DomainError::InvalidInput(format!(
                "Invalid YouTrack relation ID '{relation_id}': bucket_id and target_id must be non-empty and contain no '/'"
            )));
        }
        let enc_from = urlencoding::encode(from);
        let enc_bucket = urlencoding::encode(bucket_id);
        // Public relation IDs use readable keys. The link endpoint only accepts internal IDs.
        let target = self
            .get_raw_issue_links(from)?
            .into_iter()
            .find(|link| link.id == bucket_id)
            .and_then(|link| {
                link.issues.into_iter().find(|issue| {
                    issue.id == target_id || issue.id_readable.as_deref() == Some(target_id)
                })
            })
            .ok_or_else(|| {
                DomainError::NotFound(format!("relation '{relation_id}' on '{from}'"))
            })?;
        let enc_target = urlencoding::encode(&target.id);
        self.delete(&format!(
            "{}/api/issues/{enc_from}/links/{enc_bucket}/issues/{enc_target}",
            self.base_url
        ))
    }
}

impl KnowledgePort for YouTrackAdapter {
    fn get_doc(&self, key: &str) -> DomainResult<Document> {
        let enc_key = urlencoding::encode(key);
        let raw: YtArticle = self.get_json(&format!(
            "{}/api/articles/{enc_key}?fields={DEFAULT_ARTICLE_FIELDS}",
            self.base_url
        ))?;
        Ok(self.article_to_doc(raw))
    }

    fn list_docs(&self, project_key: Option<&str>, page: PageReq) -> DomainResult<Page<Document>> {
        match project_key {
            Some(proj) => self.search_docs(&format!("project: {}", yt_value(proj)?), page),
            None => self.search_docs("", page),
        }
    }

    fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>> {
        let limit = if page.limit == 0 { 50 } else { page.limit };
        let skip = parse_offset_cursor(page.cursor.as_deref())?;
        let trimmed = query.trim();
        let url = if trimmed.is_empty() {
            format!(
                "{}/api/articles?fields={DEFAULT_ARTICLE_FIELDS}&$top={limit}&$skip={skip}",
                self.base_url
            )
        } else {
            format!(
                "{}/api/articles?query={}&fields={DEFAULT_ARTICLE_FIELDS}&$top={limit}&$skip={skip}",
                self.base_url,
                urlencoding::encode(trimmed),
            )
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

    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        let project_id = self.resolve_project_id_internal(&cmd.project_key)?;
        let req = YtCreateArticle {
            project: YtIdRef { id: project_id },
            summary: cmd.title.clone(),
            content: cmd.body.clone(),
            parent_article: cmd
                .parent_key
                .as_ref()
                .map(|id| YtArticleIdRef::new(id.clone(), looks_like_youtrack_id(id))),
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
        let enc_key = urlencoding::encode(key);
        let needs_existing = matches!(patch.body, Patch::Set(BodyPatch::Append(_)))
            || matches!(patch.labels, LabelPatch::Modify { .. });
        let existing = if needs_existing {
            Some(self.get_json::<YtArticle>(&format!(
                "{}/api/articles/{enc_key}?fields={DEFAULT_ARTICLE_FIELDS}",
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
        let current_tags: Vec<String> = existing
            .as_ref()
            .map(|a| a.tags.iter().map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        if let Some(next_tags) = patch.labels.apply_to(&current_tags) {
            req.tags = Some(
                next_tags
                    .into_iter()
                    .map(YtTagIdentifier::from_name)
                    .collect(),
            );
        }

        let raw: YtArticle = self.post_json(
            &format!(
                "{}/api/articles/{enc_key}?fields={DEFAULT_ARTICLE_FIELDS}",
                self.base_url
            ),
            &req,
        )?;
        Ok(self.article_to_doc(raw))
    }

    fn delete_doc(&self, key: &str) -> DomainResult<()> {
        let enc_key = urlencoding::encode(key);
        self.delete(&format!("{}/api/articles/{enc_key}", self.base_url))
    }

    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        let enc_parent = urlencoding::encode(parent_key);
        let raw: Vec<YtArticle> = self.get_all_pages(
            &format!("article '{parent_key}' children"),
            &format!(
                "{}/api/articles/{enc_parent}/childArticles?fields={DEFAULT_ARTICLE_FIELDS}",
                self.base_url
            ),
        )?;
        Ok(raw.into_iter().map(|a| self.article_to_doc(a)).collect())
    }

    fn move_doc(&self, key: &str, new_parent_key: Option<&str>) -> DomainResult<Document> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct MoveBody {
            parent_article: Option<YtArticleIdRef>,
        }
        let body = MoveBody {
            parent_article: new_parent_key
                .map(|id| YtArticleIdRef::new(id.to_string(), looks_like_youtrack_id(id))),
        };
        let enc_key = urlencoding::encode(key);
        let raw: YtArticle = self.post_json(
            &format!(
                "{}/api/articles/{enc_key}?fields={DEFAULT_ARTICLE_FIELDS}",
                self.base_url
            ),
            &body,
        )?;
        Ok(self.article_to_doc(raw))
    }

    fn list_doc_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let limit = if page.limit == 0 { 100 } else { page.limit };
        let skip = parse_offset_cursor(page.cursor.as_deref())?;
        let enc_key = urlencoding::encode(key);
        let raw: Vec<YtComment> = self.get_json(&format!(
            "{}/api/articles/{enc_key}/comments?fields={COMMENT_FIELDS}&$top={limit}&$skip={skip}",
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
        let enc_key = urlencoding::encode(key);
        let created: YtComment = self.post_json(
            &format!(
                "{}/api/articles/{enc_key}/comments?fields={COMMENT_FIELDS}",
                self.base_url
            ),
            &json!({ "text": body }),
        )?;
        Ok(yt_comment_to_domain(created))
    }
}

impl HistoryPort for YouTrackAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        let enc_key = urlencoding::encode(key);
        let activities: Vec<YtActivity> = self
            .get_all_pages(
                &format!("issue '{key}' activity timeline"),
                &format!(
                    "{}/api/issues/{enc_key}/activities?categories=CustomFieldCategory&fields=id,timestamp,author(login,name),field(name,presentation),added(name,text,login,presentation),removed(name,text,login,presentation)",
                    self.base_url
                ),
            )
            .map_err(|err| map_item_404(key, err))?;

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
                // Keep secondary fields named State or Status distinct until
                // the service can match the project's primary workflow.
                field: raw_field.to_owned(),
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
        let enc_key = urlencoding::encode(key);
        let raw: Vec<YtAttachment> = self
            .get_all_pages(
                &format!("issue '{key}' attachments"),
                &format!(
                    "{}/api/issues/{enc_key}/attachments?fields={ISSUE_ATTACHMENT_FIELDS}",
                    self.base_url
                ),
            )
            .map_err(|err| map_item_404(key, err))?;
        Ok(raw
            .into_iter()
            .map(|a| yt_attachment_to_domain(a, &self.base_url))
            .collect())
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
        let enc_key = urlencoding::encode(key);
        let url = format!(
            "{}/api/issues/{enc_key}/attachments?fields={ISSUE_ATTACHMENT_FIELDS}",
            self.base_url
        );
        let raw: Vec<YtAttachment> = self
            .post_attachment_form(&url, upload)
            .map_err(|err| map_item_404(key, err))?;
        Ok(raw
            .into_iter()
            .map(|a| yt_attachment_to_domain(a, &self.base_url))
            .collect())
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
        // Build multipart form before creating the comment so missing/invalid files
        // fail cleanly without leaving an orphaned comment behind.
        let form = http::file_form("upload", &upload.files)?;
        let comment = self.add_comment(key, body)?;
        let enc_key = urlencoding::encode(key);
        let enc_comment = urlencoding::encode(&comment.id);
        let url = format!(
            "{}/api/issues/{enc_key}/comments/{enc_comment}/attachments?fields={ISSUE_ATTACHMENT_FIELDS}",
            self.base_url
        );
        let _: Vec<YtAttachment> = self
            .post_built_attachment_form(&url, form, upload.silent)
            .map_err(|err| map_item_404(key, err))?;
        Ok(comment)
    }
}

impl DocAttachmentPort for YouTrackAdapter {
    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        let enc_key = urlencoding::encode(doc_key);
        let raw: Vec<YtAttachment> = self.get_all_pages(
            &format!("article '{doc_key}' attachments"),
            &format!(
                "{}/api/articles/{enc_key}/attachments?fields={ARTICLE_ATTACHMENT_FIELDS}",
                self.base_url
            ),
        )?;
        Ok(raw
            .into_iter()
            .map(|a| yt_attachment_to_domain(a, &self.base_url))
            .collect())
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
        let enc_key = urlencoding::encode(doc_key);
        let url = format!(
            "{}/api/articles/{enc_key}/attachments?fields={ARTICLE_ATTACHMENT_FIELDS}",
            self.base_url
        );
        let raw: Vec<YtAttachment> = self.post_attachment_form(&url, upload)?;
        Ok(raw
            .into_iter()
            .map(|a| yt_attachment_to_domain(a, &self.base_url))
            .collect())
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
        let tags = self.list_raw_tags()?;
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
        let enc_id = urlencoding::encode(&existing.id);
        let updated: YtIssueTag = self.post_json(
            &format!(
                "{}/api/issueTags/{enc_id}?fields={TAG_FIELDS}",
                self.base_url
            ),
            &req,
        )?;
        Ok(yt_tag_to_label(updated))
    }

    fn delete_label(&self, name: &str) -> DomainResult<()> {
        let tags = self.list_raw_tags()?;
        let existing = tags
            .into_iter()
            .find(|t| t.name == name)
            .ok_or_else(|| DomainError::NotFound(format!("Label '{name}' not found")))?;
        let enc_id = urlencoding::encode(&existing.id);
        self.delete(&format!("{}/api/issueTags/{enc_id}", self.base_url))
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
        let raw: Vec<YtCustomFieldResponse> = self.get_all_pages(
            "YouTrack custom field definitions",
            &format!(
                "{}/api/admin/customFieldSettings/customFields?fields={CUSTOM_FIELD_FIELDS}",
                self.base_url
            ),
        )?;
        Ok(raw
            .into_iter()
            .map(|f| CustomFieldDefinition {
                id: f.id,
                name: f.name,
                field_type: f.field_type.id,
                instances_count: f.instances.len() as i32,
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
            instances_count: created.instances.len() as i32,
        })
    }

    fn list_bundles(&self, kind: BundleType) -> DomainResult<Vec<BundleDefinition>> {
        let path = bundle_wire_names(kind).0;
        let raw: Vec<YtBundleResponse> = self.get_all_pages(
            &format!("YouTrack {path} bundles"),
            &format!(
                "{}/api/admin/customFieldSettings/bundles/{path}?fields={BUNDLE_FIELDS}",
                self.base_url
            ),
        )?;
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
        let enc_bundle = urlencoding::encode(bundle_id);
        let mut results = Vec::with_capacity(values.len());
        for value in values {
            let created: YtBundleValueResponse = self.post_json(
                &format!(
                    "{}/api/admin/customFieldSettings/bundles/{path}/{enc_bundle}/values?fields=id,name,description,isResolved,ordinal",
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
        let (type_name, default_bundle_type) = match cmd.field_type {
            Some(ft) => {
                let (id, pcf) = field_type_wire_names(ft);
                let (_, bt) = field_type_id_wire_names(id)?;
                (pcf.to_string(), bt)
            }
            None => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct FieldTypeOnly {
                    field_type: YtFieldType,
                }
                let enc_field = urlencoding::encode(&cmd.field_id);
                let info: FieldTypeOnly = self.get_json(&format!(
                    "{}/api/admin/customFieldSettings/customFields/{enc_field}?fields=fieldType(id)",
                    self.base_url
                ))?;
                let (pcf, bt) = field_type_id_wire_names(&info.field_type.id)?;
                (pcf.to_string(), bt)
            }
        };
        let bundle = match &cmd.bundle_id {
            Some(id) => {
                let bt = cmd
                    .bundle_type
                    .map(|bt| bundle_wire_names(bt).1)
                    .or(default_bundle_type)
                    .ok_or_else(|| {
                        DomainError::InvalidInput(format!(
                            "Cannot attach bundle '{id}' to non-bundle field type '{type_name}' without an explicit bundle_type"
                        ))
                    })?;
                Some(YtBundleRef {
                    type_name: bt.to_string(),
                    id: id.clone(),
                })
            }
            None => None,
        };
        let req = YtAttachFieldRequest {
            type_name,
            field: YtIdRef {
                id: cmd.field_id.clone(),
            },
            bundle,
            can_be_empty: cmd.can_be_empty,
            empty_field_text: cmd.empty_field_text.clone(),
        };
        let enc_proj = urlencoding::encode(&project_id);
        let attached: YtProjectCustomFieldExt = self.post_json(
            &format!(
                "{}/api/admin/projects/{enc_proj}/customFields?fields={PROJECT_CUSTOM_FIELD_FIELDS}",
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
            required_on_create: !attached.can_be_empty
                && attached.default_count.unwrap_or_default() == 0,
            read_only_hint: None,
            values_exhaustive: !allowed_values.is_empty(),
            allowed_values,
        })
    }
}

// ============================================================================
// Filter Compilation & Conversion Helpers
// ============================================================================

/// Compile a portable [`FilterSpec`] into YouTrack query syntax without project schema context.
#[cfg(test)]
pub(crate) fn compile_filter_to_youtrack(spec: &FilterSpec) -> DomainResult<String> {
    compile_filter_to_youtrack_with_schema(spec, None, &BTreeSet::new())
}

fn compile_filter_to_youtrack_with_schema(
    spec: &FilterSpec,
    schema: Option<&(String, Vec<StatusSchemaDef>)>,
    priority_names: &BTreeSet<String>,
) -> DomainResult<String> {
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

    let state_field_name = schema.map_or("State", |(name, _)| name.as_str());
    let state_field_expr = yt_value(state_field_name)?;
    let mut parts: Vec<String> = Vec::new();

    if let Some(ref project) = spec.project {
        parts.push(format!("project: {}", yt_value(project)?));
    }

    if !spec.stages_in.is_empty() || !spec.stages_not_in.is_empty() {
        if let Some((_, states)) = schema
            && !states.is_empty()
        {
            let kept: Vec<&StatusSchemaDef> = states
                .iter()
                .filter(|st| {
                    (spec.stages_in.is_empty() || spec.stages_in.contains(&st.stage))
                        && !spec.stages_not_in.contains(&st.stage)
                })
                .collect();
            if kept.is_empty() {
                return Err(DomainError::InvalidInput(format!(
                    "Stage filter matches no workflow states in project '{}'",
                    spec.project.as_deref().unwrap_or_default()
                )));
            }
            if kept.len() < states.len() {
                let all_resolved_count = states.iter().filter(|st| st.stage.is_terminal()).count();
                let all_open_count = states.len() - all_resolved_count;
                let kept_resolved = kept.iter().filter(|st| st.stage.is_terminal()).count();
                let kept_open = kept.len() - kept_resolved;

                if kept_open == 0 && kept_resolved == all_resolved_count && all_resolved_count > 0 {
                    parts.push("#Resolved".to_string());
                } else if kept_resolved == 0 && kept_open == all_open_count && all_open_count > 0 {
                    parts.push("#Unresolved".to_string());
                } else {
                    let vals = kept
                        .into_iter()
                        .map(|st| yt_value(&st.name))
                        .collect::<DomainResult<Vec<_>>>()?;
                    parts.push(format!("{state_field_expr}: {}", vals.join(", ")));
                }
            }
        } else {
            let covers_all_open = |list: &[StageCategory]| {
                StageCategory::ALL
                    .iter()
                    .filter(|s| !s.is_terminal())
                    .all(|s| list.contains(s))
            };
            let covers_all_terminal = |list: &[StageCategory]| {
                list.contains(&StageCategory::Done) && list.contains(&StageCategory::Canceled)
            };

            if !spec.stages_not_in.is_empty() {
                let any_open_out = spec.stages_not_in.iter().any(|s| !s.is_terminal());
                let any_term_out = spec.stages_not_in.iter().any(|s| s.is_terminal());
                if covers_all_terminal(&spec.stages_not_in) && !any_open_out {
                    parts.push("#Unresolved".to_string());
                } else if covers_all_open(&spec.stages_not_in) && !any_term_out {
                    parts.push("#Resolved".to_string());
                } else {
                    return Err(DomainError::UnsupportedFilter(
                        "Fine-grained stages_not_in requires a project scope to resolve concrete YouTrack states"
                            .to_string(),
                    ));
                }
            }

            if !spec.stages_in.is_empty() {
                let has_open_in = spec.stages_in.iter().any(|s| !s.is_terminal());
                let has_term_in = spec.stages_in.iter().any(|s| s.is_terminal());
                if has_open_in && has_term_in {
                    if !(covers_all_open(&spec.stages_in) && covers_all_terminal(&spec.stages_in)) {
                        return Err(DomainError::UnsupportedFilter(
                            "Mixed open and terminal stages_in requires a project scope to resolve concrete YouTrack states"
                                .to_string(),
                        ));
                    }
                } else if covers_all_terminal(&spec.stages_in) {
                    parts.push("#Resolved".to_string());
                } else if covers_all_open(&spec.stages_in) {
                    parts.push("#Unresolved".to_string());
                } else if spec.stages_in == [StageCategory::InProgress] {
                    parts.push(format!("{state_field_expr}: {{In Progress}}"));
                } else {
                    return Err(DomainError::UnsupportedFilter(
                        "Fine-grained stages_in requires a project scope to resolve concrete YouTrack states"
                            .to_string(),
                    ));
                }
            }
        }
    }

    if !spec.statuses_in.is_empty() {
        let vals = spec
            .statuses_in
            .iter()
            .map(|s| yt_value(s))
            .collect::<DomainResult<Vec<_>>>()?;
        parts.push(format!("{state_field_expr}: {}", vals.join(", ")));
    }

    if !priority_names.is_empty() {
        let vals = priority_names
            .iter()
            .map(|name| yt_value(name))
            .collect::<DomainResult<Vec<_>>>()?;
        parts.push(format!("Priority: {}", vals.join(", ")));
    }

    if !spec.kinds_in.is_empty() {
        let vals = spec
            .kinds_in
            .iter()
            .map(|k| yt_value(k))
            .collect::<DomainResult<Vec<_>>>()?;
        parts.push(format!("Type: {}", vals.join(", ")));
    }

    if let Some(ref assignee) = spec.assignee {
        match assignee {
            AssigneeFilter::Me => parts.push("for: me".to_string()),
            AssigneeFilter::Unassigned => parts.push("#Unassigned".to_string()),
            AssigneeFilter::User(u) => parts.push(format!("for: {}", yt_value(u)?)),
        }
    }

    for label in &spec.labels_all {
        parts.push(format!("tag: {}", yt_value(label)?));
    }

    if !spec.labels_any.is_empty() {
        let vals = spec
            .labels_any
            .iter()
            .map(|l| yt_value(l))
            .collect::<DomainResult<Vec<_>>>()?;
        parts.push(format!("tag: {}", vals.join(", ")));
    }

    if let Some(ref parent) = spec.parent_key {
        parts.push(format!("Subtask of: {}", yt_value(parent)?));
    }

    if let Some(since) = spec.updated_since {
        parts.push(format!("updated: {} .. *", since.format("%Y-%m-%d")));
    }

    if let Some(ref text) = spec.text {
        let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
        parts.push(format!("\"{escaped}\""));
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

fn yt_value(s: &str) -> DomainResult<String> {
    if s.contains(['{', '}']) {
        return Err(DomainError::InvalidInput(format!(
            "YouTrack query value '{s}' cannot contain '{{' or '}}'"
        )));
    }
    if s.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                ':' | ',' | '(' | ')' | '[' | ']' | '"' | '\'' | '#' | '*' | '?' | '!' | '\\'
            )
    }) {
        Ok(format!("{{{s}}}"))
    } else {
        Ok(s.to_string())
    }
}

fn contains_unquoted_yt_project(query: &str) -> bool {
    let bytes = query.as_bytes();
    let needle = b"project:";
    let mut in_quotes = false;
    let mut in_braces = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_quotes {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if in_braces {
            if b == b'}' {
                in_braces = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b'{' => in_braces = true,
            _ if i + needle.len() <= bytes.len()
                && bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) =>
            {
                let before_ok =
                    i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
                if before_ok {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn contains_unquoted_yt_or(query: &str) -> bool {
    let bytes = query.as_bytes();
    let mut in_quotes = false;
    let mut in_braces = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_quotes {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if in_braces {
            if b == b'}' {
                in_braces = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b'{' => in_braces = true,
            _ if i + 2 <= bytes.len() && bytes[i..i + 2].eq_ignore_ascii_case(b"or") => {
                let before_ok = i > 0 && bytes[i - 1].is_ascii_whitespace();
                let after_ok = i + 2 < bytes.len() && bytes[i + 2].is_ascii_whitespace();
                if before_ok && after_ok {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn split_yt_sort_by(query: &str) -> (&str, Option<&str>) {
    let bytes = query.as_bytes();
    let needle = b"sort by:";
    let mut in_quotes = false;
    let mut in_braces = false;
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
        if in_quotes {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if in_braces {
            if b == b'}' {
                in_braces = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b'{' => in_braces = true,
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0
                && i + needle.len() <= bytes.len()
                && bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) =>
            {
                let before_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
                if before_ok {
                    return (query[..i].trim(), Some(query[i..].trim()));
                }
            }
            _ => {}
        }
        i += 1;
    }
    (query.trim(), None)
}

#[derive(Default)]
struct ProjectFieldKinds {
    kinds: HashMap<String, YtFieldKind>,
    primary_state: Option<String>,
}

impl ProjectFieldKinds {
    fn from_fields(fields: &[YtProjectCustomFieldExt]) -> DomainResult<Self> {
        let mut result = Self::default();
        for field in fields {
            let Some(kind) = native_field_kind(field) else {
                continue;
            };
            let name = &field.field.name;
            if result.kinds.insert(case_key(name), kind).is_some() {
                return Err(DomainError::Conflict(format!(
                    "Ambiguous YouTrack field '{name}' in project schema"
                )));
            }
            if kind == YtFieldKind::State && result.primary_state.is_none() {
                result.primary_state = Some(name.clone());
            }
        }
        Ok(result)
    }

    fn get(&self, name: &str) -> Option<YtFieldKind> {
        self.kinds.get(&case_key(name)).copied()
    }

    fn assignee(&self) -> YtFieldKind {
        self.get("Assignee").unwrap_or(YtFieldKind::SingleUser)
    }
}

fn native_field_kind(field: &YtProjectCustomFieldExt) -> Option<YtFieldKind> {
    let ty = field.field.field_type.as_ref()?;
    YtFieldKind::from_type_id(&ty.id)
        .or_else(|| {
            ty.presentation
                .as_deref()
                .and_then(YtFieldKind::from_type_id)
        })
        .or_else(|| {
            (ty.id.starts_with("state")
                || ty
                    .presentation
                    .as_deref()
                    .is_some_and(|p| p.starts_with("state")))
            .then_some(YtFieldKind::State)
        })
}

fn extract_state_schema(raw_fields: &[YtProjectCustomFieldExt]) -> (String, Vec<StatusSchemaDef>) {
    for rf in raw_fields {
        if native_field_kind(rf) == Some(YtFieldKind::State) {
            let mut states: Vec<StatusSchemaDef> = rf
                .bundle
                .as_ref()
                .map(|b| &b.values)
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, v)| StatusSchemaDef {
                    name: v.name.clone(),
                    aliases: vec![],
                    stage: infer_youtrack_stage(&v.name, v.is_resolved.unwrap_or(false)),
                    ordinal: v.ordinal.unwrap_or(i as i32),
                    is_default_for_stage: false,
                    allowed_from: None,
                    required_attributes: vec![],
                })
                .collect();
            mark_default_stage_statuses(&mut states);
            return (rf.field.name.clone(), states);
        }
    }
    ("State".to_string(), Vec::new())
}

fn validate_assignee_count(kind: YtFieldKind, count: usize) -> DomainResult<()> {
    if count > 1 && kind != YtFieldKind::MultiUser {
        return Err(DomainError::InvalidInput(
            "YouTrack Assignee accepts only one user in this project".into(),
        ));
    }
    Ok(())
}

/// Single-user fields clear with null, multi-user fields with an empty array.
fn assignee_update(kind: YtFieldKind, logins: &[String]) -> DomainResult<YtCustomFieldUpdate> {
    validate_assignee_count(kind, logins.len())?;
    let name = "Assignee".to_string();
    let user = |login: &String| YtLoginInput {
        login: login.clone(),
    };
    Ok(if kind == YtFieldKind::MultiUser {
        YtCustomFieldUpdate::MultiUser {
            name,
            value: logins.iter().map(user).collect(),
        }
    } else {
        YtCustomFieldUpdate::SingleUser {
            name,
            value: logins.first().map(user),
        }
    })
}

fn looks_like_youtrack_id(s: &str) -> bool {
    matches!(
        s.split_once('-'),
        Some((a, b))
            if !a.is_empty()
                && !b.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && b.bytes().all(|c| c.is_ascii_digit())
    )
}

fn attribute_to_yt_update(
    name: &str,
    val: Option<&AttributeValue>,
    kind: Option<YtFieldKind>,
) -> Option<YtCustomFieldUpdate> {
    let Some(val) = val else {
        return Some(YtCustomFieldUpdate::clear(name, kind));
    };
    let name_owned = name.to_string();
    match val {
        AttributeValue::Enum(v) => Some(match kind {
            Some(YtFieldKind::State) => YtCustomFieldUpdate::State {
                name: name_owned,
                value: Some(YtNameInput { name: v.clone() }),
            },
            Some(YtFieldKind::SingleOwned) => YtCustomFieldUpdate::SingleOwned {
                name: name_owned,
                value: Some(YtNameInput { name: v.clone() }),
            },
            Some(YtFieldKind::SingleVersion) => YtCustomFieldUpdate::SingleVersion {
                name: name_owned,
                value: Some(YtNameInput { name: v.clone() }),
            },
            Some(YtFieldKind::SingleBuild) => YtCustomFieldUpdate::SingleBuild {
                name: name_owned,
                value: Some(YtNameInput { name: v.clone() }),
            },
            Some(YtFieldKind::MultiEnum) => YtCustomFieldUpdate::MultiEnum {
                name: name_owned,
                value: vec![YtNameInput { name: v.clone() }],
            },
            Some(YtFieldKind::MultiOwned) => YtCustomFieldUpdate::MultiOwned {
                name: name_owned,
                value: vec![YtNameInput { name: v.clone() }],
            },
            Some(YtFieldKind::MultiVersion) => YtCustomFieldUpdate::MultiVersion {
                name: name_owned,
                value: vec![YtNameInput { name: v.clone() }],
            },
            Some(YtFieldKind::MultiBuild) => YtCustomFieldUpdate::MultiBuild {
                name: name_owned,
                value: vec![YtNameInput { name: v.clone() }],
            },
            _ => YtCustomFieldUpdate::SingleEnum {
                name: name_owned,
                value: Some(YtNameInput { name: v.clone() }),
            },
        }),
        AttributeValue::MultiEnum(vs) => Some(match kind {
            Some(YtFieldKind::MultiOwned) => YtCustomFieldUpdate::MultiOwned {
                name: name_owned,
                value: vs.iter().map(|v| YtNameInput { name: v.clone() }).collect(),
            },
            Some(YtFieldKind::MultiVersion) => YtCustomFieldUpdate::MultiVersion {
                name: name_owned,
                value: vs.iter().map(|v| YtNameInput { name: v.clone() }).collect(),
            },
            Some(YtFieldKind::MultiBuild) => YtCustomFieldUpdate::MultiBuild {
                name: name_owned,
                value: vs.iter().map(|v| YtNameInput { name: v.clone() }).collect(),
            },
            Some(YtFieldKind::MultiUser) => YtCustomFieldUpdate::MultiUser {
                name: name_owned,
                value: vs
                    .iter()
                    .map(|v| YtLoginInput { login: v.clone() })
                    .collect(),
            },
            _ => YtCustomFieldUpdate::MultiEnum {
                name: name_owned,
                value: vs.iter().map(|v| YtNameInput { name: v.clone() }).collect(),
            },
        }),
        AttributeValue::User(u) => Some(match kind {
            Some(YtFieldKind::MultiUser) => YtCustomFieldUpdate::MultiUser {
                name: name_owned,
                value: vec![YtLoginInput {
                    login: u.handle.clone(),
                }],
            },
            _ => YtCustomFieldUpdate::SingleUser {
                name: name_owned,
                value: Some(YtLoginInput {
                    login: u.handle.clone(),
                }),
            },
        }),
        AttributeValue::Text(t) if kind == Some(YtFieldKind::Simple) => {
            Some(YtCustomFieldUpdate::Simple {
                name: name_owned,
                value: Some(Value::String(t.clone())),
            })
        }
        AttributeValue::Text(t) => Some(YtCustomFieldUpdate::Text {
            name: name_owned,
            value: Some(YtTextInput { text: t.clone() }),
        }),
        AttributeValue::Period(p) => Some(YtCustomFieldUpdate::Period {
            name: name_owned,
            value: Some(YtPeriodInput {
                presentation: p.clone(),
            }),
        }),
        AttributeValue::Date(d) => {
            let ms = naive_date_to_utc_millis(*d);
            Some(YtCustomFieldUpdate::Date {
                name: name_owned,
                value: Some(ms),
            })
        }
        AttributeValue::Number(n) => Some(YtCustomFieldUpdate::Simple {
            name: name_owned,
            value: Some(Value::Number(n.clone())),
        }),
        AttributeValue::Bool(b) => Some(YtCustomFieldUpdate::Simple {
            name: name_owned,
            value: Some(Value::Bool(*b)),
        }),
        AttributeValue::Json(v) => Some(YtCustomFieldUpdate::Simple {
            name: name_owned,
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
    PriorityLevel::infer_from_name(name).unwrap_or(PriorityLevel::Normal)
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
    if lower.contains("[*]") || lower.contains("multi") {
        FieldValueType::MultiEnum
    } else if lower.contains("enum")
        || lower.contains("state")
        || lower.contains("ownedfield")
        || lower.contains("owned field")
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
        issues_count: t.issues_count,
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

fn yt_attachment_to_domain(a: YtAttachment, base_url: &str) -> Attachment {
    let url = a.url.map(|u| {
        if u.starts_with("http://") || u.starts_with("https://") {
            u
        } else if u.starts_with('/') {
            format!("{base_url}{u}")
        } else {
            format!("{base_url}/{u}")
        }
    });
    Attachment {
        id: a.id,
        name: a.name,
        size: a.size,
        mime_type: a.mime_type,
        url,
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

fn field_type_id_wire_names(id: &str) -> DomainResult<(&'static str, Option<&'static str>)> {
    match id.trim().to_ascii_lowercase().as_str() {
        "enum[1]" | "enum[*]" => Ok(("EnumProjectCustomField", Some("EnumBundle"))),
        "state[1]" => Ok(("StateProjectCustomField", Some("StateBundle"))),
        "ownedfield[1]" | "ownedfield[*]" => {
            Ok(("OwnedProjectCustomField", Some("OwnedFieldBundle")))
        }
        "version[1]" | "version[*]" => Ok(("VersionProjectCustomField", Some("VersionBundle"))),
        "build[1]" | "build[*]" => Ok(("BuildProjectCustomField", Some("BuildBundle"))),
        "user[1]" | "user[*]" => Ok(("UserProjectCustomField", Some("UserBundle"))),
        "text[1]" | "text" => Ok(("TextProjectCustomField", None)),
        "date" | "date and time" => Ok(("DateProjectCustomField", None)),
        "period" => Ok(("PeriodProjectCustomField", None)),
        "integer" | "float" | "string" => Ok(("SimpleProjectCustomField", None)),
        other => Err(DomainError::InvalidInput(format!(
            "Unsupported YouTrack custom field type '{other}'"
        ))),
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
    fn priority_sort_is_advertised_and_compiled() {
        assert!(build_capabilities().filter.priority_sort);
        let query = compile_filter_to_youtrack(&FilterSpec {
            project: Some("PROJ".into()),
            sort: Some(SortOrder::PriorityDesc),
            ..Default::default()
        })
        .unwrap();
        assert!(query.ends_with("sort by: Priority desc"), "{query}");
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
            "instances": [{ "id": "82-1" }, { "id": "82-2" }]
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
        assert_eq!(f.instances_count, 2);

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
        assert_eq!(history[0].field, "State");
        assert_eq!(history[0].from.as_deref(), Some("Open"));
        assert_eq!(history[0].to.as_deref(), Some("Done"));
    }

    #[test]
    fn configured_link_name_keeps_the_returned_bucket_direction() {
        let links = json!([
          {"id":"x","direction":"OUTWARD","linkType":{"id":"x","name":"Needs"},"issues":[{"id":"1"}]},
          {"id":"y","direction":"INWARD","linkType":{"id":"x","name":"Needs"},"issues":[{"id":"2"}]}
        ]);
        let server = MockHttp::json(links.to_string());
        let adapter = YouTrackAdapter::new(&server.url(), "fixture").with_link_mappings(
            HashMap::from([("depends".to_string(), "Needs".to_string())]),
        );
        let rels = adapter.list_relations("PROJ-1").unwrap();
        assert_eq!(rels[0].kind, RelationKind::BlockedBy);
        assert_eq!(rels[1].kind, RelationKind::Blocks);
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

        let server = MockHttp::start(3, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/api/issues/PROJ-1/links") => MockResponse::ok(links_resp.to_string()),
            ("DELETE", "/api/issues/PROJ-1/links/142-3s/issues/2-2") => {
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
        assert!(matches!(
            adapter.remove_relation("PROJ-1", "142-3s/a/b"),
            Err(DomainError::InvalidInput(_))
        ));
    }

    #[test]
    fn redacts_bearer_token_and_maps_item_404s() {
        let server = MockHttp::responses([
            MockResponse::status(500, r#"{"error":"leaked perm:super+secret"}"#),
            MockResponse::status(404, r#"{"error":"Entity not found"}"#),
        ]);
        let adapter = YouTrackAdapter::new(&server.url(), "perm:super+secret");

        let err = adapter.get_item("PROJ-1").unwrap_err();
        assert!(matches!(
            err,
            DomainError::Api { status: 500, ref message } if !message.contains("super+secret") && message.contains("<redacted>")
        ));

        let not_found = adapter
            .list_comments("PROJ-404", PageReq::new(10))
            .unwrap_err();
        assert!(matches!(not_found, DomainError::ItemNotFound(ref k) if k == "PROJ-404"));
    }

    #[test]
    fn patch_clear_and_multi_user_resolve_actual_field_types() {
        let issue = json!({
            "id": "2-10",
            "idReadable": "PROJ-10",
            "summary": "Field types",
            "project": { "id": "0-1", "shortName": "PROJ" },
            "customFields": [
                { "$type": "MultiOwnedIssueCustomField", "name": "Subsystems", "value": [{ "name": "Core" }] },
                { "$type": "MultiUserIssueCustomField", "name": "Assignee", "value": [{ "login": "alice", "name": "Alice" }] },
                { "$type": "SingleVersionIssueCustomField", "name": "Target", "value": { "name": "v1" } }
            ],
            "tags": [],
            "created": 1714557600000i64,
            "updated": 1714644000000i64
        });
        let issue_after = issue.clone();
        let server = MockHttp::start(2, move |req| match (req.method.as_str(), req.path()) {
            ("GET", "/api/issues/PROJ-10") => MockResponse::ok(issue.to_string()),
            ("POST", "/api/issues/PROJ-10") => MockResponse::ok(issue_after.to_string()),
            _ => MockResponse::not_found(),
        });
        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let patch = WorkItemPatch {
            assignees: Patch::Clear,
            attributes: BTreeMap::from([("Subsystems".into(), None), ("Target".into(), None)]),
            ..Default::default()
        };
        adapter.patch_item("PROJ-10", &patch).unwrap();
        assert!(matches!(
            adapter.patch_item(
                "PROJ-10",
                &WorkItemPatch {
                    milestone: Patch::Set("v2".into()),
                    ..Default::default()
                }
            ),
            Err(DomainError::Unsupported(_))
        ));

        let reqs = server.requests();
        let body = reqs[1].body_json();
        let cfs = body["customFields"].as_array().unwrap();
        let find = |n: &str| cfs.iter().find(|f| f["name"] == n).unwrap();
        assert_eq!(find("Assignee")["$type"], "MultiUserIssueCustomField");
        assert_eq!(find("Assignee")["value"], json!([]));
        assert_eq!(find("Subsystems")["$type"], "MultiOwnedIssueCustomField");
        assert_eq!(find("Subsystems")["value"], json!([]));
        assert_eq!(find("Target")["$type"], "SingleVersionIssueCustomField");
        assert!(find("Target")["value"].is_null());
    }

    #[test]
    fn yt_value_escaping_ids_braced_commands_and_attach_lookup() {
        assert_eq!(yt_value("a:b").unwrap(), "{a:b}");
        assert_eq!(yt_value("a,b").unwrap(), "{a,b}");
        assert!(matches!(
            yt_value("bad{val}"),
            Err(DomainError::InvalidInput(_))
        ));
        assert!(looks_like_youtrack_id("0-1"));
        assert!(looks_like_youtrack_id("226-42"));
        assert!(!looks_like_youtrack_id("123abc-foo"));
        assert!(!looks_like_youtrack_id("PROJ-1"));
        assert_eq!(
            youtrack_type_to_value_type("ownedField[1]", "ownedField[1]"),
            FieldValueType::SingleEnum
        );
        assert_eq!(
            youtrack_type_to_value_type("ownedField[*]", "ownedField[*]"),
            FieldValueType::MultiEnum
        );

        let q = compile_filter_to_youtrack(&FilterSpec {
            text: Some(r#"a\b "c""#.into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(q, r#""a\\b \"c\"""#);
        assert!(matches!(
            compile_filter_to_youtrack(&FilterSpec {
                stages_not_in: vec![StageCategory::Canceled],
                ..Default::default()
            }),
            Err(DomainError::UnsupportedFilter(_))
        ));

        let server = MockHttp::start(2, move |req| {
            match (req.method.as_str(), req.path()) {
            ("GET", "/api/admin/customFieldSettings/customFields/58-2") => {
                MockResponse::ok(json!({ "fieldType": { "id": "ownedField[1]" } }).to_string())
            }
            ("POST", "/api/admin/projects/0-1/customFields") => MockResponse::ok(
                json!({
                    "id": "82-2",
                    "canBeEmpty": true,
                    "field": { "id": "58-2", "name": "Subsystem", "fieldType": { "id": "ownedField[1]" } },
                    "bundle": { "id": "90-2", "values": [{ "id": "1", "name": "API" }] }
                })
                .to_string(),
            ),
            _ => MockResponse::not_found(),
        }
        });
        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let attached = adapter
            .attach_field_to_project(
                "0-1",
                &AttachFieldToProject {
                    field_id: "58-2".into(),
                    bundle_id: Some("90-2".into()),
                    can_be_empty: true,
                    empty_field_text: None,
                    field_type: None,
                    bundle_type: None,
                },
            )
            .unwrap();
        assert_eq!(attached.value_type, FieldValueType::SingleEnum);
        let reqs = server.requests();
        let body = reqs[1].body_json();
        assert_eq!(body["$type"], "OwnedProjectCustomField");
        assert_eq!(body["bundle"]["$type"], "OwnedFieldBundle");
    }

    #[test]
    fn list_projects_paginates_and_search_stops_at_total_and_parent_populated() {
        let page1: Vec<Value> = (0..100)
            .map(|i| json!({ "id": format!("0-{i}"), "name": format!("P{i}"), "shortName": format!("P{i}") }))
            .collect();
        let page2 = vec![json!({ "id": "0-100", "name": "P100", "shortName": "P100" })];
        let mut issue = sample_yt_issue("PROJ-10", "Open", false);
        issue["parent"] = json!({ "issues": [{ "idReadable": "PROJ-1" }] });
        let issues_page = json!([issue]);
        let count_resp = json!({ "count": 1 });

        let server = MockHttp::start(4, move |req| match req.path() {
            "/api/admin/projects" => {
                if req.query_param("$skip") == Some("100") {
                    MockResponse::ok(serde_json::to_string(&page2).unwrap())
                } else {
                    assert_eq!(req.query_param("$top"), Some("100"));
                    MockResponse::ok(serde_json::to_string(&page1).unwrap())
                }
            }
            "/api/issues" => MockResponse::ok(issues_page.to_string()),
            "/api/issuesGetter/count" => MockResponse::ok(count_resp.to_string()),
            _ => MockResponse::not_found(),
        });

        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let projects = adapter.list_projects().unwrap();
        assert_eq!(projects.len(), 101);

        let page = adapter
            .search_items(
                &QueryInput::Native {
                    query: "State: Open or State: {In Progress}".into(),
                    project: Some("PROJ".into()),
                },
                PageReq::new(1),
            )
            .unwrap();
        assert_eq!(page.items[0].parent_key.as_deref(), Some("PROJ-1"));
        assert!(page.next_cursor.is_none());
        let search_req = server
            .requests()
            .into_iter()
            .find(|r| r.path() == "/api/issues")
            .unwrap();
        let raw_q = urlencoding::decode(search_req.query_param("query").unwrap()).unwrap();
        assert_eq!(raw_q, "project: PROJ (State: Open or State: {In Progress})");
    }

    #[test]
    fn add_comment_with_attachments_builds_form_before_posting_comment() {
        let server = MockHttp::start(0, |_| MockResponse::ok("{}"));
        let adapter = YouTrackAdapter::new(&server.url(), "tok");
        let err = adapter
            .add_comment_with_attachments(
                "PROJ-1",
                "hi",
                &AttachmentUpload {
                    files: vec![AttachmentUploadFile {
                        path: "/nonexistent/missing-file.txt".into(),
                        name: None,
                        mime_type: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(matches!(err, DomainError::Io(_)));
        assert!(server.requests().is_empty());
    }
}
