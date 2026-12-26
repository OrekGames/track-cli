use anyhow::Result;
use std::path::{Path, PathBuf};

use crate::{
    app::AppContext,
    cli::{self, Backend},
    config::{self, CONFIG_KEYS, Config, ConfigKeySpec},
    domain::{DomainError, unicode_eq_ignore_case},
    errors::{self, CliCode, CliError},
    output::Presenter,
    token_guard::{self, TokenRedirect},
};

/// Printed in place of a secret value so tokens never reach terminals or logs.
const HIDDEN_SECRET: &str = "(set - hidden)";

fn parse_config_key(key: &str) -> Result<&'static ConfigKeySpec> {
    config::find_config_key(key).ok_or_else(|| {
        CliError::new(
            CliCode::InvalidInput,
            format!(
                "Invalid configuration key: '{key}'\nRun 'track config keys' to see valid keys."
            ),
        )
        .into()
    })
}

/// The value of `spec` that applies (later levels override earlier ones), with
/// the level it came from.
fn effective_value(
    spec: &ConfigKeySpec,
    levels: &[(&'static str, &Config)],
) -> Option<(String, &'static str)> {
    levels
        .iter()
        .rev()
        .find_map(|(level, cfg)| (spec.get)(cfg).map(|value| (value, *level)))
}

/// Colored `[project]` / `[global]` / `[config]` label for a config level.
fn level_tag(level: &str) -> String {
    use colored::Colorize;
    match level {
        "global" => "[global]".yellow().to_string(),
        "config" => "[config]".magenta().to_string(),
        _ => "[project]".cyan().to_string(),
    }
}

/// A config file `config show` reads, at its precedence level.
struct ConfigFile {
    level: &'static str,
    path: Option<PathBuf>,
    config: Option<Config>,
}

/// `config show`: every set key with the file it comes from, then whether
/// this directory's .track.toml redirects your token.
fn show_config(
    explicit_config: Option<&Path>,
    cli_backend: Option<Backend>,
    cli_url: Option<&str>,
    cli_token: Option<&str>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    use colored::Colorize;

    // --config / TRACKER_CONFIG replaces both files, so only it is shown.
    let files = match explicit_config {
        Some(path) => vec![ConfigFile {
            level: "config",
            path: Some(path.to_path_buf()),
            config: Config::load_from_path(path)?,
        }],
        None => vec![
            ConfigFile {
                level: "global",
                path: config::global_config_path(),
                config: Config::load_global_track_toml()?,
            },
            ConfigFile {
                level: "project",
                path: Some(config::local_track_config_path()?),
                config: Config::load_local_track_toml()?,
            },
        ],
    };

    if files.iter().all(|file| file.config.is_none()) {
        if presenter.is_json() {
            presenter.render_json(&serde_json::json!({}))?;
        } else {
            println!("No configuration found.");
            println!(
                "Run '{}' or '{}' to create one.",
                "track init --url <URL> --token <TOKEN>".cyan(),
                "track init --global --url <URL> --token <TOKEN>".cyan()
            );
        }
        return Ok(());
    }

    let empty = Config::default();
    let levels: Vec<(&'static str, &Config)> = files
        .iter()
        .map(|file| (file.level, file.config.as_ref().unwrap_or(&empty)))
        .collect();
    let redirect = current_token_redirect(explicit_config, cli_backend, cli_url, cli_token);

    if presenter.is_json() {
        let entries: Vec<serde_json::Value> = CONFIG_KEYS
            .iter()
            .filter_map(|spec| {
                let (value, source) = effective_value(spec, &levels)?;
                Some(serde_json::json!({
                    "key": spec.key,
                    "value": spec.displayed(&value, HIDDEN_SECRET),
                    "source": source,
                }))
            })
            .collect();
        presenter.render_json(&serde_json::json!({
            "config": entries,
            "token_redirect": redirect,
        }))?;
    } else {
        println!("{}:", "Configuration".white().bold());
        for file in &files {
            let Some(path) = &file.path else { continue };
            let status = if file.config.is_some() {
                "(exists)".green().to_string()
            } else {
                "(not found)".dimmed().to_string()
            };
            println!("  {} {} {}", level_tag(file.level), path.display(), status);
        }
        println!();

        let mut current_section = None;
        for spec in CONFIG_KEYS {
            let Some((value, source)) = effective_value(spec, &levels) else {
                continue;
            };
            let label = match spec.key.split_once('.') {
                Some((section, label)) => {
                    if current_section != Some(section) {
                        current_section = Some(section);
                        println!();
                        println!("  {}:", format!("[{section}]").white().bold());
                    }
                    format!("  {label}")
                }
                None => spec.key.to_string(),
            };
            let display = if spec.secret {
                "(set)".green().to_string()
            } else {
                value.cyan().to_string()
            };
            println!("  {} {}: {}", level_tag(source), label.dimmed(), display);
        }

        if let Some(redirect) = &redirect {
            println!();
            print_token_redirect(redirect);
        }
    }
    Ok(())
}

/// The token redirect `config show` reports, if this directory's .track.toml
/// sends the effective backend's token to a URL of its own. Config errors
/// are left for the commands that use the config to report.
fn current_token_redirect(
    explicit_config: Option<&Path>,
    cli_backend: Option<Backend>,
    cli_url: Option<&str>,
    cli_token: Option<&str>,
) -> Option<TokenRedirect> {
    let raw = Config::load_raw(explicit_config.map(Path::to_path_buf)).ok()?;
    let backend = cli_backend.unwrap_or_else(|| raw.get_backend());
    let mut effective = raw.for_backend(backend);
    effective.merge_with_cli(cli_url.map(String::from), cli_token.map(String::from));
    token_guard::find_token_redirect(explicit_config, backend, cli_url, cli_token, &effective)
        .ok()
        .flatten()
}

fn print_token_redirect(redirect: &TokenRedirect) {
    use colored::Colorize;
    let own = redirect
        .own_endpoint
        .as_deref()
        .map(|own| format!(" instead of {own}"))
        .unwrap_or_default();
    if redirect.trusted {
        println!(
            "  {} {} sends your {} token to {}{} (trusted with 'track config trust').",
            "✓".green().bold(),
            redirect.project_config.display(),
            redirect.backend,
            redirect.endpoint.cyan(),
            own
        );
    } else {
        println!(
            "  {} {} sends your {} token to {}{}.",
            "⚠ Warning:".yellow().bold(),
            redirect.project_config.display(),
            redirect.backend,
            redirect.endpoint.cyan(),
            own
        );
        println!(
            "    track refuses to connect until you run '{}' in this directory.",
            "track config trust".cyan()
        );
    }
}

/// `config trust`: allow this directory's .track.toml to send your token to
/// the URL it sets.
pub fn handle_config_trust(
    explicit_config: Option<&Path>,
    backend: Backend,
    cli_url: Option<&str>,
    cli_token: Option<&str>,
    effective: &Config,
    presenter: &Presenter<'_>,
) -> Result<()> {
    use colored::Colorize;

    let Some(redirect) =
        token_guard::find_token_redirect(explicit_config, backend, cli_url, cli_token, effective)?
    else {
        if presenter.is_json() {
            presenter.render_json(&serde_json::json!({ "trusted": false, "backend": backend }))?;
        } else {
            println!(
                "Nothing to trust: this directory's .track.toml does not send your {} token to a URL of its own.",
                backend
            );
        }
        return Ok(());
    };

    let newly_trusted = token_guard::trust(&redirect)?;
    if presenter.is_json() {
        presenter.render_json(&serde_json::json!({
            "trusted": true,
            "already_trusted": !newly_trusted,
            "backend": redirect.backend,
            "config": redirect.project_config,
            "endpoint": redirect.endpoint,
        }))?;
    } else {
        let verb = if newly_trusted {
            "Trusted"
        } else {
            "Already trusted:"
        };
        println!(
            "{} {} {} to send your {} token to {}.",
            "✓".green().bold(),
            verb,
            redirect.project_config.display(),
            redirect.backend,
            redirect.endpoint.cyan()
        );
    }
    Ok(())
}

/// Handle config backend command.
pub fn handle_config_backend(
    backend: Backend,
    explicit_config: Option<&Path>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    Config::update_backend(backend, explicit_config)?;
    let backend_name = backend.to_string();

    if presenter.is_json() {
        presenter.render_json(&serde_json::json!({
            "success": true,
            "backend": backend_name
        }))?;
    } else {
        use colored::Colorize;
        println!("Default backend set to: {}", backend_name.cyan().bold());
    }
    Ok(())
}

fn target_config_file(
    global: bool,
    explicit_config: Option<&Path>,
    ensure_global: bool,
) -> Result<(PathBuf, Option<Config>, &'static str)> {
    if global {
        let path = if ensure_global {
            config::global_config_path_ensure()?
        } else {
            config::global_config_path().ok_or_else(|| {
                anyhow::anyhow!("Could not determine home directory for global config")
            })?
        };
        Ok((path, Config::load_global_track_toml()?, "global"))
    } else if let Some(path) = explicit_config {
        Ok((path.to_path_buf(), Config::load_from_path(path)?, "config"))
    } else {
        let path = config::local_track_config_path()?;
        Ok((path, Config::load_local_track_toml()?, "project"))
    }
}

/// Handle config commands that don't need API connection.
pub fn handle_config_local(
    action: &cli::ConfigCommands,
    explicit_config: Option<&Path>,
    cli_backend: Option<Backend>,
    cli_url: Option<&str>,
    cli_token: Option<&str>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    use cli::ConfigCommands;

    match action {
        ConfigCommands::Keys => {
            if presenter.is_json() {
                let keys: Vec<serde_json::Value> = CONFIG_KEYS
                    .iter()
                    .map(|spec| {
                        serde_json::json!({
                            "key": spec.key,
                            "type": spec.value_type,
                            "description": spec.description
                        })
                    })
                    .collect();
                presenter.render_json(&keys)?;
            } else {
                use colored::Colorize;
                println!("{}:", "Available Configuration Keys".white().bold());
                println!();
                for spec in CONFIG_KEYS {
                    println!(
                        "  {} ({})",
                        spec.key.cyan().bold(),
                        spec.value_type.dimmed()
                    );
                    println!("    {}", spec.description);
                }
                println!();
                println!("{}:", "Example .track.toml file".white().bold());
                println!(
                    r#"
  # Global settings
  backend = "youtrack"
  default_project = "PROJ"

  # YouTrack-specific settings
  [youtrack]
  url = "https://youtrack.example.com"
  token = "perm:xxx"

  # Jira-specific settings (used when backend = "jira")
  [jira]
  url = "https://company.atlassian.net"
  email = "user@company.com"
  token = "api-token"

  # Linear-specific settings (used when backend = "linear")
  [linear]
  token = "lin_api_xxx"
  url = "https://linear.app/company"
  default_team = "PROJ"
"#
                );
                println!("{}:", "Usage".white().bold());
                println!(
                    "  Set a value:  {}",
                    "track config set <key> <value>".cyan()
                );
                println!("  Get a value:  {}", "track config get <key>".cyan());
                println!("  Show config:  {}", "track config show".cyan());
            }
            Ok(())
        }
        ConfigCommands::Set { key, value, global } => {
            let spec = parse_config_key(key)?;
            let (config_path, loaded, level) = target_config_file(*global, explicit_config, true)?;
            let mut cfg = loaded.unwrap_or_default();
            (spec.set)(&mut cfg, value)?;
            cfg.save(&config_path)?;

            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "success": true,
                    "key": spec.key,
                    "value": spec.displayed(value, HIDDEN_SECRET),
                    "level": level
                }))?;
            } else {
                use colored::Colorize;
                println!(
                    "{} Set {} = {}",
                    level_tag(level),
                    spec.key.cyan().bold(),
                    spec.displayed(value, HIDDEN_SECRET).green()
                );
            }
            Ok(())
        }
        ConfigCommands::Get { key } => {
            let spec = parse_config_key(key)?;
            let displayed = |value: Option<String>| {
                value.map(|v| spec.displayed(&v, HIDDEN_SECRET).to_string())
            };

            let (effective, global_value, project_value) = if let Some(path) = explicit_config {
                let explicit_cfg = Config::load_from_path(path)?.unwrap_or_default();
                let eff = effective_value(spec, &[("config", &explicit_cfg)]);
                (eff, None, None)
            } else {
                let global_cfg = Config::load_global_track_toml()?.unwrap_or_default();
                let project_cfg = Config::load_local_track_toml()?.unwrap_or_default();
                let eff =
                    effective_value(spec, &[("global", &global_cfg), ("project", &project_cfg)]);
                (
                    eff,
                    displayed((spec.get)(&global_cfg)),
                    displayed((spec.get)(&project_cfg)),
                )
            };

            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "key": spec.key,
                    "value": effective.as_ref().map(|(value, _)| spec.displayed(value, HIDDEN_SECRET)),
                    "source": effective.as_ref().map(|(_, source)| source),
                    "is_set": effective.is_some(),
                    "global_value": global_value,
                    "project_value": project_value,
                }))?;
            } else {
                use colored::Colorize;
                if let Some((value, source)) = &effective {
                    println!(
                        "{} {} = {}",
                        level_tag(source),
                        spec.key.cyan(),
                        spec.displayed(value, HIDDEN_SECRET).green()
                    );
                } else {
                    println!("{} is not set", spec.key.cyan());
                }
            }
            Ok(())
        }
        ConfigCommands::Show => {
            show_config(explicit_config, cli_backend, cli_url, cli_token, presenter)
        }
        ConfigCommands::Clear { global } => {
            let (config_path, loaded, level) = target_config_file(*global, explicit_config, true)?;

            if let Some(mut cfg) = loaded {
                cfg.default_project = None;
                cfg.backend = None;
                cfg.save(&config_path)?;
                if presenter.is_json() {
                    presenter.render_json(&serde_json::json!({
                        "success": true,
                        "level": level,
                        "message": "Configuration cleared"
                    }))?;
                } else {
                    use colored::Colorize;
                    println!(
                        "{} {}",
                        level_tag(level),
                        "Default project and backend cleared.".green()
                    );
                }
            } else if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "success": true,
                    "level": level,
                    "message": "No configuration to clear"
                }))?;
            } else {
                use colored::Colorize;
                let file_name = if *global {
                    "~/.tracker-cli/.track.toml".to_string()
                } else if let Some(path) = explicit_config {
                    path.display().to_string()
                } else {
                    ".track.toml".to_string()
                };
                println!("No {} configuration found.", file_name.cyan());
            }
            Ok(())
        }
        ConfigCommands::Path => {
            if presenter.is_json() {
                let global = config::global_config_path();
                let project = config::local_track_config_path().ok();
                let mut payload = serde_json::json!({
                    "global": global.as_ref().map(|p| p.display().to_string()),
                    "global_exists": global.as_ref().map(|p| p.exists()).unwrap_or(false),
                    "project": project.as_ref().map(|p| p.display().to_string()),
                    "project_exists": project.as_ref().map(|p| p.exists()).unwrap_or(false),
                });
                if let Some(path) = explicit_config {
                    payload["config"] = serde_json::json!(path.display().to_string());
                    payload["config_exists"] = serde_json::json!(path.exists());
                }
                presenter.render_json(&payload)?;
            } else {
                use colored::Colorize;
                if let Some(path) = explicit_config {
                    let status = if path.exists() {
                        "(exists)".green().to_string()
                    } else {
                        "(not found)".dimmed().to_string()
                    };
                    println!("Config:  {} {}", path.display(), status);
                }
                if let Some(global) = config::global_config_path() {
                    let status = if global.exists() {
                        "(exists)".green().to_string()
                    } else {
                        "(not found)".dimmed().to_string()
                    };
                    println!("Global:  {} {}", global.display(), status);
                }
                let project = config::local_track_config_path()?;
                let status = if project.exists() {
                    "(exists)".green().to_string()
                } else {
                    "(not found)".dimmed().to_string()
                };
                println!("Project: {} {}", project.display(), status);
            }
            Ok(())
        }
        ConfigCommands::Untrust => {
            let removed = token_guard::untrust_repository_config()?;
            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({ "removed": removed }))?;
            } else {
                use colored::Colorize;
                if removed == 0 {
                    println!("Nothing to untrust for this directory's .track.toml.");
                } else {
                    println!(
                        "{} Removed {} trusted token destination(s) for this directory's .track.toml.",
                        "✓".green().bold(),
                        removed
                    );
                }
            }
            Ok(())
        }
        ConfigCommands::Project { .. }
        | ConfigCommands::Test
        | ConfigCommands::Backend { .. }
        | ConfigCommands::Trust => {
            unreachable!("Project/Test/Backend/Trust command should be handled elsewhere")
        }
    }
}

