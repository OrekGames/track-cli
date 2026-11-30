use clap::{ArgGroup, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "track", version, about = "CLI for issue tracking systems")]
pub struct Cli {
    /// Output format (jsonl: the json document as compact JSON Lines; agent:
    /// compact text for AI agents). TRACK_OUTPUT sets the default
    #[arg(long, short = 'o', value_enum, global = true, default_value_t = CliFormat::Text)]
    pub format: CliFormat,

    /// Comma-separated dotted field paths to keep in JSON/JSONL output, e.g.
    /// id_readable,summary,fields.Priority (fields.<Name> is an issue's custom
    /// field by name; quote names holding '.' or ',')
    #[arg(long, global = true, value_name = "PATHS")]
    pub select: Option<String>,

    /// Verbose output (shows detailed changes and additional context)
    #[arg(long, short = 'v', global = true)]
    pub verbose: bool,

    /// When to colorize output
    #[arg(long, value_enum, global = true, default_value_t = ColorChoice::Auto)]
    pub color: ColorChoice,

    /// Backend to use (youtrack, jira, github, gitlab, linear). If not specified, uses config or defaults to YouTrack.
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
    /// TRACK_ERROR_FORMAT sets the default
    #[arg(long, value_enum, global = true, default_value_t = crate::errors::ErrorFormat::Text, value_name = "FORMAT")]
    pub error_format: crate::errors::ErrorFormat,

    #[command(subcommand)]
    pub command: Commands,
}

/// Deserialization (`backend` in config files, `TRACKER_BACKEND` merged by
/// the config loader) goes through [`Backend::parse_name`], i.e. the clap
/// value names and aliases below, so the flag and the config can't drift.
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
    /// GitHub issue tracker
    #[value(name = "github", alias = "gh")]
    GitHub,
    /// GitLab issue tracker
    #[value(name = "gitlab", alias = "gl")]
    GitLab,
    /// Linear issue tracker
    #[value(name = "linear", alias = "lin")]
    Linear,
}

impl Backend {
    /// All known backends, in stable display order.
    pub const ALL: [Backend; 5] = [
        Backend::YouTrack,
        Backend::Jira,
        Backend::GitHub,
        Backend::GitLab,
        Backend::Linear,
    ];

    /// Parse a backend name exactly as `-b/--backend` does: a full name
    /// (`github`) or its alias (`gh`), case-sensitive.
    pub fn parse_name(name: &str) -> Result<Self, String> {
        <Self as ValueEnum>::from_str(name, false).map_err(|_| {
            format!(
                "unknown backend '{name}': expected one of {}",
                Self::spellings()
            )
        })
    }

    /// Every accepted spelling, e.g. `youtrack (yt), jira (j), ...`.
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
            Backend::YouTrack => write!(f, "youtrack"),
            Backend::Jira => write!(f, "jira"),
            Backend::GitHub => write!(f, "github"),
            Backend::GitLab => write!(f, "gitlab"),
            Backend::Linear => write!(f, "linear"),
        }
    }
}

#[derive(ValueEnum, Clone, Debug, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Text,
    Json,
}

/// CLI-only output format. Maps onto [`OutputFormat`] so command handlers stay
/// exhaustive on Text/Json; JSONL is a rendering mode of JSON, not a third
/// handler variant (`main` switches it on with `output::set_jsonl_mode`).
#[derive(ValueEnum, Clone, Debug, Copy, PartialEq, Eq)]
pub enum CliFormat {
    /// Human-readable text
    Text,
    /// One pretty-printed JSON document
    Json,
    /// The json document compacted: a top-level array prints one element per
    /// line, anything else prints on a single line
    Jsonl,
    /// Compact text for AI agents: one line per list item, nothing cut
    /// without saying how to get the rest (also: TRACK_OUTPUT=agent)
    Agent,
}

impl CliFormat {
    pub fn output(self) -> OutputFormat {
        match self {
            Self::Text | Self::Agent => OutputFormat::Text,
            Self::Json | Self::Jsonl => OutputFormat::Json,
        }
    }

    pub fn is_jsonl(self) -> bool {
        matches!(self, Self::Jsonl)
    }

    pub fn is_agent(self) -> bool {
        matches!(self, Self::Agent)
    }
}

impl std::fmt::Display for CliFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text => write!(f, "text"),
            Self::Json => write!(f, "json"),
            Self::Jsonl => write!(f, "jsonl"),
            Self::Agent => write!(f, "agent"),
        }
    }
}

#[derive(ValueEnum, Clone, Debug, Copy, Default)]
pub enum ColorChoice {
    /// Colorize output if stdout is a terminal
    #[default]
    Auto,
    /// Always colorize output
    Always,
    /// Never colorize output
    Never,
}

/// How strictly `issue create`, `issue update` and `apply` check custom
/// fields before they write. The arg ids stay `validate` and `no_validate`,
/// so `conflicts_with` lists elsewhere can name them.
#[derive(clap::Args, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValidationArgs {
    /// Strict validation: every field name and listed value must match the
    /// project schema, except names and values the backend itself takes
    /// (aliases such as State for Status, value forms such as GitHub's
    /// done). Failing to fetch the schema is an error
    #[arg(long, conflicts_with = "no_validate")]
    pub validate: bool,
    /// Skip the default field validation and send the fields as given
    #[arg(long)]
    pub no_validate: bool,
}

impl ValidationArgs {
    /// The mode these flags ask for, or `None` when neither was given.
    pub fn requested(self) -> Option<crate::commands::issue::ValidationMode> {
        use crate::commands::issue::ValidationMode;
        if self.no_validate {
            Some(ValidationMode::Off)
        } else if self.validate {
            Some(ValidationMode::Strict)
        } else {
            None
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Issue operations
    #[command(visible_alias = "i")]
    Issue {
        #[command(subcommand)]
        action: IssueCommands,
    },
    /// Project operations
    #[command(visible_alias = "p")]
    Project {
        #[command(subcommand)]
        action: ProjectCommands,
    },
    /// Tag operations
    #[command(visible_alias = "t")]
    Tags {
        #[command(subcommand)]
        action: TagCommands,
    },
    /// Cache operations for offline context
    Cache {
        #[command(subcommand)]
        action: CacheCommands,
    },
    /// Evaluate AI agent performance against mock scenarios
    Eval {
        #[command(subcommand)]
        action: EvalCommands,
    },
    /// Local configuration (default project, etc.)
    #[command(visible_alias = "cfg")]
    Config {
        #[command(subcommand)]
        action: ConfigCommands,
    },
    /// Knowledge base article operations
    #[command(visible_alias = "wiki", visible_alias = "a")]
    Article {
        #[command(subcommand)]
        action: ArticleCommands,
    },
    /// Custom field admin operations (YouTrack only)
    Field {
        #[command(subcommand)]
        action: FieldCommands,
    },
    /// Bundle admin operations (YouTrack only)
    Bundle {
        #[command(subcommand)]
        action: BundleCommands,
    },
    /// Audit what each configured backend can actually do (capability checks)
    ///
    /// Goes beyond 'config test': runs non-mutating checks for auth, project
    /// resolution, search, issue/comment/link reads, field schema, field admin,
    /// and articles, and reports per-check ok/degraded/failed/skipped statuses.
    /// Use the global -b/--backend flag to audit a specific backend.
    Doctor {
        /// Audit every backend configured in .track.toml / global config / env
        #[arg(long)]
        all_backends: bool,

        /// Project to use for project-scoped checks (defaults to the configured default project)
        #[arg(long, short = 'p')]
        project: Option<String>,

        /// Run write-capability validation (local schema validation only; never mutates remote trackers)
        #[arg(
            long,
            value_name = "MODE",
            num_args = 0..=1,
            default_missing_value = "dry-run",
            value_parser = ["dry-run"],
        )]
        write_check: Option<String>,

        /// Exit non-zero if any check failed (degraded checks still exit 0)
        #[arg(long)]
        strict: bool,
    },
    /// Workflow pack operations (list, show, and validate local query packs)
    Workflow {
        #[command(subcommand)]
        action: WorkflowCommands,
    },
    /// Aggregate context for AI assistants (projects, fields, users, queries)
    #[command(visible_alias = "ctx")]
    Context {
        /// Specific project to focus context on
        #[arg(long, short = 'p')]
        project: Option<String>,

        /// Force refresh from API (ignore cached data)
        #[arg(long)]
        refresh: bool,

        /// Include unresolved issues in context
        #[arg(long)]
        include_issues: bool,

        /// Maximum issues to include when using --include-issues (default: 10)
        #[arg(long, default_value_t = 10)]
        issue_limit: usize,
    },
    /// Print a compact briefing for AI agents: this project's states, fields, values and users
    ///
    /// Offline: reads the local cache and config only. Run `track cache refresh`
    /// once to populate it. Meant to be printed at the start of an agent
    /// session, so it stays within a few hundred tokens.
    Prime {
        /// Project to brief on (defaults to the configured default project)
        #[arg(long, short = 'p')]
        project: Option<String>,

        /// Session-hook mode for the named agent: print the briefing in the JSON
        /// shape that agent's session-start hook expects (`{}` outside a track
        /// project), read the project folder from the hook's input, and never
        /// fail. `--hook` alone means `--hook=claude`
        #[arg(
            long,
            value_enum,
            value_name = "AGENT",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "claude"
        )]
        hook: Option<HookAgent>,

        /// Values listed per field before the rest is summarised
        #[arg(long, default_value_t = crate::commands::prime::DEFAULT_MAX_VALUES, value_name = "N")]
        max_values: usize,
    },
    /// Execute a JSON issue-operation plan against the selected backend
    Apply {
        /// Path to a JSON apply plan, or "-" to read from stdin
        plan: PathBuf,
        /// Parse, resolve, validate, and dedupe-check without mutating
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        validation: ValidationArgs,
        /// Explicit JSON resume state path
        #[arg(long, value_name = "PATH")]
        resume: Option<PathBuf>,
        /// Allow real delete_issue operations
        #[arg(long)]
        allow_delete: bool,
    },
    /// Generate shell completions
    Completions {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: Shell,
    },
    /// Set up AI coding agents: skill files, a session hook, project instructions
    Agent {
        #[command(subcommand)]
        action: AgentCommands,
    },
    /// Print a reference topic (backend query syntax, JSON shapes, error codes, ...)
    ///
    /// The same references the agent skill points to, from this binary, so
    /// they match the version in use. Without a topic, lists them.
    Guide {
        /// Topic to print, e.g. jira, github, json, output
        topic: Option<String>,
    },
    /// Initialize a .track.toml config file
    ///
    /// Creates a configuration file in the current directory (or globally with --global).
    /// Use 'track config keys' to see all available configuration keys.
    /// You can later modify the file with 'track config set'.
    ///
    /// Use --skills to install agent skill files globally for Claude Code, Copilot, Cursor, and Gemini CLI.
    Init {
        /// Tracker URL (e.g., https://youtrack.example.com, https://company.atlassian.net, https://api.github.com, https://gitlab.com/api/v4, or https://linear.app/workspace)
        #[arg(long, required_unless_present = "skills")]
        url: Option<String>,
        /// API token for the selected backend
        #[arg(long, required_unless_present = "skills")]
        token: Option<String>,
        /// Project to validate. Required for GitHub as owner/repo and for GitLab as project ID/path. For Linear, this is a team key/name/id.
        #[arg(long, short = 'p')]
        project: Option<String>,
        /// Backend to use. Defaults to youtrack.
        #[arg(long, short = 'b', value_enum, default_value_t = Backend::YouTrack)]
        backend: Backend,
        /// Email for Jira authentication (required for Jira backend, ignored for YouTrack)
        #[arg(long, short = 'e')]
        email: Option<String>,
        /// Install agent skill files globally for Claude Code, Copilot, Cursor, and Gemini CLI
        #[arg(long)]
        skills: bool,
        /// Create config at global level (~/.tracker-cli/.track.toml) instead of local
        #[arg(long, short = 'g')]
        global: bool,
    },
    /// Open an issue or the tracker dashboard in your browser
    Open {
        /// Issue ID to open (e.g., PROJ-123). If omitted, opens the dashboard.
        id: Option<String>,
    },
    /// Shortcut: Get issue by ID (same as 'track issue get')
    #[command(external_subcommand)]
    External(Vec<String>),
}

