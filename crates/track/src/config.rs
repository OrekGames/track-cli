//! Multi-backend configuration loader, saver, and `[workflow_pack]` parser.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::cli::Backend;
use crate::domain::{FilterSpec, QueryInput, WorkflowQueryDef, unicode_eq_ignore_case};

/// Linear GraphQL endpoint used when `linear.api_url` is not configured.
pub const DEFAULT_LINEAR_API_URL: &str = "https://api.linear.app/graphql";

/// Main configuration structure supporting multiple backends.
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct Config {
    /// Default backend to use (youtrack, jira, github, gitlab, or linear).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<Backend>,
    /// Global URL override (applies to any backend).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Global token override (applies to any backend).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Email for authentication (required for Jira).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Default project key (e.g., `"PROJ"`, `"owner/repo"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    /// Also trust the operating system's certificate store for HTTPS.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_bool"
    )]
    pub system_certs: Option<bool>,
    /// YouTrack-specific configuration.
    #[serde(default, skip_serializing_if = "BackendConfig::is_empty")]
    pub youtrack: BackendConfig,
    /// Jira-specific configuration.
    #[serde(default, skip_serializing_if = "JiraConfig::is_empty")]
    pub jira: JiraConfig,
    /// GitHub-specific configuration.
    #[serde(default, skip_serializing_if = "GitHubConfig::is_empty")]
    pub github: GitHubConfig,
    /// GitLab-specific configuration.
    #[serde(default, skip_serializing_if = "GitLabConfig::is_empty")]
    pub gitlab: GitLabConfig,
    /// Linear-specific configuration.
    #[serde(default, skip_serializing_if = "LinearConfig::is_empty")]
    pub linear: LinearConfig,
    /// Raw `[workflow_pack]` table kept verbatim so ordinary load/save never
    /// drops unknown keys. Pack-consuming commands parse it via [`load_workflow_pack`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_pack: Option<toml::Value>,
}

/// Source of the effective workflow pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowPackSource {
    Repo,
    User,
    Explicit,
}

impl WorkflowPackSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::User => "user",
            Self::Explicit => "explicit",
        }
    }
}

impl std::fmt::Display for WorkflowPackSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A parsed `[workflow_pack]` used by pack-consuming commands.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq, Default)]
pub struct WorkflowPack {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    #[serde(default)]
    pub queries: Vec<WorkflowPackQuery>,
}

impl WorkflowPack {
    /// Convert every query in this pack into canonical [`WorkflowQueryDef`] records.
    pub fn to_query_defs(&self) -> Vec<WorkflowQueryDef> {
        self.queries
            .iter()
            .map(WorkflowPackQuery::to_workflow_query_def)
            .collect()
    }
}

/// One `[[workflow_pack.queries]]` record supporting both `v3.0` structured
/// [`FilterSpec`] and native raw query strings.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct WorkflowPackQuery {
    pub name: String,
    pub description: String,
    pub query: QueryInput,
    /// Raw native query string when defined as a string (`query = "..."` or `raw = "..."`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_query: Option<String>,
}

impl WorkflowPackQuery {
    pub fn to_workflow_query_def(&self) -> WorkflowQueryDef {
        WorkflowQueryDef {
            name: self.name.clone(),
            description: self.description.clone(),
            query: self.query.clone(),
        }
    }

    /// Compact display text for tables and `workflow show` / `workflow list`.
    pub fn display_query(&self) -> String {
        match &self.query {
            QueryInput::Native { query, .. } => query.clone(),
            QueryInput::Filter(spec) => {
                serde_json::to_string(spec).unwrap_or_else(|_| "{...}".to_string())
            }
        }
    }
}

/// A semantically valid pack plus the file it was selected from.
#[derive(Debug, Clone)]
pub struct LoadedWorkflowPack {
    pub source: WorkflowPackSource,
    pub pack: WorkflowPack,
}

/// Result of whole-pack discovery for the current process.
#[derive(Debug, Clone)]
pub enum WorkflowPackState {
    None,
    Valid(LoadedWorkflowPack),
    Invalid {
        source: WorkflowPackSource,
        errors: Vec<String>,
    },
}

/// Generic backend-specific configuration (YouTrack).
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct BackendConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub link_mappings: HashMap<String, String>,
}

impl BackendConfig {
    pub fn is_empty(&self) -> bool {
        self.url.is_none() && self.token.is_none() && self.link_mappings.is_empty()
    }

    pub fn has_connection_config(&self) -> bool {
        self.url.is_some() || self.token.is_some()
    }
}

/// Optional Confluence configuration nested under `[jira.confluence]`.
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct JiraConfluenceConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_bool"
    )]
    pub disabled: Option<bool>,
}

impl JiraConfluenceConfig {
    pub fn is_empty(&self) -> bool {
        self.url.is_none()
            && self.email.is_none()
            && self.token.is_none()
            && self.disabled.is_none()
    }
}

/// Jira-specific configuration.
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct JiraConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confluence: Option<JiraConfluenceConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub link_mappings: HashMap<String, String>,
}

impl JiraConfig {
    pub fn is_empty(&self) -> bool {
        self.url.is_none()
            && self.email.is_none()
            && self.token.is_none()
            && self
                .confluence
                .as_ref()
                .is_none_or(JiraConfluenceConfig::is_empty)
            && self.link_mappings.is_empty()
    }

    pub fn has_connection_config(&self) -> bool {
        self.url.is_some() || self.email.is_some() || self.token.is_some()
    }
}

