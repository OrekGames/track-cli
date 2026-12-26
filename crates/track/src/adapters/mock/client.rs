//! Mock backend implementing all v3.0 driven ports over fixture files.

use super::manifest::{Manifest, ManifestError};
use crate::domain::{
    ActorRef, AttachFieldToProject, Attachment, AttachmentUpload, BodyPatch, BundleDefinition,
    BundleType, BundleValueDefinition, Comment, CreateBundle, CreateBundleValue, CreateCustomField,
    CreateDoc, CreateProject, CreateWorkItem, CustomFieldDefinition, DocPatch, Document,
    DomainError, DomainResult, FieldSchemaDef, HistoryEvent, LabelPatch, LabelRef, LinkTypeDef,
    Page, PageReq, Patch, PlanOpOutcome, Project, ProjectSchema, QueryInput, Relation,
    RelationKind, ResolvedPlanOp, StageCategory, TransitionRequest, TransitionTarget, UpsertLabel,
    WorkItem, WorkItemPatch, unicode_eq_ignore_case,
};
use crate::ports::{
    AttachmentPort, Backend, BatchPort, Capabilities, CorePort, DeletablePort, DocAttachmentPort,
    GraphPort, HistoryPort, KnowledgePort, LabelWritePort, SchemaAdminPort,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Call log filename relative to the mock scenario directory.
pub const CALL_LOG_FILE: &str = "call_log.jsonl";

/// Return the path to `call_log.jsonl` inside `dir`.
pub fn call_log_path(dir: &Path) -> PathBuf {
    dir.join(CALL_LOG_FILE)
}

/// Truncate or create `<dir>/call_log.jsonl` so subsequent runs start clean.
pub fn clear_call_log(dir: &Path) -> std::io::Result<()> {
    std::fs::write(call_log_path(dir), "")
}

/// Read all recorded [`CallLogEntry`] lines from `<dir>/call_log.jsonl`.
///
/// Returns an empty vector if the log file does not yet exist.
pub fn read_call_log(dir: &Path) -> std::io::Result<Vec<CallLogEntry>> {
    let path = call_log_path(dir);
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    content
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .map(|(idx, line)| {
            serde_json::from_str(line).map_err(|e| {
                std::io::Error::new(
                    ErrorKind::InvalidData,
                    format!("Invalid call_log.jsonl line {}: {e}", idx + 1),
                )
            })
        })
        .collect()
}

/// A single JSONL invocation entry written to `<mock_dir>/call_log.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLogEntry {
    pub timestamp: DateTime<Utc>,
    pub method: String,
    pub args: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub status: u16,
    pub duration_ms: u64,
}

/// Append a CLI-level event (such as `prime` or `context`) to `<dir>/call_log.jsonl`.
pub fn log_cli_command(dir: &Path, method: &str, args: &[(&str, &str)]) {
    let entry = CallLogEntry {
        timestamp: Utc::now(),
        method: method.to_string(),
        args: args
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
        response_file: None,
        error: None,
        status: 200,
        duration_ms: 0,
    };

    if let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(call_log_path(dir))
    {
        append_log_entry(&mut BufWriter::new(file), &entry);
    }
}

fn append_log_entry(writer: &mut impl Write, entry: &CallLogEntry) {
    if let Ok(json) = serde_json::to_string(entry) {
        let _ = writeln!(writer, "{json}");
        let _ = writer.flush();
    }
}

/// Fixture-backed mock implementation of the v3.0 hexagonal ports.
pub struct MockBackend {
    scenario_dir: PathBuf,
    manifest: Manifest,
    capabilities: Capabilities,
    call_counts: Mutex<BTreeMap<usize, usize>>,
    log_writer: Mutex<Option<BufWriter<File>>>,
    log_enabled: bool,
}

impl MockBackend {
    /// Create a new [`MockBackend`] rooted at `scenario_dir` with call logging enabled.
    pub fn new(scenario_dir: impl AsRef<Path>) -> DomainResult<Self> {
        let scenario_dir = scenario_dir.as_ref().to_path_buf();
        let manifest_path = scenario_dir.join("manifest.toml");
        let manifest = Manifest::load(&manifest_path)
            .map_err(|e| DomainError::Io(format!("Failed to load mock manifest: {e}")))?;
        let capabilities = manifest.capabilities.clone().into_capabilities();

        let log_writer = OpenOptions::new()
            .create(true)
            .append(true)
            .open(call_log_path(&scenario_dir))
            .ok()
            .map(BufWriter::new);

        Ok(Self {
            scenario_dir,
            manifest,
            capabilities,
            call_counts: Mutex::new(BTreeMap::new()),
            log_writer: Mutex::new(log_writer),
            log_enabled: true,
        })
    }

    /// Create a new [`MockBackend`] rooted at `scenario_dir` without writing `call_log.jsonl`.
    pub fn new_without_logging(scenario_dir: impl AsRef<Path>) -> DomainResult<Self> {
        let mut backend = Self::new(scenario_dir)?;
        backend.log_enabled = false;
        Ok(backend)
    }

    /// Read all entries currently recorded in this scenario's `call_log.jsonl`.
    pub fn read_call_log(&self) -> std::io::Result<Vec<CallLogEntry>> {
        read_call_log(&self.scenario_dir)
    }

    fn response_path(&self, filename: &str) -> PathBuf {
        self.scenario_dir.join("responses").join(filename)
    }

    fn read_response_text(&self, filename: &str) -> DomainResult<String> {
        let path = self.response_path(filename);
        std::fs::read_to_string(&path).map_err(|e| {
            DomainError::Io(format!(
                "Failed to read mock response {}: {e}",
                path.display()
            ))
        })
    }

    fn load_json<T: for<'de> Deserialize<'de>>(&self, filename: &str) -> DomainResult<T> {
        let content = self.read_response_text(filename)?;
        serde_json::from_str(&content).map_err(|e| {
            DomainError::Parse(format!("Failed to parse mock response {filename}: {e}"))
        })
    }

