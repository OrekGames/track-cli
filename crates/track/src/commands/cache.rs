//! Local 2-file flat JSON cache command handlers (`refresh`, `status`, `show`, `path`).

use anyhow::Result;
use chrono::Utc;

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
                            "fresh"
                        } else if age_seconds < 86_400 {
                            "recent"
                        } else {
                            "stale"
                        };
                        let mut out = format!(
                            "cache: usable ({freshness}) | age: {age_human} | updated: {} | backend: {} | projects: {} | schemas: {} | labels: {} | recent: {}",
                            snap.updated_at.to_rfc3339(),
                            snap.backend,
                            snap.projects.len(),
                            snap.schemas.len(),
                            snap.labels.len(),
                            runtime.recent_items.len(),
                        );
                        if age_seconds >= 86_400 {
                            out.push_str("\nhint: run track cache refresh");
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
                            "cache: scope_mismatch | found_backend: {found_backend} | hint: run track cache refresh"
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
                        presenter.render_text(
                            "cache: incompatible_version | hint: run track cache refresh",
                        )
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
                        presenter.render_text("cache: empty | hint: run track cache refresh")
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
                            "cache: {} ({}) | updated: {}\n",
                            snap.backend,
                            snap.base_url,
                            snap.updated_at.to_rfc3339()
                        );
                        if let Some(proj) = &snap.default_project {
                            out.push_str(&format!("default_project: {proj}\n"));
                        }
                        let projects: Vec<String> = snap
                            .projects
                            .iter()
                            .map(|p| format!("{} ({})", p.key, p.name))
                            .collect();
                        out.push_str(&format!(
                            "projects ({}): {}\n",
                            snap.projects.len(),
                            if projects.is_empty() {
                                "-".to_string()
                            } else {
                                projects.join(", ")
                            }
                        ));
                        if !snap.schemas.is_empty() {
                            let schemas: Vec<String> = snap
                                .schemas
                                .iter()
                                .map(|(key, entry)| {
                                    format!(
                                        "{key} ({} states, {} fields)",
                                        entry.schema.states.len(),
                                        entry.schema.fields.len()
                                    )
                                })
                                .collect();
                            out.push_str(&format!(
                                "schemas ({}): {}\n",
                                snap.schemas.len(),
                                schemas.join(", ")
                            ));
                        }
                        if !snap.labels.is_empty() {
                            let labels: Vec<&str> =
                                snap.labels.iter().map(|l| l.name.as_str()).collect();
                            out.push_str(&format!(
                                "labels ({}): {}\n",
                                snap.labels.len(),
                                labels.join(", ")
                            ));
                        }
                        if !runtime.recent_items.is_empty() {
                            out.push_str(&format!("recent ({}):\n", runtime.recent_items.len()));
                            for ri in runtime.recent_items.iter().take(10) {
                                out.push_str(&format!(
                                    "  {} [{}] {}\n",
                                    ri.key, ri.status, ri.title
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
                        presenter.render_text("cache: empty | hint: run track cache refresh")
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
                    "cache: fresh ({}) | skipped refresh",
                    format_age(age_seconds)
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
            "refreshed cache | backend: {} | projects: {} | schemas: {} | labels: {}",
            snap.backend,
            snap.projects.len(),
            snap.schemas.len(),
            snap.labels.len(),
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
