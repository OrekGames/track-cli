//! Non-mutating backend diagnostic service (`track doctor`).
//!
//! Combines static [`Capabilities`] short-circuits (reporting `Skipped`
//! immediately when an optional port is absent—never firing doomed HTTP calls!)
//! with live non-mutating read/schema probes.

use super::AppContext;
use crate::domain::*;
use crate::ports::*;
use serde::Serialize;

/// Status of one diagnostic check or backend rollup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Degraded,
    Failed,
    Skipped,
}

/// Outcome of a single diagnostic probe.
#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_count: Option<usize>,
}

impl CheckResult {
    pub fn ok(name: &'static str) -> Self {
        Self {
            name,
            status: CheckStatus::Ok,
            message: None,
            sample_count: None,
        }
    }

    pub fn skipped(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Skipped,
            message: Some(message.into()),
            sample_count: None,
        }
    }

    pub fn failed(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Failed,
            message: Some(message.into()),
            sample_count: None,
        }
    }

    pub fn from_error(name: &'static str, err: &DomainError) -> Self {
        let (status, message) = classify_domain_error(err);
        Self {
            name,
            status,
            message: Some(message),
            sample_count: None,
        }
    }

    pub fn with_count(mut self, count: usize) -> Self {
        self.sample_count = Some(count);
        self
    }

    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

/// Options for [`DiagnosticService::probe`].
#[derive(Debug, Clone, Default)]
pub struct DiagnosticOpts {
    pub project: Option<String>,
    pub write_check: bool,
}

/// Full diagnostic report for one backend.
#[derive(Debug, Clone, Serialize)]
pub struct BackendDiagnostic {
    pub backend: String,
    pub status: CheckStatus,
    pub capabilities: Capabilities,
    pub checks: Vec<CheckResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
}

/// Non-mutating backend diagnostic service.
pub struct DiagnosticService<'a> {
    ctx: &'a AppContext<'a>,
}

impl<'a> DiagnosticService<'a> {
    pub fn new(ctx: &'a AppContext<'a>) -> Self {
        Self { ctx }
    }