    fn resolve_stage_status_name(&self, item_key: &str, stage: StageCategory) -> Option<String> {
        let project_key = item_key
            .rsplit_once('-')
            .map(|(p, _)| p)
            .filter(|p| !p.is_empty())
            .unwrap_or("*");
        let schema_args = call_args([("project", project_key)]);
        let (_, rule, filename) =
            self.manifest
                .find_response("project_schema", &schema_args, None, &BTreeMap::new())?;
        if rule.status >= 400 {
            return None;
        }
        let schema: ProjectSchema = self.load_json(&filename).ok()?;
        schema
            .default_status_for_stage(stage, None)
            .map(|status| status.name.clone())
    }

    fn match_and_load<R, F>(
        &self,
        method: &str,
        args: &BTreeMap<String, String>,
        body: Option<&str>,
        parse: F,
    ) -> Option<DomainResult<R>>
    where
        F: FnOnce(&Self, &str) -> DomainResult<R>,
    {
        let start = Instant::now();

        let matched = {
            let mut counts = self.call_counts.lock().unwrap_or_else(|e| e.into_inner());
            let found = self
                .manifest
                .find_response(method, args, body, &counts)
                .map(|(rule_idx, rule, file)| (rule_idx, rule.status, rule.delay_ms, file));
            if let Some((rule_idx, _, _, _)) = &found {
                *counts.entry(*rule_idx).or_insert(0) += 1;
            }
            found.map(|(_, status, delay_ms, file)| (status, delay_ms, file))
        };

        let (status, delay_ms, filename) = matched?;

        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }

        if status >= 400 {
            let error_msg = self
                .load_json::<serde_json::Value>(&filename)
                .ok()
                .map(|v| extract_error_message(&v, status))
                .unwrap_or_else(|| format!("HTTP {status}"));
            self.log_call(method, args, None, Some(&error_msg), status, start);
            return Some(Err(DomainError::Api {
                status,
                message: error_msg,
            }));
        }

        let result = parse(self, &filename);
        match &result {
            Ok(_) => self.log_call(method, args, Some(&filename), None, status, start),
            Err(e) => self.log_call(
                method,
                args,
                Some(&filename),
                Some(&e.to_string()),
                status,
                start,
            ),
        }
        Some(result)
    }

    fn get_response<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        args: BTreeMap<String, String>,
        body: Option<&str>,
    ) -> DomainResult<T> {
        if let Some(res) = self.match_and_load(method, &args, body, Self::load_json) {
            return res;
        }
        let err = ManifestError::NoMatch {
            method: method.to_string(),
            args: args.clone(),
        };
        let msg = err.to_string();
        self.log_call(method, &args, None, Some(&msg), 404, Instant::now());
        Err(DomainError::Api {
            status: 404,
            message: msg,
        })
    }

    fn get_optional_response<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        args: BTreeMap<String, String>,
        body: Option<&str>,
    ) -> DomainResult<Option<T>> {
        match self.match_and_load(method, &args, body, Self::load_json::<Option<T>>) {
            Some(res) => res,
            None => Ok(None),
        }
    }

    fn get_unit_response(
        &self,
        method: &str,
        args: BTreeMap<String, String>,
        body: Option<&str>,
    ) -> DomainResult<()> {
        let parse_unit = |this: &Self, filename: &str| {
            let content = this.read_response_text(filename)?;
            if content.trim().is_empty() {
                return Ok(());
            }
            let _: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
                DomainError::Parse(format!("Failed to parse mock response {filename}: {e}"))
            })?;
            Ok(())
        };

        if let Some(res) = self.match_and_load(method, &args, body, parse_unit) {
            return res;
        }
        let err = ManifestError::NoMatch {
            method: method.to_string(),
            args: args.clone(),
        };
        let msg = err.to_string();
        self.log_call(method, &args, None, Some(&msg), 404, Instant::now());
        Err(DomainError::Api {
            status: 404,
            message: msg,
        })
    }

    fn get_page_response<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        args: BTreeMap<String, String>,
        body: Option<&str>,
    ) -> DomainResult<Page<T>> {
        let parse_page = |this: &Self, filename: &str| {
            let value: serde_json::Value = this.load_json(filename)?;
            if value.is_array() {
                let items: Vec<T> = serde_json::from_value(value).map_err(|e| {
                    DomainError::Parse(format!(
                        "Failed to parse mock {method} array response {filename}: {e}"
                    ))
                })?;
                Ok(Page::from_items(items))
            } else {
                serde_json::from_value(value).map_err(|e| {
                    DomainError::Parse(format!(
                        "Failed to parse mock {method} page response {filename}: {e}"
                    ))
                })
            }
        };

        if let Some(res) = self.match_and_load(method, &args, body, parse_page) {
            return res;
        }
        let err = ManifestError::NoMatch {
            method: method.to_string(),
            args: args.clone(),
        };
        let msg = err.to_string();
        self.log_call(method, &args, None, Some(&msg), 404, Instant::now());
        Err(DomainError::Api {
            status: 404,
            message: msg,
        })
    }

    fn log_call(
        &self,
        method: &str,
        args: &BTreeMap<String, String>,
        response_file: Option<&str>,
        error: Option<&str>,
        status: u16,
        start: Instant,
    ) {
        if !self.log_enabled {
            return;
        }

        let entry = CallLogEntry {
            timestamp: Utc::now(),
            method: method.to_string(),
            args: args.clone(),
            response_file: response_file.map(String::from),
            error: error.map(String::from),
            status,
            duration_ms: start.elapsed().as_millis() as u64,
        };

        let mut guard = self.log_writer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(writer) = guard.as_mut() {
            append_log_entry(writer, &entry);
        }
    }
}

fn extract_error_message(value: &serde_json::Value, status: u16) -> String {
    value
        .get("error")
        .and_then(|e| {
            e.as_str()
                .map(String::from)
                .or_else(|| e.get("message").and_then(|m| m.as_str()).map(String::from))
        })
        .or_else(|| {
            value
                .get("message")
                .and_then(|m| m.as_str())
                .map(String::from)
        })
        .unwrap_or_else(|| format!("HTTP {status}"))
}

