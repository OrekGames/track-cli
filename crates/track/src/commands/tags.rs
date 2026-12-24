//! `track tags` / `track label` command handlers over `CorePort::list_labels`
//! and optional `LabelWritePort`.

use anyhow::{Context, Result};

use crate::app::AppContext;
use crate::cli::TagCommands;
use crate::domain::UpsertLabel;
use crate::errors::CliError;
use crate::output::Presenter;

pub fn handle_tags(
    ctx: &AppContext<'_>,
    action: &TagCommands,
    presenter: &Presenter<'_>,
) -> Result<()> {
    match action {
        TagCommands::List { project } => {
            let project_key = project
                .as_deref()
                .map(|p| ctx.lookup().resolve_project_key(p))
                .transpose()?;
            let labels = ctx
                .backend
                .list_labels(project_key.as_deref())
                .context("Failed to list labels")?;
            for label in &labels {
                ctx.lookup().record_label(label);
            }
            presenter.render_list(&labels)
        }
        TagCommands::Create {
            name,
            tag_color,
            description,
            body_file,
        } => {
            let writer = ctx.backend.as_label_write().ok_or_else(|| {
                CliError::unsupported("Label creation", &ctx.backend.capabilities().backend_kind)
            })?;
            let resolved_desc = super::resolve_body(description.as_deref(), body_file.as_deref())?;
            let cmd = UpsertLabel {
                name: name.clone(),
                color: tag_color.as_deref().map(with_hash_prefix),
                description: resolved_desc,
            };
            let created = writer
                .create_label(&cmd)
                .context("Failed to create label")?;
            ctx.lookup().record_label(&created);
            presenter.render_item(&created)
        }
        TagCommands::Delete { name } => {
            let writer = ctx.backend.as_label_write().ok_or_else(|| {
                CliError::unsupported("Label deletion", &ctx.backend.capabilities().backend_kind)
            })?;
            writer
                .delete_label(name)
                .context("Failed to delete label")?;
            ctx.lookup().remove_label(name);
            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "success": true,
                    "deleted": name,
                }))
            } else {
                eprintln!("Deleted label: {name}");
                Ok(())
            }
        }
        TagCommands::Update {
            name,
            new_name,
            tag_color,
            description,
            body_file,
        } => {
            let writer = ctx.backend.as_label_write().ok_or_else(|| {
                CliError::unsupported("Label updates", &ctx.backend.capabilities().backend_kind)
            })?;
            let resolved_desc = super::resolve_body(description.as_deref(), body_file.as_deref())?;
            let cmd = UpsertLabel {
                name: new_name.as_deref().unwrap_or(name).to_string(),
                color: tag_color.as_deref().map(with_hash_prefix),
                description: resolved_desc,
            };
            let updated = writer
                .update_label(name, &cmd)
                .context("Failed to update label")?;
            if updated.name != *name {
                ctx.lookup().remove_label(name);
            }
            ctx.lookup().record_label(&updated);
            presenter.render_item(&updated)
        }
    }
}

/// Accept hex colors with or without the leading `#` and always send it.
fn with_hash_prefix(color: &str) -> String {
    if color.starts_with('#') {
        color.to_string()
    } else {
        format!("#{color}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_hash_prefix_adds_missing_hash_only() {
        assert_eq!(with_hash_prefix("d73a4a"), "#d73a4a");
        assert_eq!(with_hash_prefix("#d73a4a"), "#d73a4a");
    }
}
