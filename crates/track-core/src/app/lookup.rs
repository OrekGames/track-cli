//! Read-through schema and project lookup with live-retry on stale cache
//! rejections, attribute coercion, and best-effort cache write-backs.

use super::{AppContext, ValidationMode, upsert_schema_entry};
use crate::domain::*;
use crate::ports::*;
use chrono::{Duration, NaiveDate, Utc};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct CachedInRunSchema {
    schema: Arc<ProjectSchema>,
    live: bool,
}

/// Shared in-run memoization cache owned by [`AppContext`] so repeated calls to
/// `ctx.lookup()` reuse resolved project keys and fetched schemas.
#[derive(Default)]
pub(crate) struct LookupMemo {
    projects: Mutex<HashMap<String, String>>,
    item_projects: Mutex<HashMap<String, String>>,
    schemas: Mutex<HashMap<String, CachedInRunSchema>>,
}

/// Thread-safe read-through cache helper for `(project, kind)` schemas,
/// project key resolution, and attribute/transition validation.
pub struct SchemaLookup<'a> {
    backend: &'a dyn Backend,
    cache: &'a dyn MetadataCachePort,
    scope: String,
    use_cache: bool,
    ttl: Duration,
    memo: &'a LookupMemo,
}

impl<'a> SchemaLookup<'a> {
    pub fn from_context(ctx: &'a AppContext<'a>) -> Self {
        Self {
            backend: ctx.backend,
            cache: ctx.cache,
            scope: ctx.scope.clone(),
            use_cache: ctx.use_cache,
            ttl: ctx.schema_ttl,
            memo: &ctx.memo,
        }
    }

    /// Resolve a user-supplied project identifier (key, name, or internal ID)
    /// to its canonical project key, consulting in-run memory -> `runtime.json`
    /// -> `snapshot.json` (TTL-checked) -> live backend.
    pub fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        let folded = case_key(identifier);
        if let Some(known) = self
            .memo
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
                && now.signed_duration_since(snap.updated_at) <= self.ttl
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

    /// Resolving a name to a transition discards the original field name.
    /// Confirm that decision against current project metadata before a write,
    /// reusing the live result for all other fields and items in this run.
    pub(super) fn schema_for_field_roles(
        &self,
        project_key: &str,
    ) -> DomainResult<Arc<ProjectSchema>> {
        let (schema, live) = self.schema_with_origin(project_key)?;
        if live || schema.is_project_independent {
            return Ok(schema);
        }
        self.schema_live(project_key)
    }