fn call_args<const N: usize>(pairs: [(&str, &str); N]) -> BTreeMap<String, String> {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn push_page_args(args: &mut BTreeMap<String, String>, page: &PageReq) {
    args.insert("limit".to_string(), page.limit.to_string());
    if let Some(cursor) = &page.cursor {
        args.insert("cursor".to_string(), cursor.clone());
    }
}

fn encode_query(query: &QueryInput) -> (String, Option<String>) {
    match query {
        QueryInput::Native { query, project } => (query.clone(), project.clone()),
        QueryInput::Filter(spec) => (
            serde_json::to_string(spec).unwrap_or_else(|_| "{}".to_string()),
            spec.project.clone(),
        ),
    }
}

fn format_patch_value(patch: &Patch<String>) -> Option<String> {
    match patch {
        Patch::Unchanged => None,
        Patch::Clear => Some("null".to_string()),
        Patch::Set(v) => Some(v.clone()),
    }
}

fn format_body_patch(patch: &Patch<BodyPatch>) -> Option<String> {
    match patch {
        Patch::Unchanged => None,
        Patch::Clear => Some("null".to_string()),
        Patch::Set(BodyPatch::Replace(md)) => Some(md.clone()),
        Patch::Set(BodyPatch::Append(md)) => Some(format!("append:{md}")),
    }
}

fn format_assignees_patch(patch: &Patch<Vec<String>>) -> Option<String> {
    match patch {
        Patch::Unchanged => None,
        Patch::Clear => Some("null".to_string()),
        Patch::Set(list) => Some(list.join(",")),
    }
}

fn format_label_patch(patch: &LabelPatch) -> Option<String> {
    match patch {
        LabelPatch::Unchanged => None,
        LabelPatch::Replace(list) => Some(list.join(",")),
        LabelPatch::Modify { add, remove } => {
            let mut parts = Vec::with_capacity(add.len() + remove.len());
            parts.extend(add.iter().map(|l| format!("+{l}")));
            parts.extend(remove.iter().map(|l| format!("-{l}")));
            Some(parts.join(","))
        }
    }
}

fn format_upload_files(upload: &AttachmentUpload) -> String {
    upload
        .files
        .iter()
        .map(|f| {
            f.name
                .clone()
                .or_else(|| f.path.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| f.path.display().to_string())
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn serde_enum_name<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

impl Backend for MockBackend {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn as_deletable(&self) -> Option<&dyn DeletablePort> {
        self.capabilities.deletable_items.then_some(self)
    }

    fn as_graph(&self) -> Option<&dyn GraphPort> {
        (!self.capabilities.relation_kinds.is_empty()).then_some(self)
    }

    fn as_knowledge(&self) -> Option<&dyn KnowledgePort> {
        self.capabilities.knowledge_base.then_some(self)
    }

    fn as_history(&self) -> Option<&dyn HistoryPort> {
        self.capabilities.history.then_some(self)
    }

    fn as_attachments(&self) -> Option<&dyn AttachmentPort> {
        self.capabilities.item_attachments.then_some(self)
    }

    fn as_doc_attachments(&self) -> Option<&dyn DocAttachmentPort> {
        self.capabilities.doc_attachments.then_some(self)
    }

    fn as_batch(&self) -> Option<&dyn BatchPort> {
        self.capabilities.atomic_batch.then_some(self)
    }

    fn as_label_write(&self) -> Option<&dyn LabelWritePort> {
        self.capabilities.label_write.then_some(self)
    }

    fn as_schema_admin(&self) -> Option<&dyn SchemaAdminPort> {
        self.capabilities.schema_ddl.then_some(self)
    }
}

impl CorePort for MockBackend {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        self.get_optional_response("identity", BTreeMap::new(), None)
    }

    fn web_url(&self, item_key: Option<&str>) -> DomainResult<String> {
        let mut args = BTreeMap::new();
        if let Some(key) = item_key {
            args.insert("key".to_string(), key.to_string());
        }
        if let Some(res) = self.match_and_load("web_url", &args, None, Self::load_json) {
            return res;
        }
        self.log_call("web_url", &args, None, None, 200, Instant::now());
        Ok(match item_key {
            Some(key) => format!("https://mock.local/items/{key}"),
            None => "https://mock.local".to_string(),
        })
    }

    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        self.get_response("list_projects", BTreeMap::new(), None)
    }

    fn get_project(&self, key_or_id: &str) -> DomainResult<Project> {
        self.get_response("get_project", call_args([("key", key_or_id)]), None)
    }

    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        let args = call_args([("key", identifier)]);
        if let Some(res) = self.match_and_load(
            "resolve_project_key",
            &args,
            None,
            Self::load_json::<String>,
        ) {
            return res;
        }

        let projects = self.list_projects()?;
        projects
            .iter()
            .find(|p| {
                p.key.eq_ignore_ascii_case(identifier)
                    || p.id == identifier
                    || unicode_eq_ignore_case(&p.name, identifier)
            })
            .map(|p| p.key.clone())
            .ok_or_else(|| DomainError::ProjectNotFound(identifier.to_string()))
    }

    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema> {
        self.get_response(
            "project_schema",
            call_args([("project", project_key)]),
            None,
        )
    }

    fn list_labels(&self, project_key: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        let mut args = BTreeMap::new();
        if let Some(pk) = project_key {
            args.insert("project".to_string(), pk.to_string());
        }
        self.get_response("list_labels", args, None)
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        self.get_response("get_item", call_args([("key", key)]), None)
    }

    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>> {
        let (query_str, project) = encode_query(query);
        let mut args = call_args([("query", &query_str)]);
        if let Some(pk) = project {
            args.insert("project".to_string(), pk);
        }
        push_page_args(&mut args, &page);
        self.get_page_response("search_items", args, Some(&query_str))
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        let (query_str, project) = encode_query(query);
        let mut args = call_args([("query", &query_str)]);
        if let Some(pk) = project {
            args.insert("project".to_string(), pk);
        }
        self.get_optional_response("count_items", args, Some(&query_str))
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        let mut args = call_args([("project", &cmd.project_key), ("title", &cmd.title)]);
        if let Some(body) = &cmd.body {
            args.insert("body".to_string(), body.clone());
        }
        if let Some(kind) = &cmd.kind {
            args.insert("kind".to_string(), kind.clone());
        }
        if let Some(milestone) = &cmd.milestone {
            args.insert("milestone".to_string(), milestone.clone());
        }
        if let Some(priority) = &cmd.priority {
            args.insert("priority".to_string(), priority.clone());
        }
        if !cmd.assignees.is_empty() {
            args.insert("assignees".to_string(), cmd.assignees.join(","));
        }
        if !cmd.labels.is_empty() {
            args.insert("labels".to_string(), cmd.labels.join(","));
        }
        if let Some(parent_key) = &cmd.parent_key {
            args.insert("parent_key".to_string(), parent_key.clone());
        }
        if !cmd.attributes.is_empty() {
            let pairs: Vec<String> = cmd
                .attributes
                .iter()
                .map(|(k, v)| format!("{k}={}", v.display_text().unwrap_or_default()))
                .collect();
            args.insert("attributes".to_string(), pairs.join(","));
        }
        let body = serde_json::to_string(cmd)?;
        self.get_response("create_item", args, Some(&body))
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        let mut args = call_args([("key", key)]);
        if let Some(title) = &patch.title {
            args.insert("title".to_string(), title.clone());
        }
        if let Some(body) = format_body_patch(&patch.body) {
            args.insert("body".to_string(), body);
        }
        if let Some(kind) = format_patch_value(&patch.kind) {
            args.insert("kind".to_string(), kind);
        }
        if let Some(milestone) = format_patch_value(&patch.milestone) {
            args.insert("milestone".to_string(), milestone);
        }
        if let Some(priority) = format_patch_value(&patch.priority) {
            args.insert("priority".to_string(), priority);
        }
        if let Some(assignees) = format_assignees_patch(&patch.assignees) {
            args.insert("assignees".to_string(), assignees);
        }
        if let Some(labels) = format_label_patch(&patch.labels) {
            args.insert("labels".to_string(), labels);
        }
        if let Some(parent_key) = format_patch_value(&patch.parent_key) {
            args.insert("parent_key".to_string(), parent_key);
        }
        if let Some(version) = &patch.expected_version {
            args.insert("expected_version".to_string(), version.clone());
        }
        if !patch.attributes.is_empty() {
            let pairs: Vec<String> = patch
                .attributes
                .iter()
                .map(|(k, v)| match v {
                    Some(val) => format!("{k}={}", val.display_text().unwrap_or_default()),
                    None => format!("{k}=null"),
                })
                .collect();
            args.insert("attributes".to_string(), pairs.join(","));
        }
        let body = serde_json::to_string(patch)?;
        self.get_response("patch_item", args, Some(&body))
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let mut args = call_args([("key", key)]);
        match &req.target {
            TransitionTarget::StatusName(name) => {
                args.insert("target".to_string(), name.clone());
            }
            TransitionTarget::Stage { stage } => {
                let stage_name = stage.as_str();
                let resolved = self
                    .resolve_stage_status_name(key, *stage)
                    .unwrap_or_else(|| stage_name.to_string());
                args.insert("target".to_string(), resolved);
                args.insert("stage".to_string(), stage_name.to_string());
            }
        }
        if let Some(comment) = &req.comment {
            args.insert("comment".to_string(), comment.clone());
        }
        if let Some(version) = &req.expected_version {
            args.insert("expected_version".to_string(), version.clone());
        }
        let body = serde_json::to_string(req)?;
        self.get_response("transition_item", args, Some(&body))
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let mut args = call_args([("key", key)]);
        push_page_args(&mut args, &page);
        self.get_page_response("list_comments", args, None)
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let args = call_args([("key", key), ("body", body)]);
        self.get_response("add_comment", args, Some(body))
    }
}

impl DeletablePort for MockBackend {
    fn delete_item(&self, key: &str) -> DomainResult<()> {
        self.get_unit_response("delete_item", call_args([("key", key)]), None)
    }
}

impl GraphPort for MockBackend {
    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        match self.match_and_load("list_link_types", &BTreeMap::new(), None, Self::load_json) {
            Some(res) => res,
            None => Ok(Vec::new()),
        }
    }

    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>> {
        self.get_response("list_relations", call_args([("key", key)]), None)
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        let args = call_args([("from", from), ("kind", kind.as_str()), ("to", to)]);
        self.get_unit_response("add_relation", args, None)
    }

    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()> {
        let args = call_args([("from", from), ("relation_id", relation_id)]);
        self.get_unit_response("remove_relation", args, None)
    }
}

