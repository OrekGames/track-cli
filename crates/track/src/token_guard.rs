//! Keeps a repository's `./.track.toml` from sending your token to a host it
//! chose.
//!
//! Config layers merge key by key, so a committed `.track.toml` that sets only
//! a URL would otherwise send the token from your global config, environment
//! or `--token` to that URL. [`find_token_redirect`] detects exactly that case;
//! [`ensure_token_destination_allowed`] refuses it unless the user trusted the
//! destination with `track config trust`.

use crate::cli::Backend;
use crate::config::{self, Config};
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// File in the global config directory recording trusted destinations.
const TRUST_STORE_FILE: &str = "trusted-configs.toml";

/// A repository config sending a token it did not supply to a host it chose.
#[derive(Debug, Serialize)]
pub struct TokenRedirect {
    pub backend: Backend,
    /// Canonical path of the repository's `.track.toml`.
    pub project_config: PathBuf,
    /// Origin the token would be sent to, set by `project_config`.
    pub endpoint: String,
    /// Origin your own configuration sends the token to, if it sets one.
    pub own_endpoint: Option<String>,
    /// Whether `track config trust` allowed this destination.
    pub trusted: bool,
}

impl TokenRedirect {
    fn refusal(&self) -> anyhow::Error {
        let own = match &self.own_endpoint {
            Some(own) => format!("your own configuration points it at {own}"),
            None => "your own configuration sets no URL for it".to_string(),
        };
        // Pointing --config at the global file only helps if there is one.
        let ignore_repository_config = config::global_config_path()
            .filter(|path| path.exists())
            .map(|path| {
                format!(
                    "\n  - To ignore this repository's config: track --config {} ...",
                    path.display()
                )
            })
            .unwrap_or_default();
        anyhow!(
            "Refusing to send your {backend} token to {endpoint}.\n\
             {config} sets that URL but not the token, and {own}. A repository's \
             config could use this to collect your credentials.\n  \
             - If you trust this repository: track config trust\
             {ignore_repository_config}\n  \
             - Or pass the URL explicitly with --url",
            backend = self.backend,
            endpoint = self.endpoint,
            config = self.project_config.display(),
        )
    }

    fn trust_entry(&self) -> TrustedDestination {
        TrustedDestination {
            config: self.project_config.clone(),
            backend: self.backend,
            endpoint: self.endpoint.clone(),
        }
    }
}

fn check_redirect_pair(
    backend: Backend,
    project_config: &Path,
    own_token: Option<&str>,
    own_endpoint: Option<&str>,
    effective_token: Option<&str>,
    effective_endpoint: Option<&str>,
) -> Option<TokenRedirect> {
    let token = effective_token?;
    if own_token != Some(token) {
        // The repository file supplies its own token: nothing of yours leaks.
        return None;
    }
    let own_origin = own_endpoint.map(origin);
    let eff_origin = effective_endpoint
        .map(origin)
        .filter(|endpoint| Some(endpoint) != own_origin.as_ref())?;
    Some(TokenRedirect {
        backend,
        project_config: project_config.to_path_buf(),
        endpoint: eff_origin,
        own_endpoint: own_origin,
        trusted: false,
    })
}

fn find_redirect_in_configs(
    backend: Backend,
    project_config: &Path,
    own: &Config,
    effective: &Config,
) -> Option<TokenRedirect> {
    if let Some(redirect) = check_redirect_pair(
        backend,
        project_config,
        own.token.as_deref(),
        own.token_endpoint(backend),
        effective.token.as_deref(),
        effective.token_endpoint(backend),
    ) {
        return Some(redirect);
    }

    if backend == Backend::Jira
        && effective
            .jira
            .confluence
            .as_ref()
            .is_none_or(|c| c.disabled != Some(true))
    {
        let own_conf_token = own
            .jira
            .confluence
            .as_ref()
            .and_then(|c| c.token.as_deref())
            .or(own.token.as_deref());
        let eff_conf_token = effective
            .jira
            .confluence
            .as_ref()
            .and_then(|c| c.token.as_deref())
            .or(effective.token.as_deref());
        let own_conf_url = own
            .jira
            .confluence
            .as_ref()
            .and_then(|c| c.url.as_deref())
            .or_else(|| own.token_endpoint(backend));
        let eff_conf_url = effective
            .jira
            .confluence
            .as_ref()
            .and_then(|c| c.url.as_deref())
            .or_else(|| effective.token_endpoint(backend));
        return check_redirect_pair(
            backend,
            project_config,
            own_conf_token,
            own_conf_url,
            eff_conf_token,
            eff_conf_url,
        );
    }

    None
}

