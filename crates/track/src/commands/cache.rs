//! Local 2-file flat JSON cache command handlers (`refresh`, `status`, `show`, `path`).

use anyhow::Result;
use chrono::Utc;
use colored::Colorize;

use crate::app::{AppContext, parse_duration_str, refresh_cache_snapshot};
use crate::cli::CacheCommands;
use crate::output::Presenter;
use crate::ports::{MetadataCachePort, SnapshotLoad};

/// Offline cache subcommands (`status`, `show`, `path`).
pub fn handle_cache_offline(
    action: &CacheCommands,
    cache: &dyn MetadataCachePort,
    presenter: &Presenter<'_>,
) -> Result<()> {
    #[cfg(feature = "mock")]
    if let Some(mock_dir) = crate::adapters::mock::get_mock_dir() {
        let method = match action {
            CacheCommands::Status => "cache_status",
            CacheCommands::Show => "cache_show",
            CacheCommands::Path => "cache_path",
            CacheCommands::Refresh { .. } => "cache_refresh",
        };
        crate::adapters::mock::log_cli_command(&mock_dir, method, &[]);
    }

    match action {
        CacheCommands::Status => {
            let snap_load = cache.load_snapshot()?;
            let runtime = cache.load_runtime()?.unwrap_or_default();
            let now = Utc::now();
            match snap_load {
                SnapshotLoad::Usable(snap) => {
                    let age = now.signed_duration_since(snap.updated_at);
                    let age_seconds = age.num_seconds().max(0);
                    let age_human = format_age(age_seconds);
                    if presenter.is_json() {
                        presenter.render_json(&serde_json::json!({
                            "exists": true,
                            "status": "usable",
                            "updated_at": snap.updated_at.to_rfc3339(),
                            "age_seconds": age_seconds,
                            "age_human": age_human,
                            "backend": snap.backend,
                            "projects_count": snap.projects.len(),
                            "schemas_count": snap.schemas.len(),
                            "labels_count": snap.labels.len(),
                            "recent_items_count": runtime.recent_items.len(),
                        }))
                    } else {
                        let freshness = if age_seconds < 3600 {
                            "fresh".green().to_string()
                        } else if age_seconds < 86_400 {
                            "recent".yellow().to_string()
                        } else {
                            "stale".red().to_string()
                        };
                        let mut out = format!(
                            "{}: {}\n  {}: {}\n  {}: {}\n  {}: {}\n  {}: {}\n  {}: {}\n  {}: {}\n",
                            "Cache status".white().bold(),
                            freshness,
                            "Last updated".dimmed(),
                            age_human.cyan(),
                            "Timestamp".dimmed(),
                            snap.updated_at.to_rfc3339().dimmed(),
                            "Backend".dimmed(),
                            snap.backend.cyan(),
                            "Projects".dimmed(),
                            snap.projects.len(),
                            "Labels".dimmed(),
                            snap.labels.len(),
                            "Recent items".dimmed(),
                            runtime.recent_items.len(),
                        );
                        if age_seconds >= 86_400 {
                            out.push_str(&format!(
                                "\n  {} Run '{}' to update.\n",
                                "Tip:".yellow(),
                                "track cache refresh".cyan()
                            ));
                        }
                        presenter.render_text(&out)
                    }
                }
                SnapshotLoad::ScopeMismatch { found_backend } => {
                    if presenter.is_json() {
                        presenter.render_json(&serde_json::json!({
                            "exists": false,
                            "status": "scope_mismatch",
                            "found_backend": found_backend,
                            "recent_items_count": runtime.recent_items.len(),
                        }))
                    } else {
                        presenter.render_text(&format!(
                            "{}: {} (cache written for '{found_backend}'; run '{}' to rebuild)\n",
                            "Cache status".white().bold(),
                            "scope mismatch".yellow(),
                            "track cache refresh".cyan()
                        ))
                    }
                }
                SnapshotLoad::IncompatibleVersion => {
                    if presenter.is_json() {
                        presenter.render_json(&serde_json::json!({
                            "exists": false,
                            "status": "incompatible_version",
                            "recent_items_count": runtime.recent_items.len(),
                        }))
                    } else {
                        presenter.render_text(&format!(
                            "{}: {} (run '{}' to rebuild)\n",
                            "Cache status".white().bold(),
                            "incompatible version".yellow(),
                            "track cache refresh".cyan()
                        ))
                    }
                }
                SnapshotLoad::Missing => {
                    if presenter.is_json() {
                        presenter.render_json(&serde_json::json!({
                            "exists": false,
                            "status": "missing",
                            "recent_items_count": runtime.recent_items.len(),
                        }))
                    } else {
                        presenter.render_text(&format!(
                            "{}: {}\n  Run '{}' to populate the cache.\n",
                            "Cache status".white().bold(),
                            "empty".yellow(),
                            "track cache refresh".cyan()
                        ))
                    }
                }
            }
        }
        CacheCommands::Show => {
            let snap_load = cache.load_snapshot()?;
            let runtime = cache.load_runtime()?.unwrap_or_default();
            match snap_load {
                SnapshotLoad::Usable(snap) => {
                    if presenter.is_json() {
                        presenter.render_json(&serde_json::json!({
                            "snapshot": snap,
                            "runtime": runtime,
                        }))
                    } else {
                        let mut out = format!(
                            "{}: {}\n{}: {} ({})\n",
                            "Last updated".dimmed(),
                            snap.updated_at.to_rfc3339(),
                            "Backend".dimmed(),
                            snap.backend.cyan(),
                            snap.base_url.dimmed()
                        );
                        if let Some(proj) = &snap.default_project {
                            out.push_str(&format!(
                                "{}: {}\n",
                                "Default project".dimmed(),
                                proj.cyan().bold()
                            ));
                        }
                        out.push_str(&format!("\n{}:\n", "Projects".white().bold()));
                        for p in &snap.projects {
                            out.push_str(&format!(
                                "  {} ({}) - {}\n",
                                p.key.cyan().bold(),
                                p.id.dimmed(),
                                p.name
                            ));
                        }
                        if !snap.schemas.is_empty() {
                            out.push_str(&format!("\n{}:\n", "Schemas".white().bold()));
                            for (key, entry) in &snap.schemas {
                                let states: Vec<&str> = entry
                                    .schema
                                    .states
                                    .iter()
                                    .map(|s| s.name.as_str())
                                    .collect();
                                out.push_str(&format!(
                                    "  {}: {} states, {} fields\n",
                                    key.cyan(),
                                    states.len(),
                                    entry.schema.fields.len()
                                ));
                            }
                        }
                        if !snap.labels.is_empty() {
                            out.push_str(&format!("\n{}:\n", "Labels".white().bold()));
                            for l in &snap.labels {
                                out.push_str(&format!("  {}\n", l.name.magenta()));
                            }
                        }
                        if !runtime.recent_items.is_empty() {
                            out.push_str(&format!("\n{}:\n", "Recent Items".white().bold()));
                            for ri in runtime.recent_items.iter().take(10) {
                                out.push_str(&format!(
                                    "  {} [{}] {}\n",
                                    ri.key.cyan(),
                                    ri.status.dimmed(),
                                    ri.title
                                ));
                            }
                        }
                        presenter.render_text(&out)
                    }
                }
                _ => {
                    if presenter.is_json() {
                        presenter.render_json(&serde_json::json!({
                            "snapshot": null,
                            "runtime": runtime,
                        }))
                    } else {
                        presenter.render_text(&format!(
                            "Cache is empty. Run '{}' to populate.\n",
                            "track cache refresh".cyan()
                        ))
                    }
                }
            }
        }
        CacheCommands::Path => {
            let path = cache.cache_dir();
            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "path": path.display().to_string(),
                }))
            } else {
                presenter.render_text(&format!("{}\n", path.display()))
            }
        }
        CacheCommands::Refresh { .. } => {
            unreachable!("CacheCommands::Refresh must be dispatched to handle_cache_refresh")
        }
    }
}

