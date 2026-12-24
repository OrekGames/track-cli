//! Bundle administration command handlers (optional `SchemaAdminPort`).

use anyhow::{Context, Result, anyhow};
use colored::Colorize;

use crate::app::AppContext;
use crate::cli::BundleCommands;
use crate::domain::{BundleType, CreateBundle, CreateBundleValue};
use crate::errors::CliError;
use crate::output::Presenter;
use crate::ports::SnapshotLoad;

pub fn handle_bundle(
    ctx: &AppContext<'_>,
    action: &BundleCommands,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let admin = ctx.backend.as_schema_admin().ok_or_else(|| {
        CliError::unsupported(
            "Bundle administration",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;

    match action {
        BundleCommands::List { bundle_type } => {
            let bt = BundleType::parse(bundle_type).ok_or_else(|| {
                anyhow!(
                    "Invalid bundle type: {bundle_type}. Valid types: enum, state, ownedField, version, build"
                )
            })?;
            let bundles = admin.list_bundles(bt).context("Failed to list bundles")?;
            if presenter.is_json() {
                presenter.render_json(&bundles)
            } else if bundles.is_empty() {
                presenter.render_text(&format!("No {bundle_type} bundles found.\n"))
            } else {
                let mut out = String::new();
                for bundle in bundles {
                    out.push_str(&format!("{} ({})\n", bundle.name, bundle.id));
                    if !bundle.values.is_empty() {
                        let names: Vec<&str> =
                            bundle.values.iter().map(|v| v.name.as_str()).collect();
                        out.push_str(&format!("  Values: {}\n", names.join(", ")));
                    }
                    out.push('\n');
                }
                presenter.render_text(&out)
            }
        }
        BundleCommands::Create {
            name,
            bundle_type,
            values,
            resolved,
        } => {
            let bt = BundleType::parse(bundle_type).ok_or_else(|| {
                anyhow!("Invalid bundle type: {bundle_type}. Valid types: enum, state")
            })?;
            let cmd = CreateBundle {
                name: name.clone(),
                bundle_type: bt,
                values: build_bundle_values(values, resolved, bt)?,
            };
            let bundle = admin
                .create_bundle(&cmd)
                .context("Failed to create bundle")?;
            presenter.render_item(&bundle)
        }
        BundleCommands::AddValue {
            bundle_id,
            bundle_type,
            value,
            resolved,
        } => {
            let bt = BundleType::parse(bundle_type).ok_or_else(|| {
                anyhow!("Invalid bundle type: {bundle_type}. Valid types: enum, state")
            })?;
            let val = CreateBundleValue {
                name: value.clone(),
                description: None,
                is_resolved: (bt == BundleType::State).then_some(*resolved),
                ordinal: None,
            };
            let created = admin
                .add_bundle_values(bundle_id, bt, &[val])
                .context("Failed to add value to bundle")?;
            invalidate_all_cached_schemas(ctx);
            if presenter.is_json() {
                presenter.render_json(&created)
            } else if let Some(first) = created.first() {
                presenter.render_text(&format!(
                    "{} Added value '{}' to bundle (id: {})\n",
                    "✓".green().bold(),
                    first.name.cyan(),
                    first.id
                ))
            } else {
                Ok(())
            }
        }
    }
}

/// Build the ordered values of a new bundle, flagging `resolved` names on
/// state bundles.
pub(crate) fn build_bundle_values(
    values: &[String],
    resolved: &[String],
    bundle_type: BundleType,
) -> Result<Vec<CreateBundleValue>> {
    if let Some(unknown) = resolved.iter().find(|name| !values.contains(name)) {
        return Err(anyhow!(
            "Resolved value '{unknown}' is not one of --values ({})",
            values.join(", ")
        ));
    }

    Ok(values
        .iter()
        .enumerate()
        .map(|(i, v)| CreateBundleValue {
            name: v.clone(),
            description: None,
            is_resolved: (bundle_type == BundleType::State).then(|| resolved.contains(v)),
            ordinal: Some(i as i32),
        })
        .collect())
}

fn invalidate_all_cached_schemas(ctx: &AppContext<'_>) {
    if let Ok(SnapshotLoad::Usable(mut snap)) = ctx.cache.load_snapshot()
        && !snap.schemas.is_empty()
    {
        snap.schemas.clear();
        let _ = ctx.cache.save_snapshot(&snap, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn state_bundle_values_flag_resolved_and_keep_order() {
        let values = build_bundle_values(
            &names(&["Open", "Done"]),
            &names(&["Done"]),
            BundleType::State,
        )
        .unwrap();
        let summary: Vec<_> = values
            .iter()
            .map(|v| (v.name.as_str(), v.is_resolved, v.ordinal))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Open", Some(false), Some(0)),
                ("Done", Some(true), Some(1))
            ]
        );
    }

    #[test]
    fn enum_bundle_values_carry_no_resolved_flag() {
        let values = build_bundle_values(&names(&["A"]), &[], BundleType::Enum).unwrap();
        assert_eq!(values[0].is_resolved, None);
    }

    #[test]
    fn rejects_resolved_value_missing_from_values() {
        let err = build_bundle_values(
            &names(&["Open", "Done"]),
            &names(&["done"]),
            BundleType::State,
        )
        .unwrap_err();
        assert!(err.to_string().contains("'done'"), "got: {err}");
    }
}