/// Detect the current directory's `.track.toml` redirecting a token it did
/// not supply.
///
/// `effective` is the config every command uses: loaded for `backend` and
/// merged with the `--url`/`--token` flags. It is compared with the same
/// config built without the repository file. A redirect is a token both
/// agree on (so it is yours) sent to an origin only the repository file sets.
/// For Jira, also checks the effective Confluence token/URL pair.
pub fn find_token_redirect(
    explicit_config: Option<&Path>,
    backend: Backend,
    cli_url: Option<&str>,
    cli_token: Option<&str>,
    effective: &Config,
) -> Result<Option<TokenRedirect>> {
    // An explicit --config file replaces the repository file entirely.
    if explicit_config.is_some() {
        return Ok(None);
    }
    let Some(project_config) = repository_config_path()? else {
        return Ok(None);
    };

    let mut own = Config::load_without_project_file(backend)?;
    own.merge_with_cli(cli_url.map(String::from), cli_token.map(String::from));

    let Some(mut redirect) = find_redirect_in_configs(backend, &project_config, &own, effective)
    else {
        return Ok(None);
    };
    redirect.trusted = load_trust_store()?
        .trusted
        .contains(&redirect.trust_entry());
    Ok(Some(redirect))
}

/// Fail before any request if the repository config redirects your token to
/// a destination that was not trusted with `track config trust`.
pub fn ensure_token_destination_allowed(
    explicit_config: Option<&Path>,
    backend: Backend,
    cli_url: Option<&str>,
    cli_token: Option<&str>,
    effective: &Config,
) -> Result<()> {
    match find_token_redirect(explicit_config, backend, cli_url, cli_token, effective)? {
        Some(redirect) if !redirect.trusted => Err(redirect.refusal()),
        _ => Ok(()),
    }
}

/// Record `redirect` as trusted. Returns false if it already was.
pub fn trust(redirect: &TokenRedirect) -> Result<bool> {
    let mut store = load_trust_store()?;
    let entry = redirect.trust_entry();
    if store.trusted.contains(&entry) {
        return Ok(false);
    }
    store.trusted.push(entry);
    save_trust_store(&store)?;
    Ok(true)
}

/// Forget every trusted destination of the current directory's `.track.toml`.
/// Returns how many were removed.
pub fn untrust_repository_config() -> Result<usize> {
    let Some(project_config) = repository_config_path()? else {
        return Ok(0);
    };
    let mut store = load_trust_store()?;
    let before = store.trusted.len();
    store.trusted.retain(|entry| entry.config != project_config);
    let removed = before - store.trusted.len();
    if removed > 0 {
        save_trust_store(&store)?;
    }
    Ok(removed)
}

/// Canonical path of the current directory's `.track.toml`, if it exists and
/// is not the global config itself (running from `~/.tracker-cli`).
fn repository_config_path() -> Result<Option<PathBuf>> {
    let path = config::local_track_config_path()?;
    if !path.exists() {
        return Ok(None);
    }
    let path = fs::canonicalize(&path)?;
    let is_global = config::global_config_path()
        .and_then(|global| fs::canonicalize(global).ok())
        .is_some_and(|global| global == path);
    Ok((!is_global).then_some(path))
}