/// GitHub-specific configuration.
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct GitHubConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
}

impl GitHubConfig {
    pub fn is_empty(&self) -> bool {
        self.token.is_none()
            && self.owner.is_none()
            && self.repo.is_none()
            && self.api_url.is_none()
    }

    pub fn has_connection_config(&self) -> bool {
        !self.is_empty()
    }
}

/// GitLab-specific configuration.
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct GitLabConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub link_mappings: HashMap<String, String>,
}

impl GitLabConfig {
    pub fn is_empty(&self) -> bool {
        self.token.is_none()
            && self.url.is_none()
            && self.project_id.is_none()
            && self.namespace.is_none()
            && self.link_mappings.is_empty()
    }

    pub fn has_connection_config(&self) -> bool {
        self.token.is_some()
            || self.url.is_some()
            || self.project_id.is_some()
            || self.namespace.is_some()
    }
}

/// Linear-specific configuration.
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct LinearConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_team: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_linear_project: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub link_mappings: HashMap<String, String>,
}

impl LinearConfig {
    pub fn is_empty(&self) -> bool {
        self.token.is_none()
            && self.api_url.is_none()
            && self.url.is_none()
            && self.default_team.is_none()
            && self.default_linear_project.is_none()
            && self.link_mappings.is_empty()
    }

    pub fn has_connection_config(&self) -> bool {
        self.token.is_some()
            || self.api_url.is_some()
            || self.url.is_some()
            || self.default_team.is_some()
            || self.default_linear_project.is_some()
    }
}

/// Declarative descriptor for one supported `.track.toml` configuration key.
pub(crate) struct ConfigKeySpec {
    pub key: &'static str,
    pub env_prefix: &'static str,
    pub env_suffix: &'static str,
    pub value_type: &'static str,
    pub description: &'static str,
    pub secret: bool,
    pub get: fn(&Config) -> Option<String>,
    pub set: fn(&mut Config, &str) -> Result<()>,
}

impl ConfigKeySpec {
    /// `value` as safe to print: secrets are replaced by `HIDDEN_SECRET`.
    pub fn displayed<'a>(&self, value: &'a str, hidden: &'a str) -> &'a str {
        if self.secret { hidden } else { value }
    }
}

fn parse_bool_setting(key: &str, value: &str) -> Result<bool> {
    value.parse().map_err(|_| {
        crate::errors::CliError::new(
            crate::errors::CliCode::InvalidInput,
            format!("Invalid {key} '{value}'. Valid: true, false"),
        )
        .into()
    })
}

fn set_backend(cfg: &mut Config, value: &str) -> Result<()> {
    use clap::ValueEnum;
    let backend = Backend::from_str(value, true).map_err(|_| {
        crate::errors::CliError::new(
            crate::errors::CliCode::InvalidInput,
            format!("Invalid backend '{value}'. Valid: {}", Backend::spellings()),
        )
    })?;
    cfg.backend = Some(backend);
    Ok(())
}

fn confluence_mut(cfg: &mut Config) -> &mut JiraConfluenceConfig {
    cfg.jira.confluence.get_or_insert_with(Default::default)
}

macro_rules! str_key {
    ($key:literal, $prefix:literal, $suffix:literal, $desc:literal, $secret:expr, $($field:ident).+) => {
        ConfigKeySpec {
            key: $key,
            env_prefix: $prefix,
            env_suffix: $suffix,
            value_type: "string",
            description: $desc,
            secret: $secret,
            get: |c| c.$($field).+.clone(),
            set: |c, v| {
                c.$($field).+ = Some(v.to_string());
                Ok(())
            },
        }
    };
}

macro_rules! conf_key {
    ($key:literal, $suffix:literal, $desc:literal, $secret:expr, $field:ident) => {
        ConfigKeySpec {
            key: $key,
            env_prefix: "JIRA_",
            env_suffix: $suffix,
            value_type: "string",
            description: $desc,
            secret: $secret,
            get: |c| c.jira.confluence.as_ref().and_then(|cf| cf.$field.clone()),
            set: |c, v| {
                confluence_mut(c).$field = Some(v.to_string());
                Ok(())
            },
        }
    };
}