impl KnowledgePort for MockBackend {
    fn get_doc(&self, key: &str) -> DomainResult<Document> {
        self.get_response("get_doc", call_args([("key", key)]), None)
    }

    fn list_docs(&self, project_key: Option<&str>, page: PageReq) -> DomainResult<Page<Document>> {
        let mut args = BTreeMap::new();
        if let Some(pk) = project_key {
            args.insert("project".to_string(), pk.to_string());
        }
        push_page_args(&mut args, &page);
        self.get_page_response("list_docs", args, None)
    }

    fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>> {
        let mut args = call_args([("query", query)]);
        push_page_args(&mut args, &page);
        self.get_page_response("search_docs", args, Some(query))
    }

    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        let mut args = call_args([("project", &cmd.project_key), ("title", &cmd.title)]);
        if let Some(parent_key) = &cmd.parent_key {
            args.insert("parent_key".to_string(), parent_key.clone());
        }
        let body = serde_json::to_string(cmd)?;
        self.get_response("create_doc", args, Some(&body))
    }

    fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        let mut args = call_args([("key", key)]);
        if let Some(title) = &patch.title {
            args.insert("title".to_string(), title.clone());
        }
        let body = serde_json::to_string(patch)?;
        self.get_response("patch_doc", args, Some(&body))
    }

    fn delete_doc(&self, key: &str) -> DomainResult<()> {
        self.get_unit_response("delete_doc", call_args([("key", key)]), None)
    }

    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        self.get_response(
            "list_child_docs",
            call_args([("parent_key", parent_key)]),
            None,
        )
    }

    fn move_doc(&self, key: &str, new_parent_key: Option<&str>) -> DomainResult<Document> {
        let mut args = call_args([("key", key)]);
        if let Some(parent_key) = new_parent_key {
            args.insert("parent_key".to_string(), parent_key.to_string());
        }
        self.get_response("move_doc", args, None)
    }

    fn list_doc_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        let mut args = call_args([("key", key)]);
        push_page_args(&mut args, &page);
        self.get_page_response("list_doc_comments", args, None)
    }

    fn add_doc_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let args = call_args([("key", key), ("body", body)]);
        self.get_response("add_doc_comment", args, Some(body))
    }
}