    fn schema_with_origin(&self, project_key: &str) -> DomainResult<(Arc<ProjectSchema>, bool)> {
        let folded = case_key(project_key);
        if let Some(entry) = self
            .memo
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

    /// Run a schema validation + coercion closure against the cached schema; if
    /// validation fails on a cached (non-live) schema, automatically re-fetch
    /// live and re-run once so stale `snapshot.json` never causes false
    /// rejections while avoiding duplicate coercion on success.
    pub fn validate_with_live_retry<T, F>(
        &self,
        project_key: &str,
        check: F,
    ) -> DomainResult<(Arc<ProjectSchema>, T, ValidationReport)>
    where
        F: Fn(&ProjectSchema) -> (T, ValidationReport),
    {
        let (schema, is_live) = self.schema_with_origin(project_key)?;
        let (value, report) = check(&schema);
        if report.is_ok() || is_live || schema.is_project_independent {
            return Ok((schema, value, report));
        }

        let fresh = self.schema_live(project_key)?;
        let (fresh_value, fresh_report) = check(&fresh);
        Ok((fresh, fresh_value, fresh_report))
    }

    /// A plan-local hint or a readable key identifies the owning project.
    /// A default is only sufficient when the schema is project-independent.
    /// Otherwise read the item, even when a different project is configured.
    pub(crate) fn resolve_target_schema_key(
        &self,
        item_key: &str,
        project_hint: Option<&str>,
        default_project: Option<&str>,
    ) -> DomainResult<String> {
        if let Some(hint) = project_hint {
            return Ok(hint.to_owned());
        }
        if let Some(derived) = Self::derive_project_key(item_key) {
            return Ok(derived);
        }
        if let Some(project) = self
            .memo
            .item_projects
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(item_key)
        {
            return Ok(project.clone());
        }
        let scope = default_project.unwrap_or_default();
        if self.schema(scope).is_ok_and(|s| s.is_project_independent) {
            return Ok(scope.to_owned());
        }
        let project = self.backend.get_item(item_key)?.project.key;
        if project.trim().is_empty() {
            return Err(DomainError::InvalidInput(format!(
                "Cannot resolve project for {item_key}"
            )));
        }
        self.memo
            .item_projects
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(item_key.to_owned(), project.clone());
        Ok(project)
    }

    /// Best-effort cache write-back after creating or updating a project.
    pub fn record_project(&self, project: &Project) {
        self.mutate_existing_snapshot(|snap| {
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

    /// Best-effort cache write-back after creating or updating a single label.
    pub fn record_label(&self, label: &LabelRef) {
        self.record_labels_inner(std::slice::from_ref(label), false);
    }

    /// Best-effort cache write-back after reading multiple labels
    /// in a single snapshot read-modify-write.
    pub fn record_labels(&self, labels: &[LabelRef]) {
        self.record_labels_inner(labels, true);
    }

    fn record_labels_inner(&self, labels: &[LabelRef], require_use_cache: bool) {
        if (require_use_cache && !self.use_cache) || labels.is_empty() {
            return;
        }
        self.mutate_existing_snapshot(|snap| {
            for label in labels {
                if let Some(existing) = snap
                    .labels
                    .iter_mut()
                    .find(|l| unicode_eq_ignore_case(&l.name, &label.name))
                {
                    *existing = label.clone();
                } else {
                    snap.labels.push(label.clone());
                }
            }
        });
    }

    /// Best-effort cache write-back after deleting a label.
    pub fn remove_label(&self, name: &str) {
        self.mutate_existing_snapshot(|snap| {
            snap.labels
                .retain(|l| !unicode_eq_ignore_case(&l.name, name));
        });
    }

    /// Best-effort invalidation of one project's cached schema (e.g. after DDL attach).
    pub fn invalidate_schema(&self, project_key: &str) {
        self.memo
            .schemas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&case_key(project_key));
        self.mutate_existing_snapshot(|snap| {
            snap.schemas
                .retain(|k, _| !unicode_eq_ignore_case(k, project_key));
        });
    }

    /// Derive a project key from a work item key (`"PROJ-123"` -> `"PROJ"`,
    /// `"owner/repo#42"` -> `"owner/repo"`). UUIDs and purely numeric ID
    /// pairs are ambiguous. Neither identifies a readable project prefix.
    pub fn derive_project_key(item_key: &str) -> Option<String> {
        let trimmed = item_key.trim();
        if is_uuid(trimmed) {
            return None;
        }
        if let Some((repo, num)) = trimmed.rsplit_once('#')
            && !repo.is_empty()
            && num.chars().all(|c| c.is_ascii_digit())
            && !num.is_empty()
        {
            return Some(repo.to_string());
        }
        if let Some((prefix, suffix)) = trimmed.rsplit_once('-')
            && prefix.chars().any(|c| !c.is_ascii_digit())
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
            insert_attribute(&mut coerced, canonical_name, value, &mut report);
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
                    insert_attribute(&mut coerced, canonical, None, &mut report);
                }
                Some(input) => {
                    let (canonical, value) =
                        coerce_one_attribute(schema, kind, raw_name, input, mode, &mut report);
                    insert_attribute(&mut coerced, canonical, Some(value), &mut report);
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
                        requested: format!(
                            "{} (cannot transition from '{curr}'; allowed source states: {})",
                            status_def.name,
                            allowed.join(", ")
                        ),
                        valid_states: Vec::new(),
                        suggestion: None,
                    });
                }
            }
        }

        report
    }

    /// Validate a work item kind/type name against `schema.kinds` when non-empty.
    pub fn validate_kind(
        schema: &ProjectSchema,
        kind: &str,
        mode: ValidationMode,
    ) -> ValidationReport {
        let mut report = ValidationReport::default();
        if mode == ValidationMode::Off || schema.kinds.is_empty() {
            return report;
        }
        if !schema
            .kinds
            .iter()
            .any(|k| unicode_eq_ignore_case(&k.name, kind))
        {
            let valid: Vec<String> = schema.kinds.iter().map(|k| k.name.clone()).collect();
            report
                .errors
                .push(FieldProblem::invalid_value("Type", kind, valid));
        }
        report
    }

    /// Enforce `required_on_create` fields and `KindSchemaDef.required_fields`
    /// on create payloads when non-empty.
    pub fn validate_required_on_create(
        schema: &ProjectSchema,
        draft: &CreateWorkItem<AttributeInput>,
        coerced_attrs: &BTreeMap<String, AttributeValue>,
        mode: ValidationMode,
    ) -> ValidationReport {
        let mut report = ValidationReport::default();
        if mode == ValidationMode::Off {
            return report;
        }

        let kind = draft.kind.as_deref();
        let mut required_names: Vec<String> = Vec::new();
        for field in schema.fields_for_kind(kind) {
            if field.required_on_create
                && !required_names
                    .iter()
                    .any(|n| unicode_eq_ignore_case(n, &field.name))
            {
                required_names.push(field.name.clone());
            }
        }
        if let Some(k) = kind
            && let Some(kd) = schema
                .kinds
                .iter()
                .find(|kd| unicode_eq_ignore_case(&kd.name, k))
        {
            for name in &kd.required_fields {
                if !required_names
                    .iter()
                    .any(|n| unicode_eq_ignore_case(n, name))
                {
                    required_names.push(name.clone());
                }
            }
        }

        for req_name in required_names {
            if schema.is_primary_status(&req_name, kind)
                || core_create_field_satisfied(&req_name, draft)
                || coerced_attrs
                    .keys()
                    .any(|k| unicode_eq_ignore_case(k, &req_name))
            {
                continue;
            }
            if let Some(def) = schema.find_field(&req_name, kind) {
                if def.read_only_hint.is_some() {
                    continue;
                }
                if coerced_attrs.keys().any(|k| {
                    unicode_eq_ignore_case(k, &def.name)
                        || def
                            .aliases
                            .iter()
                            .any(|alias| unicode_eq_ignore_case(k, alias))
                }) {
                    continue;
                }
            }
            report
                .errors
                .push(FieldProblem::missing_required(&req_name));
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
        self.memo
            .projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(folded.to_string(), key.to_string());
    }

    fn remember_schema(&self, folded: &str, schema: Arc<ProjectSchema>, live: bool) {
        self.memo
            .schemas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(folded.to_string(), CachedInRunSchema { schema, live });
    }

    fn write_back_resolved_project(&self, folded: &str, resolved_key: &str) {
        if !self.use_cache {
            return;
        }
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
        if !self.use_cache {
            return;
        }
        let now = Utc::now();
        self.mutate_existing_snapshot(|snap| {
            upsert_schema_entry(&mut snap.schemas, now, schema.clone());
        });
    }

    /// Mutate `snapshot.json` only when a usable snapshot already exists on disk;
    /// never fabricate a fresh `projects: []` snapshot from opportunistic write-backs.
    fn mutate_existing_snapshot(&self, f: impl FnOnce(&mut CacheSnapshot)) {
        let Ok(SnapshotLoad::Usable(mut snap)) = self.cache.load_snapshot() else {
            return;
        };
        f(&mut snap);
        let _ = self.cache.save_snapshot(&snap, false);
    }
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn core_create_field_satisfied(name: &str, draft: &CreateWorkItem<AttributeInput>) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "summary" | "title" => !draft.title.is_empty(),
        "description" | "body" => draft.body.is_some(),
        "priority" => draft.priority.is_some(),
        "type" | "issue type" | "issuetype" | "kind" => draft.kind.is_some(),
        "assignee" | "assignees" => !draft.assignees.is_empty(),
        "labels" | "tags" => !draft.labels.is_empty(),
        "milestone" | "fix versions" | "fixversions" => draft.milestone.is_some(),
        "parent" | "parent_key" => draft.parent_key.is_some(),
        _ => false,
    }
}