/// Shown under every subcommand's help in place of the global options:
/// each one's short flag, or its long one, in the order `track --help`
/// lists them.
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

/// Give every subcommand a hidden copy of each global option.
///
/// clap repeats global options in the help of every subcommand, which is
/// most of what an agent reads when it asks how one command works. An
/// argument a subcommand already defines is not propagated again, so the
/// hidden copy is the one its help uses. The options keep working there.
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
            // A subcommand may define an option of its own under a global's
            // name (`init --url`); that one stays as it is.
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
    /// The command as it is parsed: global options are listed once, in the
    /// top-level help, instead of under every subcommand.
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

    /// Parse the process arguments.
    pub fn try_parse_args() -> Result<(Self, clap::ArgMatches), clap::Error> {
        let matches = Self::parsing_command().try_get_matches()?;
        let cli = <Self as clap::FromArgMatches>::from_arg_matches(&matches)?;
        Ok((cli, matches))
    }

    /// Generate shell completions and write to stdout
    pub fn generate_completions(shell: Shell) {
        let mut cmd = Cli::command();
        clap_complete::generate(shell, &mut cmd, "track", &mut std::io::stdout());
    }
}

/// An agent whose session-start hook `track prime --hook` can answer.
#[derive(ValueEnum, Clone, Debug, Copy, PartialEq, Eq)]
pub enum HookAgent {
    /// Orek.ai (the hook shape it will read once it ships session hooks)
    Orek,
    /// Claude Code
    Claude,
    /// OpenAI Codex
    Codex,
    /// Cursor
    Cursor,
    /// Google Antigravity
    Antigravity,
    /// Gemini CLI
    Gemini,
}

/// The name `--hook=` takes, so the command an installer writes and the one
/// clap parses cannot drift apart.
impl std::fmt::Display for HookAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            self.to_possible_value()
                .expect("HookAgent has no skipped variants")
                .get_name(),
        )
    }
}

/// A coding agent `track agent install` can set up. Reported in declaration
/// order (`ValueEnum::value_variants`).
#[derive(ValueEnum, Clone, Debug, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgentTool {
    /// Orek.ai
    Orek,
    /// Claude Code
    Claude,
    /// OpenAI Codex
    Codex,
    /// Cursor
    Cursor,
    /// Google Antigravity
    Antigravity,
    /// Gemini CLI
    Gemini,
    /// GitHub Copilot (skill only; its locations are not verified)
    Copilot,
}

/// Where agent setup is written.
#[derive(ValueEnum, Clone, Debug, Copy, Default, PartialEq, Eq)]
pub enum AgentScope {
    /// Your home directory: applies to every project on this machine
    #[default]
    User,
    /// The current directory: meant to be committed and shared with the team
    Project,
}