    /// Run all static capability checks and live non-mutating probes.
    pub fn probe(&self, opts: &DiagnosticOpts) -> BackendDiagnostic {
        let backend = self.ctx.backend;
        let caps = backend.capabilities().clone();
        let mut checks: Vec<CheckResult> = Vec::new();

        // 1. Auth & connectivity via list_projects
        let projects = match backend.list_projects() {
            Ok(list) => {
                checks.push(CheckResult::ok("auth_connectivity").with_count(list.len()));
                Some(list)
            }
            Err(err) => {
                checks.push(CheckResult::from_error("auth_connectivity", &err));
                None
            }
        };

        let auth_failed = projects.is_none();
        let auth_skip_msg = "skipped because auth_connectivity failed";

        // 2. Project resolution
        let target_project = opts
            .project
            .as_deref()
            .or(self.ctx.default_project.as_deref());
        let resolved_project: Option<String> = if auth_failed {
            checks.push(CheckResult::skipped("project_resolution", auth_skip_msg));
            None
        } else {
            match target_project {
                Some(proj) => match backend.resolve_project_key(proj) {
                    Ok(key) => {
                        checks.push(
                            CheckResult::ok("project_resolution")
                                .with_message(format!("resolved '{proj}' -> '{key}'")),
                        );
                        Some(key)
                    }
                    Err(err) => {
                        checks.push(CheckResult::from_error("project_resolution", &err));
                        None
                    }
                },
                None => match projects.as_ref().and_then(|p| p.first()) {
                    Some(first) => {
                        checks.push(
                            CheckResult::ok("project_resolution")
                                .with_message(format!("using first project '{}'", first.key)),
                        );
                        Some(first.key.clone())
                    }
                    None => {
                        checks.push(CheckResult::skipped(
                            "project_resolution",
                            "no project configured or returned by list_projects",
                        ));
                        None
                    }
                },
            }
        };

        // 3. Item search
        let sample_key: Option<String> = if auth_failed {
            checks.push(CheckResult::skipped("item_search", auth_skip_msg));
            None
        } else {
            let search_project = resolved_project
                .clone()
                .or_else(|| self.ctx.default_project.clone());
            let search_query = QueryInput::Filter(Box::new(FilterSpec {
                project: search_project,
                ..Default::default()
            }));
            match backend.search_items(&search_query, PageReq::new(5)) {
                Ok(page) => {
                    let first_key = page.items.first().map(|i| i.key.clone());
                    checks.push(CheckResult::ok("item_search").with_count(page.items.len()));
                    first_key
                }
                Err(err) => {
                    checks.push(CheckResult::from_error("item_search", &err));
                    None
                }
            }
        };

        // 4. Single item read
        if auth_failed {
            checks.push(CheckResult::skipped("item_read", auth_skip_msg));
        } else {
            match sample_key.as_deref() {
                Some(key) => match backend.get_item(key) {
                    Ok(_) => checks.push(
                        CheckResult::ok("item_read").with_message(format!("fetched '{key}'")),
                    ),
                    Err(err) => checks.push(CheckResult::from_error("item_read", &err)),
                },
                None => checks.push(CheckResult::skipped(
                    "item_read",
                    "no sample item available from search",
                )),
            }
        }

        // 5. Comments read
        if auth_failed {
            checks.push(CheckResult::skipped("comments_read", auth_skip_msg));
        } else {
            match sample_key.as_deref() {
                Some(key) => match backend.list_comments(key, PageReq::new(10)) {
                    Ok(page) => {
                        checks.push(CheckResult::ok("comments_read").with_count(page.items.len()))
                    }
                    Err(err) => checks.push(CheckResult::from_error("comments_read", &err)),
                },
                None => checks.push(CheckResult::skipped(
                    "comments_read",
                    "no sample item available",
                )),
            }
        }

        // 6. Relations read (short-circuited via GraphPort capability!)
        match backend.as_graph() {
            None => checks.push(CheckResult::skipped(
                "relations_read",
                format!("backend '{}' does not expose GraphPort", caps.backend_kind),
            )),
            Some(_) if auth_failed => {
                checks.push(CheckResult::skipped("relations_read", auth_skip_msg));
            }
            Some(graph) => match sample_key.as_deref() {
                Some(key) => match graph.list_relations(key) {
                    Ok(rels) => {
                        checks.push(CheckResult::ok("relations_read").with_count(rels.len()))
                    }
                    Err(err) => checks.push(CheckResult::from_error("relations_read", &err)),
                },
                None => checks.push(CheckResult::skipped(
                    "relations_read",
                    "no sample item available",
                )),
            },
        }

        // 7. Project schema
        let fetched_schema = if auth_failed {
            checks.push(CheckResult::skipped("field_schema", auth_skip_msg));
            None
        } else {
            match resolved_project.as_deref() {
                Some(proj) => match backend.project_schema(proj) {
                    Ok(schema) => {
                        checks.push(
                            CheckResult::ok("field_schema")
                                .with_count(schema.fields.len() + schema.states.len()),
                        );
                        Some(schema)
                    }
                    Err(err) => {
                        checks.push(CheckResult::from_error("field_schema", &err));
                        None
                    }
                },
                None => {
                    checks.push(CheckResult::skipped(
                        "field_schema",
                        "no project resolved for schema probe",
                    ));
                    None
                }
            }
        };

        // 8. Schema admin DDL (short-circuited via capabilities!)
        match backend.as_schema_admin() {
            None => checks.push(CheckResult::skipped(
                "schema_admin",
                format!(
                    "backend '{}' does not support schema DDL (SchemaAdminPort)",
                    caps.backend_kind
                ),
            )),
            Some(_) if auth_failed => {
                checks.push(CheckResult::skipped("schema_admin", auth_skip_msg));
            }
            Some(admin) => match admin.list_field_definitions() {
                Ok(defs) => checks.push(CheckResult::ok("schema_admin").with_count(defs.len())),
                Err(err) => checks.push(CheckResult::from_error("schema_admin", &err)),
            },
        }

        // 9. Knowledge base (short-circuited via capabilities!)
        match backend.as_knowledge() {
            None => checks.push(CheckResult::skipped(
                "knowledge_base",
                format!(
                    "backend '{}' does not expose KnowledgePort",
                    caps.backend_kind
                ),
            )),
            Some(_) if auth_failed => {
                checks.push(CheckResult::skipped("knowledge_base", auth_skip_msg));
            }
            Some(kb) => match kb.list_docs(resolved_project.as_deref(), PageReq::new(5)) {
                Ok(page) => {
                    checks.push(CheckResult::ok("knowledge_base").with_count(page.items.len()))
                }
                Err(err) => checks.push(CheckResult::from_error("knowledge_base", &err)),
            },
        }

        // 10. Optional local write-validation check (never mutates remote tracker)
        if opts.write_check {
            if auth_failed {
                checks.push(CheckResult::skipped("write_validation", auth_skip_msg));
            } else {
                match fetched_schema {
                    Some(ref schema) if !schema.states.is_empty() => {
                        let draft = CreateWorkItem {
                            project_key: schema.project_key.clone(),
                            title: "Local validation probe".into(),
                            ..Default::default()
                        };
                        let report = super::SchemaLookup::validate_required_on_create(
                            schema,
                            &draft,
                            &Default::default(),
                            super::ValidationMode::Strict,
                        );
                        if report.errors.is_empty() {
                            checks.push(CheckResult::ok("write_validation").with_message(format!(
                                "Minimal create passed local pre-write validation for '{}'. Server permissions and workflow rules remain untested.",
                                schema.project_key
                            )));
                        } else {
                            checks.push(CheckResult::skipped("write_validation", format!(
                                "Minimal create needs additional input for local pre-write validation: {}",
                                report.errors.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
                            )));
                        }
                    }
                    Some(_) => checks.push(CheckResult::skipped(
                        "write_validation",
                        "project schema returned no workflow states",
                    )),
                    None => checks.push(CheckResult::skipped(
                        "write_validation",
                        "skipped because field_schema did not succeed",
                    )),
                }
            }
        }

        let status = rollup_status(&checks);
        let recommendation = build_recommendation(status, &checks);

        BackendDiagnostic {
            backend: self.ctx.backend_name.clone(),
            status,
            capabilities: caps,
            checks,
            recommendation,
        }
    }
}

