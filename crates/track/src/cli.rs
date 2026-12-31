//! Clap CLI definitions for `track-cli` v3.0.
//!
//! All nested subcommand enums and multi-flag leaf variants are boxed so
//! `size_of::<Cli>() <= 256` and `size_of::<Commands>() <= 64`, allowing
//! `src/bin/track.rs` to run directly on the OS main thread without an 8 MiB
//! thread spawn.

use std::path::PathBuf;
use std::str::FromStr;

use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde::{Deserialize, Serialize};

use crate::domain::{PriorityLevel, StageCategory};

/// Default value cap per field in `track prime`.
pub const DEFAULT_PRIME_MAX_VALUES: usize = 12;

fn parse_stage(raw: &str) -> Result<StageCategory, String> {
    StageCategory::from_str(raw)
}

fn parse_priority_level(raw: &str) -> Result<PriorityLevel, String> {
    PriorityLevel::from_str(raw)
}

#[derive(Parser, Debug)]
#[command(name = "track", version, about = "CLI for issue tracking systems")]
pub struct Cli {
    /// Output format (text: compact plain text [default]; jsonl: compact JSON Lines).
    /// TRACK_OUTPUT overrides the default when -o is omitted.
    #[arg(long, short = 'o', value_enum, global = true, default_value_t = CliFormat::Text)]
    pub format: CliFormat,

    /// Comma-separated dotted field paths to keep in -o jsonl output, e.g.
    /// key,title,priority,attributes.Components.value (quote names holding '.' or ',')
    #[arg(long, global = true, value_name = "PATHS")]
    pub select: Option<String>,

    /// Verbose output (shows detailed changes and additional context)
    #[arg(long, short = 'v', global = true)]
    pub verbose: bool,

    /// Backend to use (youtrack, jira, github, gitlab, linear). Defaults to config or youtrack.
    #[arg(long, short = 'b', value_enum, global = true, env = "TRACKER_BACKEND")]
    pub backend: Option<Backend>,

    /// Path to a TOML config file
    #[arg(long, env = "TRACKER_CONFIG", global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Tracker instance URL (overrides config file)
    #[arg(long, env = "TRACKER_URL", global = true)]
    pub url: Option<String>,

    /// API token (overrides config file)
    #[arg(long, env = "TRACKER_TOKEN", global = true)]
    pub token: Option<String>,

    /// Answer project lookups from the tracker instead of the local cache
    #[arg(
        long,
        global = true,
        env = "TRACK_NO_CACHE",
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub no_cache: bool,

    /// How errors are written to stderr (json: one object on one line).
    /// TRACK_ERROR_FORMAT sets the default.
    #[arg(long, value_enum, global = true, default_value_t = crate::errors::ErrorFormat::Text, value_name = "FORMAT")]
    pub error_format: crate::errors::ErrorFormat,

    #[command(subcommand)]
    pub command: Commands,
}

/// Supported tracker backends.
#[derive(ValueEnum, Clone, Debug, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// YouTrack issue tracker
    #[default]
    #[value(name = "youtrack", alias = "yt")]
    YouTrack,
    /// Jira issue tracker
    #[value(name = "jira", alias = "j")]
    Jira,
    /// GitHub Issues & Wiki
    #[value(name = "github", alias = "gh")]
    GitHub,
    /// GitLab Issues & Wiki
    #[value(name = "gitlab", alias = "gl")]
    GitLab,
    /// Linear issue tracker
    #[value(name = "linear", alias = "lin")]
    Linear,
}

impl Backend {
    pub const ALL: [Backend; 5] = [
        Backend::YouTrack,
        Backend::Jira,
        Backend::GitHub,
        Backend::GitLab,
        Backend::Linear,
    ];

    pub fn parse_name(name: &str) -> Result<Self, String> {
        <Self as ValueEnum>::from_str(name, false).map_err(|_| {
            format!(
                "unknown backend '{name}': expected one of {}",
                Self::spellings()
            )
        })
    }

    pub fn spellings() -> String {
        Self::ALL
            .iter()
            .filter_map(|b| b.to_possible_value())
            .map(|value| {
                let mut names = value.get_name_and_aliases();
                let name = names.next().unwrap_or_default();
                let aliases: Vec<&str> = names.collect();
                if aliases.is_empty() {
                    name.to_string()
                } else {
                    format!("{name} ({})", aliases.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl<'de> Deserialize<'de> for Backend {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Self::parse_name(&name).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Backend::YouTrack => f.write_str("youtrack"),
            Backend::Jira => f.write_str("jira"),
            Backend::GitHub => f.write_str("github"),
            Backend::GitLab => f.write_str("gitlab"),
            Backend::Linear => f.write_str("linear"),
        }
    }
}

/// CLI output format. Maps directly onto [`crate::output::RenderMode`].
#[derive(ValueEnum, Clone, Debug, Copy, Default, PartialEq, Eq)]
pub enum CliFormat {
    /// Compact plain text (default; also: TRACK_OUTPUT=text)
    #[default]
    Text,
    /// Compact JSON Lines: one JSON object per line (also: TRACK_OUTPUT=jsonl)
    Jsonl,
}

impl CliFormat {
    pub const fn render_mode(self) -> crate::output::RenderMode {
        match self {
            Self::Text => crate::output::RenderMode::Text,
            Self::Jsonl => crate::output::RenderMode::Jsonl,
        }
    }
}

impl std::fmt::Display for CliFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text => f.write_str("text"),
            Self::Jsonl => f.write_str("jsonl"),
        }
    }
}

/// Pre-write schema validation flags shared by `issue create`, `issue update`, and `apply`.
#[derive(Args, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValidationArgs {
    /// Strict validation: every field and value must match the project schema;
    /// failing to fetch the schema is an error.
    #[arg(long, conflicts_with = "no_validate")]
    pub validate: bool,
    /// Skip pre-write field validation and send fields as given.
    #[arg(long)]
    pub no_validate: bool,
}