#[derive(Subcommand, Debug)]
pub enum AgentCommands {
    /// Set up coding agents: skill, session-start hook, instructions
    ///
    /// For every selected tool that has one, a session-start hook runs
    /// `track prime --hook=<agent>`, which puts the project briefing in the
    /// agent's context in directories that have a .track.toml and adds
    /// nothing elsewhere. A short instructions block (AGENTS.md and the
    /// tools' own files) tells the agent to run `track prime` itself where
    /// no hook fires. The skill goes where each tool reads skills.
    Install {
        /// Where to install
        #[arg(long, value_enum, default_value_t = AgentScope::User)]
        scope: AgentScope,
        /// Tools to set up, comma-separated (default: all)
        #[arg(long, value_enum, value_delimiter = ',', value_name = "TOOLS")]
        tools: Vec<AgentTool>,
        /// Install only the skill files
        #[arg(long, conflicts_with = "hooks_only")]
        skills_only: bool,
        /// Install only the hooks, instructions and environment settings
        #[arg(long)]
        hooks_only: bool,
    },
    /// Remove what `agent install` wrote, and nothing else
    Uninstall {
        /// Which installation to remove
        #[arg(long, value_enum, default_value_t = AgentScope::User)]
        scope: AgentScope,
        /// Tools to remove, comma-separated (default: all). A skill folder or
        /// instructions file that another tool also reads is kept unless that
        /// tool is named too
        #[arg(long, value_enum, value_delimiter = ',', value_name = "TOOLS")]
        tools: Vec<AgentTool>,
    },
    /// Show what is installed for you and for the current directory
    Status,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommands {
    /// Set a configuration value (use 'config keys' to see available keys)
    Set {
        /// Configuration key to set (e.g., "url", "token", "backend", "jira.email")
        key: String,
        /// Value to set
        value: String,
        /// Write to global config (~/.tracker-cli/.track.toml) instead of project config
        #[arg(long, short = 'g')]
        global: bool,
    },
    /// Get a configuration value (shows effective value with source)
    Get {
        /// Configuration key to get
        key: String,
    },
    /// Set the default project for issue commands
    #[command(visible_alias = "proj")]
    Project {
        /// Project ID or shortName (e.g., "OGIT" or "0-2")
        id: String,
    },
    /// Set the default backend
    Backend {
        /// Backend name
        #[arg(value_enum)]
        backend: Backend,
    },
    /// Show configuration from all sources with origin markers
    Show,
    /// List all available configuration keys
    Keys,
    /// Clear configuration (remove default project and backend)
    Clear {
        /// Clear global config instead of project config
        #[arg(long, short = 'g')]
        global: bool,
    },
    /// Show config file paths
    Path,
    /// Test connection to the tracker (validates URL and token)
    Test,
    /// Allow this directory's .track.toml to send your own token to the URL it sets
    ///
    /// track refuses when a repository's .track.toml sets a backend URL but not its
    /// token, since that would send the token from your global config,
    /// environment or --token to a host the repository chose. Run this inside a
    /// repository you trust to allow it; changing the URL requires trusting again.
    Trust,
    /// Revoke every `config trust` for this directory's .track.toml
    Untrust,
}

#[derive(Subcommand, Debug)]
pub enum WorkflowCommands {
    /// List effective pack queries and unshadowed cached built-ins
    List,
    /// Show the selected workflow pack, source, and queries
    Show,
    /// Validate the selected workflow pack (offline; no backend calls)
    Validate,
}

#[derive(Subcommand, Debug)]
pub enum CacheCommands {
    /// Refresh the local cache with current tracker data
    Refresh {
        /// Only refresh if cache is older than specified duration (e.g., "1h", "30m", "1d")
        #[arg(long, value_name = "DURATION")]
        if_stale: Option<String>,
    },
    /// Show cache freshness status (age, last update time)
    Status,
    /// Show cached context (for AI assistants)
    Show,
    /// Show cache file path
    Path,
}

#[derive(Subcommand, Debug)]
pub enum EvalCommands {
    /// Run evaluation on a scenario's call log
    Run {
        /// Path to scenario directory (containing scenario.toml and call_log.jsonl)
        #[arg(required = true)]
        scenario: PathBuf,

        /// Minimum score percentage required for success (for CI)
        #[arg(long, default_value_t = 0)]
        min_score: u8,

        /// Require all expected outcomes to pass
        #[arg(long)]
        strict: bool,
    },
    /// Run all scenarios in a directory and report results
    RunAll {
        /// Path to fixtures directory (default: ./fixtures/scenarios)
        #[arg(long, default_value = "./fixtures/scenarios")]
        path: PathBuf,

        /// Minimum score percentage required for each scenario
        #[arg(long, default_value_t = 70)]
        min_score: u8,

        /// Stop on first failure
        #[arg(long)]
        fail_fast: bool,
    },
    /// List available scenarios
    List {
        /// Path to fixtures directory (default: ./fixtures/scenarios)
        #[arg(long, default_value = "./fixtures/scenarios")]
        path: PathBuf,
    },
    /// Show scenario details and prompt
    Show {
        /// Path to scenario directory
        #[arg(required = true)]
        scenario: PathBuf,
    },
    /// Clear the call log for a scenario (prepare for new evaluation)
    Clear {
        /// Path to scenario directory
        #[arg(required = true)]
        scenario: PathBuf,
    },
    /// Clear all call logs in a directory
    ClearAll {
        /// Path to fixtures directory (default: ./fixtures/scenarios)
        #[arg(long, default_value = "./fixtures/scenarios")]
        path: PathBuf,
    },
    /// Check mock mode status and environment
    Status,
}

#[derive(Subcommand, Debug)]
pub enum IssueCommands {
    /// Get issue by ID
    #[command(visible_alias = "g")]
    Get {
        /// Issue ID (e.g., PROJ-123)
        id: String,
        /// Show full context (subtasks, links, comments)
        #[arg(long)]
        full: bool,
    },
    /// Create new issue
    #[command(visible_alias = "new", visible_alias = "c")]
    Create {
        /// Project ID or shortName (uses default project from 'track config project' if not specified)
        #[arg(long, short = 'p', conflicts_with = "json")]
        project: Option<String>,
        /// Issue summary
        #[arg(
            long,
            short = 's',
            required_unless_present = "json",
            conflicts_with = "json"
        )]
        summary: Option<String>,
        /// Issue description
        #[arg(long, short = 'd', conflicts_with = "json", allow_hyphen_values = true)]
        description: Option<String>,
        /// Read body text from a file ("-" for stdin), sets description
        #[arg(long, value_name = "PATH", conflicts_with_all = ["description", "json"])]
        body_file: Option<PathBuf>,
        /// Custom field value (format: FIELD=VALUE, can be repeated)
        #[arg(
            long = "field",
            short = 'f',
            value_name = "FIELD=VALUE",
            conflicts_with = "json"
        )]
        fields: Vec<String>,
        /// Issue state (e.g., "Open", "In Progress")
        #[arg(long, conflicts_with = "json")]
        state: Option<String>,
        /// Issue priority (e.g., "Major", "Minor")
        #[arg(long, conflicts_with = "json")]
        priority: Option<String>,
        /// Assignee login, @username, numeric user id, or ""/"0" to clear
        #[arg(long, conflicts_with = "json")]
        assignee: Option<String>,
        /// Tag name (can be repeated)
        #[arg(long = "tag", short = 't', conflicts_with = "json")]
        tags: Vec<String>,
        /// Parent issue ID to create this as a subtask (e.g., PROJ-123)
        #[arg(long, conflicts_with = "json")]
        parent: Option<String>,
        #[command(flatten)]
        validation: ValidationArgs,
        /// Validate only, do not create the issue
        #[arg(long, conflicts_with = "no_validate")]
        dry_run: bool,
        /// JSON payload for issue creation
        #[arg(long, conflicts_with_all = ["project", "summary", "description", "body_file", "fields", "state", "priority", "assignee", "tags", "parent", "validate", "no_validate", "dry_run"], value_name = "JSON")]
        json: Option<String>,
    },
    /// Update existing issue(s) - supports comma-separated IDs for batch updates
    #[command(visible_alias = "u", group(
        ArgGroup::new("update_fields")
            .args(["summary", "description", "body_file", "fields", "state", "priority", "assignee", "tags", "parent", "json"])
            .required(true)
            .multiple(true)
    ))]
    Update {
        /// Issue ID(s) - comma-separated for batch updates (e.g., PROJ-123 or PROJ-1,PROJ-2,PROJ-3)
        #[arg(value_delimiter = ',', required = true)]
        ids: Vec<String>,
        /// New summary
        #[arg(long, short = 's')]
        summary: Option<String>,
        /// New description
        #[arg(long, short = 'd', allow_hyphen_values = true)]
        description: Option<String>,
        /// Read body text from a file ("-" for stdin), sets description
        #[arg(long, value_name = "PATH", conflicts_with_all = ["description", "json"])]
        body_file: Option<PathBuf>,
        /// Custom field value (format: FIELD=VALUE, can be repeated)
        #[arg(
            long = "field",
            short = 'f',
            value_name = "FIELD=VALUE",
            conflicts_with = "json"
        )]
        fields: Vec<String>,
        /// Issue state (e.g., "Open", "In Progress")
        #[arg(long, conflicts_with = "json")]
        state: Option<String>,
        /// Issue priority (e.g., "Major", "Minor")
        #[arg(long, conflicts_with = "json")]
        priority: Option<String>,
        /// Assignee login, @username, numeric user id, or ""/"0" to clear
        #[arg(long, conflicts_with = "json")]
        assignee: Option<String>,
        /// Tag name (can be repeated)
        #[arg(long = "tag", short = 't', conflicts_with = "json")]
        tags: Vec<String>,
        /// Parent issue ID to set on this issue (e.g., PROJ-123)
        #[arg(long, conflicts_with = "json")]
        parent: Option<String>,
        #[command(flatten)]
        validation: ValidationArgs,
        /// Validate only, do not update the issue
        #[arg(long, conflicts_with = "no_validate")]
        dry_run: bool,
        /// JSON payload for issue update
        #[arg(long, conflicts_with_all = ["summary", "description", "body_file", "fields", "state", "priority", "assignee", "tags", "parent", "validate", "no_validate", "dry_run"], value_name = "JSON")]
        json: Option<String>,
    },
    /// Search issues
    #[command(visible_alias = "s", visible_alias = "find")]
    Search {
        /// Search query (e.g., "project: MyProject #Unresolved")
        #[arg(required_unless_present = "template")]
        query: Option<String>,

        /// Use a pre-built query template (see: track cache show for available templates)
        #[arg(long, short = 'T', conflicts_with = "query")]
        template: Option<String>,

        /// Project for template substitution (replaces {PROJECT} in template)
        #[arg(long, short = 'p')]
        project: Option<String>,

        /// Maximum number of results
        #[arg(long, default_value_t = 20, conflicts_with = "all")]
        limit: usize,
        /// Number of results to skip
        #[arg(long, default_value_t = 0, conflicts_with = "all")]
        skip: usize,
        /// Fetch all results (paginate automatically)
        #[arg(long)]
        all: bool,
    },
    /// Inspect many issues at once with per-issue success/failure results
    #[command(visible_alias = "ix")]
    Inspect {
        /// Issue ID(s) - comma-separated (e.g., PROJ-1,PROJ-2,PROJ-3)
        #[arg(value_delimiter = ',', conflicts_with_all = ["query", "template"])]
        ids: Vec<String>,

        /// Read issue IDs from a file, one per line ("-" for stdin);
        /// merged (deduplicated) with positional IDs
        #[arg(long = "ids", value_name = "PATH", conflicts_with_all = ["query", "template"])]
        ids_file: Option<PathBuf>,

        /// Search query to select issues (e.g., "project: PROJ #Unresolved")
        #[arg(long, short = 'q', conflicts_with = "template")]
        query: Option<String>,

        /// Use a pre-built query template (see: track cache show for available templates)
        #[arg(long, short = 'T')]
        template: Option<String>,

        /// Project for template substitution (replaces {PROJECT} in template)
        #[arg(long, short = 'p')]
        project: Option<String>,

        /// Maximum number of results (default: 20; query mode only)
        #[arg(long, conflicts_with = "all")]
        limit: Option<usize>,

        /// Number of results to skip (query mode only)
        #[arg(long, conflicts_with = "all")]
        skip: Option<usize>,

        /// Fetch all query results (paginate automatically)
        #[arg(long)]
        all: bool,

        /// Context to include: comments, links, subtasks, history, all
        /// (comma-separated and/or repeated)
        #[arg(
            long = "include",
            short = 'I',
            value_delimiter = ',',
            value_name = "KIND"
        )]
        include: Vec<String>,

        /// Emit one JSON object per issue result (JSON Lines; overrides -o)
        #[arg(long)]
        jsonl: bool,

        /// Exit non-zero if any issue fails to inspect (after reporting all results)
        #[arg(long)]
        strict: bool,
    },
    /// Delete issue(s) by ID - supports comma-separated IDs for batch deletion
    #[command(visible_alias = "rm", visible_alias = "del")]
    Delete {
        /// Issue ID(s) - comma-separated for batch deletion (e.g., PROJ-123 or PROJ-1,PROJ-2,PROJ-3)
        #[arg(value_delimiter = ',', required = true)]
        ids: Vec<String>,
    },
    /// List attachments on an issue
    Attachments {
        /// Issue ID (e.g., PROJ-123)
        id: String,
    },
    /// Upload attachment(s) to an issue
    Attach {
        /// Issue ID (e.g., PROJ-123)
        id: String,
        /// File path(s) to upload
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Override the uploaded filename; only valid with one file
        #[arg(long)]
        name: Option<String>,
        /// Override the uploaded MIME type; only valid with one file
        #[arg(long = "mime-type")]
        mime_type: Option<String>,
        /// Backend attachment comment, where supported
        #[arg(long)]
        comment: Option<String>,
        /// Suppress notifications where the backend supports it
        #[arg(long)]
        silent: bool,
    },
    /// Add a comment to an issue
    #[command(visible_alias = "cmt")]
    Comment {
        /// Issue ID (e.g., PROJ-123)
        id: String,
        /// Comment text
        #[arg(
            short = 'm',
            long = "message",
            required_unless_present = "body_file",
            allow_hyphen_values = true
        )]
        text: Option<String>,
        /// Read comment text from a file ("-" for stdin)
        #[arg(long, value_name = "PATH", conflicts_with = "text")]
        body_file: Option<PathBuf>,
        /// File path(s) to attach to this comment
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
        /// Override the uploaded filename; only valid with one attached file
        #[arg(long)]
        name: Option<String>,
        /// Override the uploaded MIME type; only valid with one attached file
        #[arg(long = "mime-type")]
        mime_type: Option<String>,
        /// Suppress notifications where the backend supports it
        #[arg(long)]
        silent: bool,
    },
    /// List comments on an issue
    Comments {
        /// Issue ID (e.g., PROJ-123)
        id: String,
        /// Maximum number of comments to show
        #[arg(long, default_value_t = 10, conflicts_with = "all")]
        limit: usize,
        /// Fetch all comments (paginate automatically)
        #[arg(long)]
        all: bool,
    },
    /// Show an issue's change history (field transition timeline)
    #[command(visible_alias = "hist")]
    History {
        /// Issue ID (e.g., PROJ-123)
        id: String,
        /// Only show changes to this field (canonical name, e.g. "status")
        #[arg(long)]
        field: Option<String>,
        /// Only show changes within this window (e.g. 1d, 24h, 2w, 30m)
        #[arg(long)]
        since: Option<String>,
    },
    /// Link two issues together
    Link {
        /// Source issue ID (e.g., PROJ-123)
        source: String,
        /// Target issue ID (e.g., PROJ-456)
        target: String,
        /// Link type: relates, depends, duplicates, subtask
        #[arg(long = "type", short = 't', default_value = "relates")]
        link_type: String,
    },
    /// Remove a link between issues
    #[command(visible_alias = "ul")]
    Unlink {
        /// Source issue ID (e.g., PROJ-123)
        source: String,
        /// Link ID to remove (from `issue get --full` or `issue links` output)
        link_id: String,
    },
    /// Start work on issue(s) (set state to in-progress) - supports comma-separated IDs
    Start {
        /// Issue ID(s) - comma-separated for batch (e.g., PROJ-123 or PROJ-1,PROJ-2,PROJ-3)
        #[arg(value_delimiter = ',', required = true)]
        ids: Vec<String>,
        /// State field name; auto-detected from the project schema when omitted.
        /// "State"/"Stage"/"Status" route to workflow transitions
        #[arg(long)]
        field: Option<String>,
        /// State value for in-progress. Defaults to the backend's own:
        /// "Develop" (YouTrack), "In Progress" (Jira, Linear), "open" (GitHub, GitLab)
        #[arg(long)]
        state: Option<String>,
    },
    /// Complete issue(s) (set state to done/resolved) - supports comma-separated IDs
    #[command(visible_alias = "done", visible_alias = "resolve")]
    Complete {
        /// Issue ID(s) - comma-separated for batch (e.g., PROJ-123 or PROJ-1,PROJ-2,PROJ-3)
        #[arg(value_delimiter = ',', required = true)]
        ids: Vec<String>,
        /// State field name; auto-detected from the project schema when omitted.
        /// "State"/"Stage"/"Status" route to workflow transitions
        #[arg(long)]
        field: Option<String>,
        /// State value for done. Defaults to the backend's own:
        /// "Done" (YouTrack, Jira, Linear), "closed" (GitHub, GitLab)
        #[arg(long)]
        state: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ProjectCommands {
    /// List all projects
    #[command(visible_alias = "ls")]
    List,
    /// Get project by ID or shortName
    #[command(visible_alias = "g")]
    Get {
        /// Project ID or short name
        id: String,
    },
    /// Create a new project
    #[command(visible_alias = "new", visible_alias = "c")]
    Create {
        /// Human-readable project name
        #[arg(long, short = 'n')]
        name: String,
        /// Short name / project key (e.g., "PROJ" for PROJ-123 issues)
        #[arg(long, short = 's')]
        short_name: String,
        /// Project description
        #[arg(long, short = 'd', allow_hyphen_values = true)]
        description: Option<String>,
        /// Read body text from a file ("-" for stdin), sets description
        #[arg(long, value_name = "PATH", conflicts_with = "description")]
        body_file: Option<PathBuf>,
        /// Project leader / owner (user ID, login, or "me"; defaults to authenticated account if omitted)
        #[arg(long, short = 'l')]
        leader: Option<String>,
    },
    /// List custom fields for a project
    #[command(visible_alias = "f")]
    Fields {
        /// Project ID or short name (e.g., "OGIT" or "0-2")
        id: String,
    },
    /// Attach a custom field to a project
    AttachField {
        /// Project ID or short name
        project: String,
        /// Field ID to attach
        #[arg(long, short = 'f', required = true)]
        field: String,
        /// Bundle ID (required for enum/state fields)
        #[arg(long)]
        bundle: Option<String>,
        /// Make field required (cannot be empty)
        #[arg(long)]
        required: bool,
        /// Text to show when field is empty
        #[arg(long)]
        empty_text: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum FieldCommands {
    /// List all custom field definitions
    #[command(visible_alias = "ls")]
    List,
    /// Create a new custom field definition
    #[command(visible_alias = "c")]
    Create {
        /// Field name
        name: String,
        /// Field type: enum, multi-enum, state, text, date, integer, float, period
        #[arg(long, short = 't', default_value = "enum")]
        field_type: String,
    },
    /// Create a field with values and attach to project in one step
    #[command(visible_alias = "setup")]
    New {
        /// Field name
        name: String,
        /// Field type: enum, state
        #[arg(long, short = 't', default_value = "enum")]
        field_type: String,
        /// Project to attach to
        #[arg(long, short = 'p', required = true)]
        project: String,
        /// Comma-separated values for the field
        #[arg(long, value_delimiter = ',', required = true)]
        values: Vec<String>,
        /// Value(s) that represent resolved state (for state fields, comma-separated)
        #[arg(long, value_delimiter = ',')]
        resolved: Vec<String>,
        /// Make the field required (cannot be empty)
        #[arg(long)]
        required: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum BundleCommands {
    /// List bundles by type
    #[command(visible_alias = "ls")]
    List {
        /// Bundle type: enum, state, ownedField, version, build
        #[arg(long, short = 't', default_value = "enum")]
        bundle_type: String,
    },
    /// Create a new bundle with optional initial values
    #[command(visible_alias = "c")]
    Create {
        /// Bundle name
        name: String,
        /// Bundle type: enum, state
        #[arg(long, short = 't', default_value = "enum")]
        bundle_type: String,
        /// Initial values (comma-separated)
        #[arg(long, value_delimiter = ',')]
        values: Vec<String>,
        /// Value(s) that represent resolved state (for state bundles, comma-separated)
        #[arg(long, value_delimiter = ',')]
        resolved: Vec<String>,
    },
    /// Add a value to an existing bundle
    AddValue {
        /// Bundle ID
        bundle_id: String,
        /// Bundle type: enum, state
        #[arg(long, short = 't', required = true)]
        bundle_type: String,
        /// Value name to add
        #[arg(long, required = true)]
        value: String,
        /// Mark this value as resolved (for state bundles)
        #[arg(long)]
        resolved: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum TagCommands {
    /// List all available tags
    #[command(visible_alias = "ls")]
    List,
    /// Create a new tag/label
    #[command(visible_alias = "c")]
    Create {
        /// Tag name
        name: String,
        /// Color hex string (e.g., "#d73a4a" or "d73a4a")
        #[arg(long = "tag-color")]
        tag_color: Option<String>,
        /// Description
        #[arg(long, short = 'd', allow_hyphen_values = true)]
        description: Option<String>,
        /// Read body text from a file ("-" for stdin), sets description
        #[arg(long, value_name = "PATH", conflicts_with = "description")]
        body_file: Option<PathBuf>,
    },
    /// Delete a tag/label
    #[command(visible_alias = "rm")]
    Delete {
        /// Tag name to delete
        name: String,
    },
    /// Update a tag/label
    #[command(visible_alias = "u")]
    Update {
        /// Current tag name
        name: String,
        /// New name (rename)
        #[arg(long)]
        new_name: Option<String>,
        /// New color hex string
        #[arg(long = "tag-color")]
        tag_color: Option<String>,
        /// New description
        #[arg(long, short = 'd', allow_hyphen_values = true)]
        description: Option<String>,
        /// Read body text from a file ("-" for stdin), sets description
        #[arg(long, value_name = "PATH", conflicts_with = "description")]
        body_file: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ArticleCommands {
    /// Get article by ID
    #[command(visible_alias = "g")]
    Get {
        /// Article ID (e.g., PROJ-A-1 or database ID)
        id: String,
    },
    /// List articles
    #[command(visible_alias = "ls")]
    List {
        /// Filter by project ID or shortName
        #[arg(long, short = 'p')]
        project: Option<String>,
        /// Maximum number of results
        #[arg(long, default_value_t = 20, conflicts_with = "all")]
        limit: usize,
        /// Number of results to skip
        #[arg(long, default_value_t = 0, conflicts_with = "all")]
        skip: usize,
        /// Fetch all articles (paginate automatically)
        #[arg(long)]
        all: bool,
    },
    /// Search articles
    #[command(visible_alias = "s", visible_alias = "find")]
    Search {
        /// Search query
        query: String,
        /// Maximum number of results
        #[arg(long, default_value_t = 20, conflicts_with = "all")]
        limit: usize,
        /// Number of results to skip
        #[arg(long, default_value_t = 0, conflicts_with = "all")]
        skip: usize,
        /// Fetch all results (paginate automatically)
        #[arg(long)]
        all: bool,
    },
    /// Create new article
    #[command(visible_alias = "new", visible_alias = "c")]
    Create {
        /// Project ID or shortName
        #[arg(long, short = 'p', required = true)]
        project: String,
        /// Article title
        #[arg(long, short = 's', required = true)]
        summary: String,
        /// Article content (Markdown)
        #[arg(long, short = 'c', allow_hyphen_values = true)]
        content: Option<String>,
        /// Read body text from a file ("-" for stdin), sets content
        #[arg(long, value_name = "PATH", conflicts_with_all = ["content", "content_file"])]
        body_file: Option<PathBuf>,
        /// Read content from file (hidden, use --body-file instead)
        #[arg(long, conflicts_with_all = ["content", "body_file"], hide = true)]
        content_file: Option<PathBuf>,
        /// Parent article ID (for creating child articles)
        #[arg(long)]
        parent: Option<String>,
        /// Tag name (can be repeated)
        #[arg(long = "tag", short = 't')]
        tags: Vec<String>,
    },
    /// Update existing article
    #[command(visible_alias = "u")]
    Update {
        /// Article ID
        id: String,
        /// New title
        #[arg(long, short = 's')]
        summary: Option<String>,
        /// New content (Markdown)
        #[arg(long, short = 'c', allow_hyphen_values = true)]
        content: Option<String>,
        /// Read body text from a file ("-" for stdin), sets content
        #[arg(long, value_name = "PATH", conflicts_with_all = ["content", "content_file"])]
        body_file: Option<PathBuf>,
        /// Read content from file (hidden, use --body-file instead)
        #[arg(long, conflicts_with_all = ["content", "body_file"], hide = true)]
        content_file: Option<PathBuf>,
        /// Tag name (can be repeated)
        #[arg(long = "tag", short = 't')]
        tags: Vec<String>,
    },
    /// Delete article by ID
    #[command(visible_alias = "rm", visible_alias = "del")]
    Delete {
        /// Article ID
        id: String,
    },
    /// Show article hierarchy (children)
    Tree {
        /// Article ID to show children for
        id: String,
    },
    /// Move article to new parent
    Move {
        /// Article ID to move
        id: String,
        /// New parent article ID (omit to move to root)
        #[arg(long)]
        parent: Option<String>,
    },
    /// List attachments on an article
    Attachments {
        /// Article ID
        id: String,
    },
    /// Upload attachment(s) to an article
    Attach {
        /// Article ID
        id: String,
        /// File path(s) to upload
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Override the uploaded filename; only valid with one file
        #[arg(long)]
        name: Option<String>,
        /// Override the uploaded MIME type; only valid with one file
        #[arg(long = "mime-type")]
        mime_type: Option<String>,
        /// Backend attachment comment, where supported
        #[arg(long)]
        comment: Option<String>,
        /// Suppress notifications where the backend supports it
        #[arg(long)]
        silent: bool,
        /// Mark the article/wiki attachment update as minor where supported
        #[arg(long)]
        minor_edit: bool,
    },
    /// Add a comment to an article
    #[command(visible_alias = "cmt")]
    Comment {
        /// Article ID
        id: String,
        /// Comment text
        #[arg(
            short = 'm',
            long = "message",
            required_unless_present = "body_file",
            allow_hyphen_values = true
        )]
        text: Option<String>,
        /// Read comment text from a file ("-" for stdin)
        #[arg(long, value_name = "PATH", conflicts_with = "text")]
        body_file: Option<PathBuf>,
        /// File path(s) to attach to this comment
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
        /// Override the uploaded filename; only valid with one attached file
        #[arg(long)]
        name: Option<String>,
        /// Override the uploaded MIME type; only valid with one attached file
        #[arg(long = "mime-type")]
        mime_type: Option<String>,
        /// Suppress notifications where the backend supports it
        #[arg(long)]
        silent: bool,
    },
    /// List comments on an article
    Comments {
        /// Article ID
        id: String,
        /// Maximum number of comments to show
        #[arg(long, default_value_t = 10, conflicts_with = "all")]
        limit: usize,
        /// Fetch all comments (paginate automatically)
        #[arg(long)]
        all: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALIASES: [(&str, Backend); 5] = [
        ("yt", Backend::YouTrack),
        ("j", Backend::Jira),
        ("gh", Backend::GitHub),
        ("gl", Backend::GitLab),
        ("lin", Backend::Linear),
    ];

    #[test]
    fn backend_deserializes_every_name_and_alias_the_flag_accepts() {
        for backend in Backend::ALL {
            let value = backend.to_possible_value().unwrap();
            for name in value.get_name_and_aliases() {
                let parsed: Backend = serde_json::from_value(serde_json::json!(name)).unwrap();
                assert_eq!(parsed, backend, "{name}");
                let flag = Cli::try_parse_from(["track", "-b", name, "config", "path"]).unwrap();
                assert_eq!(flag.backend, Some(backend), "{name}");
            }
        }
        for (alias, backend) in ALIASES {
            assert_eq!(Backend::parse_name(alias), Ok(backend));
        }
    }

    #[test]
    fn backend_serializes_to_the_full_name() {
        for (alias, backend) in ALIASES {
            let json = serde_json::to_value(Backend::parse_name(alias).unwrap()).unwrap();
            assert_eq!(json, serde_json::json!(backend.to_string()));
        }
    }

    #[test]
    fn backend_rejects_unknown_names_listing_every_spelling() {
        let err = serde_json::from_value::<Backend>(serde_json::json!("nope")).unwrap_err();
        assert_eq!(
            err.to_string(),
            "unknown backend 'nope': expected one of youtrack (yt), jira (j), github (gh), gitlab (gl), linear (lin)"
        );
        // Case-sensitive, like the flag.
        assert!(Backend::parse_name("GH").is_err());
        assert!(Cli::try_parse_from(["track", "-b", "GH", "config", "path"]).is_err());
    }

    #[test]
    fn subcommand_help_names_every_global_option() {
        let command = Cli::parsing_command();
        let globals: Vec<&clap::Arg> = command
            .get_arguments()
            .filter(|arg| arg.is_global_set())
            .collect();
        assert!(globals.len() >= 10, "{} globals", globals.len());
        let issue = command.find_subcommand("issue").unwrap();
        for sub in [
            command.find_subcommand("cache").unwrap(),
            issue.find_subcommand("get").unwrap(),
        ] {
            let note = sub
                .get_after_help()
                .expect("a global options note")
                .to_string();
            assert!(note.starts_with("Global options (-o, "), "{note}");
            for arg in &globals {
                let flag = match (arg.get_short(), arg.get_long()) {
                    (Some(short), _) => format!("-{short}"),
                    (None, Some(long)) => format!("--{long}"),
                    (None, None) => panic!("global {:?} has no flag", arg.get_id()),
                };
                assert!(
                    note.contains(&format!("{flag},")) || note.contains(&format!("{flag})")),
                    "{} help does not name {flag}: {note}",
                    sub.get_name()
                );
            }
        }
    }

    #[test]
    fn parses_global_flags_for_issue_get() {
        let cli = Cli::parse_from([
            "track",
            "--format",
            "json",
            "--url",
            "https://youtrack.example.com",
            "--token",
            "perm:token",
            "issue",
            "get",
            "PROJ-1",
        ]);

        assert!(matches!(cli.format, CliFormat::Json));
        assert_eq!(cli.url.as_deref(), Some("https://youtrack.example.com"));
        assert_eq!(cli.token.as_deref(), Some("perm:token"));

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Get { id, full } => {
                    assert_eq!(id, "PROJ-1");
                    assert!(!full); // Default is false
                }
                _ => panic!("expected issue get"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_issue_search_select_jsonl() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "search",
            "q",
            "--select",
            "id_readable,summary",
            "-o",
            "jsonl",
        ]);

        assert_eq!(cli.select.as_deref(), Some("id_readable,summary"));
        assert!(matches!(cli.format, CliFormat::Jsonl));
        assert!(cli.format.is_jsonl());
        assert_eq!(cli.format.output(), OutputFormat::Json);
    }

    #[test]
    fn parses_issue_create_parameters() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "--project",
            "PROJ",
            "--summary",
            "Test summary",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Create {
                    project,
                    summary,
                    description,
                    json,
                    ..
                } => {
                    assert_eq!(project.as_deref(), Some("PROJ"));
                    assert_eq!(summary.as_deref(), Some("Test summary"));
                    assert!(description.is_none());
                    assert!(json.is_none());
                }
                _ => panic!("expected issue create"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_config_path_flag() {
        let cli = Cli::parse_from([
            "track",
            "--config",
            "/tmp/track-config.toml",
            "project",
            "list",
        ]);

        assert_eq!(cli.config, Some(PathBuf::from("/tmp/track-config.toml")));
    }

    #[test]
    fn rejects_create_json_with_fields() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "create",
            "--json",
            "{\"summary\":\"Test\",\"project\":\"PROJ\"}",
            "--summary",
            "Oops",
            "--project",
            "PROJ",
        ]);

        assert!(result.is_err());
    }

    #[test]
    fn rejects_update_without_fields() {
        let result = Cli::try_parse_from(["track", "issue", "update", "PROJ-1"]);

        assert!(result.is_err());
    }

    #[test]
    fn parses_update_json_payload() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1",
            "--json",
            "{\"summary\":\"Updated\"}",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update { ids, json, .. } => {
                    assert_eq!(ids, vec!["PROJ-1"]);
                    assert_eq!(json.as_deref(), Some("{\"summary\":\"Updated\"}"));
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_article_attach_with_options() {
        let cli = Cli::parse_from([
            "track",
            "article",
            "attach",
            "KB-A-1",
            "image.png",
            "--name",
            "diagram.png",
            "--mime-type",
            "image/png",
            "--comment",
            "reference image",
            "--silent",
            "--minor-edit",
        ]);

        match cli.command {
            Commands::Article { action } => match action {
                ArticleCommands::Attach {
                    id,
                    paths,
                    name,
                    mime_type,
                    comment,
                    silent,
                    minor_edit,
                } => {
                    assert_eq!(id, "KB-A-1");
                    assert_eq!(paths, vec![PathBuf::from("image.png")]);
                    assert_eq!(name.as_deref(), Some("diagram.png"));
                    assert_eq!(mime_type.as_deref(), Some("image/png"));
                    assert_eq!(comment.as_deref(), Some("reference image"));
                    assert!(silent);
                    assert!(minor_edit);
                }
                _ => panic!("expected article attach"),
            },
            _ => panic!("expected article command"),
        }
    }

    #[test]
    fn parses_article_comment_with_attach() {
        let cli = Cli::parse_from([
            "track",
            "article",
            "comment",
            "KB-A-1",
            "-m",
            "See attached",
            "--attach",
            "image.png",
            "--name",
            "diagram.png",
            "--mime-type",
            "image/png",
        ]);

        match cli.command {
            Commands::Article { action } => match action {
                ArticleCommands::Comment {
                    id,
                    text,
                    attach,
                    name,
                    mime_type,
                    ..
                } => {
                    assert_eq!(id, "KB-A-1");
                    assert_eq!(text.as_deref(), Some("See attached"));
                    assert_eq!(attach, vec![PathBuf::from("image.png")]);
                    assert_eq!(name.as_deref(), Some("diagram.png"));
                    assert_eq!(mime_type.as_deref(), Some("image/png"));
                }
                _ => panic!("expected article comment"),
            },
            _ => panic!("expected article command"),
        }
    }

    #[test]
    fn rejects_article_comment_attach_without_text() {
        let result = Cli::try_parse_from([
            "track",
            "article",
            "comment",
            "KB-A-1",
            "--attach",
            "image.png",
        ]);

        assert!(result.is_err());
    }

    #[test]
    fn parses_create_with_custom_fields_and_tags() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Bug fix",
            "--state",
            "Open",
            "--priority",
            "Major",
            "--assignee",
            "john.doe",
            "--tag",
            "bug",
            "--tag",
            "urgent",
            "--field",
            "Type=Bug",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Create {
                    project,
                    summary,
                    state,
                    priority,
                    assignee,
                    tags,
                    fields,
                    ..
                } => {
                    assert_eq!(project.as_deref(), Some("PROJ"));
                    assert_eq!(summary.as_deref(), Some("Bug fix"));
                    assert_eq!(state.as_deref(), Some("Open"));
                    assert_eq!(priority.as_deref(), Some("Major"));
                    assert_eq!(assignee.as_deref(), Some("john.doe"));
                    assert_eq!(tags, vec!["bug", "urgent"]);
                    assert_eq!(fields, vec!["Type=Bug"]);
                }
                _ => panic!("expected issue create"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_update_with_state_only() {
        let cli = Cli::parse_from(["track", "issue", "update", "PROJ-1", "--state", "Resolved"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update { ids, state, .. } => {
                    assert_eq!(ids, vec!["PROJ-1"]);
                    assert_eq!(state.as_deref(), Some("Resolved"));
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_create_with_parent_flag() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Subtask summary",
            "--parent",
            "PROJ-100",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Create {
                    project,
                    summary,
                    parent,
                    ..
                } => {
                    assert_eq!(project.as_deref(), Some("PROJ"));
                    assert_eq!(summary.as_deref(), Some("Subtask summary"));
                    assert_eq!(parent.as_deref(), Some("PROJ-100"));
                }
                _ => panic!("expected issue create"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_create_without_parent_flag() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Regular issue",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Create { parent, .. } => {
                    assert!(parent.is_none());
                }
                _ => panic!("expected issue create"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_update_with_parent_flag() {
        let cli = Cli::parse_from(["track", "issue", "update", "PROJ-1", "--parent", "PROJ-100"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update {
                    ids,
                    parent,
                    summary,
                    ..
                } => {
                    assert_eq!(ids, vec!["PROJ-1"]);
                    assert_eq!(parent.as_deref(), Some("PROJ-100"));
                    assert!(summary.is_none());
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn rejects_update_json_with_parent_flag() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1",
            "--json",
            r#"{"summary":"X"}"#,
            "--parent",
            "PROJ-100",
        ]);
        assert!(result.is_err());
    }

    #[test]
    fn parses_comment_command() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "comment",
            "PROJ-123",
            "-m",
            "This is a comment",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Comment { id, text, .. } => {
                    assert_eq!(id, "PROJ-123");
                    assert_eq!(text.as_deref(), Some("This is a comment"));
                }
                _ => panic!("expected issue comment"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_issue_attachments_command() {
        let cli = Cli::parse_from(["track", "issue", "attachments", "PROJ-123"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Attachments { id } => {
                    assert_eq!(id, "PROJ-123");
                }
                _ => panic!("expected issue attachments"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_issue_attach_command() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "attach",
            "PROJ-123",
            "report.txt",
            "--name",
            "custom.txt",
            "--mime-type",
            "text/plain",
            "--comment",
            "supporting material",
            "--silent",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Attach {
                    id,
                    paths,
                    name,
                    mime_type,
                    comment,
                    silent,
                } => {
                    assert_eq!(id, "PROJ-123");
                    assert_eq!(paths, vec![PathBuf::from("report.txt")]);
                    assert_eq!(name.as_deref(), Some("custom.txt"));
                    assert_eq!(mime_type.as_deref(), Some("text/plain"));
                    assert_eq!(comment.as_deref(), Some("supporting material"));
                    assert!(silent);
                }
                _ => panic!("expected issue attach"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_issue_comment_with_attachment() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "comment",
            "PROJ-123",
            "-m",
            "See attached",
            "--attach",
            "evidence.log",
            "--name",
            "evidence.txt",
            "--mime-type",
            "text/plain",
            "--silent",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Comment {
                    id,
                    text,
                    attach,
                    name,
                    mime_type,
                    silent,
                    ..
                } => {
                    assert_eq!(id, "PROJ-123");
                    assert_eq!(text.as_deref(), Some("See attached"));
                    assert_eq!(attach, vec![PathBuf::from("evidence.log")]);
                    assert_eq!(name.as_deref(), Some("evidence.txt"));
                    assert_eq!(mime_type.as_deref(), Some("text/plain"));
                    assert!(silent);
                }
                _ => panic!("expected issue comment"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn rejects_issue_comment_attachment_without_message_or_body_file() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "comment",
            "PROJ-123",
            "--attach",
            "evidence.log",
        ]);
        assert!(
            result.is_err(),
            "comment attachments still require comment text"
        );
    }

    #[test]
    fn parses_comments_command() {
        let cli = Cli::parse_from(["track", "issue", "comments", "PROJ-123", "--limit", "5"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Comments { id, limit, all } => {
                    assert_eq!(id, "PROJ-123");
                    assert_eq!(limit, 5);
                    assert!(!all);
                }
                _ => panic!("expected issue comments"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_link_command_with_default_type() {
        let cli = Cli::parse_from(["track", "issue", "link", "PROJ-123", "PROJ-456"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Link {
                    source,
                    target,
                    link_type,
                } => {
                    assert_eq!(source, "PROJ-123");
                    assert_eq!(target, "PROJ-456");
                    assert_eq!(link_type, "relates");
                }
                _ => panic!("expected issue link"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_link_command_with_custom_type() {
        let cli = Cli::parse_from([
            "track", "issue", "link", "PROJ-123", "PROJ-456", "-t", "depends",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Link {
                    source,
                    target,
                    link_type,
                } => {
                    assert_eq!(source, "PROJ-123");
                    assert_eq!(target, "PROJ-456");
                    assert_eq!(link_type, "depends");
                }
                _ => panic!("expected issue link"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_unlink_command() {
        let cli = Cli::parse_from(["track", "issue", "unlink", "PROJ-123", "142-3t/PROJ-456"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Unlink { source, link_id } => {
                    assert_eq!(source, "PROJ-123");
                    assert_eq!(link_id, "142-3t/PROJ-456");
                }
                _ => panic!("expected issue unlink"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_unlink_alias() {
        let cli = Cli::parse_from(["track", "issue", "ul", "PROJ-123", "abc123"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Unlink { source, link_id } => {
                    assert_eq!(source, "PROJ-123");
                    assert_eq!(link_id, "abc123");
                }
                _ => panic!("expected issue unlink via alias"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_start_command_with_defaults() {
        let cli = Cli::parse_from(["track", "issue", "start", "PROJ-123"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Start { ids, field, state } => {
                    assert_eq!(ids, vec!["PROJ-123"]);
                    assert_eq!(field, None, "field defaults to schema auto-resolution");
                    assert_eq!(state, None, "state defaults to the backend's own");
                }
                _ => panic!("expected issue start"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_complete_command_with_custom_values() {
        let cli = Cli::parse_from([
            "track", "issue", "complete", "PROJ-123", "--field", "State", "--state", "Resolved",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Complete { ids, field, state } => {
                    assert_eq!(ids, vec!["PROJ-123"]);
                    assert_eq!(field.as_deref(), Some("State"));
                    assert_eq!(state.as_deref(), Some("Resolved"));
                }
                _ => panic!("expected issue complete"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_done_alias_for_complete() {
        let cli = Cli::parse_from(["track", "issue", "done", "PROJ-123"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Complete { ids, .. } => {
                    assert_eq!(ids, vec!["PROJ-123"]);
                }
                _ => panic!("expected issue complete via done alias"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_get_with_full_flag() {
        let cli = Cli::parse_from(["track", "issue", "get", "PROJ-123", "--full"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Get { id, full } => {
                    assert_eq!(id, "PROJ-123");
                    assert!(full);
                }
                _ => panic!("expected issue get"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_init_command() {
        let cli = Cli::parse_from([
            "track",
            "init",
            "--url",
            "https://youtrack.example.com",
            "--token",
            "perm:xxx",
        ]);

        match cli.command {
            Commands::Init {
                url,
                token,
                project,
                backend,
                email,
                skills,
                global,
            } => {
                assert_eq!(url.as_deref(), Some("https://youtrack.example.com"));
                assert_eq!(token.as_deref(), Some("perm:xxx"));
                assert!(project.is_none());
                assert!(matches!(backend, Backend::YouTrack)); // Default
                assert!(email.is_none());
                assert!(!skills);
                assert!(!global);
            }
            _ => panic!("expected init command"),
        }
    }

    #[test]
    fn parses_init_command_with_project() {
        let cli = Cli::parse_from([
            "track",
            "init",
            "--url",
            "https://youtrack.example.com",
            "--token",
            "perm:xxx",
            "--project",
            "PROJ",
        ]);

        match cli.command {
            Commands::Init {
                url,
                token,
                project,
                backend,
                ..
            } => {
                assert_eq!(url.as_deref(), Some("https://youtrack.example.com"));
                assert_eq!(token.as_deref(), Some("perm:xxx"));
                assert_eq!(project.as_deref(), Some("PROJ"));
                assert!(matches!(backend, Backend::YouTrack));
            }
            _ => panic!("expected init command"),
        }
    }

    #[test]
    fn parses_init_command_with_jira_backend() {
        let cli = Cli::parse_from([
            "track",
            "init",
            "--url",
            "https://example.atlassian.net",
            "--token",
            "api-token",
            "--backend",
            "jira",
            "--email",
            "test@example.com",
        ]);

        match cli.command {
            Commands::Init {
                url,
                token,
                backend,
                email,
                ..
            } => {
                assert_eq!(url.as_deref(), Some("https://example.atlassian.net"));
                assert_eq!(token.as_deref(), Some("api-token"));
                assert!(matches!(backend, Backend::Jira));
                assert_eq!(email.as_deref(), Some("test@example.com"));
            }
            _ => panic!("expected init command"),
        }
    }

    #[test]
    fn parses_init_command_with_github_project() {
        let cli = Cli::parse_from([
            "track",
            "init",
            "--url",
            "https://api.github.com",
            "--token",
            "ghp-token",
            "--backend",
            "github",
            "--project",
            "owner/repo",
        ]);

        match cli.command {
            Commands::Init {
                url,
                token,
                backend,
                project,
                ..
            } => {
                assert_eq!(url.as_deref(), Some("https://api.github.com"));
                assert_eq!(token.as_deref(), Some("ghp-token"));
                assert!(matches!(backend, Backend::GitHub));
                assert_eq!(project.as_deref(), Some("owner/repo"));
            }
            _ => panic!("expected init command"),
        }
    }

    #[test]
    fn parses_init_skills_only() {
        let cli = Cli::parse_from(["track", "init", "--skills"]);

        match cli.command {
            Commands::Init {
                url, token, skills, ..
            } => {
                assert!(url.is_none());
                assert!(token.is_none());
                assert!(skills);
            }
            _ => panic!("expected init command"),
        }
    }

    #[test]
    fn rejects_init_without_url() {
        let result = Cli::try_parse_from(["track", "init", "--token", "perm:xxx"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_init_without_token() {
        let result = Cli::try_parse_from(["track", "init", "--url", "https://example.com"]);
        assert!(result.is_err());
    }

    #[test]
    fn parses_open_command_with_issue_id() {
        let cli = Cli::parse_from(["track", "open", "PROJ-123"]);

        match cli.command {
            Commands::Open { id } => {
                assert_eq!(id.as_deref(), Some("PROJ-123"));
            }
            _ => panic!("expected open command"),
        }
    }

    #[test]
    fn parses_open_command_without_id() {
        let cli = Cli::parse_from(["track", "open"]);

        match cli.command {
            Commands::Open { id } => {
                assert!(id.is_none());
            }
            _ => panic!("expected open command"),
        }
    }

    #[test]
    fn parses_config_test_command() {
        let cli = Cli::parse_from(["track", "config", "test"]);

        match cli.command {
            Commands::Config { action } => match action {
                ConfigCommands::Test => {}
                _ => panic!("expected config test"),
            },
            _ => panic!("expected config command"),
        }
    }

    #[test]
    fn parses_config_backend_command() {
        let cli = Cli::parse_from(["track", "config", "backend", "jira"]);

        match cli.command {
            Commands::Config { action } => match action {
                ConfigCommands::Backend { backend } => {
                    assert!(matches!(backend, Backend::Jira));
                }
                _ => panic!("expected config backend"),
            },
            _ => panic!("expected config command"),
        }
    }

    #[test]
    fn parses_config_backend_with_alias() {
        let cli = Cli::parse_from(["track", "config", "backend", "yt"]);

        match cli.command {
            Commands::Config { action } => match action {
                ConfigCommands::Backend { backend } => {
                    assert!(matches!(backend, Backend::YouTrack));
                }
                _ => panic!("expected config backend"),
            },
            _ => panic!("expected config command"),
        }
    }

    #[test]
    fn parses_external_subcommand_as_issue_shortcut() {
        let cli = Cli::parse_from(["track", "PROJ-123"]);

        match cli.command {
            Commands::External(args) => {
                assert_eq!(args, vec!["PROJ-123"]);
            }
            _ => panic!("expected external subcommand"),
        }
    }

    #[test]
    fn parses_config_set_command() {
        let cli = Cli::parse_from(["track", "config", "set", "jira.email", "test@example.com"]);

        match cli.command {
            Commands::Config { action } => match action {
                ConfigCommands::Set { key, value, global } => {
                    assert_eq!(key, "jira.email");
                    assert_eq!(value, "test@example.com");
                    assert!(!global);
                }
                _ => panic!("expected config set"),
            },
            _ => panic!("expected config command"),
        }
    }

    #[test]
    fn parses_config_get_command() {
        let cli = Cli::parse_from(["track", "config", "get", "backend"]);

        match cli.command {
            Commands::Config { action } => match action {
                ConfigCommands::Get { key } => {
                    assert_eq!(key, "backend");
                }
                _ => panic!("expected config get"),
            },
            _ => panic!("expected config command"),
        }
    }

    #[test]
    fn parses_config_keys_command() {
        let cli = Cli::parse_from(["track", "config", "keys"]);

        match cli.command {
            Commands::Config { action } => {
                assert!(matches!(action, ConfigCommands::Keys));
            }
            _ => panic!("expected config command"),
        }
    }

    #[test]
    fn parses_context_command() {
        let cli = Cli::parse_from(["track", "context"]);

        match cli.command {
            Commands::Context {
                project,
                refresh,
                include_issues,
                issue_limit,
            } => {
                assert!(project.is_none());
                assert!(!refresh);
                assert!(!include_issues);
                assert_eq!(issue_limit, 10);
            }
            _ => panic!("expected context command"),
        }
    }

    #[test]
    fn parses_context_command_with_flags() {
        let cli = Cli::parse_from([
            "track",
            "context",
            "--project",
            "PROJ",
            "--refresh",
            "--include-issues",
            "--issue-limit",
            "25",
        ]);

        match cli.command {
            Commands::Context {
                project,
                refresh,
                include_issues,
                issue_limit,
            } => {
                assert_eq!(project.as_deref(), Some("PROJ"));
                assert!(refresh);
                assert!(include_issues);
                assert_eq!(issue_limit, 25);
            }
            _ => panic!("expected context command"),
        }
    }

    #[test]
    fn parses_context_alias() {
        let cli = Cli::parse_from(["track", "ctx"]);

        assert!(matches!(cli.command, Commands::Context { .. }));
    }

    #[test]
    fn parses_search_with_query() {
        let cli = Cli::parse_from(["track", "issue", "search", "project: PROJ #Unresolved"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Search {
                    query,
                    template,
                    project,
                    limit,
                    skip,
                    all,
                } => {
                    assert_eq!(query.as_deref(), Some("project: PROJ #Unresolved"));
                    assert!(template.is_none());
                    assert!(project.is_none());
                    assert_eq!(limit, 20);
                    assert_eq!(skip, 0);
                    assert!(!all);
                }
                _ => panic!("expected issue search"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_search_with_template() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "search",
            "--template",
            "unresolved",
            "--project",
            "PROJ",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Search {
                    query,
                    template,
                    project,
                    ..
                } => {
                    assert!(query.is_none());
                    assert_eq!(template.as_deref(), Some("unresolved"));
                    assert_eq!(project.as_deref(), Some("PROJ"));
                }
                _ => panic!("expected issue search"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_search_with_template_short_flags() {
        let cli = Cli::parse_from(["track", "i", "s", "-T", "my_issues", "-p", "PROJ"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Search {
                    query,
                    template,
                    project,
                    ..
                } => {
                    assert!(query.is_none());
                    assert_eq!(template.as_deref(), Some("my_issues"));
                    assert_eq!(project.as_deref(), Some("PROJ"));
                }
                _ => panic!("expected issue search"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn rejects_search_with_both_query_and_template() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "search",
            "some query",
            "--template",
            "unresolved",
        ]);

        assert!(result.is_err());
    }

    #[test]
    fn parses_create_with_validate_flag() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Test",
            "--validate",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Create {
                    validation,
                    dry_run,
                    ..
                } => {
                    assert!(validation.validate);
                    assert!(!dry_run);
                }
                _ => panic!("expected issue create"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_create_with_validate_and_dry_run() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Test",
            "--validate",
            "--dry-run",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Create {
                    validation,
                    dry_run,
                    ..
                } => {
                    assert!(validation.validate);
                    assert!(dry_run);
                }
                _ => panic!("expected issue create"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn dry_run_no_longer_needs_validate() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Test",
            "--dry-run",
        ]);

        match cli.command {
            Commands::Issue {
                action:
                    IssueCommands::Create {
                        validation,
                        dry_run,
                        ..
                    },
            } => {
                assert!(dry_run);
                assert_eq!(validation, ValidationArgs::default());
                assert_eq!(validation.requested(), None);
            }
            _ => panic!("expected issue create"),
        }
    }

    #[test]
    fn no_validate_conflicts_with_validate_and_dry_run() {
        for flag in ["--validate", "--dry-run"] {
            let result = Cli::try_parse_from([
                "track",
                "issue",
                "update",
                "PROJ-1",
                "--field",
                "Priority=High",
                "--no-validate",
                flag,
            ]);
            assert!(result.is_err(), "--no-validate must conflict with {flag}");
        }
    }

    #[test]
    fn shared_validation_flags_keep_their_conflicts() {
        // `--json` names the flattened args by id.
        for flag in ["--validate", "--no-validate"] {
            for command in [
                &["issue", "create", "--json", "{}"][..],
                &["issue", "update", "PROJ-1", "--json", "{}"][..],
            ] {
                let result = Cli::try_parse_from(["track"].iter().chain(command).chain([&flag]));
                assert!(result.is_err(), "--json must conflict with {flag}");
            }
        }
        let result =
            Cli::try_parse_from(["track", "apply", "p.json", "--validate", "--no-validate"]);
        assert!(result.is_err());
        // A plan-level dry run may still turn validation off.
        let cli = Cli::parse_from(["track", "apply", "p.json", "--dry-run", "--no-validate"]);
        let Commands::Apply { validation, .. } = cli.command else {
            panic!("expected apply command");
        };
        assert_eq!(
            validation.requested(),
            Some(crate::commands::issue::ValidationMode::Off)
        );
    }

    #[test]
    fn parses_update_with_validate_flag() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "update",
            "PROJ-123",
            "--field",
            "Priority=Major",
            "--validate",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update {
                    validation,
                    dry_run,
                    ..
                } => {
                    assert!(validation.validate);
                    assert!(!dry_run);
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_update_with_validate_and_dry_run() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "update",
            "PROJ-123",
            "--field",
            "State=Done",
            "--validate",
            "--dry-run",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update {
                    validation,
                    dry_run,
                    ..
                } => {
                    assert!(validation.validate);
                    assert!(dry_run);
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_cache_refresh_command() {
        let cli = Cli::parse_from(["track", "cache", "refresh"]);

        match cli.command {
            Commands::Cache { action } => match action {
                CacheCommands::Refresh { if_stale } => {
                    assert!(if_stale.is_none());
                }
                _ => panic!("expected cache refresh"),
            },
            _ => panic!("expected cache command"),
        }
    }

    #[test]
    fn parses_cache_refresh_with_if_stale() {
        let cli = Cli::parse_from(["track", "cache", "refresh", "--if-stale", "1h"]);

        match cli.command {
            Commands::Cache { action } => match action {
                CacheCommands::Refresh { if_stale } => {
                    assert_eq!(if_stale.as_deref(), Some("1h"));
                }
                _ => panic!("expected cache refresh"),
            },
            _ => panic!("expected cache command"),
        }
    }

    #[test]
    fn parses_cache_status_command() {
        let cli = Cli::parse_from(["track", "cache", "status"]);

        match cli.command {
            Commands::Cache { action } => {
                assert!(matches!(action, CacheCommands::Status));
            }
            _ => panic!("expected cache command"),
        }
    }

    // =========================================================================
    // Batch Operations Tests
    // =========================================================================

    #[test]
    fn parses_update_with_multiple_ids() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1,PROJ-2,PROJ-3",
            "--field",
            "Priority=Major",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update { ids, fields, .. } => {
                    assert_eq!(ids, vec!["PROJ-1", "PROJ-2", "PROJ-3"]);
                    assert_eq!(fields, vec!["Priority=Major"]);
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_delete_with_multiple_ids() {
        let cli = Cli::parse_from(["track", "issue", "delete", "PROJ-1,PROJ-2"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Delete { ids } => {
                    assert_eq!(ids, vec!["PROJ-1", "PROJ-2"]);
                }
                _ => panic!("expected issue delete"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_start_with_multiple_ids() {
        let cli = Cli::parse_from(["track", "issue", "start", "PROJ-1,PROJ-2,PROJ-3"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Start { ids, field, state } => {
                    assert_eq!(ids, vec!["PROJ-1", "PROJ-2", "PROJ-3"]);
                    assert_eq!(field, None, "field defaults to schema auto-resolution");
                    assert_eq!(state, None, "state defaults to the backend's own");
                }
                _ => panic!("expected issue start"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_complete_with_multiple_ids() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "complete",
            "PROJ-1,PROJ-2",
            "--state",
            "Done",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Complete { ids, state, .. } => {
                    assert_eq!(ids, vec!["PROJ-1", "PROJ-2"]);
                    assert_eq!(state.as_deref(), Some("Done"));
                }
                _ => panic!("expected issue complete"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_single_id_in_batch_commands() {
        // Single ID should work the same way - stored in a Vec with one element
        let cli = Cli::parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1",
            "--field",
            "Priority=Major",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update { ids, .. } => {
                    assert_eq!(ids, vec!["PROJ-1"]);
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    // =========================================================================
    // --body-file Tests
    // =========================================================================

    #[test]
    fn parses_issue_create_with_body_file() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Title",
            "--body-file",
            "/tmp/desc.md",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Create {
                    body_file,
                    description,
                    ..
                } => {
                    assert_eq!(body_file, Some(PathBuf::from("/tmp/desc.md")));
                    assert!(description.is_none());
                }
                _ => panic!("expected issue create"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_issue_update_with_body_file() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1",
            "--body-file",
            "desc.md",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update {
                    ids,
                    body_file,
                    description,
                    ..
                } => {
                    assert_eq!(ids, vec!["PROJ-1"]);
                    assert_eq!(body_file, Some(PathBuf::from("desc.md")));
                    assert!(description.is_none());
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_issue_update_body_file_satisfies_required_group() {
        // --body-file alone should satisfy the update_fields requirement
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1",
            "--body-file",
            "desc.md",
        ]);
        assert!(
            result.is_ok(),
            "body-file should satisfy update_fields group"
        );
    }

    #[test]
    fn rejects_issue_create_body_file_with_description() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Title",
            "--description",
            "inline",
            "--body-file",
            "file.md",
        ]);
        assert!(result.is_err(), "body-file and description should conflict");
    }

    #[test]
    fn rejects_issue_create_body_file_with_json() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "create",
            "--json",
            "{\"summary\":\"Test\"}",
            "--body-file",
            "file.md",
        ]);
        assert!(result.is_err(), "body-file and json should conflict");
    }

    #[test]
    fn rejects_issue_update_body_file_with_description() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1",
            "-d",
            "inline",
            "--body-file",
            "file.md",
        ]);
        assert!(result.is_err(), "body-file and description should conflict");
    }

    #[test]
    fn rejects_issue_update_body_file_with_json() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "update",
            "PROJ-1",
            "--json",
            "{\"summary\":\"Test\"}",
            "--body-file",
            "file.md",
        ]);
        assert!(result.is_err(), "body-file and json should conflict");
    }

    #[test]
    fn parses_issue_comment_with_body_file() {
        let cli = Cli::parse_from([
            "track",
            "issue",
            "comment",
            "PROJ-1",
            "--body-file",
            "comment.md",
        ]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Comment {
                    id,
                    text,
                    body_file,
                    ..
                } => {
                    assert_eq!(id, "PROJ-1");
                    assert!(text.is_none());
                    assert_eq!(body_file, Some(PathBuf::from("comment.md")));
                }
                _ => panic!("expected issue comment"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn rejects_issue_comment_without_message_or_body_file() {
        let result = Cli::try_parse_from(["track", "issue", "comment", "PROJ-1"]);
        assert!(
            result.is_err(),
            "comment requires either --message or --body-file"
        );
    }

    #[test]
    fn rejects_issue_comment_with_both_message_and_body_file() {
        let result = Cli::try_parse_from([
            "track",
            "issue",
            "comment",
            "PROJ-1",
            "-m",
            "inline",
            "--body-file",
            "file.md",
        ]);
        assert!(result.is_err(), "message and body-file should conflict");
    }

    #[test]
    fn parses_project_create_with_body_file() {
        let cli = Cli::parse_from([
            "track",
            "project",
            "create",
            "-n",
            "My Project",
            "-s",
            "PROJ",
            "--body-file",
            "desc.md",
        ]);

        match cli.command {
            Commands::Project { action } => match action {
                ProjectCommands::Create {
                    body_file,
                    description,
                    ..
                } => {
                    assert_eq!(body_file, Some(PathBuf::from("desc.md")));
                    assert!(description.is_none());
                }
                _ => panic!("expected project create"),
            },
            _ => panic!("expected project command"),
        }
    }

    #[test]
    fn parses_project_create_with_leader_flag() {
        let cli = Cli::parse_from([
            "track",
            "project",
            "create",
            "-n",
            "My Project",
            "-s",
            "PROJ",
            "-l",
            "alice",
        ]);

        match cli.command {
            Commands::Project { action } => match action {
                ProjectCommands::Create {
                    name,
                    short_name,
                    leader,
                    ..
                } => {
                    assert_eq!(name, "My Project");
                    assert_eq!(short_name, "PROJ");
                    assert_eq!(leader.as_deref(), Some("alice"));
                }
                _ => panic!("expected project create"),
            },
            _ => panic!("expected project command"),
        }
    }

    #[test]
    fn parses_tag_create_with_body_file() {
        let cli = Cli::parse_from(["track", "tags", "create", "bug", "--body-file", "desc.md"]);

        match cli.command {
            Commands::Tags { action } => match action {
                TagCommands::Create {
                    name,
                    body_file,
                    description,
                    ..
                } => {
                    assert_eq!(name, "bug");
                    assert_eq!(body_file, Some(PathBuf::from("desc.md")));
                    assert!(description.is_none());
                }
                _ => panic!("expected tag create"),
            },
            _ => panic!("expected tag command"),
        }
    }

    #[test]
    fn parses_tag_update_with_body_file() {
        let cli = Cli::parse_from(["track", "tags", "update", "bug", "--body-file", "desc.md"]);

        match cli.command {
            Commands::Tags { action } => match action {
                TagCommands::Update {
                    name,
                    body_file,
                    description,
                    ..
                } => {
                    assert_eq!(name, "bug");
                    assert_eq!(body_file, Some(PathBuf::from("desc.md")));
                    assert!(description.is_none());
                }
                _ => panic!("expected tag update"),
            },
            _ => panic!("expected tag command"),
        }
    }

    #[test]
    fn parses_article_create_with_body_file() {
        let cli = Cli::parse_from([
            "track",
            "article",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Title",
            "--body-file",
            "article.md",
        ]);

        match cli.command {
            Commands::Article { action } => match action {
                ArticleCommands::Create {
                    body_file,
                    content,
                    content_file,
                    ..
                } => {
                    assert_eq!(body_file, Some(PathBuf::from("article.md")));
                    assert!(content.is_none());
                    assert!(content_file.is_none());
                }
                _ => panic!("expected article create"),
            },
            _ => panic!("expected article command"),
        }
    }

    #[test]
    fn parses_article_create_with_content_file_backward_compat() {
        let cli = Cli::parse_from([
            "track",
            "article",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Title",
            "--content-file",
            "article.md",
        ]);

        match cli.command {
            Commands::Article { action } => match action {
                ArticleCommands::Create {
                    content_file,
                    body_file,
                    content,
                    ..
                } => {
                    assert_eq!(content_file, Some(PathBuf::from("article.md")));
                    assert!(body_file.is_none());
                    assert!(content.is_none());
                }
                _ => panic!("expected article create"),
            },
            _ => panic!("expected article command"),
        }
    }

    #[test]
    fn rejects_article_create_body_file_with_content() {
        let result = Cli::try_parse_from([
            "track",
            "article",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Title",
            "-c",
            "inline content",
            "--body-file",
            "file.md",
        ]);
        assert!(result.is_err(), "body-file and content should conflict");
    }

    #[test]
    fn rejects_article_create_body_file_with_content_file() {
        let result = Cli::try_parse_from([
            "track",
            "article",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Title",
            "--content-file",
            "old.md",
            "--body-file",
            "new.md",
        ]);
        assert!(
            result.is_err(),
            "body-file and content-file should conflict"
        );
    }

    #[test]
    fn parses_article_comment_with_body_file() {
        let cli = Cli::parse_from([
            "track",
            "article",
            "comment",
            "ART-1",
            "--body-file",
            "comment.md",
        ]);

        match cli.command {
            Commands::Article { action } => match action {
                ArticleCommands::Comment {
                    id,
                    text,
                    body_file,
                    ..
                } => {
                    assert_eq!(id, "ART-1");
                    assert!(text.is_none());
                    assert_eq!(body_file, Some(PathBuf::from("comment.md")));
                }
                _ => panic!("expected article comment"),
            },
            _ => panic!("expected article command"),
        }
    }

    #[test]
    fn rejects_batch_commands_without_ids() {
        // Without IDs these used to parse and report "0 issues <action>" as success.
        for args in [
            &["track", "issue", "update", "--state", "Done"][..],
            &["track", "issue", "delete"],
            &["track", "issue", "start"],
            &["track", "issue", "complete"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_err(),
                "expected missing IDs to be rejected: {args:?}"
            );
        }
    }

    #[test]
    fn accepts_markdown_text_starting_with_hyphen() {
        // Bullet lists, rules, and "-1" votes used to be rejected as unknown flags.
        let parse = |args: &[&str]| {
            Cli::try_parse_from(args).unwrap_or_else(|e| panic!("{args:?} rejected: {e}"))
        };

        let create = parse(&[
            "track",
            "article",
            "create",
            "-p",
            "KB",
            "-s",
            "Title",
            "-c",
            "- item one",
        ]);
        match create.command {
            Commands::Article {
                action: ArticleCommands::Create { content, .. },
            } => assert_eq!(content.as_deref(), Some("- item one")),
            _ => panic!("expected article create"),
        }

        let update = parse(&["track", "article", "update", "KB-A-1", "--content", "---"]);
        match update.command {
            Commands::Article {
                action: ArticleCommands::Update { content, .. },
            } => assert_eq!(content.as_deref(), Some("---")),
            _ => panic!("expected article update"),
        }

        let issue_comment = parse(&["track", "issue", "comment", "PROJ-1", "-m", "-1"]);
        match issue_comment.command {
            Commands::Issue {
                action: IssueCommands::Comment { text, .. },
            } => assert_eq!(text.as_deref(), Some("-1")),
            _ => panic!("expected issue comment"),
        }

        let article_comment = parse(&["track", "article", "comment", "KB-A-1", "-m", "- [ ] todo"]);
        match article_comment.command {
            Commands::Article {
                action: ArticleCommands::Comment { text, .. },
            } => assert_eq!(text.as_deref(), Some("- [ ] todo")),
            _ => panic!("expected article comment"),
        }
    }

    #[test]
    fn parses_issue_update_body_file_stdin_sentinel() {
        let cli = Cli::parse_from(["track", "issue", "update", "PROJ-1", "--body-file", "-"]);

        match cli.command {
            Commands::Issue { action } => match action {
                IssueCommands::Update { body_file, .. } => {
                    assert_eq!(body_file, Some(PathBuf::from("-")));
                }
                _ => panic!("expected issue update"),
            },
            _ => panic!("expected issue command"),
        }
    }

    #[test]
    fn parses_apply_command_with_plan_path() {
        let cli = Cli::parse_from(["track", "apply", "plan.json"]);

        match cli.command {
            Commands::Apply {
                plan,
                dry_run,
                validation,
                resume,
                allow_delete,
                ..
            } => {
                assert_eq!(plan, PathBuf::from("plan.json"));
                assert!(!dry_run);
                assert_eq!(validation.requested(), None);
                assert!(resume.is_none());
                assert!(!allow_delete);
            }
            _ => panic!("expected apply command"),
        }
    }

    #[test]
    fn parses_workflow_list_show_validate() {
        let list = Cli::parse_from(["track", "workflow", "list"]);
        assert!(matches!(
            list.command,
            Commands::Workflow {
                action: WorkflowCommands::List
            }
        ));

        let show = Cli::parse_from(["track", "-o", "json", "workflow", "show"]);
        assert!(matches!(show.format, CliFormat::Json));
        assert!(matches!(
            show.command,
            Commands::Workflow {
                action: WorkflowCommands::Show
            }
        ));

        let validate = Cli::parse_from(["track", "workflow", "validate"]);
        assert!(matches!(
            validate.command,
            Commands::Workflow {
                action: WorkflowCommands::Validate
            }
        ));
    }

    #[test]
    fn parses_apply_command_with_stdin_and_flags() {
        let cli = Cli::parse_from([
            "track",
            "apply",
            "-",
            "--dry-run",
            "--validate",
            "--resume",
            "state.json",
            "--allow-delete",
        ]);

        match cli.command {
            Commands::Apply {
                plan,
                dry_run,
                validation,
                resume,
                allow_delete,
                ..
            } => {
                assert_eq!(plan, PathBuf::from("-"));
                assert!(dry_run);
                assert_eq!(
                    validation.requested(),
                    Some(crate::commands::issue::ValidationMode::Strict)
                );
                assert_eq!(resume, Some(PathBuf::from("state.json")));
                assert!(allow_delete);
            }
            _ => panic!("expected apply command"),
        }
    }
}