/// All documented configuration keys, grouped with top-level keys first and each
/// section contiguous so `track config show` emits one header per section.
pub(crate) const CONFIG_KEYS: &[ConfigKeySpec] = &[
    ConfigKeySpec {
        key: "backend",
        env_prefix: "TRACKER_",
        env_suffix: "BACKEND",
        value_type: "youtrack | jira | github | gitlab | linear",
        description: "Default backend to use",
        secret: false,
        get: |c| c.backend.map(|b| b.to_string()),
        set: set_backend,
    },
    str_key!("url", "TRACKER_", "URL", "Tracker instance URL", false, url),
    str_key!("token", "TRACKER_", "TOKEN", "API token", true, token),
    str_key!(
        "email",
        "TRACKER_",
        "EMAIL",
        "Email for authentication (required for Jira)",
        false,
        email
    ),
    str_key!(
        "default_project",
        "TRACKER_",
        "DEFAULT_PROJECT",
        "Default project shortName (e.g., \"PROJ\")",
        false,
        default_project
    ),
    ConfigKeySpec {
        key: "system_certs",
        env_prefix: "TRACKER_",
        env_suffix: "SYSTEM_CERTS",
        value_type: "true | false",
        description: "Also trust the operating system's certificates for HTTPS (for proxies that inspect HTTPS)",
        secret: false,
        get: |c| c.system_certs.map(|enabled| enabled.to_string()),
        set: |c, v| {
            c.system_certs = Some(parse_bool_setting("system_certs", v)?);
            Ok(())
        },
    },
    str_key!(
        "youtrack.url",
        "YOUTRACK_",
        "URL",
        "YouTrack-specific URL (overrides 'url' when backend=youtrack)",
        false,
        youtrack.url
    ),
    str_key!(
        "youtrack.token",
        "YOUTRACK_",
        "TOKEN",
        "YouTrack-specific token",
        true,
        youtrack.token
    ),
    str_key!(
        "jira.url",
        "JIRA_",
        "URL",
        "Jira-specific URL (overrides 'url' when backend=jira)",
        false,
        jira.url
    ),
    str_key!(
        "jira.email",
        "JIRA_",
        "EMAIL",
        "Jira-specific email",
        false,
        jira.email
    ),
    str_key!(
        "jira.token",
        "JIRA_",
        "TOKEN",
        "Jira-specific token",
        true,
        jira.token
    ),
    conf_key!(
        "jira.confluence.url",
        "CONFLUENCE_URL",
        "Confluence base URL (defaults to Jira URL)",
        false,
        url
    ),
    conf_key!(
        "jira.confluence.email",
        "CONFLUENCE_EMAIL",
        "Confluence-specific email (defaults to Jira email)",
        false,
        email
    ),
    conf_key!(
        "jira.confluence.token",
        "CONFLUENCE_TOKEN",
        "Confluence-specific API token (defaults to Jira token)",
        true,
        token
    ),
    ConfigKeySpec {
        key: "jira.confluence.disabled",
        env_prefix: "JIRA_",
        env_suffix: "CONFLUENCE_DISABLED",
        value_type: "true | false",
        description: "Disable Confluence knowledge base integration for Jira",
        secret: false,
        get: |c| {
            c.jira
                .confluence
                .as_ref()
                .and_then(|cf| cf.disabled)
                .map(|b| b.to_string())
        },
        set: |c, v| {
            confluence_mut(c).disabled = Some(parse_bool_setting("jira.confluence.disabled", v)?);
            Ok(())
        },
    },
    str_key!(
        "github.token",
        "GITHUB_",
        "TOKEN",
        "GitHub personal access token",
        true,
        github.token
    ),
    str_key!(
        "github.owner",
        "GITHUB_",
        "OWNER",
        "GitHub repository owner (user or organization)",
        false,
        github.owner
    ),
    str_key!(
        "github.repo",
        "GITHUB_",
        "REPO",
        "GitHub repository name",
        false,
        github.repo
    ),
    str_key!(
        "github.api_url",
        "GITHUB_",
        "API_URL",
        "GitHub API URL (defaults to https://api.github.com)",
        false,
        github.api_url
    ),
    str_key!(
        "gitlab.token",
        "GITLAB_",
        "TOKEN",
        "GitLab personal access token",
        true,
        gitlab.token
    ),
    str_key!(
        "gitlab.url",
        "GITLAB_",
        "URL",
        "GitLab instance URL (e.g., https://gitlab.com)",
        false,
        gitlab.url
    ),
    str_key!(
        "gitlab.project_id",
        "GITLAB_",
        "PROJECT_ID",
        "GitLab numeric project ID",
        false,
        gitlab.project_id
    ),
    str_key!(
        "gitlab.namespace",
        "GITLAB_",
        "NAMESPACE",
        "GitLab namespace/group path",
        false,
        gitlab.namespace
    ),
    str_key!(
        "linear.token",
        "LINEAR_",
        "TOKEN",
        "Linear personal API key (env alias: LINEAR_API_KEY)",
        true,
        linear.token
    ),
    str_key!(
        "linear.api_url",
        "LINEAR_",
        "API_URL",
        "Linear GraphQL API URL (defaults to https://api.linear.app/graphql)",
        false,
        linear.api_url
    ),
    str_key!(
        "linear.url",
        "LINEAR_",
        "URL",
        "Linear workspace URL used by 'track open'",
        false,
        linear.url
    ),
    str_key!(
        "linear.default_team",
        "LINEAR_",
        "DEFAULT_TEAM",
        "Default Linear team key/name/id",
        false,
        linear.default_team
    ),
    str_key!(
        "linear.default_linear_project",
        "LINEAR_",
        "DEFAULT_PROJECT",
        "Default Linear project association for issue create",
        false,
        linear.default_linear_project
    ),
];

pub(crate) fn find_config_key(key: &str) -> Option<&'static ConfigKeySpec> {
    CONFIG_KEYS.iter().find(|spec| spec.key == key)
}

fn strip_ascii_prefix<'a>(key: &'a str, prefix: &str) -> Option<&'a str> {
    key.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
        .then(|| &key[prefix.len()..])
}