// ============================================================================
// Boxed Top-Level Leaf Arg Structs
// ============================================================================

#[derive(Args, Debug, Clone)]
pub struct DoctorArgs {
    /// Audit every backend configured in .track.toml / global config / env
    #[arg(long)]
    pub all_backends: bool,
    /// Project to use for project-scoped checks (defaults to configured default project)
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Run write-capability validation (local schema validation only; never mutates remote trackers)
    #[arg(
        long,
        value_name = "MODE",
        num_args = 0..=1,
        default_missing_value = "dry-run",
        value_parser = ["dry-run"],
    )]
    pub write_check: Option<String>,
    /// Exit non-zero if any check failed (degraded checks still exit 0)
    #[arg(long)]
    pub strict: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ContextArgs {
    /// Specific project to focus context on
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Force refresh from API (ignore cached data)
    #[arg(long)]
    pub refresh: bool,
    /// Include unresolved issues in context
    #[arg(long)]
    pub include_issues: bool,
    /// Maximum issues to include when using --include-issues (default: 10)
    #[arg(long, default_value_t = 10)]
    pub issue_limit: usize,
}

#[derive(Args, Debug, Clone)]
pub struct PrimeArgs {
    /// Project to brief on (defaults to configured default project)
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Session-hook mode for the named agent (`--hook` alone means `--hook=claude`)
    #[arg(
        long,
        value_enum,
        value_name = "AGENT",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "claude"
    )]
    pub hook: Option<HookAgent>,
    /// Values listed per field before the rest is summarised
    #[arg(long, default_value_t = DEFAULT_PRIME_MAX_VALUES, value_name = "N")]
    pub max_values: usize,
}

#[derive(Args, Debug, Clone)]
pub struct ApplyArgs {
    /// Path to a v3 JSON declarative plan, or "-" to read from stdin
    pub plan: PathBuf,
    /// Parse, resolve, validate, and dedupe-check without mutating
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub validation: ValidationArgs,
    /// Explicit JSON resume journal path
    #[arg(long, value_name = "PATH")]
    pub resume: Option<PathBuf>,
    /// Allow real delete_item operations
    #[arg(long)]
    pub allow_delete: bool,
}

#[derive(Args, Debug, Clone)]
pub struct InitArgs {
    /// Tracker URL
    #[arg(long, required_unless_present = "skills")]
    pub url: Option<String>,
    /// API token for the selected backend
    #[arg(long, required_unless_present = "skills")]
    pub token: Option<String>,
    /// Project key (GitHub: owner/repo; GitLab: project ID/path; Linear: team key/name/id)
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Backend to use (defaults to youtrack)
    #[arg(long, short = 'b', value_enum, default_value_t = Backend::YouTrack)]
    pub backend: Backend,
    /// Email for Jira authentication
    #[arg(long, short = 'e')]
    pub email: Option<String>,
    /// Install agent skill files globally for coding agents
    #[arg(long)]
    pub skills: bool,
    /// Create config at global level (~/.tracker-cli/.track.toml) instead of local
    #[arg(long, short = 'g')]
    pub global: bool,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Issue operations
    #[command(visible_alias = "i")]
    Issue {
        #[command(subcommand)]
        action: Box<IssueCommands>,
    },
    /// Project operations
    #[command(visible_alias = "p")]
    Project {
        #[command(subcommand)]
        action: Box<ProjectCommands>,
    },
    /// Label / tag operations
    #[command(visible_alias = "t", visible_alias = "labels")]
    Tags {
        #[command(subcommand)]
        action: Box<TagCommands>,
    },
    /// Cache operations for offline context
    Cache {
        #[command(subcommand)]
        action: Box<CacheCommands>,
    },
    /// Local configuration (default project, backend, trust, etc.)
    #[command(visible_alias = "cfg")]
    Config {
        #[command(subcommand)]
        action: Box<ConfigCommands>,
    },
    /// Knowledge base article / wiki document operations
    #[command(visible_alias = "wiki", visible_alias = "a", visible_alias = "doc")]
    Article {
        #[command(subcommand)]
        action: Box<ArticleCommands>,
    },
    /// Custom field admin operations (YouTrack only)
    Field {
        #[command(subcommand)]
        action: Box<FieldCommands>,
    },
    /// Bundle admin operations (YouTrack only)
    Bundle {
        #[command(subcommand)]
        action: Box<BundleCommands>,
    },
    /// Audit what each configured backend can actually do (capability checks)
    Doctor(Box<DoctorArgs>),
    /// Workflow pack operations (list, show, and validate local query packs)
    Workflow {
        #[command(subcommand)]
        action: Box<WorkflowCommands>,
    },
    /// Aggregate context for AI assistants (projects, fields, users, queries)
    #[command(visible_alias = "ctx")]
    Context(Box<ContextArgs>),
    /// Print a compact offline briefing for AI agents
    Prime(Box<PrimeArgs>),
    /// Execute a v3 JSON declarative plan against the selected backend
    Apply(Box<ApplyArgs>),
    /// Generate shell completions
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
    /// Set up AI coding agents: skill files, session hook, project instructions
    Agent {
        #[command(subcommand)]
        action: Box<AgentCommands>,
    },
    /// Print a reference topic (backend query syntax, JSON shapes, error codes, ...)
    Guide {
        /// Topic to print, e.g. jira, github, json, output
        topic: Option<String>,
    },
    /// Initialize a .track.toml config file
    Init(Box<InitArgs>),
    /// Open an issue or the tracker dashboard in your browser
    Open {
        /// Issue key to open (e.g., PROJ-123). If omitted, opens the dashboard.
        id: Option<String>,
    },
    /// Shortcut: Get issue by key (same as 'track issue get')
    #[command(external_subcommand)]
    External(Vec<String>),
}

