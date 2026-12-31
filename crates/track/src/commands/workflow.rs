//! Offline `track workflow` handlers over `[workflow_pack]`, cached server
//! templates, and backend `FilterSpec` built-ins.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::app::search::{TemplateSource, TemplateSources};
use crate::cli::{Backend, WorkflowCommands};
use crate::config::{
    LoadedWorkflowPack, WorkflowPackState, load_workflow_pack, require_valid_workflow_pack,
};
use crate::domain::{QueryInput, WorkflowQueryDef};
use crate::output::Presenter;
use crate::ports::{MetadataCachePort, SnapshotLoad};

#[derive(Serialize)]
struct WorkflowListItem {
    name: String,
    description: String,
    query: QueryInput,
    source: &'static str,
    shadows_builtin: bool,
}

#[derive(Serialize)]
struct WorkflowShowPack {
    source: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_project: Option<String>,
    queries: Vec<WorkflowQueryDef>,
}

#[derive(Serialize)]
struct WorkflowValidateWarning {
    code: String,
    query: String,
    message: String,
}

#[derive(Serialize)]
struct WorkflowValidateReport {
    valid: bool,
    source: Option<String>,
    errors: Vec<String>,
    warnings: Vec<WorkflowValidateWarning>,
}

pub fn handle_workflow(
    action: &WorkflowCommands,
    cache: &dyn MetadataCachePort,
    backend: Backend,
    default_project: Option<&str>,
    explicit_config: Option<&Path>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    match action {
        WorkflowCommands::List => {
            handle_list(cache, backend, default_project, explicit_config, presenter)
        }
        WorkflowCommands::Show => handle_show(explicit_config, presenter),
        WorkflowCommands::Validate => handle_validate(backend, explicit_config, presenter),
    }
}

fn handle_list(
    cache: &dyn MetadataCachePort,
    backend: Backend,
    default_project: Option<&str>,
    explicit_config: Option<&Path>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let loaded = require_valid_workflow_pack(explicit_config)?;
    let pack = loaded.as_ref().map(|l| l.pack.to_query_defs());
    let pack_source = loaded.as_ref().map_or("pack", |l| l.source.as_str());
    let project = default_project.or_else(|| loaded.as_ref()?.pack.default_project.as_deref());
    let snapshot = match cache.load_snapshot() {
        Ok(SnapshotLoad::Usable(snap)) => Some(snap),
        _ => None,
    };
    let items: Vec<_> = TemplateSources {
        pack: pack.as_deref(),
        overrides: super::template_overrides(backend),
    }
    .entries(snapshot.as_ref(), project)
    .into_iter()
    .map(|(def, source)| {
        let (source, shadows_builtin) = match source {
            TemplateSource::Pack { shadows_builtin } => (pack_source, shadows_builtin),
            TemplateSource::Server => ("server", false),
            TemplateSource::Builtin => ("builtin", false),
        };
        WorkflowListItem {
            name: def.name,
            description: def.description,
            query: def.query,
            source,
            shadows_builtin,
        }
    })
    .collect();

    if presenter.is_json() {
        presenter.render_json(&items)
    } else if items.is_empty() {
        presenter.render_text("No workflow queries available.\n")
    } else {
        let mut out = String::from("Workflow queries:\n");
        for item in &items {
            let shadow = if item.shadows_builtin {
                " (shadows built-in)"
            } else {
                ""
            };
            out.push_str(&format!("  {}  [{}]{}\n", item.name, item.source, shadow));
            if !item.description.is_empty() {
                out.push_str(&format!("    {}\n", item.description));
            }
            out.push_str(&format!("    {}\n", format_query(&item.query)));
        }
        presenter.render_text(&out)
    }
}

fn handle_show(explicit_config: Option<&Path>, presenter: &Presenter<'_>) -> Result<()> {
    let loaded = require_valid_workflow_pack(explicit_config)?;
    if presenter.is_json() {
        match loaded {
            Some(l) => presenter.render_json(&show_pack(&l)),
            None => presenter.render_json(&serde_json::Value::Null),
        }
    } else {
        match loaded {
            Some(l) => {
                let mut out = format!("Workflow pack: {} [{}]\n", l.pack.name, l.source);
                if let Some(desc) = &l.pack.description {
                    out.push_str(&format!("  {desc}\n"));
                }
                if let Some(proj) = &l.pack.default_project {
                    out.push_str(&format!("  default_project: {proj}\n"));
                }
                out.push_str("  queries:\n");
                for q in &l.pack.queries {
                    out.push_str(&format!(
                        "    {}: {}\n      {}\n",
                        q.name,
                        q.description,
                        q.display_query()
                    ));
                }
                presenter.render_text(&out)
            }
            None => presenter.render_text("No workflow pack is configured.\n"),
        }
    }
}

fn handle_validate(
    backend: Backend,
    explicit_config: Option<&Path>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let state = load_workflow_pack(explicit_config)?;
    let (valid, source, errors, warnings) = match state {
        WorkflowPackState::None => (true, None, Vec::new(), Vec::new()),
        WorkflowPackState::Valid(loaded) => {
            let warnings = TemplateSources {
                pack: Some(&loaded.pack.to_query_defs()),
                overrides: super::template_overrides(backend),
            }
            .entries(None, None)
            .into_iter()
            .filter(|(_, source)| {
                matches!(
                    source,
                    TemplateSource::Pack {
                        shadows_builtin: true
                    }
                )
            })
            .map(|(q, _)| WorkflowValidateWarning {
                code: "shadows_builtin".to_string(),
                query: q.name.clone(),
                message: format!("Query '{}' shadows the built-in template.", q.name),
            })
            .collect();
            (true, Some(loaded.source), Vec::new(), warnings)
        }
        WorkflowPackState::Invalid { source, errors } => (false, Some(source), errors, Vec::new()),
    };

    let report = WorkflowValidateReport {
        valid,
        source: source.map(|s| s.as_str().to_string()),
        errors,
        warnings,
    };

    if presenter.is_json() {
        presenter.render_json(&report)?;
    } else {
        let mut out = format!(
            "valid: {}{}\n",
            report.valid,
            report
                .source
                .as_deref()
                .map(|s| format!("  source: {s}"))
                .unwrap_or_default()
        );
        for err in &report.errors {
            out.push_str(&format!("error: {err}\n"));
        }
        for warn in &report.warnings {
            out.push_str(&format!(
                "warning: {} ({}) {}\n",
                warn.code, warn.query, warn.message
            ));
        }
        presenter.render_text(&out)?;
    }

    if report.valid {
        Ok(())
    } else {
        Err(crate::errors::CliError::new(
            crate::errors::CliCode::InvalidInput,
            report.errors.join("\n"),
        )
        .into())
    }
}

fn show_pack(loaded: &LoadedWorkflowPack) -> WorkflowShowPack {
    WorkflowShowPack {
        source: loaded.source.as_str().to_string(),
        name: loaded.pack.name.clone(),
        description: loaded.pack.description.clone(),
        default_project: loaded.pack.default_project.clone(),
        queries: loaded.pack.to_query_defs(),
    }
}

fn format_query(query: &QueryInput) -> String {
    match query {
        QueryInput::Native { query, .. } => query.clone(),
        QueryInput::Filter(spec) => {
            serde_json::to_string(spec).unwrap_or_else(|_| "<filter>".to_string())
        }
    }
}