fn merge_tracker_env_vars<I>(root: &mut toml::Table, vars: I)
where
    I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    let mut backend_overrides: Vec<(&'static str, String)> = Vec::new();
    let mut tracker_email: Option<String> = None;
    let mut has_jira_email_env = false;
    let mut has_linear_token_env = false;
    let mut linear_api_key: Option<String> = None;

    for (raw_key, raw_value) in vars {
        let Some(key) = raw_key.to_str() else {
            continue;
        };
        let Some(value) = raw_value.to_str() else {
            continue;
        };
        if value.trim().is_empty() {
            continue;
        }

        if let Some(suffix) = strip_ascii_prefix(key, "LINEAR_")
            && suffix.eq_ignore_ascii_case("API_KEY")
        {
            linear_api_key = Some(value.to_string());
            continue;
        }

        for spec in CONFIG_KEYS {
            if let Some(suffix) = strip_ascii_prefix(key, spec.env_prefix)
                && suffix.eq_ignore_ascii_case(spec.env_suffix)
            {
                if spec.env_prefix == "TRACKER_" {
                    if spec.key == "email" {
                        tracker_email = Some(value.to_string());
                    }
                    root.insert(spec.key.to_string(), toml::Value::String(value.to_string()));
                } else {
                    if spec.key == "jira.email" {
                        has_jira_email_env = true;
                    } else if spec.key == "linear.token" {
                        has_linear_token_env = true;
                    }
                    backend_overrides.push((spec.key, value.to_string()));
                }
                break;
            }
        }
    }

    // Preserve TRACKER_EMAIL precedence over file `[jira].email` without
    // falsely creating a `[jira]` section when none exists.
    if let Some(email) = tracker_email
        && !has_jira_email_env
        && root
            .get("jira")
            .and_then(toml::Value::as_table)
            .is_some_and(|t| t.contains_key("email"))
    {
        insert_dotted_string(root, "jira.email", email);
    }

    if !has_linear_token_env && let Some(api_key) = linear_api_key {
        backend_overrides.push(("linear.token", api_key));
    }

    for (dotted, value) in backend_overrides {
        insert_dotted_string(root, dotted, value);
    }
}

fn merge_toml_tables(dst: &mut toml::Table, src: toml::Table) {
    for (k, v) in src {
        match (dst.get_mut(&k), v) {
            (Some(toml::Value::Table(dst_sub)), toml::Value::Table(src_sub)) => {
                merge_toml_tables(dst_sub, src_sub);
            }
            (_, v) => {
                dst.insert(k, v);
            }
        }
    }
}

fn insert_dotted_string(root: &mut toml::Table, dotted_key: &str, value: String) {
    let mut parts = dotted_key.split('.').peekable();
    let mut current = root;
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            current.insert(part.to_string(), toml::Value::String(value));
            return;
        }
        let entry = current
            .entry(part.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !entry.is_table() {
            *entry = toml::Value::Table(toml::Table::new());
        }
        current = entry.as_table_mut().expect("ensured table");
    }
}

impl Config {
    pub fn load(config_path: Option<PathBuf>, backend: Backend) -> Result<Self> {
        Ok(Self::load_raw(config_path)?.for_backend(backend))
    }

    pub fn for_backend(mut self, backend: Backend) -> Self {
        self.apply_backend_config(backend);
        self
    }

    pub fn load_raw(config_path: Option<PathBuf>) -> Result<Self> {
        let explicit_path = config_path.as_deref();
        if let Some(path) = explicit_path
            && !path.exists()
        {
            return Err(anyhow!("Config file not found: {}", path.display()));
        }
        Self::load_layers(&config_paths(explicit_path))
    }

    pub fn load_without_project_file(backend: Backend) -> Result<Self> {
        let paths: Vec<PathBuf> = global_config_path().into_iter().collect();
        Ok(Self::load_layers(&paths)?.for_backend(backend))
    }

    fn load_layers(paths: &[PathBuf]) -> Result<Self> {
        let mut root = toml::Table::new();
        for path in paths {
            if path.exists() {
                let table =
                    read_toml_table(path).map_err(|e| anyhow!("Failed to load config: {e}"))?;
                merge_toml_tables(&mut root, table);
            }
        }

        merge_tracker_env_vars(&mut root, std::env::vars_os());

        toml::Value::Table(root)
            .try_into::<Config>()
            .map_err(|e| anyhow!("Failed to load config: {e}"))
    }

    pub fn use_system_certs(&self) -> bool {
        self.system_certs == Some(true)
    }

    pub fn configured_backends(&self) -> Vec<Backend> {
        let mut found = Vec::new();
        if self.youtrack.has_connection_config() {
            found.push(Backend::YouTrack);
        }
        if self.jira.has_connection_config() {
            found.push(Backend::Jira);
        }
        if self.github.has_connection_config() {
            found.push(Backend::GitHub);
        }
        if self.gitlab.has_connection_config() {
            found.push(Backend::GitLab);
        }
        if self.linear.has_connection_config() {
            found.push(Backend::Linear);
        }

        let default = self.get_backend();
        if !found.contains(&default) && (self.url.is_some() || self.token.is_some()) {
            found.push(default);
        }

        Backend::ALL
            .into_iter()
            .filter(|b| found.contains(b))
            .collect()
    }