fn classify_domain_error(err: &DomainError) -> (CheckStatus, String) {
    match err {
        DomainError::Unauthorized | DomainError::Api { status: 401, .. } => {
            (CheckStatus::Failed, err.to_string())
        }
        DomainError::Api { status: 403, .. } => (
            CheckStatus::Degraded,
            format!("{err} (token likely lacks the required scope)"),
        ),
        DomainError::Api { status: 404, .. }
        | DomainError::NotFound(_)
        | DomainError::ItemNotFound(_)
        | DomainError::ProjectNotFound(_) => (CheckStatus::Degraded, err.to_string()),
        DomainError::Unsupported(msg) => (CheckStatus::Skipped, msg.clone()),
        _ => (CheckStatus::Failed, err.to_string()),
    }
}

fn rollup_status(checks: &[CheckResult]) -> CheckStatus {
    let status_of = |name: &str| checks.iter().find(|c| c.name == name).map(|c| c.status);
    let search = status_of("item_search");
    let read = status_of("item_read");
    let reads_usable =
        matches!(search, Some(CheckStatus::Ok)) || matches!(read, Some(CheckStatus::Ok));
    let reads_broken = !reads_usable
        && [search, read]
            .iter()
            .any(|s| matches!(s, Some(CheckStatus::Degraded | CheckStatus::Failed)));

    let any_failed = checks.iter().any(|c| c.status == CheckStatus::Failed);
    let any_degraded = checks.iter().any(|c| c.status == CheckStatus::Degraded);

    if any_failed {
        if reads_usable {
            CheckStatus::Degraded
        } else {
            CheckStatus::Failed
        }
    } else if reads_broken {
        CheckStatus::Failed
    } else if any_degraded {
        CheckStatus::Degraded
    } else {
        CheckStatus::Ok
    }
}

fn build_recommendation(status: CheckStatus, checks: &[CheckResult]) -> Option<String> {
    match status {
        CheckStatus::Ok | CheckStatus::Skipped => None,
        CheckStatus::Failed => Some(
            "Backend is not usable: fix configuration, credentials, or connectivity (see failed checks)."
                .to_string(),
        ),
        CheckStatus::Degraded => {
            let reads_ok = checks
                .iter()
                .any(|c| (c.name == "item_search" || c.name == "item_read") && c.status == CheckStatus::Ok);
            if reads_ok {
                Some(
                    "Read/search workflows are usable; broader token scope or configuration is needed for the degraded/failed checks."
                        .to_string(),
                )
            } else {
                Some("Some capability checks did not pass; inspect check messages.".to_string())
            }
        }
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use super::*;
    use crate::adapters::cache_fs::InMemoryMetadataCache;
    use crate::adapters::mock::MockBackend;
    use tempfile::TempDir;

    #[test]
    fn doctor_skips_unsupported_capabilities_without_firing_calls() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        std::fs::write(
            dir.path().join("responses/projects.json"),
            r#"[{"id":"1","key":"PROJ","name":"Core","description":null}]"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("responses/empty.json"), "[]").unwrap();
        std::fs::write(
            dir.path().join("responses/schema.json"),
            r#"{"project_key":"PROJ","status_field_name":"Status","states":[{"name":"Open","stage":"todo","ordinal":0}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[capabilities]
knowledge_base = false
schema_ddl = false

[[responses]]
method = "list_projects"
file = "projects.json"

[[responses]]
method = "search_items"
file = "empty.json"

[[responses]]
method = "project_schema"
file = "schema.json"
"#,
        )
        .unwrap();

        let backend = MockBackend::new(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");
        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test")
            .with_default_project(Some("PROJ".into()));

        let diag = ctx.doctor().probe(&DiagnosticOpts {
            project: None,
            write_check: true,
        });
        assert_eq!(diag.status, CheckStatus::Ok);
        assert_eq!(
            diag.checks
                .iter()
                .find(|c| c.name == "knowledge_base")
                .unwrap()
                .status,
            CheckStatus::Skipped
        );
        assert_eq!(
            diag.checks
                .iter()
                .find(|c| c.name == "schema_admin")
                .unwrap()
                .status,
            CheckStatus::Skipped
        );

        let calls = backend.read_call_log().unwrap();
        assert!(!calls.iter().any(|c| c.method == "list_docs"));
        assert!(!calls.iter().any(|c| c.method == "list_field_definitions"));
    }
}