/// Online `track cache refresh [--if-stale <DURATION>]`.
pub fn handle_cache_refresh(
    ctx: &AppContext<'_>,
    if_stale: Option<&str>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    #[cfg(feature = "mock")]
    if let Some(mock_dir) = crate::adapters::mock::get_mock_dir() {
        crate::adapters::mock::log_cli_command(&mock_dir, "cache_refresh", &[]);
    }

    if let Some(stale_duration) = if_stale {
        let max_age = parse_duration_str(stale_duration)?;
        if let SnapshotLoad::Usable(existing) = ctx.cache.load_snapshot()? {
            let age = Utc::now().signed_duration_since(existing.updated_at);
            if age < max_age {
                let age_seconds = age.num_seconds().max(0);
                if presenter.is_json() {
                    return presenter.render_json(&serde_json::json!({
                        "success": true,
                        "skipped": true,
                        "message": "Cache is fresh",
                        "age_seconds": age_seconds,
                    }));
                }
                return presenter.render_text(&format!(
                    "{} (last updated {})\n",
                    "Cache is fresh, skipping refresh".green(),
                    format_age(age_seconds).cyan()
                ));
            }
        }
    }

    let snap = refresh_cache_snapshot(
        ctx.backend,
        ctx.cache,
        &ctx.backend_name,
        &ctx.base_url,
        &ctx.scope,
        ctx.default_project.as_deref(),
    )?;

    if presenter.is_json() {
        presenter.render_json(&serde_json::json!({
            "success": true,
            "message": "Cache refreshed",
            "backend": snap.backend,
            "projects_count": snap.projects.len(),
            "schemas_count": snap.schemas.len(),
            "labels_count": snap.labels.len(),
            "link_types_count": snap.link_types.len(),
            "docs_count": snap.docs.len(),
        }))
    } else {
        presenter.render_text(&format!(
            "{}\n  {}: {}\n  {}: {}\n  {}: {}\n  {}: {}\n  {}: {}\n",
            "Cache refreshed successfully".green(),
            "Backend".dimmed(),
            snap.backend.cyan(),
            "Projects".dimmed(),
            snap.projects.len(),
            "Schemas".dimmed(),
            snap.schemas.len(),
            "Labels".dimmed(),
            snap.labels.len(),
            "Link types".dimmed(),
            snap.link_types.len(),
        ))
    }
}

fn format_age(seconds: i64) -> String {
    if seconds < 60 {
        format!("{seconds}s ago")
    } else if seconds < 3600 {
        format!("{}m ago", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h ago", seconds / 3600)
    } else {
        format!("{}d ago", seconds / 86_400)
    }
}
