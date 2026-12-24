//! Read-through schema and project lookup with live-retry on stale cache
//! rejections, attribute coercion, and best-effort cache write-backs.

use super::{AppContext, DEFAULT_CACHE_STALE_HOURS, ValidationMode, parse_duration_str};
use crate::domain::*;
use crate::ports::*;
use chrono::{Duration, NaiveDate, Utc};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

const TTL_ENV: &str = "TRACK_SCHEMA_TTL";

fn default_ttl() -> Duration {
    std::env::var(TTL_ENV)
        .ok()
        .and_then(|v| parse_duration_str(&v).ok())
        .unwrap_or_else(|| Duration::hours(DEFAULT_CACHE_STALE_HOURS))
}

#[derive(Clone)]
struct CachedInRunSchema {
    schema: Arc<ProjectSchema>,
    live: bool,
}

/// Thread-safe read-through cache helper for `(project, kind)` schemas,
/// project key resolution, and attribute/transition validation.
pub struct SchemaLookup<'a> {
    backend: &'a dyn Backend,
    cache: &'a dyn MetadataCachePort,
    backend_name: String,
    base_url: String,
    scope: String,
    use_cache: bool,
    ttl: Duration,
    projects: Mutex<HashMap<String, String>>,
    schemas: Mutex<HashMap<String, CachedInRunSchema>>,
}

impl<'a> SchemaLookup<'a> {
    pub fn from_context(ctx: &'a AppContext<'a>) -> Self {
        Self {
            backend: ctx.backend,
            cache: ctx.cache,
            backend_name: ctx.backend_name.clone(),
            base_url: ctx.base_url.clone(),
            scope: ctx.scope.clone(),
            use_cache: ctx.use_cache,
            ttl: default_ttl(),
            projects: Mutex::new(HashMap::new()),
            schemas: Mutex::new(HashMap::new()),
        }
    }