fn global_options_note(globals: &[clap::Arg]) -> String {
    let flags: Vec<String> = globals
        .iter()
        .filter_map(|arg| {
            arg.get_short()
                .map(|short| format!("-{short}"))
                .or_else(|| arg.get_long().map(|long| format!("--{long}")))
        })
        .collect();
    format!("Global options ({}): see 'track --help'", flags.join(", "))
}

fn hide_globals_in_subcommands(
    command: clap::Command,
    globals: &[clap::Arg],
    note: &str,
) -> clap::Command {
    let names: Vec<String> = command
        .get_subcommands()
        .map(|sub| sub.get_name().to_string())
        .collect();
    names.into_iter().fold(command, |command, name| {
        command.mut_subcommand(name, |sub| {
            let own: Vec<clap::Id> = sub
                .get_arguments()
                .map(|arg| arg.get_id().clone())
                .collect();
            let hidden = globals
                .iter()
                .filter(|arg| !own.contains(arg.get_id()))
                .cloned()
                .map(|arg| arg.hide(true));
            let sub = sub.args(hidden).after_help(note.to_string());
            hide_globals_in_subcommands(sub, globals, note)
        })
    })
}

impl Cli {
    pub fn parsing_command() -> clap::Command {
        let command = Cli::command();
        let globals: Vec<clap::Arg> = command
            .get_arguments()
            .filter(|arg| arg.is_global_set())
            .cloned()
            .collect();
        let note = global_options_note(&globals);
        hide_globals_in_subcommands(command, &globals, &note)
    }

    pub fn try_parse_args() -> Result<(Self, clap::ArgMatches), clap::Error> {
        let matches = match Cli::command().try_get_matches() {
            Ok(m) => m,
            Err(e)
                if matches!(
                    e.kind(),
                    clap::error::ErrorKind::DisplayHelp
                        | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                ) =>
            {
                return Err(Self::parsing_command().try_get_matches().unwrap_err());
            }
            Err(e) => return Err(e),
        };
        let cli = <Self as clap::FromArgMatches>::from_arg_matches(&matches)?;
        Ok((cli, matches))
    }

    pub fn generate_completions(shell: Shell) {
        let mut cmd = Cli::command();
        clap_complete::generate(shell, &mut cmd, "track", &mut std::io::stdout());
    }
}

/// An agent whose session-start hook `track prime --hook` can answer.
#[derive(ValueEnum, Clone, Debug, Copy, PartialEq, Eq)]
pub enum HookAgent {
    Orek,
    Claude,
    Codex,
    Cursor,
    Antigravity,
    Gemini,
}

impl std::fmt::Display for HookAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            self.to_possible_value()
                .expect("HookAgent has no skipped variants")
                .get_name(),
        )
    }
}

/// A coding agent `track agent install` can set up.
#[derive(ValueEnum, Clone, Debug, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgentTool {
    Orek,
    Claude,
    Codex,
    Cursor,
    Antigravity,
    Gemini,
    Copilot,
}

/// Where agent setup is written.
#[derive(ValueEnum, Clone, Debug, Copy, Default, PartialEq, Eq)]
pub enum AgentScope {
    #[default]
    User,
    Project,
}

#[derive(Subcommand, Debug)]
pub enum AgentCommands {
    /// Set up coding agents: skill, session-start hook, instructions
    Install {
        #[arg(long, value_enum, default_value_t = AgentScope::User)]
        scope: AgentScope,
        #[arg(long, value_enum, value_delimiter = ',', value_name = "TOOLS")]
        tools: Vec<AgentTool>,
        #[arg(long, conflicts_with = "hooks_only")]
        skills_only: bool,
        #[arg(long)]
        hooks_only: bool,
    },
    /// Remove what `agent install` wrote
    Uninstall {
        #[arg(long, value_enum, default_value_t = AgentScope::User)]
        scope: AgentScope,
        #[arg(long, value_enum, value_delimiter = ',', value_name = "TOOLS")]
        tools: Vec<AgentTool>,
    },
    /// Show what is installed for you and for the current directory
    Status,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommands {
    /// Set a configuration value
    Set {
        key: String,
        value: String,
        #[arg(long, short = 'g')]
        global: bool,
    },
    /// Get a configuration value
    Get { key: String },
    /// Set the default project for issue commands
    #[command(visible_alias = "proj")]
    Project { id: String },
    /// Set the default backend
    Backend {
        #[arg(value_enum)]
        backend: Backend,
    },
    /// Show configuration from all sources with origin markers
    Show,
    /// List all available configuration keys
    Keys,
    /// Clear configuration (remove default project and backend)
    Clear {
        #[arg(long, short = 'g')]
        global: bool,
    },
    /// Show config file paths
    Path,
    /// Test connection to the tracker
    Test,
    /// Allow this directory's .track.toml to send your own token to its URL
    Trust,
    /// Revoke every `config trust` for this directory's .track.toml
    Untrust,
}

#[derive(Subcommand, Debug)]
pub enum WorkflowCommands {
    /// List effective pack queries, server templates, and built-ins
    List,
    /// Show the selected workflow pack, source, and queries
    Show,
    /// Validate the selected workflow pack (offline)
    Validate,
}

#[derive(Subcommand, Debug)]
pub enum CacheCommands {
    /// Refresh the local cache with current tracker data
    Refresh {
        #[arg(long, value_name = "DURATION")]
        if_stale: Option<String>,
    },
    /// Show cache freshness status
    Status,
    /// Show cached context
    Show,
    /// Show cache directory path
    Path,
}

// ============================================================================
// Boxed Issue Leaf Arg Structs
// ============================================================================

#[derive(Args, Debug, Clone)]
pub struct IssueCreateArgs {
    /// Project key (uses default project if omitted)
    #[arg(long, short = 'p', conflicts_with = "json")]
    pub project: Option<String>,
    /// Work item title (alias: --summary / -s)
    #[arg(
        long,
        short = 's',
        visible_alias = "summary",
        required_unless_present = "json",
        conflicts_with = "json"
    )]
    pub title: Option<String>,
    /// Markdown body (alias: --description / -d)
    #[arg(
        long,
        short = 'd',
        visible_alias = "description",
        conflicts_with = "json",
        allow_hyphen_values = true
    )]
    pub body: Option<String>,
    /// Read body text from a file ("-" for stdin)
    #[arg(long, value_name = "PATH", conflicts_with_all = ["body", "json"])]
    pub body_file: Option<PathBuf>,
    /// Work item kind / type (e.g. "Bug", "Task", "Epic")
    #[arg(long, alias = "type", conflicts_with = "json")]
    pub kind: Option<String>,
    /// Milestone / cycle / sprint name
    #[arg(long, conflicts_with = "json")]
    pub milestone: Option<String>,
    /// Initial workflow status name (alias: --state)
    #[arg(long, visible_alias = "state", conflicts_with_all = ["stage", "json"])]
    pub status: Option<String>,
    /// Initial canonical workflow stage (triage, todo, in_progress, blocked, review, done, canceled)
    #[arg(long, value_parser = parse_stage, conflicts_with_all = ["status", "json"])]
    pub stage: Option<StageCategory>,
    /// Priority name (e.g., "Major", "High")
    #[arg(long, conflicts_with = "json")]
    pub priority: Option<String>,
    /// Assignee handle (repeatable)
    #[arg(long = "assignee", conflicts_with = "json")]
    pub assignees: Vec<String>,
    /// Label / tag name (repeatable; alias: --tag / -t)
    #[arg(
        long = "label",
        short = 't',
        visible_alias = "tag",
        conflicts_with = "json"
    )]
    pub labels: Vec<String>,
    /// Parent work item key (e.g., PROJ-123)
    #[arg(long, alias = "parent-key", conflicts_with = "json")]
    pub parent: Option<String>,
    /// Custom attribute value (format: FIELD=VALUE, repeatable)
    #[arg(
        long = "field",
        short = 'f',
        value_name = "FIELD=VALUE",
        conflicts_with = "json"
    )]
    pub fields: Vec<String>,
    #[command(flatten)]
    pub validation: ValidationArgs,
    /// Validate only, do not create the work item
    #[arg(long, conflicts_with = "no_validate")]
    pub dry_run: bool,
    /// Raw v3 JSON CreateWorkItem payload
    #[arg(
        long,
        conflicts_with_all = [
            "project", "title", "body", "body_file", "kind", "milestone",
            "status", "stage", "priority", "assignees", "labels", "parent",
            "fields", "validate", "no_validate", "dry_run"
        ],
        value_name = "JSON"
    )]
    pub json: Option<String>,
}