    fn apply_backend_config(&mut self, backend: Backend) {
        match backend {
            Backend::YouTrack => {
                if let Some(u) = self.youtrack.url.take() {
                    self.url = Some(u);
                }
                if let Some(t) = self.youtrack.token.take() {
                    self.token = Some(t);
                }
            }
            Backend::Jira => {
                if let Some(u) = self.jira.url.take() {
                    self.url = Some(u);
                }
                if let Some(e) = self.jira.email.take() {
                    self.email = Some(e);
                }
                if let Some(t) = self.jira.token.take() {
                    self.token = Some(t);
                }
            }
            Backend::GitHub => {
                if let Some(api_url) = self.github.api_url.take() {
                    self.url = Some(api_url);
                } else {
                    let is_github_url = self
                        .url
                        .as_deref()
                        .is_some_and(|u| u.to_lowercase().contains("github"));
                    if !is_github_url {
                        self.url = Some("https://api.github.com".to_string());
                    }
                }
                if let Some(t) = self.github.token.take() {
                    self.token = Some(t);
                }
            }
            Backend::GitLab => {
                if let Some(u) = self.gitlab.url.take() {
                    self.url = Some(u);
                }
                if let Some(t) = self.gitlab.token.take() {
                    self.token = Some(t);
                }
            }
            Backend::Linear => {
                if let Some(u) = self.linear.url.take() {
                    self.url = Some(u);
                } else {
                    let is_linear_url = self
                        .url
                        .as_deref()
                        .is_some_and(|u| u.to_lowercase().contains("linear"));
                    if !is_linear_url {
                        self.url = None;
                    }
                }
                if let Some(t) = self.linear.token.take() {
                    self.token = Some(t);
                }
                if self.default_project.is_none()
                    && let Some(team) = self.linear.default_team.clone()
                {
                    self.default_project = Some(team);
                }
            }
        }
    }

    pub fn token_endpoint(&self, backend: Backend) -> Option<&str> {
        match backend {
            Backend::Linear => Some(
                self.linear
                    .api_url
                    .as_deref()
                    .unwrap_or(DEFAULT_LINEAR_API_URL),
            ),
            _ => self.url.as_deref(),
        }
    }

    pub fn merge_with_cli(&mut self, cli_url: Option<String>, cli_token: Option<String>) {
        if let Some(url) = cli_url {
            self.url = Some(url);
        }
        if let Some(token) = cli_token {
            self.token = Some(token);
        }
    }

    pub fn validate(&self, backend: Backend) -> Result<()> {
        let backend_name = match backend {
            Backend::YouTrack => "YouTrack",
            Backend::Jira => "Jira",
            Backend::GitHub => "GitHub",
            Backend::GitLab => "GitLab",
            Backend::Linear => "Linear",
        };

        if backend != Backend::Linear && self.url.is_none() {
            return Err(anyhow!(
                "{backend_name} URL not configured. Set via --url, TRACKER_URL env var, or config file. No config file yet? Run 'track init' to create one."
            ));
        }
        if self.token.as_deref().is_none_or(|t| t.trim().is_empty()) {
            if backend == Backend::GitHub {
                return Err(anyhow!(
                    "GitHub token is not configured. Set it with 'track config set github.token <TOKEN>', set GITHUB_TOKEN, or pass --token."
                ));
            }
            return Err(anyhow!(
                "{backend_name} token not configured. Set via --token, TRACKER_TOKEN env var, or config file. No config file yet? Run 'track init' to create one."
            ));
        }
        if backend == Backend::Jira && self.email.is_none() {
            return Err(anyhow!(
                "Jira email not configured. Set via JIRA_EMAIL env var or config file. No config file yet? Run 'track init --backend jira --email you@example.com' to create one."
            ));
        }
        if backend == Backend::GitHub {
            if self.github.owner.is_none() {
                return Err(anyhow!(
                    "GitHub repository is not fully configured: missing github.owner. Set it with 'track config set github.owner <VALUE>' or re-run 'track init --backend github --project owner/repo'."
                ));
            }
            if self.github.repo.is_none() {
                return Err(anyhow!(
                    "GitHub repository is not fully configured: missing github.repo. Set it with 'track config set github.repo <VALUE>' or re-run 'track init --backend github --project owner/repo'."
                ));
            }
        }
        if backend == Backend::GitLab && self.gitlab.project_id.is_none() {
            return Err(anyhow!(
                "GitLab project_id not configured. Set via 'track config set gitlab.project_id <ID>' or GITLAB_PROJECT_ID env var"
            ));
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let toml_string =
            toml::to_string_pretty(self).map_err(|e| anyhow!("Failed to serialize config: {e}"))?;

        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);

        let mut file = options
            .open(path)
            .map_err(|e| save_io_error("open", path, &e))?;
        file.write_all(toml_string.as_bytes())
            .map_err(|e| save_io_error("write", path, &e))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn load_local_track_toml() -> Result<Option<Self>> {
        let path = local_track_config_path()?;
        Self::load_from_path(&path)
    }

    pub fn load_global_track_toml() -> Result<Option<Self>> {
        let path = global_config_path()
            .ok_or_else(|| anyhow!("Could not determine home directory for global config"))?;
        Self::load_from_path(&path)
    }

    pub fn load_from_path(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let content = fs::read_to_string(path)
            .map_err(|e| anyhow!("Failed to read {}: {e}", path.display()))?;
        let config: Config = toml::from_str(&content)
            .map_err(|e| anyhow!("Failed to parse {}: {e}", path.display()))?;
        Ok(Some(config))
    }

    pub fn update_default_project(project_key: &str, explicit_config: Option<&Path>) -> Result<()> {
        let path = match explicit_config {
            Some(p) => p.to_path_buf(),
            None => local_track_config_path()?,
        };
        if let Some(mut config) = Self::load_from_path(&path)? {
            config.default_project = Some(project_key.to_string());
            config.save(&path)?;
            Ok(())
        } else {
            Err(anyhow!(
                "No {} found. Run 'track init' first, or create the file manually.",
                path.display()
            ))
        }
    }

    pub fn update_backend(backend: Backend, explicit_config: Option<&Path>) -> Result<()> {
        let path = match explicit_config {
            Some(p) => p.to_path_buf(),
            None => local_track_config_path()?,
        };
        if let Some(mut config) = Self::load_from_path(&path)? {
            config.backend = Some(backend);
            config.save(&path)?;
            Ok(())
        } else {
            Err(anyhow!(
                "No {} found. Run 'track init' first, or create the file manually.",
                path.display()
            ))
        }
    }

    pub fn get_backend(&self) -> Backend {
        self.backend.unwrap_or_default()
    }
}

fn save_io_error(action: &str, path: &Path, error: &std::io::Error) -> anyhow::Error {
    let cause = match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            let parent = path
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "the directory".to_string());
            format!("permission denied (check write access to '{parent}')")
        }
        _ => error.to_string(),
    };
    anyhow!(
        "Failed to {action} config file at '{}': {cause}",
        path.display()
    )
}