    /// Resolve a user-supplied project identifier (key, name, or internal ID)
    /// to its canonical project key, consulting in-run memory -> `runtime.json`
    /// -> `snapshot.json` -> live backend.
    pub fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        let folded = case_key(identifier);
        if let Some(known) = self
            .projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&folded)
        {
            return Ok(known.clone());
        }

        if self.use_cache {
            let now = Utc::now();
            if let Ok(Some(runtime)) = self.cache.load_runtime()
                && let Some(entry) = runtime.resolved_projects.get(&folded)
                && now.signed_duration_since(entry.fetched_at) <= self.ttl
            {
                self.remember_project(&folded, &entry.resolved_key);
                return Ok(entry.resolved_key.clone());
            }

            if let Ok(SnapshotLoad::Usable(snap)) = self.cache.load_snapshot()
                && let Some(project) = snap.find_project(identifier)
            {
                self.remember_project(&folded, &project.key);
                return Ok(project.key.clone());
            }
        }

        self.resolve_project_key_live(identifier)
    }

    /// Ask the backend directly for a project's canonical key and persist it in `runtime.json`.
    pub fn resolve_project_key_live(&self, identifier: &str) -> DomainResult<String> {
        let resolved = self.backend.resolve_project_key(identifier)?;
        let folded = case_key(identifier);
        self.remember_project(&folded, &resolved);
        if self.use_cache {
            self.write_back_resolved_project(&folded, &resolved);
        }
        Ok(resolved)
    }

    /// Load a project's schema from in-run memory, `snapshot.json` (if within TTL),
    /// or live backend.
    pub fn schema(&self, project_key: &str) -> DomainResult<Arc<ProjectSchema>> {
        let (schema, _) = self.schema_with_origin(project_key)?;
        Ok(schema)
    }

    fn schema_with_origin(&self, project_key: &str) -> DomainResult<(Arc<ProjectSchema>, bool)> {
        let folded = case_key(project_key);
        if let Some(entry) = self
            .schemas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&folded)
        {
            return Ok((Arc::clone(&entry.schema), entry.live));
        }

        if self.use_cache
            && let Ok(SnapshotLoad::Usable(snap)) = self.cache.load_snapshot()
            && let Some(entry) = snap.find_schema(project_key).or_else(|| {
                snap.schemas
                    .values()
                    .find(|e| e.schema.is_project_independent)
            })
        {
            let fresh = entry.schema.is_project_independent
                || Utc::now().signed_duration_since(entry.fetched_at) <= self.ttl;
            if fresh {
                let arc = Arc::new(entry.schema.clone());
                self.remember_schema(&folded, Arc::clone(&arc), false);
                return Ok((arc, false));
            }
        }

        let live = self.schema_live(project_key)?;
        Ok((live, true))
    }

    /// Always fetch a project's schema live from the backend and opportunistically
    /// write it back into `snapshot.json`.
    pub fn schema_live(&self, project_key: &str) -> DomainResult<Arc<ProjectSchema>> {
        let schema = self.backend.project_schema(project_key)?;
        let arc = Arc::new(schema);
        let folded = case_key(project_key);
        self.remember_schema(&folded, Arc::clone(&arc), true);
        if self.use_cache {
            self.write_back_schema(&arc);
        }
        Ok(arc)
    }

    /// Run a schema validation closure against the cached schema; if validation
    /// fails on a cached (non-live) schema, automatically re-fetch live and
    /// re-run once so stale `snapshot.json` never causes false rejections.
    pub fn validate_with_live_retry<F>(
        &self,
        project_key: &str,
        check: F,
    ) -> DomainResult<(Arc<ProjectSchema>, ValidationReport)>
    where
        F: Fn(&ProjectSchema) -> ValidationReport,
    {
        let (schema, is_live) = self.schema_with_origin(project_key)?;
        let report = check(&schema);
        if report.is_ok() || is_live || schema.is_project_independent {
            return Ok((schema, report));
        }

        let fresh = self.schema_live(project_key)?;
        let fresh_report = check(&fresh);
        Ok((fresh, fresh_report))
    }

    /// Best-effort cache write-back after creating or updating a project.
    pub fn record_project(&self, project: &Project) {
        self.mutate_snapshot(|snap| {
            if let Some(existing) = snap
                .projects
                .iter_mut()
                .find(|p| unicode_eq_ignore_case(&p.key, &project.key) || p.id == project.id)
            {
                *existing = project.clone();
            } else {
                snap.projects.push(project.clone());
            }
        });
    }

    /// Best-effort cache write-back after creating or updating a label.
    pub fn record_label(&self, label: &LabelRef) {
        self.mutate_snapshot(|snap| {
            if let Some(existing) = snap
                .labels
                .iter_mut()
                .find(|l| unicode_eq_ignore_case(&l.name, &label.name))
            {
                *existing = label.clone();
            } else {
                snap.labels.push(label.clone());
            }
        });
    }

    /// Best-effort cache write-back after deleting a label.
    pub fn remove_label(&self, name: &str) {
        self.mutate_snapshot(|snap| {
            snap.labels
                .retain(|l| !unicode_eq_ignore_case(&l.name, name));
        });
    }

    /// Best-effort invalidation of one project's cached schema (e.g. after DDL attach).
    pub fn invalidate_schema(&self, project_key: &str) {
        self.schemas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&case_key(project_key));
        self.mutate_snapshot(|snap| {
            snap.schemas
                .retain(|k, _| !unicode_eq_ignore_case(k, project_key));
        });
    }

    /// Derive a project key from a work item key (`"PROJ-123"` -> `"PROJ"`,
    /// `"owner/repo#42"` -> `"owner/repo"`).
    pub fn derive_project_key(item_key: &str) -> Option<String> {
        let trimmed = item_key.trim();
        if let Some((repo, num)) = trimmed.rsplit_once('#')
            && !repo.is_empty()
            && num.chars().all(|c| c.is_ascii_digit())
            && !num.is_empty()
        {
            return Some(repo.to_string());
        }
        if let Some((prefix, suffix)) = trimmed.rsplit_once('-')
            && !prefix.is_empty()
            && suffix.chars().all(|c| c.is_ascii_digit())
            && !suffix.is_empty()
        {
            return Some(prefix.to_string());
        }
        None
    }

    /// Coerce untyped [`AttributeInput`] entries into typed [`AttributeValue`]s
    /// and validate them against `(schema, kind)`.
    pub fn coerce_and_validate_attributes(
        schema: &ProjectSchema,
        kind: Option<&str>,
        inputs: &BTreeMap<String, AttributeInput>,
        mode: ValidationMode,
    ) -> (BTreeMap<String, AttributeValue>, ValidationReport) {
        let mut coerced = BTreeMap::new();
        let mut report = ValidationReport::default();

        for (raw_name, input) in inputs {
            let (canonical_name, value) =
                coerce_one_attribute(schema, kind, raw_name, input, mode, &mut report);
            coerced.insert(canonical_name, value);
        }

        (coerced, report)
    }

    /// Coerce untyped nullable patch attributes (`None` = clear) and validate
    /// against `(schema, kind)`.
    pub fn coerce_and_validate_patch_attributes(
        schema: &ProjectSchema,
        kind: Option<&str>,
        inputs: &BTreeMap<String, Option<AttributeInput>>,
        mode: ValidationMode,
    ) -> (BTreeMap<String, Option<AttributeValue>>, ValidationReport) {
        let mut coerced = BTreeMap::new();
        let mut report = ValidationReport::default();

        for (raw_name, input_opt) in inputs {
            match input_opt {
                None => {
                    let canonical = schema
                        .find_field(raw_name, kind)
                        .map(|f| f.name.clone())
                        .unwrap_or_else(|| raw_name.clone());
                    if mode != ValidationMode::Off {
                        check_field_exists_and_writable(schema, kind, raw_name, mode, &mut report);
                    }
                    coerced.insert(canonical, None);
                }
                Some(input) => {
                    let (canonical, value) =
                        coerce_one_attribute(schema, kind, raw_name, input, mode, &mut report);
                    coerced.insert(canonical, Some(value));
                }
            }
        }

        (coerced, report)
    }

    /// Validate a workflow [`TransitionTarget`] against `(schema, kind)` and
    /// optional current status (checking `allowed_from` if advertised).
    pub fn validate_transition(
        schema: &ProjectSchema,
        kind: Option<&str>,
        target: &TransitionTarget,
        current_status: Option<&str>,
        mode: ValidationMode,
    ) -> ValidationReport {
        let mut report = ValidationReport::default();
        if mode == ValidationMode::Off {
            return report;
        }
        let states = schema.states_for_kind(kind);
        if states.is_empty() {
            return report;
        }

        let resolved = schema.resolve_transition_target(target, kind);
        match resolved {
            None => {
                let requested = match target {
                    TransitionTarget::StatusName(name) => name.clone(),
                    TransitionTarget::Stage { stage } => format!("stage:{stage}"),
                };
                let valid_states: Vec<String> = states.iter().map(|s| s.name.clone()).collect();
                report
                    .errors
                    .push(FieldProblem::invalid_state(&requested, valid_states));
            }
            Some(status_def) => {
                if let (Some(curr), Some(allowed)) = (current_status, &status_def.allowed_from)
                    && !allowed.iter().any(|s| unicode_eq_ignore_case(s, curr))
                {
                    report.errors.push(FieldProblem::InvalidState {
                        requested: status_def.name.clone(),
                        valid_states: allowed.clone(),
                        suggestion: None,
                    });
                }
            }
        }

        report
    }

    /// Validate a priority name against `schema.priorities` when non-empty.
    pub fn validate_priority(
        schema: &ProjectSchema,
        priority: &str,
        mode: ValidationMode,
    ) -> ValidationReport {
        let mut report = ValidationReport::default();
        if mode == ValidationMode::Off || schema.priorities.is_empty() {
            return report;
        }
        if !schema
            .priorities
            .iter()
            .any(|p| unicode_eq_ignore_case(&p.name, priority))
        {
            let valid: Vec<String> = schema.priorities.iter().map(|p| p.name.clone()).collect();
            report
                .errors
                .push(FieldProblem::invalid_value("Priority", priority, valid));
        }
        report
    }

    fn remember_project(&self, folded: &str, key: &str) {
        self.projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(folded.to_string(), key.to_string());
    }

    fn remember_schema(&self, folded: &str, schema: Arc<ProjectSchema>, live: bool) {
        self.schemas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(folded.to_string(), CachedInRunSchema { schema, live });
    }

    fn write_back_resolved_project(&self, folded: &str, resolved_key: &str) {
        let mut runtime = match self.cache.load_runtime() {
            Ok(Some(rt)) => rt,
            _ => CacheRuntime {
                version: CACHE_VERSION,
                scope: self.scope.clone(),
                ..Default::default()
            },
        };
        runtime.version = CACHE_VERSION;
        runtime.scope = self.scope.clone();
        runtime.resolved_projects.insert(
            folded.to_string(),
            TimedResolution {
                resolved_key: resolved_key.to_string(),
                fetched_at: Utc::now(),
            },
        );
        let _ = self.cache.save_runtime(&runtime);
    }

    fn write_back_schema(&self, schema: &ProjectSchema) {
        let now = Utc::now();
        self.mutate_snapshot(|snap| {
            snap.schemas.insert(
                schema.project_key.clone(),
                CachedSchemaEntry {
                    fetched_at: now,
                    schema: schema.clone(),
                    template_counts: BTreeMap::new(),
                },
            );
        });
    }

    fn mutate_snapshot(&self, f: impl FnOnce(&mut CacheSnapshot)) {
        let mut snap = match self.cache.load_snapshot() {
            Ok(SnapshotLoad::Usable(existing)) => existing,
            _ => CacheSnapshot {
                version: CACHE_VERSION,
                updated_at: Utc::now(),
                backend: self.backend_name.clone(),
                base_url: self.base_url.clone(),
                scope: self.scope.clone(),
                default_project: None,
                current_user: None,
                projects: Vec::new(),
                schemas: BTreeMap::new(),
                labels: Vec::new(),
                link_types: Vec::new(),
                docs: Vec::new(),
            },
        };
        f(&mut snap);
        let _ = self.cache.save_snapshot(&snap, false);
    }
}