#[derive(Args, Debug, Clone)]
#[command(group(
    ArgGroup::new("update_fields")
        .args([
            "title", "body", "append_body", "body_file", "kind", "milestone",
            "status", "stage", "priority", "assignees", "labels", "add_labels",
            "remove_labels", "parent", "fields", "json"
        ])
        .required(true)
        .multiple(true)
))]
pub struct IssueUpdateArgs {
    /// Work item key(s) — comma-separated for batch updates
    #[arg(value_delimiter = ',', required = true)]
    pub ids: Vec<String>,
    /// New title (alias: --summary / -s)
    #[arg(long, short = 's', visible_alias = "summary", conflicts_with = "json")]
    pub title: Option<String>,
    /// Replacement Markdown body (alias: --description / -d)
    #[arg(
        long,
        short = 'd',
        visible_alias = "description",
        conflicts_with_all = ["append_body", "body_file", "json"],
        allow_hyphen_values = true
    )]
    pub body: Option<String>,
    /// Append Markdown to the existing body losslessly
    #[arg(
        long,
        conflicts_with_all = ["body", "body_file", "json"],
        allow_hyphen_values = true
    )]
    pub append_body: Option<String>,
    /// Read replacement body text from a file ("-" for stdin)
    #[arg(long, value_name = "PATH", conflicts_with_all = ["body", "append_body", "json"])]
    pub body_file: Option<PathBuf>,
    /// Work item kind / type (pass "" to clear)
    #[arg(long, alias = "type", conflicts_with = "json")]
    pub kind: Option<String>,
    /// Milestone / cycle / sprint (pass "" to clear)
    #[arg(long, conflicts_with = "json")]
    pub milestone: Option<String>,
    /// Transition to workflow status name (alias: --state)
    #[arg(long, visible_alias = "state", conflicts_with_all = ["stage", "json"])]
    pub status: Option<String>,
    /// Transition to canonical workflow stage
    #[arg(long, value_parser = parse_stage, conflicts_with_all = ["status", "json"])]
    pub stage: Option<StageCategory>,
    /// Priority name (pass "" to clear)
    #[arg(long, conflicts_with = "json")]
    pub priority: Option<String>,
    /// Assignee handle (repeatable; pass "" or "0" to clear)
    #[arg(long = "assignee", conflicts_with = "json")]
    pub assignees: Vec<String>,
    /// Replace all labels / tags (repeatable; alias: --tag / -t)
    #[arg(
        long = "label",
        short = 't',
        visible_alias = "tag",
        conflicts_with_all = ["add_labels", "remove_labels", "json"]
    )]
    pub labels: Vec<String>,
    /// Add label(s) incrementally without removing existing labels
    #[arg(long = "add-label", alias = "add-tag", conflicts_with_all = ["labels", "json"])]
    pub add_labels: Vec<String>,
    /// Remove label(s) incrementally
    #[arg(long = "remove-label", alias = "remove-tag", conflicts_with_all = ["labels", "json"])]
    pub remove_labels: Vec<String>,
    /// Parent work item key (pass "" to clear)
    #[arg(long, alias = "parent-key", conflicts_with = "json")]
    pub parent: Option<String>,
    /// Custom attribute update (FIELD=VALUE, or FIELD= to clear; repeatable)
    #[arg(
        long = "field",
        short = 'f',
        value_name = "FIELD=VALUE",
        conflicts_with = "json"
    )]
    pub fields: Vec<String>,
    /// Expected version / ETag for optimistic concurrency checks
    #[arg(long, conflicts_with = "json")]
    pub expected_version: Option<String>,
    #[command(flatten)]
    pub validation: ValidationArgs,
    /// Validate only, do not mutate the work item
    #[arg(long, conflicts_with = "no_validate")]
    pub dry_run: bool,
    /// Raw v3 JSON WorkItemPatch payload
    #[arg(
        long,
        conflicts_with_all = [
            "title", "body", "append_body", "body_file", "kind", "milestone",
            "status", "stage", "priority", "assignees", "labels", "add_labels",
            "remove_labels", "parent", "fields", "expected_version",
            "validate", "no_validate", "dry_run"
        ],
        value_name = "JSON"
    )]
    pub json: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct IssueSearchArgs {
    /// Backend-native search query (omit when using -T/--template or structured filter flags)
    pub query: Option<String>,
    /// Named query template (workflow pack, server template, or built-in)
    #[arg(long, short = 'T', conflicts_with = "query")]
    pub template: Option<String>,
    /// Project key filter / template substitution
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Filter by canonical stage(s), comma-separated
    #[arg(long, value_delimiter = ',', value_parser = parse_stage)]
    pub stage: Vec<StageCategory>,
    /// Filter by backend status name(s), comma-separated (alias: --state)
    #[arg(long, visible_alias = "state", value_delimiter = ',')]
    pub status: Vec<String>,
    /// Filter by priority level(s) (urgent, high, normal, low, none)
    #[arg(long, value_delimiter = ',', value_parser = parse_priority_level)]
    pub priority: Vec<PriorityLevel>,
    /// Filter by work item kind(s)
    #[arg(long, value_delimiter = ',')]
    pub kind: Vec<String>,
    /// Filter by assignee ("me", "unassigned", or handle)
    #[arg(long)]
    pub assignee: Option<String>,
    /// Filter by label(s) (all must match; alias: --tag)
    #[arg(long = "label", visible_alias = "tag")]
    pub labels: Vec<String>,
    /// Filter by milestone / cycle / sprint
    #[arg(long)]
    pub milestone: Option<String>,
    /// Full-text search term (structured filter mode)
    #[arg(long)]
    pub text: Option<String>,
    /// Maximum number of results
    #[arg(long, default_value_t = 20, conflicts_with = "all")]
    pub limit: usize,
    /// Number of results to skip
    #[arg(long, default_value_t = 0, conflicts_with_all = ["all", "cursor"])]
    pub skip: usize,
    /// Opaque pagination cursor from a previous search page
    #[arg(long, conflicts_with_all = ["all", "skip"])]
    pub cursor: Option<String>,
    /// Fetch all results (paginate automatically up to TRACK_MAX_RESULTS)
    #[arg(long)]
    pub all: bool,
}