pub fn config_paths(explicit: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path) = explicit {
        paths.push(path.to_path_buf());
        return paths;
    }
    if let Some(path) = global_config_path() {
        paths.push(path);
    }
    if let Some(path) = get_local_track_config_path()
        && !paths.contains(&path)
    {
        paths.push(path);
    }
    paths
}

fn get_local_track_config_path() -> Option<PathBuf> {
    std::env::current_dir()
        .ok()
        .map(|dir| dir.join(".track.toml"))
}

pub fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn home_dir() -> Option<PathBuf> {
    env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty())?;
            let path = std::env::var_os("HOMEPATH").filter(|v| !v.is_empty())?;
            let mut joined = drive;
            joined.push(path);
            Some(PathBuf::from(joined))
        })
        .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
}

pub fn local_track_config_path() -> Result<PathBuf> {
    std::env::current_dir()
        .map(|dir| dir.join(".track.toml"))
        .map_err(|e| anyhow!("Failed to get current directory: {e}"))
}

pub fn global_config_path() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".tracker-cli").join(".track.toml"))
}

pub fn global_config_path_ensure() -> Result<PathBuf> {
    let path = global_config_path()
        .ok_or_else(|| anyhow!("Could not determine home directory for global config"))?;
    if let Some(parent) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(parent)
            .map_err(|e| anyhow!("Failed to create directory {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(path)
}

pub fn is_project_context() -> bool {
    get_local_track_config_path()
        .map(|p| p.exists())
        .unwrap_or(false)
}

pub fn global_cache_dir() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".tracker-cli").join("cache"))
}

pub fn resolve_backend(explicit: Option<&Path>) -> Backend {
    Config::load_raw(explicit.map(Path::to_path_buf))
        .map(|config| config.get_backend())
        .unwrap_or_default()
}

fn optional_bool<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<bool>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BoolOrStrOrInt {
        Bool(bool),
        Int(i64),
        Str(String),
    }

    match Option::<BoolOrStrOrInt>::deserialize(deserializer)? {
        None => Ok(None),
        Some(BoolOrStrOrInt::Bool(b)) => Ok(Some(b)),
        Some(BoolOrStrOrInt::Int(0)) => Ok(Some(false)),
        Some(BoolOrStrOrInt::Int(1)) => Ok(Some(true)),
        Some(BoolOrStrOrInt::Int(n)) => Err(serde::de::Error::custom(format!(
            "invalid boolean integer {n}, expected 0 or 1"
        ))),
        Some(BoolOrStrOrInt::Str(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Ok(Some(true)),
            "false" | "no" | "off" | "0" => Ok(Some(false)),
            _ => Err(serde::de::Error::custom(format!(
                "invalid boolean string '{s}'"
            ))),
        },
    }
}

/// Load the effective `[workflow_pack]` using whole-pack source selection.
pub fn load_workflow_pack(explicit: Option<&Path>) -> Result<WorkflowPackState> {
    let Some((path, source)) = select_workflow_pack_file(explicit)? else {
        return Ok(WorkflowPackState::None);
    };
    if !path.exists() {
        if source == WorkflowPackSource::Explicit {
            return Err(anyhow!("Config file not found: {}", path.display()));
        }
        return Ok(WorkflowPackState::None);
    }

    let table = read_toml_table(&path)?;
    let Some(pack_value) = table.get("workflow_pack") else {
        return Ok(WorkflowPackState::None);
    };

    match parse_workflow_pack_table(pack_value) {
        Ok(pack) => match validate_workflow_pack(&pack) {
            Ok(()) => Ok(WorkflowPackState::Valid(LoadedWorkflowPack {
                source,
                pack,
            })),
            Err(errors) => Ok(WorkflowPackState::Invalid { source, errors }),
        },
        Err(errors) => Ok(WorkflowPackState::Invalid { source, errors }),
    }
}

pub fn require_valid_workflow_pack(explicit: Option<&Path>) -> Result<Option<LoadedWorkflowPack>> {
    match load_workflow_pack(explicit)? {
        WorkflowPackState::None => Ok(None),
        WorkflowPackState::Valid(loaded) => Ok(Some(loaded)),
        WorkflowPackState::Invalid { errors, .. } => Err(crate::errors::CliError::new(
            crate::errors::CliCode::InvalidInput,
            errors.join("\n"),
        )
        .into()),
    }
}