impl HistoryPort for MockBackend {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        self.get_response("list_history", call_args([("key", key)]), None)
    }
}

impl AttachmentPort for MockBackend {
    fn list_item_attachments(&self, key: &str) -> DomainResult<Vec<Attachment>> {
        self.get_response("list_item_attachments", call_args([("key", key)]), None)
    }

    fn upload_item_attachments(
        &self,
        key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        let mut args = call_args([("key", key), ("files", &format_upload_files(upload))]);
        if let Some(comment) = &upload.comment {
            args.insert("comment".to_string(), comment.clone());
        }
        self.get_response("upload_item_attachments", args, None)
    }

    fn add_comment_with_attachments(
        &self,
        key: &str,
        body: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Comment> {
        let args = call_args([
            ("key", key),
            ("body", body),
            ("files", &format_upload_files(upload)),
        ]);
        self.get_response("add_comment_with_attachments", args, Some(body))
    }
}

impl DocAttachmentPort for MockBackend {
    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        self.get_response("list_doc_attachments", call_args([("key", doc_key)]), None)
    }

    fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        let mut args = call_args([("key", doc_key), ("files", &format_upload_files(upload))]);
        if let Some(comment) = &upload.comment {
            args.insert("comment".to_string(), comment.clone());
        }
        self.get_response("upload_doc_attachments", args, None)
    }
}

impl BatchPort for MockBackend {
    fn apply_atomic(&self, ops: &[ResolvedPlanOp]) -> DomainResult<Vec<PlanOpOutcome>> {
        let args = call_args([("count", &ops.len().to_string())]);
        let body = serde_json::to_string(ops)?;
        self.get_response("apply_atomic", args, Some(&body))
    }
}

impl LabelWritePort for MockBackend {
    fn create_label(&self, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let mut args = call_args([("name", &cmd.name)]);
        if let Some(color) = &cmd.color {
            args.insert("color".to_string(), color.clone());
        }
        if let Some(description) = &cmd.description {
            args.insert("description".to_string(), description.clone());
        }
        let body = serde_json::to_string(cmd)?;
        self.get_response("create_label", args, Some(&body))
    }

    fn update_label(&self, current_name: &str, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        let mut args = call_args([("name", current_name), ("new_name", &cmd.name)]);
        if let Some(color) = &cmd.color {
            args.insert("color".to_string(), color.clone());
        }
        if let Some(description) = &cmd.description {
            args.insert("description".to_string(), description.clone());
        }
        let body = serde_json::to_string(cmd)?;
        self.get_response("update_label", args, Some(&body))
    }

    fn delete_label(&self, name: &str) -> DomainResult<()> {
        self.get_unit_response("delete_label", call_args([("name", name)]), None)
    }
}

impl SchemaAdminPort for MockBackend {
    fn create_project(&self, cmd: &CreateProject) -> DomainResult<Project> {
        let mut args = call_args([("name", &cmd.name), ("key", &cmd.key)]);
        if let Some(leader) = &cmd.leader {
            args.insert("leader".to_string(), leader.clone());
        }
        let body = serde_json::to_string(cmd)?;
        self.get_response("create_project", args, Some(&body))
    }

    fn list_field_definitions(&self) -> DomainResult<Vec<CustomFieldDefinition>> {
        self.get_response("list_field_definitions", BTreeMap::new(), None)
    }

    fn create_field_definition(
        &self,
        cmd: &CreateCustomField,
    ) -> DomainResult<CustomFieldDefinition> {
        let args = call_args([
            ("name", &cmd.name),
            ("field_type", &serde_enum_name(&cmd.field_type)),
        ]);
        let body = serde_json::to_string(cmd)?;
        self.get_response("create_field_definition", args, Some(&body))
    }

    fn list_bundles(&self, kind: BundleType) -> DomainResult<Vec<BundleDefinition>> {
        let args = call_args([("kind", &serde_enum_name(&kind))]);
        self.get_response("list_bundles", args, None)
    }

    fn create_bundle(&self, cmd: &CreateBundle) -> DomainResult<BundleDefinition> {
        let args = call_args([
            ("name", &cmd.name),
            ("kind", &serde_enum_name(&cmd.bundle_type)),
        ]);
        let body = serde_json::to_string(cmd)?;
        self.get_response("create_bundle", args, Some(&body))
    }

    fn add_bundle_values(
        &self,
        bundle_id: &str,
        kind: BundleType,
        values: &[CreateBundleValue],
    ) -> DomainResult<Vec<BundleValueDefinition>> {
        let args = call_args([
            ("bundle_id", bundle_id),
            ("kind", &serde_enum_name(&kind)),
            ("count", &values.len().to_string()),
        ]);
        let body = serde_json::to_string(values)?;
        self.get_response("add_bundle_values", args, Some(&body))
    }

