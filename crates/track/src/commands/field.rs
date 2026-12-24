//! Custom field administration command handlers (optional `SchemaAdminPort`).

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use serde::Serialize;

use crate::app::AppContext;
use crate::cli::FieldCommands;
use crate::domain::{
    AttachFieldToProject, BundleType, CreateBundle, CreateCustomField, CustomFieldDefinition,
    CustomFieldType,
};
use crate::errors::CliError;
use crate::output::Presenter;

pub fn handle_field(
    ctx: &AppContext<'_>,
    action: &FieldCommands,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let admin = ctx.backend.as_schema_admin().ok_or_else(|| {
        CliError::unsupported(
            "Custom field administration",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;

    match action {
        FieldCommands::List => {
            let fields = admin
                .list_field_definitions()
                .context("Failed to list custom field definitions")?;
            if presenter.is_json() {
                presenter.render_json(&fields)
            } else if fields.is_empty() {
                presenter.render_text("No custom fields defined.\n")
            } else {
                let mut out = format!("{:<40} {:<20} NAME\n{}\n", "ID", "TYPE", "-".repeat(80));
                for field in fields {
                    out.push_str(&format!(
                        "{:<40} {:<20} {}\n",
                        field.id, field.field_type, field.name
                    ));
                }
                presenter.render_text(&out)
            }
        }
        FieldCommands::Create { name, field_type } => {
            let ft = CustomFieldType::parse(field_type).ok_or_else(|| {
                anyhow!(
                    "Invalid field type: {field_type}. Valid types: enum, multi-enum, state, text, date, integer, float, period"
                )
            })?;
            let field = admin
                .create_field_definition(&CreateCustomField {
                    name: name.clone(),
                    field_type: ft,
                })
                .context("Failed to create custom field")?;
            presenter.render_item(&field)
        }
        FieldCommands::New {
            name,
            field_type,
            project,
            values,
            resolved,
            required,
        } => {
            let ft = CustomFieldType::parse(field_type).ok_or_else(|| {
                anyhow!("Invalid field type: {field_type}. Valid types: enum, state")
            })?;
            let bundle_type = match ft {
                CustomFieldType::SingleEnum | CustomFieldType::MultiEnum => BundleType::Enum,
                CustomFieldType::State => BundleType::State,
                _ => {
                    return Err(anyhow!(
                        "Field type '{field_type}' does not support bundles. Use 'track field create' for this type."
                    ));
                }
            };
            let bundle_values = super::bundle::build_bundle_values(values, resolved, bundle_type)?;
            let project_key = ctx
                .lookup()
                .resolve_project_key_live(project)
                .with_context(|| format!("Failed to resolve project '{project}'"))?;

            let bundle = admin
                .create_bundle(&CreateBundle {
                    name: format!("{name} values"),
                    bundle_type,
                    values: bundle_values,
                })
                .context("Failed to create bundle")?;
            let field = admin
                .create_field_definition(&CreateCustomField {
                    name: name.clone(),
                    field_type: ft,
                })
                .context("Failed to create custom field")?;
            let attached = admin
                .attach_field_to_project(
                    &project_key,
                    &AttachFieldToProject {
                        field_id: field.id.clone(),
                        bundle_id: Some(bundle.id.clone()),
                        can_be_empty: !required,
                        empty_field_text: None,
                        field_type: Some(ft),
                        bundle_type: Some(bundle_type),
                    },
                )
                .context("Failed to attach field to project")?;
            ctx.lookup().invalidate_schema(&project_key);

            #[derive(Serialize)]
            struct NewFieldResult {
                field: CustomFieldDefinition,
                bundle_id: String,
                attached_to_project: String,
                values: Vec<String>,
            }
            let result = NewFieldResult {
                field,
                bundle_id: bundle.id,
                attached_to_project: project.clone(),
                values: values.clone(),
            };
            if presenter.is_json() {
                presenter.render_json(&result)
            } else {
                presenter.render_text(&format!(
                    "{} Created field '{}' with {} values and attached to project '{}'\n  Field ID: {}\n  Bundle ID: {}\n  Values: {}\n",
                    "✓".green().bold(),
                    attached.name.cyan(),
                    values.len(),
                    project.cyan(),
                    result.field.id,
                    result.bundle_id,
                    values.join(", ")
                ))
            }
        }
    }
}