fn select_workflow_pack_file(
    explicit: Option<&Path>,
) -> Result<Option<(PathBuf, WorkflowPackSource)>> {
    if let Some(path) = explicit {
        return Ok(Some((path.to_path_buf(), WorkflowPackSource::Explicit)));
    }
    if let Some(path) = get_local_track_config_path()
        && path.exists()
        && toml_has_workflow_pack(&path)?
    {
        return Ok(Some((path, WorkflowPackSource::Repo)));
    }
    if let Some(path) = global_config_path()
        && path.exists()
        && toml_has_workflow_pack(&path)?
    {
        return Ok(Some((path, WorkflowPackSource::User)));
    }
    Ok(None)
}

fn read_toml_table(path: &Path) -> Result<toml::Table> {
    let content =
        fs::read_to_string(path).map_err(|e| anyhow!("Failed to read {}: {e}", path.display()))?;
    content
        .parse::<toml::Table>()
        .map_err(|e| anyhow!("Failed to parse {}: {e}", path.display()))
}

fn toml_has_workflow_pack(path: &Path) -> Result<bool> {
    Ok(read_toml_table(path)?.contains_key("workflow_pack"))
}

/// Parse a `[workflow_pack]` table, supporting both `v3.0` structured
/// `FilterSpec` (`filter = { ... }` or `query = { ... }`) and raw native query
/// strings (`query = "..."` or `raw = "..."`). Unknown fields are denied.
fn parse_workflow_pack_table(value: &toml::Value) -> Result<WorkflowPack, Vec<String>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictPack {
        name: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        default_project: Option<String>,
        #[serde(default)]
        queries: Vec<StrictQuery>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictQuery {
        name: String,
        description: String,
        #[serde(default)]
        query: Option<toml::Value>,
        #[serde(default)]
        raw: Option<String>,
        #[serde(default)]
        filter: Option<FilterSpec>,
    }

    let strict: StrictPack = value
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| vec![format!("Invalid workflow_pack: {e}")])?;

    let mut errors = Vec::new();
    let mut queries = Vec::with_capacity(strict.queries.len());

    for q in strict.queries {
        let count = usize::from(q.query.is_some())
            + usize::from(q.raw.is_some())
            + usize::from(q.filter.is_some());
        if count == 0 {
            errors.push(format!(
                "query '{}' must specify one of 'query', 'raw', or 'filter'",
                q.name
            ));
            continue;
        }
        if count > 1 {
            errors.push(format!(
                "query '{}' may specify only one of 'query', 'raw', or 'filter'",
                q.name
            ));
            continue;
        }

        if let Some(spec) = q.filter {
            queries.push(WorkflowPackQuery {
                name: q.name,
                description: q.description,
                query: QueryInput::Filter(Box::new(spec)),
                raw_query: None,
            });
        } else if let Some(raw) = q.raw {
            queries.push(WorkflowPackQuery {
                name: q.name,
                description: q.description,
                query: QueryInput::Native {
                    query: raw.clone(),
                    project: None,
                },
                raw_query: Some(raw),
            });
        } else if let Some(val) = q.query {
            match val {
                toml::Value::String(s) => queries.push(WorkflowPackQuery {
                    name: q.name,
                    description: q.description,
                    query: QueryInput::Native {
                        query: s.clone(),
                        project: None,
                    },
                    raw_query: Some(s),
                }),
                toml::Value::Table(_) => {
                    let parsed = val
                        .clone()
                        .try_into::<QueryInput>()
                        .or_else(|_| {
                            val.try_into::<FilterSpec>()
                                .map(|spec| QueryInput::Filter(Box::new(spec)))
                        })
                        .map_err(|e| format!("Invalid query '{}': {e}", q.name));
                    match parsed {
                        Ok(input) => {
                            let raw_query = match &input {
                                QueryInput::Native { query, .. } => Some(query.clone()),
                                QueryInput::Filter(_) => None,
                            };
                            queries.push(WorkflowPackQuery {
                                name: q.name,
                                description: q.description,
                                query: input,
                                raw_query,
                            });
                        }
                        Err(e) => errors.push(e),
                    }
                }
                other => errors.push(format!(
                    "Invalid query '{}': expected string or table, got {}",
                    q.name,
                    other.type_str()
                )),
            }
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(WorkflowPack {
        name: strict.name,
        description: strict.description,
        default_project: strict.default_project,
        queries,
    })
}

fn is_valid_query_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        }
        _ => false,
    }
}