fn check_field_exists_and_writable<'a>(
    schema: &'a ProjectSchema,
    kind: Option<&str>,
    raw_name: &str,
    mode: ValidationMode,
    report: &mut ValidationReport,
) -> Option<&'a FieldSchemaDef> {
    let field = schema.find_field(raw_name, kind);
    let Some(def) = field else {
        let available: Vec<String> = schema
            .fields_for_kind(kind)
            .into_iter()
            .map(|f| f.name.clone())
            .collect();
        let problem = FieldProblem::unknown_field(raw_name, available);
        if schema.exhaustive_fields || mode == ValidationMode::Strict {
            report.errors.push(problem);
        } else {
            report.warnings.push(problem);
        }
        return None;
    };

    if let Some(ref hint) = def.read_only_hint {
        report
            .errors
            .push(FieldProblem::read_only(&def.name, hint.clone()));
    }
    Some(def)
}

fn coerce_one_attribute(
    schema: &ProjectSchema,
    kind: Option<&str>,
    raw_name: &str,
    input: &AttributeInput,
    mode: ValidationMode,
    report: &mut ValidationReport,
) -> (String, AttributeValue) {
    let field = if mode == ValidationMode::Off {
        schema.find_field(raw_name, kind)
    } else {
        check_field_exists_and_writable(schema, kind, raw_name, mode, report)
    };

    let Some(def) = field else {
        return (raw_name.to_string(), fallback_attribute_value(input));
    };

    let value = match (def.value_type, input) {
        (FieldValueType::Text, AttributeInput::Text(s)) => AttributeValue::Text(s.clone()),
        (FieldValueType::Text, AttributeInput::Number(n)) => AttributeValue::Text(n.to_string()),
        (FieldValueType::Text, AttributeInput::Bool(b)) => AttributeValue::Text(b.to_string()),
        (FieldValueType::Text, AttributeInput::List(vs)) => AttributeValue::Text(vs.join(", ")),

        (FieldValueType::Number, AttributeInput::Number(n)) => AttributeValue::Number(n.clone()),
        (FieldValueType::Number, AttributeInput::Text(s)) => {
            if let Ok(i) = s.trim().parse::<i64>() {
                AttributeValue::int(i)
            } else if let Ok(f) = s.trim().parse::<f64>()
                && let Some(val) = AttributeValue::float(f)
            {
                val
            } else {
                if mode != ValidationMode::Off {
                    report.errors.push(FieldProblem::invalid_value(
                        &def.name,
                        s,
                        vec!["<number>".into()],
                    ));
                }
                AttributeValue::Text(s.clone())
            }
        }
        (FieldValueType::Number, other) => fallback_attribute_value(other),

        (FieldValueType::Bool, AttributeInput::Bool(b)) => AttributeValue::Bool(*b),
        (FieldValueType::Bool, AttributeInput::Text(s)) => {
            match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => AttributeValue::Bool(true),
                "false" | "0" | "no" => AttributeValue::Bool(false),
                _ => {
                    if mode != ValidationMode::Off {
                        report.errors.push(FieldProblem::invalid_value(
                            &def.name,
                            s,
                            vec!["true".into(), "false".into()],
                        ));
                    }
                    AttributeValue::Text(s.clone())
                }
            }
        }
        (FieldValueType::Bool, other) => fallback_attribute_value(other),

        (FieldValueType::Date, AttributeInput::Text(s)) => {
            match NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d") {
                Ok(d) => AttributeValue::Date(d),
                Err(_) => {
                    if mode != ValidationMode::Off {
                        report.errors.push(FieldProblem::invalid_value(
                            &def.name,
                            s,
                            vec!["YYYY-MM-DD".into()],
                        ));
                    }
                    AttributeValue::Text(s.clone())
                }
            }
        }
        (FieldValueType::Date, other) => fallback_attribute_value(other),

        (FieldValueType::Period, AttributeInput::Text(s)) => AttributeValue::Period(s.clone()),
        (FieldValueType::Period, other) => fallback_attribute_value(other),

        (FieldValueType::SingleEnum, AttributeInput::Text(s)) => {
            if mode != ValidationMode::Off
                && let ValueCheck::Invalid { valid_values } = check_field_membership(def, s)
            {
                report
                    .errors
                    .push(FieldProblem::invalid_value(&def.name, s, valid_values));
            }
            let canonical_val = def
                .allowed_values
                .iter()
                .find(|v| unicode_eq_ignore_case(v, s))
                .cloned()
                .unwrap_or_else(|| s.clone());
            AttributeValue::Enum(canonical_val)
        }
        (FieldValueType::SingleEnum, other) => fallback_attribute_value(other),

        (FieldValueType::MultiEnum, AttributeInput::List(vs)) => {
            let mut canonical_vals = Vec::with_capacity(vs.len());
            for v in vs {
                if mode != ValidationMode::Off
                    && let ValueCheck::Invalid { valid_values } = check_field_membership(def, v)
                {
                    report
                        .errors
                        .push(FieldProblem::invalid_value(&def.name, v, valid_values));
                }
                let canonical = def
                    .allowed_values
                    .iter()
                    .find(|known| unicode_eq_ignore_case(known, v))
                    .cloned()
                    .unwrap_or_else(|| v.clone());
                canonical_vals.push(canonical);
            }
            AttributeValue::MultiEnum(canonical_vals)
        }
        (FieldValueType::MultiEnum, AttributeInput::Text(s)) => {
            let parts: Vec<String> = s
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect();
            let mut canonical_vals = Vec::with_capacity(parts.len());
            for v in parts {
                if mode != ValidationMode::Off
                    && let ValueCheck::Invalid { valid_values } = check_field_membership(def, &v)
                {
                    report
                        .errors
                        .push(FieldProblem::invalid_value(&def.name, &v, valid_values));
                }
                let canonical = def
                    .allowed_values
                    .iter()
                    .find(|known| unicode_eq_ignore_case(known, &v))
                    .cloned()
                    .unwrap_or(v);
                canonical_vals.push(canonical);
            }
            AttributeValue::MultiEnum(canonical_vals)
        }
        (FieldValueType::MultiEnum, other) => fallback_attribute_value(other),

        (FieldValueType::User, AttributeInput::Text(s)) => AttributeValue::User(ActorRef {
            id: None,
            handle: s.clone(),
            name: None,
        }),
        (FieldValueType::User, other) => fallback_attribute_value(other),
    };

    (def.name.clone(), value)
}