/// A native ID, label and alias may all identify the same destination.
/// Reject conflicting assignments, even when one is a clear or validation is off.
fn insert_attribute<T>(
    fields: &mut BTreeMap<String, T>,
    name: String,
    value: T,
    report: &mut ValidationReport,
) {
    if fields
        .keys()
        .any(|other| unicode_eq_ignore_case(other, &name))
    {
        report.errors.push(FieldProblem::DuplicateField { name });
    } else {
        fields.insert(name, value);
    }
}

fn format_input(input: &AttributeInput) -> String {
    match input {
        AttributeInput::Text(s) => s.clone(),
        AttributeInput::Number(n) => n.to_string(),
        AttributeInput::Bool(b) => b.to_string(),
        AttributeInput::List(vs) => format!("[{}]", vs.join(", ")),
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
        if schema.is_primary_status(raw_name, kind) {
            report
                .errors
                .push(FieldProblem::read_only(raw_name, "Use --status or --stage"));
            return None;
        }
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
    } else if unicode_eq_ignore_case(&def.name, &schema.status_field_name) {
        report.errors.push(FieldProblem::read_only(
            &def.name,
            "Use --status or --stage",
        ));
    }
    Some(def)
}

fn validate_and_canonicalize_enum_item(
    def: &FieldSchemaDef,
    value: &str,
    mode: ValidationMode,
    report: &mut ValidationReport,
) -> String {
    if mode != ValidationMode::Off
        && let ValueCheck::Invalid { valid_values } = check_field_membership(def, value)
    {
        report
            .errors
            .push(FieldProblem::invalid_value(&def.name, value, valid_values));
    }
    def.allowed_values
        .iter()
        .find(|known| unicode_eq_ignore_case(known, value))
        .cloned()
        .unwrap_or_else(|| value.to_string())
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
        return (raw_name.to_string(), AttributeValue::from(input));
    };

    let push_type_err =
        |report: &mut ValidationReport, other: &AttributeInput, expected: Vec<String>| {
            if mode != ValidationMode::Off {
                report.errors.push(FieldProblem::invalid_value(
                    &def.name,
                    &format_input(other),
                    expected,
                ));
            }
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
                push_type_err(report, input, vec!["<number>".into()]);
                AttributeValue::Text(s.clone())
            }
        }
        (FieldValueType::Number, other) => {
            push_type_err(report, other, vec!["<number>".into()]);
            AttributeValue::from(other)
        }

        (FieldValueType::Bool, AttributeInput::Bool(b)) => AttributeValue::Bool(*b),
        (FieldValueType::Bool, AttributeInput::Text(s)) => {
            match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => AttributeValue::Bool(true),
                "false" | "0" | "no" => AttributeValue::Bool(false),
                _ => {
                    push_type_err(report, input, vec!["true".into(), "false".into()]);
                    AttributeValue::Text(s.clone())
                }
            }
        }
        (FieldValueType::Bool, other) => {
            push_type_err(report, other, vec!["true".into(), "false".into()]);
            AttributeValue::from(other)
        }

        (FieldValueType::Date, AttributeInput::Text(s)) => {
            match NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d") {
                Ok(d) => AttributeValue::Date(d),
                Err(_) => {
                    push_type_err(report, input, vec!["YYYY-MM-DD".into()]);
                    AttributeValue::Text(s.clone())
                }
            }
        }
        (FieldValueType::Date, other) => {
            push_type_err(report, other, vec!["YYYY-MM-DD".into()]);
            AttributeValue::from(other)
        }

        (FieldValueType::Period, AttributeInput::Text(s)) => AttributeValue::Period(s.clone()),
        (FieldValueType::Period, other) => {
            push_type_err(report, other, vec!["<period>".into()]);
            AttributeValue::from(other)
        }

        (FieldValueType::SingleEnum, AttributeInput::Text(s)) => {
            AttributeValue::Enum(validate_and_canonicalize_enum_item(def, s, mode, report))
        }
        (FieldValueType::SingleEnum, AttributeInput::Number(n)) => {
            let s = n.to_string();
            AttributeValue::Enum(validate_and_canonicalize_enum_item(def, &s, mode, report))
        }
        (FieldValueType::SingleEnum, AttributeInput::Bool(b)) => {
            let s = b.to_string();
            AttributeValue::Enum(validate_and_canonicalize_enum_item(def, &s, mode, report))
        }
        (FieldValueType::SingleEnum, other @ AttributeInput::List(_)) => {
            let expected = if def.allowed_values.is_empty() {
                vec!["<value>".into()]
            } else {
                def.allowed_values.clone()
            };
            push_type_err(report, other, expected);
            AttributeValue::from(other)
        }

        (FieldValueType::MultiEnum, AttributeInput::List(vs)) => {
            let canonical_vals = vs
                .iter()
                .map(|v| validate_and_canonicalize_enum_item(def, v, mode, report))
                .collect();
            AttributeValue::MultiEnum(canonical_vals)
        }
        (FieldValueType::MultiEnum, AttributeInput::Text(s)) => {
            let canonical_vals = s
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|v| validate_and_canonicalize_enum_item(def, v, mode, report))
                .collect();
            AttributeValue::MultiEnum(canonical_vals)
        }
        (FieldValueType::MultiEnum, other) => {
            let expected = if def.allowed_values.is_empty() {
                vec!["<list>".into()]
            } else {
                def.allowed_values.clone()
            };
            push_type_err(report, other, expected);
            AttributeValue::from(other)
        }

        (FieldValueType::User, AttributeInput::Text(s)) => AttributeValue::User(ActorRef {
            id: None,
            handle: s.clone(),
            name: None,
        }),
        (FieldValueType::User, other) => {
            push_type_err(report, other, vec!["<user>".into()]);
            AttributeValue::from(other)
        }
    };

    (def.name.clone(), value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::InMemoryMetadataCache;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubBackend {
        caps: Capabilities,
        live_schema: ProjectSchema,
        schema_calls: AtomicUsize,
    }

    impl Backend for StubBackend {
        fn issue_policy(&self) -> IssuePolicy {
            IssuePolicy {
                named_state_fields: true,
                ..Default::default()
            }
        }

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
                aliases: vec![],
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

    fn cache_with_schema(stale: ProjectSchema) -> InMemoryMetadataCache {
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
                        },
                    )]),
                    labels: vec![],
                    link_types: vec![],
                    docs: vec![],
                },
                false,
            )
            .unwrap();
        cache
    }

    #[test]
    fn workflow_role_changes_ignore_cached_names_but_reuse_one_live_lookup() {
        use crate::app::{FieldTarget, IssueFields};
        let mut stale = schema_with_values(&[]);
        stale.status_field_name = "Workflow".into();
        let cache = cache_with_schema(stale);
        let mut live = schema_with_values(&[]);
        live.status_field_name = "Phase".into();
        live.fields[0].name = "Workflow".into();
        live.fields[0].value_type = FieldValueType::SingleEnum;
        let backend = StubBackend {
            caps: Capabilities::default(),
            live_schema: live,
            schema_calls: AtomicUsize::new(0),
        };
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        assert_eq!(
            ctx.lookup().schema("PROJ").unwrap().status_field_name,
            "Workflow"
        );
        assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 0);

        for scope in [
            FieldTarget::Project("PROJ"),
            FieldTarget::Items(&["PROJ-1".into(), "PROJ-2".into()]),
        ] {
            let fields = ctx
                .items()
                .resolve_fields(
                    scope,
                    IssueFields::default(),
                    vec![
                        ("Workflow".into(), "Open".into()),
                        ("Phase".into(), "Ready".into()),
                    ],
                )
                .unwrap();
            assert_eq!(
                fields.status,
                Some(TransitionTarget::StatusName("Ready".into()))
            );
            assert_eq!(
                fields.custom.get("Workflow").map(String::as_str),
                Some("Open")
            );
        }
        assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stale_cached_schema_retries_live_before_rejecting() {
        let stale = schema_with_values(&["Old"]);
        let live = schema_with_values(&["Old", "New"]);
        let cache = cache_with_schema(stale);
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
        let (_, coerced, report) = lookup
            .validate_with_live_retry("PROJ", |s| {
                SchemaLookup::coerce_and_validate_attributes(
                    s,
                    None,
                    &inputs,
                    ValidationMode::Default,
                )
            })
            .unwrap();

        assert!(report.is_ok(), "live retry should accept newly added value");
        assert_eq!(
            coerced.get("Components"),
            Some(&AttributeValue::MultiEnum(vec!["New".into()]))
        );
        assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 1);

        // Subsequent ctx.lookup() call shares AppContext's LookupMemo.
        let _ = ctx.lookup().schema("PROJ").unwrap();
        assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn mutate_snapshot_does_not_fabricate_empty_snapshot() {
        let cache = InMemoryMetadataCache::new("stub", "scope");
        let backend = StubBackend {
            caps: Capabilities::default(),
            live_schema: schema_with_values(&["Old"]),
            schema_calls: AtomicUsize::new(0),
        };
        let ctx = AppContext::new(&backend, &cache, "stub", "https://stub.local", "scope");
        let lookup = ctx.lookup();

        lookup.record_labels(&[LabelRef {
            issues_count: None,
            id: None,
            name: "bug".into(),
            color: None,
            description: None,
        }]);
        let _ = lookup.schema_live("PROJ").unwrap();

        assert!(matches!(
            cache.load_snapshot().unwrap(),
            SnapshotLoad::Missing
        ));
    }

    #[test]
    fn derive_project_key_handles_jira_github_and_excludes_uuid() {
        assert_eq!(
            SchemaLookup::derive_project_key("PROJ-123").as_deref(),
            Some("PROJ")
        );
        assert_eq!(
            SchemaLookup::derive_project_key("owner/repo#42").as_deref(),
            Some("owner/repo")
        );
        assert_eq!(
            SchemaLookup::derive_project_key("550e8400-e29b-41d4-a716-446655440000"),
            None
        );
        assert_eq!(SchemaLookup::derive_project_key("not-a-key"), None);
        assert_eq!(SchemaLookup::derive_project_key("2-47"), None);
        assert_eq!(
            SchemaLookup::derive_project_key("A2-47").as_deref(),
            Some("A2")
        );
    }

    #[test]
    fn coerce_rejects_mismatched_types_and_state_fields_and_enforces_required() {
        let mut schema = schema_with_values(&["A"]);
        schema.fields.push(FieldSchemaDef {
            id: "n1".into(),
            name: "Points".into(),
            aliases: vec![],
            value_type: FieldValueType::Number,
            required_on_create: true,
            read_only_hint: None,
            allowed_values: vec![],
            values_exhaustive: false,
        });
        schema.kinds.push(KindSchemaDef {
            name: "Task".into(),
            states_override: None,
            required_fields: vec![],
            extra_fields: vec![],
        });

        let bad_attrs = BTreeMap::from([
            ("Points".to_string(), AttributeInput::Bool(true)),
            ("Status".to_string(), AttributeInput::Text("Done".into())),
        ]);
        let (_, report) = SchemaLookup::coerce_and_validate_attributes(
            &schema,
            Some("Task"),
            &bad_attrs,
            ValidationMode::Default,
        );
        assert!(report.errors.iter().any(|e| matches!(
            e,
            FieldProblem::InvalidValue { field, .. } if field == "Points"
        )));
        assert!(report.errors.iter().any(|e| matches!(
            e,
            FieldProblem::ReadOnlyField { name, hint } if name == "Status" && hint.contains("--status")
        )));

        let kind_err = SchemaLookup::validate_kind(&schema, "Unknown", ValidationMode::Default);
        assert!(!kind_err.is_ok());

        let draft = CreateWorkItem::<AttributeInput> {
            project_key: "PROJ".into(),
            kind: Some("Task".into()),
            title: "T".into(),
            ..Default::default()
        };
        let req_err = SchemaLookup::validate_required_on_create(
            &schema,
            &draft,
            &BTreeMap::new(),
            ValidationMode::Default,
        );
        assert!(req_err.errors.iter().any(|e| matches!(
            e,
            FieldProblem::MissingRequired { field } if field == "Points"
        )));
    }
}