pub fn validate_workflow_pack(pack: &WorkflowPack) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();

    if pack.name.trim().is_empty() {
        errors.push("workflow pack name must be non-empty".to_string());
    }
    if let Some(description) = &pack.description
        && description.trim().is_empty()
    {
        errors.push("workflow pack description must be non-empty when present".to_string());
    }
    if let Some(project) = &pack.default_project
        && project.trim().is_empty()
    {
        errors.push("workflow pack default_project must be non-empty when present".to_string());
    }
    if pack.queries.is_empty() {
        errors.push("workflow_pack.queries must contain at least one query".to_string());
    }

    for (index, query) in pack.queries.iter().enumerate() {
        if pack
            .queries
            .iter()
            .take(index)
            .any(|other| unicode_eq_ignore_case(&other.name, &query.name))
        {
            errors.push(format!(
                "Duplicate query name '{}' in workflow pack (already declared)",
                query.name
            ));
        }
    }

    for query in &pack.queries {
        if query.name.trim().is_empty() {
            errors.push("workflow pack query name must be non-empty".to_string());
        } else if !is_valid_query_name(&query.name) {
            errors.push(format!(
                "Invalid query name '{}': must match ^[a-z][a-z0-9_]*$",
                query.name
            ));
        }
        if query.description.trim().is_empty() {
            errors.push(format!(
                "query '{}' description must be non-empty",
                query.name
            ));
        }
        match &query.query {
            QueryInput::Native { query: raw, .. } if raw.trim().is_empty() => {
                errors.push(format!("query '{}' query must be non-empty", query.name));
            }
            QueryInput::Filter(spec) if spec.is_empty() => {
                errors.push(format!("query '{}' filter must be non-empty", query.name));
            }
            _ => {}
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub fn pack_query_named<'a>(pack: &'a WorkflowPack, name: &str) -> Option<&'a WorkflowPackQuery> {
    pack.queries
        .iter()
        .find(|query| unicode_eq_ignore_case(&query.name, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{AssigneeFilter, StageCategory};

    #[cfg(unix)]
    #[test]
    fn config_save_uses_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("test.toml");
        Config::default().save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn workflow_pack_parses_both_native_and_structured_filter_spec() {
        let value: toml::Value = toml::from_str(
            r#"
name = "Hybrid Pack"
default_project = "DEMO"

[[queries]]
name = "legacy_ready"
description = "Native query"
query = "project: {PROJECT} #Unresolved"

[[queries]]
name = "my_open"
description = "Structured v3 filter"
[queries.filter]
stages_not_in = ["done", "canceled"]
assignee = "me"
"#,
        )
        .unwrap();

        let pack = parse_workflow_pack_table(&value).unwrap();
        validate_workflow_pack(&pack).unwrap();
        assert_eq!(pack.queries.len(), 2);
        assert!(matches!(pack.queries[0].query, QueryInput::Native { .. }));
        match &pack.queries[1].query {
            QueryInput::Filter(spec) => {
                assert_eq!(
                    spec.stages_not_in,
                    vec![StageCategory::Done, StageCategory::Canceled]
                );
                assert_eq!(spec.assignee, Some(AssigneeFilter::Me));
            }
            other => panic!("expected Filter, got {other:?}"),
        }
    }

    #[test]
    fn jira_confluence_config_parses_from_toml() {
        let toml_str = r#"
backend = "jira"
[jira]
url = "https://acme.atlassian.net"
email = "dev@acme.com"
token = "tok"

[jira.confluence]
url = "https://acme.atlassian.net/wiki"
disabled = false
"#;
        let cfg: Config = toml::from_str(toml_str).unwrap();
        let conf = cfg.jira.confluence.as_ref().unwrap();
        assert_eq!(conf.url.as_deref(), Some("https://acme.atlassian.net/wiki"));
        assert_eq!(conf.disabled, Some(false));
    }

    #[test]
    fn merge_tracker_env_vars_handles_utf8_allowlist_email_and_linear_alias() {
        use std::ffi::OsString;

        let mut root: toml::Table = toml::from_str(
            r#"
[jira]
email = "file@acme.com"
"#,
        )
        .unwrap();

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut vars = vec![
            // Multibyte UTF-8 key where byte 8 is mid-char (must not panic).
            (OsString::from("ééééX"), OsString::from("boom")),
            // Unknown TRACKER_* key must not clobber `[github]`.
            (OsString::from("TRACKER_GITHUB"), OsString::from("oops")),
            // Empty / whitespace values are ignored.
            (OsString::from("TRACKER_URL"), OsString::from("   ")),
            // TRACKER_EMAIL overrides file [jira].email.
            (
                OsString::from("TRACKER_EMAIL"),
                OsString::from("env@acme.com"),
            ),
            // LINEAR_API_KEY alias maps to linear.token when LINEAR_TOKEN is unset.
            (
                OsString::from("LINEAR_API_KEY"),
                OsString::from("lin_key_1"),
            ),
        ];
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            vars.push((OsString::from_vec(vec![0xff, 0xfe]), OsString::from("x")));
            vars.push((
                OsString::from("TRACKER_TOKEN"),
                OsString::from_vec(vec![0xff]),
            ));
        }

        merge_tracker_env_vars(&mut root, vars);
        let cfg: Config = toml::Value::Table(root.clone()).try_into().unwrap();
        assert!(cfg.url.is_none());
        assert!(cfg.token.is_none());
        assert_eq!(cfg.linear.token.as_deref(), Some("lin_key_1"));
        assert_eq!(
            cfg.clone().for_backend(Backend::Jira).email.as_deref(),
            Some("env@acme.com")
        );

        // LINEAR_TOKEN takes precedence over LINEAR_API_KEY regardless of order.
        merge_tracker_env_vars(
            &mut root,
            vec![
                (
                    OsString::from("LINEAR_TOKEN"),
                    OsString::from("lin_primary"),
                ),
                (
                    OsString::from("LINEAR_API_KEY"),
                    OsString::from("lin_alias"),
                ),
            ],
        );
        let cfg2: Config = toml::Value::Table(root).try_into().unwrap();
        assert_eq!(cfg2.linear.token.as_deref(), Some("lin_primary"));
    }

    #[test]
    fn validate_rejects_empty_and_blank_tokens() {
        let blank = Config {
            url: Some("https://acme.example".into()),
            token: Some("   ".into()),
            ..Default::default()
        };
        assert!(blank.validate(Backend::YouTrack).is_err());

        let empty = Config {
            url: Some("https://acme.example".into()),
            token: Some(String::new()),
            ..Default::default()
        };
        assert!(empty.validate(Backend::YouTrack).is_err());
    }
}