impl IssueSearchArgs {
    pub fn has_structured_filters(&self) -> bool {
        !self.stage.is_empty()
            || !self.status.is_empty()
            || !self.priority.is_empty()
            || !self.kind.is_empty()
            || self.assignee.is_some()
            || !self.labels.is_empty()
            || self.milestone.is_some()
            || self.text.is_some()
    }
}

impl From<&IssueSearchArgs> for crate::domain::FilterSpec {
    fn from(args: &IssueSearchArgs) -> Self {
        use crate::domain::AssigneeFilter;
        let assignee = args.assignee.as_deref().map(|a| {
            if a.eq_ignore_ascii_case("me") {
                AssigneeFilter::Me
            } else if a.eq_ignore_ascii_case("unassigned") || a.eq_ignore_ascii_case("none") {
                AssigneeFilter::Unassigned
            } else {
                AssigneeFilter::User(a.to_string())
            }
        });
        Self {
            project: args.project.clone(),
            stages_in: args.stage.clone(),
            statuses_in: args.status.clone(),
            priorities_in: args.priority.clone(),
            kinds_in: args.kind.clone(),
            assignee,
            labels_all: args.labels.clone(),
            milestone: args.milestone.clone(),
            text: args.text.clone(),
            ..Default::default()
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct IssueInspectArgs {
    /// Work item key(s) — comma-separated
    #[arg(value_delimiter = ',', conflicts_with_all = ["query", "template"])]
    pub ids: Vec<String>,
    /// Read work item keys from a file, one per line ("-" for stdin)
    #[arg(long = "ids", value_name = "PATH", conflicts_with_all = ["query", "template"])]
    pub ids_file: Option<PathBuf>,
    /// Search query to select items
    #[arg(long, short = 'q', conflicts_with = "template")]
    pub query: Option<String>,
    /// Named query template
    #[arg(long, short = 'T')]
    pub template: Option<String>,
    /// Project key for template/filter scoping
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Maximum number of results (default: 20; query mode only)
    #[arg(long, conflicts_with = "all")]
    pub limit: Option<usize>,
    /// Number of results to skip (query mode only)
    #[arg(long, conflicts_with_all = ["all", "cursor"])]
    pub skip: Option<usize>,
    /// Pagination cursor (query mode only)
    #[arg(long, conflicts_with_all = ["all", "skip"])]
    pub cursor: Option<String>,
    /// Fetch all query results
    #[arg(long)]
    pub all: bool,
    /// Context to include: comments, links, subtasks, history, all
    #[arg(
        long = "include",
        short = 'I',
        value_delimiter = ',',
        value_name = "KIND"
    )]
    pub include: Vec<String>,
    /// Exit non-zero if any item fails to inspect
    #[arg(long)]
    pub strict: bool,
}

#[derive(Args, Debug, Clone)]
pub struct IssueAttachArgs {
    /// Work item key
    pub id: String,
    /// File path(s) to upload
    #[arg(required = true, value_name = "PATH")]
    pub paths: Vec<PathBuf>,
    /// Override uploaded filename (only valid with one file)
    #[arg(long)]
    pub name: Option<String>,
    /// Override uploaded MIME type (only valid with one file)
    #[arg(long = "mime-type")]
    pub mime_type: Option<String>,
    /// Attachment comment, where supported
    #[arg(long)]
    pub comment: Option<String>,
    /// Suppress notifications where supported
    #[arg(long)]
    pub silent: bool,
}

#[derive(Args, Debug, Clone)]
pub struct IssueCommentArgs {
    /// Work item key
    pub id: String,
    /// Comment text
    #[arg(
        short = 'm',
        long = "message",
        required_unless_present = "body_file",
        allow_hyphen_values = true
    )]
    pub text: Option<String>,
    /// Read comment text from a file ("-" for stdin)
    #[arg(long, value_name = "PATH", conflicts_with = "text")]
    pub body_file: Option<PathBuf>,
    /// File path(s) to attach to this comment
    #[arg(long = "attach", value_name = "PATH")]
    pub attach: Vec<PathBuf>,
    /// Override uploaded filename (only valid with one attached file)
    #[arg(long)]
    pub name: Option<String>,
    /// Override uploaded MIME type (only valid with one attached file)
    #[arg(long = "mime-type")]
    pub mime_type: Option<String>,
    /// Suppress notifications where supported
    #[arg(long)]
    pub silent: bool,
}

