//! Thin CLI command handlers wired over `crate::app` services and `crate::ports`.

pub mod agent;
pub mod apply;
pub mod article;
pub mod attachments;
pub mod bundle;
pub mod cache;
pub mod config;
pub mod context;
pub mod doctor;
pub mod field;
pub mod init;
pub mod inspect;
pub mod issue;
pub mod open;
pub mod prime;
pub mod project;
pub mod tags;
pub mod workflow;

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, anyhow};

use crate::adapters::{
    DEFAULT_LINEAR_API_URL, FsMetadataCache, GitHubAdapter, GitLabAdapter, JiraAdapter,
    LinearAdapter, YouTrackAdapter, resolve_cache_root,
};
use crate::cli::Backend;
use crate::config::Config;
use crate::ports::Backend as BackendPort;

/// Register the same templates as the online adapter without creating a client.
pub(crate) fn template_overrides(backend: Backend) -> Vec<crate::domain::WorkflowQueryDef> {
    match backend {
        Backend::GitHub => crate::adapters::github::template_overrides(),
        Backend::GitLab => crate::adapters::gitlab::template_overrides(),
        _ => Vec::new(),
    }
}

/// Construct a concrete `v3.0` [`BackendPort`] from a backend-collapsed [`Config`].
///
/// Missing settings return an error instead of panicking so multi-backend tools
/// like `track doctor` can probe safely.
pub fn build_backend(backend: Backend, config: &Config) -> Result<Box<dyn BackendPort>> {
    let missing = |what: &str| anyhow!("{what} not configured");
    let use_system_certs = config.use_system_certs();

    match backend {
        Backend::YouTrack => {
            let url = config.url.as_ref().ok_or_else(|| missing("YouTrack URL"))?;
            let token = config
                .token
                .as_ref()
                .ok_or_else(|| missing("YouTrack token"))?;
            let adapter = YouTrackAdapter::new(url, token)
                .with_system_certs(use_system_certs)
                .with_link_mappings(config.youtrack.link_mappings.clone());
            Ok(Box::new(adapter))
        }
        Backend::Jira => {
            let url = config.url.as_ref().ok_or_else(|| missing("Jira URL"))?;
            let email = config.email.as_ref().ok_or_else(|| missing("Jira email"))?;
            let token = config.token.as_ref().ok_or_else(|| missing("Jira token"))?;

            let mut adapter = JiraAdapter::new(url, email, token)
                .with_system_certs(use_system_certs)
                .with_link_mappings(config.jira.link_mappings.clone());

            if let Some(conf) = &config.jira.confluence {
                if conf.disabled == Some(true) {
                    adapter = adapter.without_confluence();
                } else {
                    let conf_url = conf.url.as_deref().unwrap_or(url);
                    let conf_email = conf.email.as_deref();
                    let conf_token = conf.token.as_deref();
                    if conf_email.is_some() || conf_token.is_some() {
                        adapter = adapter.with_confluence_credentials(
                            conf_url,
                            conf_email.unwrap_or(email),
                            conf_token.unwrap_or(token),
                        );
                    } else if let Some(custom_url) = conf.url.as_deref() {
                        adapter = adapter.with_confluence_url(custom_url);
                    }
                }
            }

            Ok(Box::new(adapter))
        }
        Backend::GitHub => {
            let owner = config
                .github
                .owner
                .as_deref()
                .ok_or_else(|| missing("GitHub owner"))?;
            let repo = config
                .github
                .repo
                .as_deref()
                .ok_or_else(|| missing("GitHub repo"))?;
            let token = config
                .token
                .as_ref()
                .ok_or_else(|| missing("GitHub token"))?;
            let adapter = if let Some(api_url) = config.url.as_deref() {
                GitHubAdapter::with_base_url(api_url, owner, repo, token, use_system_certs)
            } else {
                GitHubAdapter::new(owner, repo, token, use_system_certs)
            };
            Ok(Box::new(adapter))
        }
        Backend::GitLab => {
            let base_url = config.url.as_ref().ok_or_else(|| missing("GitLab URL"))?;
            let token = config
                .token
                .as_ref()
                .ok_or_else(|| missing("GitLab token"))?;
            let project_id = config.gitlab.project_id.as_deref();
            let adapter = GitLabAdapter::new(base_url, token, project_id, use_system_certs)
                .with_link_mappings(config.gitlab.link_mappings.clone());
            Ok(Box::new(adapter))
        }
        Backend::Linear => {
            let token = config
                .token
                .as_ref()
                .ok_or_else(|| missing("Linear token"))?;
            let api_url = config
                .linear
                .api_url
                .as_deref()
                .unwrap_or(DEFAULT_LINEAR_API_URL);
            let default_team = config
                .linear
                .default_team
                .clone()
                .or_else(|| config.default_project.clone());
            let adapter = LinearAdapter::with_base_url(api_url, token, use_system_certs)
                .with_defaults(default_team, config.linear.default_linear_project.clone())
                .with_workspace_url(config.url.clone())
                .with_link_mappings(config.linear.link_mappings.clone());
            Ok(Box::new(adapter))
        }
    }
}