pub fn handle_config_online(
    ctx: &AppContext<'_>,
    action: &cli::ConfigCommands,
    explicit_config: Option<&Path>,
    effective_token: Option<&str>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    use cli::ConfigCommands;

    match action {
        ConfigCommands::Project { id } => {
            let projects = ctx.backend.list_projects()?;
            let project = projects
                .iter()
                .find(|p| {
                    p.key.eq_ignore_ascii_case(id)
                        || p.id == *id
                        || unicode_eq_ignore_case(&p.name, id)
                })
                .ok_or_else(|| DomainError::ProjectNotFound(id.clone()))?;

            Config::update_default_project(&project.key, explicit_config)?;

            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "success": true,
                    "default_project": project.key
                }))?;
            } else {
                use colored::Colorize;
                println!("Default project set to: {}", project.key.cyan().bold());
            }
            Ok(())
        }
        ConfigCommands::Test => {
            let projects = ctx.backend.list_projects().map_err(|error| {
                let redacted = errors::redact_domain_error(error, effective_token);
                if ctx.backend_name.eq_ignore_ascii_case("github") {
                    anyhow::Error::from(errors::DomainErrorWithHint {
                        message: format!(
                            "GitHub connection test failed while listing repositories: {redacted}"
                        ),
                        hint: "Check github.token/GITHUB_TOKEN and run 'track -b github doctor' for per-check details.".to_string(),
                        source: redacted,
                    })
                } else {
                    anyhow::Error::from(redacted)
                }
            })?;
            let url = &ctx.base_url;

            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "success": true,
                    "url": url,
                    "projects_count": projects.len()
                }))?;
            } else {
                use colored::Colorize;
                println!("{} Connected to {}", "✓".green().bold(), url.cyan());
                println!(
                    "  {} projects accessible",
                    projects.len().to_string().white().bold()
                );
            }
            Ok(())
        }
        ConfigCommands::Show
        | ConfigCommands::Clear { .. }
        | ConfigCommands::Path
        | ConfigCommands::Keys
        | ConfigCommands::Set { .. }
        | ConfigCommands::Get { .. }
        | ConfigCommands::Backend { .. }
        | ConfigCommands::Trust
        | ConfigCommands::Untrust => {
            unreachable!("Local config commands should be handled before API validation")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displayed_hides_every_secret_key() {
        for spec in CONFIG_KEYS {
            let shown = spec.displayed("ghp_secret", HIDDEN_SECRET);
            if spec.secret {
                assert_eq!(shown, HIDDEN_SECRET, "{} leaked its value", spec.key);
            } else {
                assert_eq!(shown, "ghp_secret", "{} must show its value", spec.key);
            }
        }
        assert!(config::find_config_key("github.token").unwrap().secret);
        assert!(
            config::find_config_key("jira.confluence.token")
                .unwrap()
                .secret
        );
    }

    #[test]
    fn effective_value_prefers_project_over_global() {
        let global_cfg = Config {
            url: Some("https://global.example.com".to_string()),
            email: Some("global@example.com".to_string()),
            ..Default::default()
        };
        let project_cfg = Config {
            url: Some("https://project.example.com".to_string()),
            ..Default::default()
        };

        assert_eq!(
            effective_value(
                config::find_config_key("url").unwrap(),
                &[("global", &global_cfg), ("project", &project_cfg)]
            ),
            Some(("https://project.example.com".to_string(), "project"))
        );
        assert_eq!(
            effective_value(
                config::find_config_key("email").unwrap(),
                &[("global", &global_cfg), ("project", &project_cfg)]
            ),
            Some(("global@example.com".to_string(), "global"))
        );
        assert_eq!(
            effective_value(
                config::find_config_key("token").unwrap(),
                &[("global", &global_cfg), ("project", &project_cfg)]
            ),
            None
        );
    }

    #[test]
    fn config_keys_are_grouped_by_section() {
        // `config show` prints a section header whenever the section changes,
        // so top-level keys must come first and each section's keys must be
        // contiguous.
        let sections: Vec<Option<&str>> = CONFIG_KEYS
            .iter()
            .map(|spec| spec.key.split_once('.').map(|(section, _)| section))
            .collect();
        for (index, section) in sections.iter().enumerate() {
            let first = sections.iter().position(|s| s == section).unwrap();
            assert!(
                sections[first..=index].iter().all(|s| s == section),
                "keys of section {section:?} must be contiguous"
            );
        }
        assert!(sections[0].is_none(), "top-level keys must come first");
    }
}