#[derive(Subcommand, Debug)]
pub enum IssueCommands {
    /// Get work item by key
    #[command(visible_alias = "g")]
    Get {
        id: String,
        /// Show full context (relations and comments)
        #[arg(long)]
        full: bool,
    },
    /// Create new work item
    #[command(visible_alias = "new", visible_alias = "c")]
    Create(Box<IssueCreateArgs>),
    /// Update existing work item(s)
    #[command(visible_alias = "u")]
    Update(Box<IssueUpdateArgs>),
    /// Search work items
    #[command(visible_alias = "s", visible_alias = "find")]
    Search(Box<IssueSearchArgs>),
    /// Inspect many work items at once with per-item success/failure results
    #[command(visible_alias = "ix")]
    Inspect(Box<IssueInspectArgs>),
    /// Delete work item(s) by key
    #[command(visible_alias = "rm", visible_alias = "del")]
    Delete {
        #[arg(value_delimiter = ',', required = true)]
        ids: Vec<String>,
    },
    /// List attachments on a work item
    Attachments { id: String },
    /// Upload attachment(s) to a work item
    Attach(Box<IssueAttachArgs>),
    /// Add a comment to a work item
    #[command(visible_alias = "cmt")]
    Comment(Box<IssueCommentArgs>),
    /// List comments on a work item
    Comments {
        id: String,
        #[arg(long, default_value_t = 10, conflicts_with = "all")]
        limit: usize,
        #[arg(long, conflicts_with = "all")]
        cursor: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Show a work item's change history
    #[command(visible_alias = "hist")]
    History {
        id: String,
        /// Only show changes to this field (canonical name, e.g. "status")
        #[arg(long)]
        field: Option<String>,
        /// Only show changes within this window (e.g. 1d, 24h, 2w, 30m)
        #[arg(long)]
        since: Option<String>,
    },
    /// Link two work items together
    Link {
        source: String,
        target: String,
        /// Use blocks if SOURCE blocks TARGET or blocked_by if TARGET blocks SOURCE.
        ///
        /// Other kinds include relates_to, duplicates, duplicated_by, parent_of,
        /// child_of and custom names where supported.
        ///
        /// On YouTrack and Linear, depends means blocked_by and required means blocks.
        /// On Jira and GitLab, depends means blocks and required means blocked_by.
        /// The alias required-for follows required. Use subtask-of for child_of or
        /// parent-of for parent_of. GitHub supports only these hierarchy links.
        #[arg(long = "type", short = 't', default_value = "relates_to")]
        link_type: String,
    },
    /// Remove a relation between work items
    #[command(visible_alias = "ul")]
    Unlink { source: String, link_id: String },
    /// Start work on item(s) (transition to in_progress stage or named status)
    Start {
        #[arg(value_delimiter = ',', required = true)]
        ids: Vec<String>,
        /// YouTrack state field or Jira/Linear/GitHub/GitLab Status (defaults to the primary workflow field)
        #[arg(long)]
        field: Option<String>,
        /// Explicit workflow status name (defaults to project schema's default InProgress status)
        #[arg(long, visible_alias = "state")]
        status: Option<String>,
    },
    /// Complete work item(s) (transition to done stage or named status)
    #[command(visible_alias = "done", visible_alias = "resolve")]
    Complete {
        #[arg(value_delimiter = ',', required = true)]
        ids: Vec<String>,
        /// YouTrack state field or Jira/Linear/GitHub/GitLab Status (defaults to the primary workflow field)
        #[arg(long)]
        field: Option<String>,
        /// Explicit workflow status name (defaults to project schema's default Done status)
        #[arg(long, visible_alias = "state")]
        status: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ProjectCommands {
    /// List all projects
    #[command(visible_alias = "ls")]
    List,
    /// Get project by key or ID
    #[command(visible_alias = "g")]
    Get { id: String },
    /// Create a new project (YouTrack only)
    #[command(visible_alias = "new", visible_alias = "c")]
    Create {
        #[arg(long, short = 'n')]
        name: String,
        #[arg(long, short = 's', visible_alias = "key")]
        short_name: String,
        #[arg(long, short = 'd', allow_hyphen_values = true)]
        description: Option<String>,
        #[arg(long, value_name = "PATH", conflicts_with = "description")]
        body_file: Option<PathBuf>,
        #[arg(long, short = 'l')]
        leader: Option<String>,
    },
    /// List schema fields and workflow states for a project
    #[command(visible_alias = "f")]
    Fields { id: String },
    /// Attach a custom field to a project (YouTrack only)
    AttachField {
        project: String,
        #[arg(long, short = 'f', required = true)]
        field: String,
        #[arg(long)]
        bundle: Option<String>,
        #[arg(long)]
        required: bool,
        #[arg(long)]
        empty_text: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum FieldCommands {
    #[command(visible_alias = "ls")]
    List,
    #[command(visible_alias = "c")]
    Create {
        name: String,
        #[arg(long, short = 't', default_value = "enum")]
        field_type: String,
    },
    #[command(visible_alias = "setup")]
    New {
        name: String,
        #[arg(long, short = 't', default_value = "enum")]
        field_type: String,
        #[arg(long, short = 'p', required = true)]
        project: String,
        #[arg(long, value_delimiter = ',', required = true)]
        values: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        resolved: Vec<String>,
        #[arg(long)]
        required: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum BundleCommands {
    #[command(visible_alias = "ls")]
    List {
        #[arg(long, short = 't', default_value = "enum")]
        bundle_type: String,
    },
    #[command(visible_alias = "c")]
    Create {
        name: String,
        #[arg(long, short = 't', default_value = "enum")]
        bundle_type: String,
        #[arg(long, value_delimiter = ',')]
        values: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        resolved: Vec<String>,
    },
    AddValue {
        bundle_id: String,
        #[arg(long, short = 't', required = true)]
        bundle_type: String,
        #[arg(long, required = true)]
        value: String,
        #[arg(long)]
        resolved: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum TagCommands {
    /// List all available labels / tags
    #[command(visible_alias = "ls")]
    List {
        /// Optional project key scope
        #[arg(long, short = 'p')]
        project: Option<String>,
    },
    /// Create a new label / tag
    #[command(visible_alias = "c")]
    Create {
        name: String,
        #[arg(long = "tag-color", alias = "label-color")]
        tag_color: Option<String>,
        #[arg(long, short = 'd', allow_hyphen_values = true)]
        description: Option<String>,
        #[arg(long, value_name = "PATH", conflicts_with = "description")]
        body_file: Option<PathBuf>,
    },
    /// Delete a label / tag
    #[command(visible_alias = "rm")]
    Delete { name: String },
    /// Update a label / tag
    #[command(visible_alias = "u")]
    Update {
        name: String,
        #[arg(long)]
        new_name: Option<String>,
        #[arg(long = "tag-color", alias = "label-color")]
        tag_color: Option<String>,
        #[arg(long, short = 'd', allow_hyphen_values = true)]
        description: Option<String>,
        #[arg(long, value_name = "PATH", conflicts_with = "description")]
        body_file: Option<PathBuf>,
    },
}

// ============================================================================
// Boxed Article / Document Leaf Arg Structs
// ============================================================================

#[derive(Args, Debug, Clone)]
pub struct ArticleCreateArgs {
    #[arg(long, short = 'p', required = true)]
    pub project: String,
    /// Document title (alias: --summary / -s)
    #[arg(long, short = 's', visible_alias = "summary", required = true)]
    pub title: String,
    /// Document body (Markdown; alias: --content / -c)
    #[arg(
        long,
        short = 'c',
        visible_alias = "content",
        allow_hyphen_values = true
    )]
    pub body: Option<String>,
    #[arg(long, value_name = "PATH", conflicts_with_all = ["body", "content_file"])]
    pub body_file: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["body", "body_file"], hide = true)]
    pub content_file: Option<PathBuf>,
    #[arg(long)]
    pub parent: Option<String>,
    /// Label / tag name (repeatable; alias: --tag / -t)
    #[arg(long = "label", short = 't', visible_alias = "tag")]
    pub labels: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub struct ArticleUpdateArgs {
    pub id: String,
    /// New title (alias: --summary / -s)
    #[arg(long, short = 's', visible_alias = "summary")]
    pub title: Option<String>,
    /// Replacement Markdown body (alias: --content / -c)
    #[arg(
        long,
        short = 'c',
        visible_alias = "content",
        conflicts_with_all = ["append_body", "body_file", "content_file"],
        allow_hyphen_values = true
    )]
    pub body: Option<String>,
    /// Append Markdown to the existing document body losslessly
    #[arg(
        long,
        conflicts_with_all = ["body", "body_file", "content_file"],
        allow_hyphen_values = true
    )]
    pub append_body: Option<String>,
    #[arg(long, value_name = "PATH", conflicts_with_all = ["body", "append_body", "content_file"])]
    pub body_file: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["body", "append_body", "body_file"], hide = true)]
    pub content_file: Option<PathBuf>,
    /// Replace labels / tags (repeatable; alias: --tag / -t)
    #[arg(long = "label", short = 't', visible_alias = "tag")]
    pub labels: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub struct ArticleAttachArgs {
    pub id: String,
    #[arg(required = true, value_name = "PATH")]
    pub paths: Vec<PathBuf>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long = "mime-type")]
    pub mime_type: Option<String>,
    #[arg(long)]
    pub comment: Option<String>,
    #[arg(long)]
    pub silent: bool,
    #[arg(long)]
    pub minor_edit: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ArticleCommentArgs {
    pub id: String,
    #[arg(
        short = 'm',
        long = "message",
        required_unless_present = "body_file",
        allow_hyphen_values = true
    )]
    pub text: Option<String>,
    #[arg(long, value_name = "PATH", conflicts_with = "text")]
    pub body_file: Option<PathBuf>,
    #[arg(long = "attach", value_name = "PATH")]
    pub attach: Vec<PathBuf>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long = "mime-type")]
    pub mime_type: Option<String>,
    #[arg(long)]
    pub silent: bool,
}

