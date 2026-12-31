//! Project command handlers (`list`, `get`, `fields`, plus `SchemaAdminPort`
//! `create` and `attach-field`).

use anyhow::{Context, Result};

use crate::app::AppContext;
use crate::cli::ProjectCommands;
use crate::domain::{AttachFieldToProject, CreateProject};
use crate::errors::{CliCode, CliError};
use crate::output::{Presenter, clean_inline};

pub fn handle_project(
    ctx: &AppContext<'_>,
    action: &ProjectCommands,
    presenter: &Presenter<'_>,
) -> Result<()> {
    match action {
        ProjectCommands::List => {
            let projects = ctx
                .backend
                .list_projects()
                .context("Failed to list projects")?;
            presenter.render_list(&projects)
        }
        ProjectCommands::Get { id } => {
            let project_key = ctx
                .lookup()
                .resolve_project_key(id)
                .with_context(|| format!("Failed to resolve project '{id}'"))?;
            let project = ctx
                .backend
                .get_project(&project_key)
                .with_context(|| format!("Failed to fetch project '{id}'"))?;
            presenter.render_item(&project)
        }
        ProjectCommands::Create {
            name,
            short_name,
            description,
            body_file,
            leader,
        } => {
            let admin = ctx.require_schema_admin()?;
            if leader.as_deref().is_some_and(|l| l.trim().is_empty()) {
                return Err(CliError::new(
                    CliCode::InvalidInput,
                    "--leader must not be empty: pass a user ID, handle, or \"me\", \
                     or omit --leader to make yourself the project leader",
                )
                .into());
            }
            let resolved_desc = super::resolve_body(description.as_deref(), body_file.as_deref())?;
            let project = admin
                .create_project(&CreateProject {
                    name: name.clone(),
                    key: short_name.clone(),
                    description: resolved_desc,
                    leader: leader.clone(),
                })
                .context("Failed to create project")?;
            ctx.lookup().record_project(&project);
            if presenter.is_json() {
                presenter.render_json(&project)
            } else {
                presenter.render_text(&format!(
                    "created {}  {} | id: {}",
                    clean_inline(&project.key),
                    clean_inline(&project.name),
                    clean_inline(&project.id)
                ))
            }
        }
        ProjectCommands::Fields { id } => {
            let project_key = ctx.lookup().resolve_project_key(id)?;
            let schema = ctx.lookup().schema_live(&project_key)?;
            if presenter.is_json() {
                presenter.render_json(schema.as_ref())
            } else {
                presenter.render_list(&schema.fields)
            }
        }
        ProjectCommands::AttachField {
            project,
            field,
            bundle,
            required,
            empty_text,
        } => {
            let admin = ctx.require_schema_admin()?;
            let project_key = ctx.lookup().resolve_project_key(project)?;
            let attached = admin
                .attach_field_to_project(
                    &project_key,
                    &AttachFieldToProject {
                        field_id: field.clone(),
                        bundle_id: bundle.clone(),
                        can_be_empty: !required,
                        empty_field_text: empty_text.clone(),
                        field_type: None,
                        bundle_type: None,
                    },
                )
                .with_context(|| {
                    format!("Failed to attach field '{field}' to project '{project}'")
                })?;
            ctx.lookup().invalidate_schema(&project_key);
            if presenter.is_json() {
                presenter.render_json(&attached)
            } else {
                presenter.render_text(&format!(
                    "attached {} -> {}",
                    clean_inline(&attached.name),
                    clean_inline(project)
                ))
            }
        }
    }
}