fn fallback_attribute_value(input: &AttributeInput) -> AttributeValue {
    match input {
        AttributeInput::Text(s) => AttributeValue::Text(s.clone()),
        AttributeInput::Number(n) => AttributeValue::Number(n.clone()),
        AttributeInput::Bool(b) => AttributeValue::Bool(*b),
        AttributeInput::List(vs) => AttributeValue::MultiEnum(vs.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubBackend {
        caps: Capabilities,
        live_schema: ProjectSchema,
        schema_calls: AtomicUsize,
    }

    impl Backend for StubBackend {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
    }

    impl CorePort for StubBackend {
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
            Ok(id.to_uppercase())
        }
        fn project_schema(&self, _: &str) -> DomainResult<ProjectSchema> {
            self.schema_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.live_schema.clone())
        }
        fn list_labels(&self, _: Option<&str>) -> DomainResult<Vec<LabelRef>> {
            Ok(vec![])
        }
        fn get_item(&self, _: &str) -> DomainResult<WorkItem> {
            Err(DomainError::ItemNotFound("x".into()))
        }
        fn search_items(&self, _: &QueryInput, _: PageReq) -> DomainResult<Page<WorkItem>> {
            Ok(Page::from_items(vec![]))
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

    fn schema_with_values(vals: &[&str]) -> ProjectSchema {
        ProjectSchema {
            project_key: "PROJ".into(),
            is_project_independent: false,
            exhaustive_fields: true,
            status_field_name: "Status".into(),
            states: vec![StatusSchemaDef {
                name: "Open".into(),
                stage: StageCategory::Todo,
                ordinal: 0,
                is_default_for_stage: true,
                allowed_from: None,
                required_attributes: vec![],
            }],
            priorities: vec![],
            kinds: vec![],
            fields: vec![FieldSchemaDef {
                id: "c1".into(),
                name: "Components".into(),
                aliases: vec![],
                value_type: FieldValueType::MultiEnum,
                required_on_create: false,
                read_only_hint: None,
                allowed_values: vals.iter().map(|s| (*s).to_string()).collect(),
                values_exhaustive: true,
            }],
            assignable_users: vec![],
            server_templates: vec![],
        }
    }

    #[test]
    fn stale_cached_schema_retries_live_before_rejecting() {
        let stale = schema_with_values(&["Old"]);
        let live = schema_with_values(&["Old", "New"]);
        let cache = InMemoryMetadataCache::new("stub", "scope");
        cache
            .save_snapshot(
                &CacheSnapshot {
                    version: CACHE_VERSION,
                    updated_at: Utc::now(),
                    backend: "stub".into(),
                    base_url: "https://stub.local".into(),
                    scope: "scope".into(),
                    default_project: Some("PROJ".into()),
                    current_user: None,
                    projects: vec![],
                    schemas: BTreeMap::from([(
                        "PROJ".into(),
                        CachedSchemaEntry {
                            fetched_at: Utc::now(),
                            schema: stale,
                            template_counts: BTreeMap::new(),
                        },
                    )]),
                    labels: vec![],
                    link_types: vec![],
                    docs: vec![],
                },
                false,
            )
            .unwrap();

        let backend = StubBackend {
            caps: Capabilities::default(),
            live_schema: live,
            schema_calls: AtomicUsize::new(0),
        };
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let lookup = ctx.lookup();

        let inputs = BTreeMap::from([(
            "Components".to_string(),
            AttributeInput::List(vec!["New".into()]),
        )]);
        let (_, report) = lookup
            .validate_with_live_retry("PROJ", |s| {
                SchemaLookup::coerce_and_validate_attributes(
                    s,
                    None,
                    &inputs,
                    ValidationMode::Default,
                )
                .1
            })
            .unwrap();

        assert!(report.is_ok(), "live retry should accept newly added value");
        assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn derive_project_key_handles_jira_and_github_keys() {
        assert_eq!(
            SchemaLookup::derive_project_key("PROJ-123").as_deref(),
            Some("PROJ")
        );
        assert_eq!(
            SchemaLookup::derive_project_key("owner/repo#42").as_deref(),
            Some("owner/repo")
        );
        assert_eq!(SchemaLookup::derive_project_key("not-a-key"), None);
    }
}