#[derive(Subcommand, Debug)]
pub enum ArticleCommands {
    #[command(visible_alias = "g")]
    Get {
        id: String,
    },
    #[command(visible_alias = "ls")]
    List {
        #[arg(long, short = 'p')]
        project: Option<String>,
        #[arg(long, default_value_t = 20, conflicts_with = "all")]
        limit: usize,
        #[arg(long, default_value_t = 0, conflicts_with_all = ["all", "cursor"])]
        skip: usize,
        #[arg(long, conflicts_with_all = ["all", "skip"])]
        cursor: Option<String>,
        #[arg(long)]
        all: bool,
    },
    #[command(visible_alias = "s", visible_alias = "find")]
    Search {
        query: String,
        #[arg(long, default_value_t = 20, conflicts_with = "all")]
        limit: usize,
        #[arg(long, default_value_t = 0, conflicts_with_all = ["all", "cursor"])]
        skip: usize,
        #[arg(long, conflicts_with_all = ["all", "skip"])]
        cursor: Option<String>,
        #[arg(long)]
        all: bool,
    },
    #[command(visible_alias = "new", visible_alias = "c")]
    Create(Box<ArticleCreateArgs>),
    #[command(visible_alias = "u")]
    Update(Box<ArticleUpdateArgs>),
    #[command(visible_alias = "rm", visible_alias = "del")]
    Delete {
        id: String,
    },
    Tree {
        id: String,
    },
    Move {
        id: String,
        #[arg(long)]
        parent: Option<String>,
    },
    Attachments {
        id: String,
    },
    Attach(Box<ArticleAttachArgs>),
    #[command(visible_alias = "cmt")]
    Comment(Box<ArticleCommentArgs>),
    Comments {
        id: String,
        #[arg(long, default_value_t = 10, conflicts_with = "all")]
        limit: usize,
        #[arg(long)]
        all: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_and_commands_stay_small_on_the_stack() {
        let cli_bytes = std::mem::size_of::<Cli>();
        let cmd_bytes = std::mem::size_of::<Commands>();
        println!("size_of::<Cli>() = {cli_bytes} bytes, size_of::<Commands>() = {cmd_bytes} bytes");
        assert!(cli_bytes <= 256, "Cli grew to {cli_bytes} bytes");
        assert!(cmd_bytes <= 64, "Commands grew to {cmd_bytes} bytes");
    }

    #[test]
    fn parses_v3_flags_and_legacy_aliases_interchangeably() {
        let v3 = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "--title",
            "Fix bug",
            "--body",
            "Details",
            "--status",
            "Open",
            "--kind",
            "Bug",
            "--milestone",
            "v3.0",
            "--label",
            "backend",
        ]);
        match v3.command {
            Commands::Issue { action } => match *action {
                IssueCommands::Create(args) => {
                    assert_eq!(args.title.as_deref(), Some("Fix bug"));
                    assert_eq!(args.body.as_deref(), Some("Details"));
                    assert_eq!(args.status.as_deref(), Some("Open"));
                    assert_eq!(args.kind.as_deref(), Some("Bug"));
                    assert_eq!(args.milestone.as_deref(), Some("v3.0"));
                    assert_eq!(args.labels, vec!["backend"]);
                }
                _ => panic!("expected create"),
            },
            _ => panic!("expected issue"),
        }