/// Compute the cache scope key identifying the exact tracker instance or mock dir.
pub fn cache_scope(backend: Backend, config: &Config) -> String {
    #[cfg(feature = "mock")]
    if let Some(mock_dir) = crate::adapters::mock::get_mock_dir() {
        let dir = std::fs::canonicalize(&mock_dir).unwrap_or(mock_dir);
        return format!("mock:{}", dir.display());
    }

    let endpoint = config.token_endpoint(backend).unwrap_or_default();
    let bound_to = match backend {
        Backend::GitHub => format!(
            "{}/{}",
            config.github.owner.as_deref().unwrap_or_default(),
            config.github.repo.as_deref().unwrap_or_default()
        ),
        Backend::GitLab => config.gitlab.project_id.clone().unwrap_or_default(),
        _ => String::new(),
    };
    format!("{}|{bound_to}", endpoint.trim_end_matches('/'))
}

/// Construct the 2-file flat JSON filesystem cache for `(backend, config)`.
pub fn open_cache(
    backend: Backend,
    config: &Config,
    explicit_config: Option<&Path>,
) -> FsMetadataCache {
    let root = resolve_cache_root(explicit_config)
        .unwrap_or_else(|| std::path::PathBuf::from(".tracker-cache"));
    let scope = cache_scope(backend, config);
    FsMetadataCache::new(root, backend.to_string(), scope)
}

/// Replace `secret` with `<redacted>` so wrapper/error copy cannot echo tokens.
pub fn without_secret(text: &str, secret: &str) -> String {
    crate::adapters::http::without_secret(text, secret)
}

/// Resolve text content from an inline string or a file path (`"-"` for stdin).
///
/// Trims trailing `\r`/`\n` from file/stdin content so editor newlines are not sent.
pub fn resolve_body(inline: Option<&str>, body_file: Option<&Path>) -> Result<Option<String>> {
    if let Some(path) = body_file {
        let content = if path.as_os_str() == "-" {
            let mut buf = String::new();
            std::io::stdin()
                .lock()
                .read_to_string(&mut buf)
                .context("Failed to read from stdin")?;
            buf
        } else {
            if !path.exists() {
                anyhow::bail!("File '{}' does not exist", path.display());
            }
            if !path.is_file() {
                anyhow::bail!("Path '{}' is not a file", path.display());
            }
            std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read '{}'", path.display()))?
        };
        Ok(Some(content.trim_end_matches(['\r', '\n']).to_string()))
    } else {
        Ok(inline.map(String::from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_file(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("body.txt");
        std::fs::write(&file, content).unwrap();
        (dir, file)
    }

    #[test]
    fn resolve_body_handles_inline_file_and_newlines() {
        assert_eq!(resolve_body(None, None).unwrap(), None);
        assert_eq!(
            resolve_body(Some("hello"), None).unwrap().as_deref(),
            Some("hello")
        );
        let (_dir, file) = temp_file("line1\r\nline2\r\n");
        assert_eq!(
            resolve_body(None, Some(&file)).unwrap().as_deref(),
            Some("line1\r\nline2")
        );
    }
}