    fn attach_field_to_project(
        &self,
        project_key: &str,
        cmd: &AttachFieldToProject,
    ) -> DomainResult<FieldSchemaDef> {
        let mut args = call_args([("project", project_key), ("field_id", &cmd.field_id)]);
        if let Some(bundle_id) = &cmd.bundle_id {
            args.insert("bundle_id".to_string(), bundle_id.clone());
        }
        let body = serde_json::to_string(cmd)?;
        self.get_response("attach_field_to_project", args, Some(&body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{AttachmentUploadFile, BodyPatch, ErrorCode, FilterSpec, StageCategory};
    use std::fs;

    fn scenario_dir(manifest: &str, responses: &[(&str, String)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("manifest.toml"), manifest).unwrap();
        fs::create_dir(dir.path().join("responses")).unwrap();
        for (name, content) in responses {
            fs::write(dir.path().join("responses").join(name), content).unwrap();
        }
        dir
    }

    fn work_item_json(key: &str, title: &str) -> String {
        format!(
            r#"{{
                "id": "id-{key}",
                "key": "{key}",
                "project": {{ "id": "0-1", "key": "DEMO", "name": "Demo" }},
                "kind": "Task",
                "milestone": null,
                "title": "{title}",
                "body": null,
                "body_lossy": false,
                "status": {{ "name": "Open", "stage": "todo" }},
                "priority": null,
                "assignees": [],
                "labels": [],
                "parent_key": null,
                "attributes": {{}},
                "url": null,
                "version": null,
                "created_at": "2026-05-01T00:00:00Z",
                "updated_at": "2026-05-01T00:00:00Z",
                "resolved_at": null
            }}"#
        )
    }

    fn doc_json(key: &str, title: &str) -> String {
        format!(
            r#"{{
                "id": "d-{key}",
                "key": "{key}",
                "project": {{ "id": "0-1", "key": "DEMO", "name": "Demo" }},
                "title": "{title}",
                "body": "hello",
                "body_lossy": false,
                "parent": null,
                "has_children": false,
                "labels": [],
                "author": null,
                "url": null,
                "created_at": "2026-05-01T00:00:00Z",
                "updated_at": "2026-05-01T00:00:00Z"
            }}"#
        )
    }

    fn comment_json(id: &str, body: &str) -> String {
        format!(r#"{{"id": "{id}", "body": "{body}"}}"#)
    }

    #[test]
    fn search_items_accepts_array_and_page_envelope() {
        let dir = scenario_dir(
            r#"
[[responses]]
method = "search_items"
file = "array.json"
[responses.when]
body_contains = "alpha"

[[responses]]
method = "search_items"
file = "page.json"
[responses.when]
body_contains = "beta"
"#,
            &[
                (
                    "array.json",
                    format!("[{}]", work_item_json("DEMO-1", "Alpha")),
                ),
                (
                    "page.json",
                    format!(
                        r#"{{"items": [{}], "next_cursor": "cur-2", "total": 42}}"#,
                        work_item_json("DEMO-2", "Beta")
                    ),
                ),
            ],
        );
        let backend = MockBackend::new(dir.path()).unwrap();

        let p1 = backend
            .search_items(
                &QueryInput::Native {
                    query: "alpha".into(),
                    project: Some("DEMO".into()),
                },
                PageReq::new(10),
            )
            .unwrap();
        assert_eq!(p1.items.len(), 1);
        assert_eq!(p1.items[0].key, "DEMO-1");
        assert_eq!(p1.next_cursor, None);
        assert_eq!(p1.total, None);

        let p2 = backend
            .search_items(
                &QueryInput::Filter(Box::new(FilterSpec {
                    project: Some("DEMO".into()),
                    text: Some("beta".into()),
                    ..Default::default()
                })),
                PageReq::new(5).with_cursor(Some("cur-1".into())),
            )
            .unwrap();
        assert_eq!(p2.items.len(), 1);
        assert_eq!(p2.items[0].key, "DEMO-2");
        assert_eq!(p2.next_cursor.as_deref(), Some("cur-2"));
        assert_eq!(p2.total, Some(42));

        let log = read_call_log(dir.path()).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].method, "search_items");
        assert_eq!(log[0].args["project"], "DEMO");
        assert_eq!(log[0].args["query"], "alpha");
        assert_eq!(log[1].args["cursor"], "cur-1");
        assert_eq!(log[1].args["limit"], "5");
    }

    #[test]
    fn capability_toggles_gate_optional_ports() {
        let dir = scenario_dir(
            r#"
[capabilities]
deletable_items = false
knowledge_base = false
history = false
item_attachments = false
doc_attachments = false
label_write = false
schema_ddl = false
relation_kinds = []
atomic_batch = true
"#,
            &[],
        );
        let backend = MockBackend::new_without_logging(dir.path()).unwrap();

        assert!(backend.as_deletable().is_none());
        assert!(backend.as_knowledge().is_none());
        assert!(backend.as_history().is_none());
        assert!(backend.as_attachments().is_none());
        assert!(backend.as_doc_attachments().is_none());
        assert!(backend.as_label_write().is_none());
        assert!(backend.as_schema_admin().is_none());
        assert!(backend.as_graph().is_none());
        assert!(backend.as_batch().is_some());

        let full_dir = scenario_dir("", &[]);
        let full = MockBackend::new_without_logging(full_dir.path()).unwrap();
        assert!(full.as_deletable().is_some());
        assert!(full.as_knowledge().is_some());
        assert!(full.as_history().is_some());
        assert!(full.as_attachments().is_some());
        assert!(full.as_doc_attachments().is_some());
        assert!(full.as_label_write().is_some());
        assert!(full.as_schema_admin().is_some());
        assert!(full.as_graph().is_some());
        assert!(full.as_batch().is_none());
    }

    #[test]
    fn error_status_simulation_reads_error_and_message_keys() {
        let dir = scenario_dir(
            r#"
[[responses]]
method = "get_item"
file = "err_field.json"
status = 404
[responses.args]
key = "MISS-1"

[[responses]]
method = "get_item"
file = "msg_field.json"
status = 429
[responses.args]
key = "RATE-1"

[[responses]]
method = "get_item"
file = "empty_obj.json"
status = 503
[responses.args]
key = "DOWN-1"
"#,
            &[
                ("err_field.json", r#"{"error":"item gone"}"#.into()),
                ("msg_field.json", r#"{"message":"slow down"}"#.into()),
                ("empty_obj.json", "{}".into()),
            ],
        );
        let backend = MockBackend::new(dir.path()).unwrap();

        let e1 = backend.get_item("MISS-1").unwrap_err();
        assert_eq!(e1.error_code(), ErrorCode::NotFound);
        assert!(e1.to_string().contains("item gone"));

        let e2 = backend.get_item("RATE-1").unwrap_err();
        assert_eq!(e2.error_code(), ErrorCode::RateLimited);
        assert!(e2.to_string().contains("slow down"));

        let e3 = backend.get_item("DOWN-1").unwrap_err();
        assert_eq!(e3.error_code(), ErrorCode::Server);
        assert!(e3.to_string().contains("HTTP 503"));

        let log = read_call_log(dir.path()).unwrap();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0].status, 404);
        assert_eq!(log[0].error.as_deref(), Some("item gone"));
        assert_eq!(log[0].response_file, None);
        assert_eq!(log[1].status, 429);
        assert_eq!(log[2].status, 503);
    }

    #[test]
    fn resolve_project_key_falls_back_to_list_projects() {
        let dir = scenario_dir(
            r#"
[[responses]]
method = "list_projects"
file = "projects.json"
"#,
            &[(
                "projects.json",
                r#"[{"id":"0-1","key":"DEMO","name":"Demo Project","description":null}]"#.into(),
            )],
        );
        let backend = MockBackend::new(dir.path()).unwrap();

        assert_eq!(backend.resolve_project_key("demo").unwrap(), "DEMO");
        assert_eq!(backend.resolve_project_key("0-1").unwrap(), "DEMO");
        assert_eq!(backend.resolve_project_key("demo project").unwrap(), "DEMO");
        assert_eq!(
            backend
                .resolve_project_key("NOPE")
                .unwrap_err()
                .error_code(),
            ErrorCode::ProjectNotFound
        );
    }

    #[test]
    fn create_patch_transition_and_unit_ports_log_canonical_v3_names() {
        let dir = scenario_dir(
            r#"
[capabilities]
atomic_batch = true

[[responses]]
method = "create_item"
file = "item.json"
[responses.when]
body_contains = "login"

[[responses]]
method = "patch_item"
file = "item.json"

[[responses]]
method = "transition_item"
file = "item.json"

[[responses]]
method = "delete_item"
file = "empty.json"

[[responses]]
method = "add_relation"
file = "ok.json"

[[responses]]
method = "remove_relation"
file = "empty.json"

[[responses]]
method = "list_docs"
file = "docs.json"

[[responses]]
method = "list_doc_comments"
file = "comments.json"

[[responses]]
method = "upload_item_attachments"
file = "attachments.json"

[[responses]]
method = "apply_atomic"
file = "batch.json"

[[responses]]
method = "create_label"
file = "label.json"

[[responses]]
method = "create_project"
file = "project.json"
[responses.args]
leader = "alice"
"#,
            &[
                ("item.json", work_item_json("DEMO-1", "Fix login")),
                ("empty.json", "".into()),
                ("ok.json", "{}".into()),
                (
                    "docs.json",
                    format!(
                        r#"{{"items":[{}],"next_cursor":"d2"}}"#,
                        doc_json("DOC-1", "Guide")
                    ),
                ),
                ("comments.json", format!("[{}]", comment_json("c-1", "hi"))),
                ("attachments.json", "[]".into()),
                (
                    "batch.json",
                    r#"[{"index":0,"op":"delete_item","status":"deleted","key":"DEMO-1"}]"#.into(),
                ),
                ("label.json", r#"{"name":"bug"}"#.into()),
                (
                    "project.json",
                    r#"{"id":"0-2","key":"NEW","name":"New","description":null}"#.into(),
                ),
            ],
        );
        let backend = MockBackend::new(dir.path()).unwrap();

        let created = backend
            .create_item(&CreateWorkItem {
                project_key: "DEMO".into(),
                kind: None,
                milestone: None,
                title: "Fix login timeout".into(),
                body: Some("details".into()),
                initial_status: None,
                priority: Some("High".into()),
                assignees: vec![],
                labels: vec![],
                parent_key: None,
                attributes: BTreeMap::new(),
            })
            .unwrap();
        assert_eq!(created.key, "DEMO-1");

        backend
            .patch_item(
                "DEMO-1",
                &WorkItemPatch {
                    body: Patch::Set(BodyPatch::Append("\nmore".into())),
                    priority: Patch::Clear,
                    ..Default::default()
                },
            )
            .unwrap();

        backend
            .transition_item(
                "DEMO-1",
                &TransitionRequest {
                    target: TransitionTarget::Stage {
                        stage: StageCategory::InProgress,
                    },
                    transition_attributes: BTreeMap::new(),
                    comment: Some("starting".into()),
                    expected_version: None,
                },
            )
            .unwrap();

        backend.delete_item("DEMO-1").unwrap();
        backend
            .add_relation("DEMO-1", &RelationKind::Blocks, "DEMO-2")
            .unwrap();
        backend.remove_relation("DEMO-1", "rel-1").unwrap();

        let docs = backend.list_docs(Some("DEMO"), PageReq::new(20)).unwrap();
        assert_eq!(docs.items[0].key, "DOC-1");
        assert_eq!(docs.next_cursor.as_deref(), Some("d2"));

        let doc_comments = backend
            .list_doc_comments("DOC-1", PageReq::new(10))
            .unwrap();
        assert_eq!(doc_comments.items.len(), 1);

        let uploaded = backend
            .upload_item_attachments(
                "DEMO-1",
                &AttachmentUpload {
                    files: vec![AttachmentUploadFile {
                        path: PathBuf::from("/tmp/log.txt"),
                        name: None,
                        mime_type: None,
                    }],
                    comment: None,
                    silent: false,
                    minor_edit: false,
                },
            )
            .unwrap();
        assert!(uploaded.is_empty());

        let outcomes = backend
            .apply_atomic(&[ResolvedPlanOp::DeleteItem {
                key: "DEMO-1".into(),
            }])
            .unwrap();
        assert_eq!(outcomes.len(), 1);

        let label = backend
            .create_label(&UpsertLabel {
                name: "bug".into(),
                color: None,
                description: None,
            })
            .unwrap();
        assert_eq!(label.name, "bug");

        let proj = backend
            .create_project(&CreateProject {
                name: "New".into(),
                key: "NEW".into(),
                description: None,
                leader: Some("alice".into()),
            })
            .unwrap();
        assert_eq!(proj.key, "NEW");

        let log = read_call_log(dir.path()).unwrap();
        let methods: Vec<&str> = log.iter().map(|e| e.method.as_str()).collect();
        assert_eq!(
            methods,
            vec![
                "create_item",
                "patch_item",
                "transition_item",
                "delete_item",
                "add_relation",
                "remove_relation",
                "list_docs",
                "list_doc_comments",
                "upload_item_attachments",
                "apply_atomic",
                "create_label",
                "create_project",
            ]
        );
        assert_eq!(log[1].args["priority"], "null");
        assert_eq!(log[2].args["target"], "in_progress");
        assert_eq!(log[4].args["from"], "DEMO-1");
        assert_eq!(log[4].args["kind"], "blocks");
        assert_eq!(log[4].args["to"], "DEMO-2");
        assert_eq!(log[8].args["files"], "log.txt");
        assert_eq!(log[11].args["leader"], "alice");
    }

    #[test]
    fn call_log_round_trip_and_clear() {
        let dir = scenario_dir("", &[]);
        assert!(read_call_log(dir.path()).unwrap().is_empty());

        log_cli_command(dir.path(), "prime", &[("hook", "claude")]);
        let entries = read_call_log(dir.path()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].method, "prime");
        assert_eq!(entries[0].args["hook"], "claude");
        assert_eq!(entries[0].status, 200);

        clear_call_log(dir.path()).unwrap();
        assert!(read_call_log(dir.path()).unwrap().is_empty());
        assert!(dir.path().join(CALL_LOG_FILE).is_file());
        assert!(clear_call_log(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn web_url_and_optional_probes_work_without_rules() {
        let dir = scenario_dir("", &[]);
        let backend = MockBackend::new(dir.path()).unwrap();
        assert_eq!(backend.identity().unwrap(), None);
        assert_eq!(
            backend
                .count_items(&QueryInput::Native {
                    query: "all".into(),
                    project: None
                })
                .unwrap(),
            None
        );
        assert!(backend.list_link_types().unwrap().is_empty());
        assert_eq!(
            backend.web_url(Some("DEMO-1")).unwrap(),
            "https://mock.local/items/DEMO-1"
        );
        assert_eq!(backend.web_url(None).unwrap(), "https://mock.local");
    }

    #[test]
    fn create_and_patch_log_body_assignees_and_labels() {
        let dir = scenario_dir(
            r#"
[[responses]]
method = "create_item"
file = "item.json"

[[responses]]
method = "patch_item"
file = "item.json"
"#,
            &[("item.json", work_item_json("DEMO-1", "Task"))],
        );
        let backend = MockBackend::new(dir.path()).unwrap();

        backend
            .create_item(&CreateWorkItem {
                project_key: "DEMO".into(),
                title: "Task".into(),
                body: Some("initial body".into()),
                assignees: vec!["alice".into(), "bob".into()],
                labels: vec!["bug".into(), "urgent".into()],
                ..Default::default()
            })
            .unwrap();

        backend
            .patch_item(
                "DEMO-1",
                &WorkItemPatch {
                    body: Patch::Set(BodyPatch::Append("\nextra".into())),
                    assignees: Patch::Set(vec!["carol".into()]),
                    labels: LabelPatch::Modify {
                        add: vec!["v3".into()],
                        remove: vec!["bug".into()],
                    },
                    ..Default::default()
                },
            )
            .unwrap();

        let log = read_call_log(dir.path()).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].args["body"], "initial body");
        assert_eq!(log[0].args["assignees"], "alice,bob");
        assert_eq!(log[0].args["labels"], "bug,urgent");
        assert_eq!(log[1].args["body"], "append:\nextra");
        assert_eq!(log[1].args["assignees"], "carol");
        assert_eq!(log[1].args["labels"], "+v3,-bug");
    }

    #[test]
    fn transition_item_resolves_stage_from_project_schema() {
        let dir = scenario_dir(
            r#"
[[responses]]
method = "project_schema"
file = "schema.json"
[responses.args]
project = "*"

[[responses]]
method = "transition_item"
file = "item.json"
"#,
            &[
                (
                    "schema.json",
                    r#"{
                        "project_key": "DEMO",
                        "is_project_independent": false,
                        "exhaustive_fields": true,
                        "status_field_name": "Stage",
                        "states": [
                            {"name": "Backlog", "stage": "todo", "ordinal": 0, "is_default_for_stage": true},
                            {"name": "Building", "stage": "in_progress", "ordinal": 1, "is_default_for_stage": true},
                            {"name": "Shipped", "stage": "done", "ordinal": 2, "is_default_for_stage": true}
                        ]
                    }"#
                    .into(),
                ),
                ("item.json", work_item_json("DEMO-1", "Task")),
            ],
        );
        let backend = MockBackend::new(dir.path()).unwrap();

        backend
            .transition_item(
                "DEMO-1",
                &TransitionRequest {
                    target: TransitionTarget::Stage {
                        stage: StageCategory::InProgress,
                    },
                    transition_attributes: BTreeMap::new(),
                    comment: None,
                    expected_version: None,
                },
            )
            .unwrap();

        let log = read_call_log(dir.path()).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].method, "transition_item");
        assert_eq!(log[0].args["target"], "Building");
        assert_eq!(log[0].args["stage"], "in_progress");
    }

    #[test]
    fn sequence_rules_with_distinct_when_matchers_keep_separate_counters() {
        let dir = scenario_dir(
            r#"
[[responses]]
method = "search_items"
sequence = ["a1.json", "a2.json"]
[responses.when]
body_contains = "alpha"

[[responses]]
method = "search_items"
sequence = ["b1.json", "b2.json"]
[responses.when]
body_contains = "beta"
"#,
            &[
                ("a1.json", format!("[{}]", work_item_json("DEMO-1", "A1"))),
                ("a2.json", format!("[{}]", work_item_json("DEMO-2", "A2"))),
                ("b1.json", format!("[{}]", work_item_json("DEMO-3", "B1"))),
                ("b2.json", format!("[{}]", work_item_json("DEMO-4", "B2"))),
            ],
        );
        let backend = MockBackend::new(dir.path()).unwrap();
        let q_alpha = QueryInput::Native {
            query: "alpha".into(),
            project: Some("DEMO".into()),
        };
        let q_beta = QueryInput::Native {
            query: "beta".into(),
            project: Some("DEMO".into()),
        };

        assert_eq!(
            backend
                .search_items(&q_alpha, PageReq::new(10))
                .unwrap()
                .items[0]
                .key,
            "DEMO-1"
        );
        assert_eq!(
            backend
                .search_items(&q_beta, PageReq::new(10))
                .unwrap()
                .items[0]
                .key,
            "DEMO-3"
        );
        assert_eq!(
            backend
                .search_items(&q_alpha, PageReq::new(10))
                .unwrap()
                .items[0]
                .key,
            "DEMO-2"
        );
    }
}