        let legacy = Cli::parse_from([
            "track",
            "i",
            "u",
            "PROJ-1",
            "--summary",
            "New title",
            "--description",
            "New body",
            "--state",
            "Done",
            "--tag",
            "urgent",
        ]);
        match legacy.command {
            Commands::Issue { action } => match *action {
                IssueCommands::Update(args) => {
                    assert_eq!(args.ids, vec!["PROJ-1"]);
                    assert_eq!(args.title.as_deref(), Some("New title"));
                    assert_eq!(args.body.as_deref(), Some("New body"));
                    assert_eq!(args.status.as_deref(), Some("Done"));
                    assert_eq!(args.labels, vec!["urgent"]);
                }
                _ => panic!("expected update"),
            },
            _ => panic!("expected issue"),
        }

        let append = Cli::parse_from([
            "track",
            "i",
            "u",
            "PROJ-1",
            "--append-body",
            "\nMore",
            "--stage",
            "in_progress",
        ]);
        match append.command {
            Commands::Issue { action } => match *action {
                IssueCommands::Update(args) => {
                    assert_eq!(args.append_body.as_deref(), Some("\nMore"));
                    assert_eq!(args.stage, Some(StageCategory::InProgress));
                }
                _ => panic!("expected update"),
            },
            _ => panic!("expected issue"),
        }
    }

    #[test]
    fn backend_deserializes_every_name_and_alias() {
        for backend in Backend::ALL {
            let value = backend.to_possible_value().unwrap();
            for name in value.get_name_and_aliases() {
                let parsed: Backend = serde_json::from_value(serde_json::json!(name)).unwrap();
                assert_eq!(parsed, backend, "{name}");
            }
        }
    }

    #[test]
    fn eval_subcommand_is_removed() {
        assert!(Cli::try_parse_from(["track", "eval", "status"]).is_ok());
        // `eval` falls through to `External`, not a built-in `Eval` command.
        let cli = Cli::parse_from(["track", "eval", "status"]);
        assert!(matches!(cli.command, Commands::External(_)));
    }

    #[test]
    fn format_defaults_to_text_and_accepts_jsonl_override() {
        assert_eq!(CliFormat::default(), CliFormat::Text);
        assert_eq!(
            Cli::parse_from(["track", "project", "list"]).format,
            CliFormat::Text
        );
        assert_eq!(
            Cli::parse_from(["track", "-o", "text", "project", "list"]).format,
            CliFormat::Text
        );
        assert_eq!(
            Cli::parse_from(["track", "--format", "jsonl", "project", "list"]).format,
            CliFormat::Jsonl
        );
        assert!(Cli::try_parse_from(["track", "-o", "agent", "project", "list"]).is_err());
        assert!(Cli::try_parse_from(["track", "-o", "json", "project", "list"]).is_err());
        assert!(Cli::try_parse_from(["track", "--color", "never", "project", "list"]).is_err());
        assert!(Cli::try_parse_from(["track", "issue", "inspect", "PROJ-1", "--jsonl"]).is_err());
    }
}