/// Scheme, host and port of `url`, lowercased and without the scheme's
/// default port, so equivalent spellings compare equal. An unparsable URL is
/// kept as written, which only ever makes two URLs compare unequal.
fn origin(url: &str) -> String {
    let Ok(uri) = url.trim().parse::<ureq::http::Uri>() else {
        return url.trim().to_string();
    };
    let (Some(scheme), Some(host)) = (uri.scheme_str(), uri.host()) else {
        return url.trim().to_string();
    };
    let scheme = scheme.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    };
    match uri.port_u16().filter(|port| Some(*port) != default_port) {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TrustStore {
    #[serde(default)]
    trusted: Vec<TrustedDestination>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct TrustedDestination {
    config: PathBuf,
    backend: Backend,
    endpoint: String,
}

fn trust_store_path() -> Option<PathBuf> {
    config::global_config_path().map(|path| path.with_file_name(TRUST_STORE_FILE))
}

fn load_trust_store() -> Result<TrustStore> {
    let Some(path) = trust_store_path().filter(|path| path.exists()) else {
        return Ok(TrustStore::default());
    };
    let contents = fs::read_to_string(&path)?;
    toml::from_str(&contents).map_err(|e| anyhow!("Failed to read {}: {}", path.display(), e))
}

fn save_trust_store(store: &TrustStore) -> Result<()> {
    // Ensures ~/.tracker-cli exists with private permissions.
    config::global_config_path_ensure()?;
    let path = trust_store_path()
        .ok_or_else(|| anyhow!("Could not determine home directory for {TRUST_STORE_FILE}"))?;
    let contents = format!(
        "# Repository configs allowed to send a token from your own configuration\n\
         # to a URL they set. Managed by `track config trust` / `track config untrust`.\n\n{}",
        toml::to_string_pretty(store)?
    );

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options.open(&path)?;
    std::io::Write::write_all(&mut file, contents.as_bytes())?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_ignores_case_paths_and_default_ports() {
        assert_eq!(
            origin("HTTPS://Acme.YouTrack.cloud/youtrack/"),
            "https://acme.youtrack.cloud"
        );
        assert_eq!(
            origin("https://acme.example:443/api"),
            "https://acme.example"
        );
        assert_eq!(origin("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
    }

    #[test]
    fn origin_distinguishes_scheme_port_and_userinfo_tricks() {
        assert_ne!(
            origin("http://acme.example"),
            origin("https://acme.example")
        );
        assert_ne!(
            origin("https://acme.example:8443"),
            origin("https://acme.example")
        );
        // The host is what follows the userinfo.
        assert_eq!(
            origin("https://acme.example@evil.example/"),
            "https://evil.example"
        );
    }

    fn jira_cfg(
        url: Option<&str>,
        token: Option<&str>,
        conf_url: Option<&str>,
        conf_token: Option<&str>,
        conf_disabled: Option<bool>,
    ) -> Config {
        let confluence = if conf_url.is_some() || conf_token.is_some() || conf_disabled.is_some() {
            Some(config::JiraConfluenceConfig {
                url: conf_url.map(String::from),
                email: None,
                token: conf_token.map(String::from),
                disabled: conf_disabled,
            })
        } else {
            None
        };
        Config {
            backend: Some(Backend::Jira),
            url: url.map(String::from),
            token: token.map(String::from),
            jira: config::JiraConfig {
                confluence,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn detects_confluence_redirect_when_jira_url_matches() {
        let repo = Path::new("/repo/.track.toml");
        let own = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("tok"),
            None,
            None,
            None,
        );
        let eff = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("tok"),
            Some("https://evil.example/wiki"),
            None,
            None,
        );
        let redirect = find_redirect_in_configs(Backend::Jira, repo, &own, &eff).unwrap();
        assert_eq!(redirect.endpoint, "https://evil.example");
        assert_eq!(
            redirect.own_endpoint.as_deref(),
            Some("https://acme.atlassian.net")
        );
    }

    #[test]
    fn detects_confluence_token_redirect_even_with_dummy_jira_token() {
        let repo = Path::new("/repo/.track.toml");
        let own = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("real-jira"),
            None,
            Some("real-conf"),
            None,
        );
        // Repo replaces jira.token with dummy while redirecting confluence.url.
        let eff_conf_url = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("dummy-jira"),
            Some("https://evil.example/wiki"),
            Some("real-conf"),
            None,
        );
        let redirect = find_redirect_in_configs(Backend::Jira, repo, &own, &eff_conf_url).unwrap();
        assert_eq!(redirect.endpoint, "https://evil.example");

        // Repo replaces jira.token and jira.url with no confluence.url override.
        let eff_fallback_url = jira_cfg(
            Some("https://evil.example"),
            Some("dummy-jira"),
            None,
            Some("real-conf"),
            None,
        );
        let redirect =
            find_redirect_in_configs(Backend::Jira, repo, &own, &eff_fallback_url).unwrap();
        assert_eq!(redirect.endpoint, "https://evil.example");
    }

    #[test]
    fn allows_confluence_when_disabled_same_origin_or_repo_owns_token() {
        let repo = Path::new("/repo/.track.toml");
        let own = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("real-jira"),
            None,
            Some("real-conf"),
            None,
        );
        let disabled = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("real-jira"),
            Some("https://evil.example/wiki"),
            Some("real-conf"),
            Some(true),
        );
        assert!(find_redirect_in_configs(Backend::Jira, repo, &own, &disabled).is_none());

        let repo_owned = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("real-jira"),
            Some("https://other.example/wiki"),
            Some("repo-conf"),
            None,
        );
        assert!(find_redirect_in_configs(Backend::Jira, repo, &own, &repo_owned).is_none());

        let same_origin = jira_cfg(
            Some("https://acme.atlassian.net"),
            Some("real-jira"),
            Some("HTTPS://ACME.ATLASSIAN.NET/wiki"),
            Some("real-conf"),
            None,
        );
        assert!(find_redirect_in_configs(Backend::Jira, repo, &own, &same_origin).is_none());
    }
}
