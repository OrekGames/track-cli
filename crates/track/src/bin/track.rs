//! Main-thread binary entrypoint for `track-cli` v3.0.
//!
//! Runs directly on the OS main thread (no 8 MiB worker thread spawn), passes
//! immutable [`OutputOpts`] / [`Presenter`] with zero mutable process globals,
//! dispatches offline commands before touching TLS roots, and guards against
//! `TRACK_MOCK_DIR` in `--no-default-features` release builds.

use std::process::ExitCode;

use anyhow::Result;

use track::app::{AppContext, ValidationMode};
use track::cli::{
    AgentCommands, ArticleCommands, BundleCommands, CacheCommands, Cli, CliFormat, ColorChoice,
    Commands, ConfigCommands, FieldCommands, IssueCommands, ProjectCommands, TagCommands,
};
use track::color;
use track::commands::{self, build_backend, cache_scope, open_cache};
use track::config::{self, Config};
use track::errors::{self, CliCode, CliError, ErrorFormat};
use track::output::{
    OUTPUT_ENV, OutputOpts, Presenter, Selection, output_error, parse_select_paths,
};
use track::ports::{Backend as BackendPort, MetadataCachePort, SnapshotLoad};
use track::token_guard;

const ERROR_FORMAT_ENV: &str = "TRACK_ERROR_FORMAT";
#[cfg(not(feature = "mock"))]
const MOCK_DIR_ENV: &str = "TRACK_MOCK_DIR";

fn main() -> ExitCode {
    cli_main()
}

/// Whether the process was started as `track prime --hook[=AGENT]`, judged from
/// raw arguments so hook invocations stay silent even if arguments fail to parse.
fn is_prime_hook_invocation<I: IntoIterator<Item = String>>(args: I) -> bool {
    let args: Vec<String> = args.into_iter().skip(1).collect();
    args.iter().any(|arg| arg == "prime")
        && args
            .iter()
            .any(|arg| arg == "--hook" || arg.starts_with("--hook="))
}

fn value_enum_from_env<T: clap::ValueEnum>(var: &str) -> Option<T> {
    let val = std::env::var(var).ok()?;
    T::from_str(val.trim(), true).ok()
}

fn command_supports_cli_jsonl(command: &Commands) -> bool {
    !matches!(command, Commands::Completions { .. })
}

fn is_read_only(command: &Commands) -> bool {
    match command {
        Commands::Issue { action } => {
            matches!(
                action.as_ref(),
                IssueCommands::Create(args) if args.dry_run
            ) || matches!(
                action.as_ref(),
                IssueCommands::Update(args) if args.dry_run
            ) || matches!(
                action.as_ref(),
                IssueCommands::Get { .. }
                    | IssueCommands::Search(_)
                    | IssueCommands::Inspect(_)
                    | IssueCommands::Attachments { .. }
                    | IssueCommands::Comments { .. }
                    | IssueCommands::History { .. }
            )
        }
        Commands::Project { action } => matches!(
            action.as_ref(),
            ProjectCommands::List | ProjectCommands::Get { .. } | ProjectCommands::Fields { .. }
        ),
        Commands::Tags { action } => matches!(action.as_ref(), TagCommands::List { .. }),
        Commands::Cache { action } => matches!(
            action.as_ref(),
            CacheCommands::Status | CacheCommands::Show | CacheCommands::Path
        ),
        Commands::Config { action } => matches!(
            action.as_ref(),
            ConfigCommands::Get { .. }
                | ConfigCommands::Show
                | ConfigCommands::Keys
                | ConfigCommands::Path
                | ConfigCommands::Test
        ),
        Commands::Article { action } => matches!(
            action.as_ref(),
            ArticleCommands::Get { .. }
                | ArticleCommands::List { .. }
                | ArticleCommands::Search { .. }
                | ArticleCommands::Tree { .. }
                | ArticleCommands::Attachments { .. }
                | ArticleCommands::Comments { .. }
        ),
        Commands::Field { action } => matches!(action.as_ref(), FieldCommands::List),
        Commands::Bundle { action } => matches!(action.as_ref(), BundleCommands::List { .. }),
        Commands::Agent { action } => matches!(action.as_ref(), AgentCommands::Status),
        Commands::Apply(args) => args.dry_run,
        Commands::Doctor(_)
        | Commands::Workflow { .. }
        | Commands::Context(_)
        | Commands::Prime(_)
        | Commands::Guide { .. }
        | Commands::Completions { .. }
        | Commands::External(_) => true,
        Commands::Init(_) | Commands::Open { .. } => false,
    }
}

/// Guard against running a release binary compiled with `--no-default-features`
/// when `TRACK_MOCK_DIR` is set, so mock runs never accidentally touch live trackers.
#[cfg(not(feature = "mock"))]
fn check_mock_feature_guard() -> Result<()> {
    if std::env::var_os(MOCK_DIR_ENV).is_some_and(|v| !v.is_empty()) {
        return Err(CliError::new(
            CliCode::InvalidInput,
            "`TRACK_MOCK_DIR` is set, but this release binary was compiled without `mock` support",
        )
        .with_hint("Unset TRACK_MOCK_DIR or build with default features (`cargo build -p track`).")
        .into());
    }
    Ok(())
}

#[cfg(feature = "mock")]
fn check_mock_feature_guard() -> Result<()> {
    Ok(())
}

/// Zero-overhead parser for the common `track prime` and `track prime --hook[=AGENT]`
/// session-start paths, avoiding constructing the 60-subcommand Clap tree on every
/// agent turn/session start. Falls back to full Clap parsing whenever extra flags
/// or unrecognized hook names are supplied.
fn try_fast_parse_prime() -> Option<Cli> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hook = match args.as_slice() {
        [cmd] if cmd == "prime" => None,
        [cmd, flag] if cmd == "prime" && flag == "--hook" => Some(track::cli::HookAgent::Claude),
        [cmd, flag] if cmd == "prime" => {
            let agent_name = flag.strip_prefix("--hook=")?;
            Some(<track::cli::HookAgent as clap::ValueEnum>::from_str(agent_name, true).ok()?)
        }
        _ => return None,
    };

    let format = value_enum_from_env::<CliFormat>(OUTPUT_ENV).unwrap_or(CliFormat::Agent);
    let error_format = value_enum_from_env::<ErrorFormat>(ERROR_FORMAT_ENV).unwrap_or(
        if format.render_mode().is_json() {
            ErrorFormat::Json
        } else {
            ErrorFormat::Text
        },
    );
    let backend = value_enum_from_env::<track::cli::Backend>("TRACKER_BACKEND");
    let config = std::env::var_os("TRACKER_CONFIG")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let url = std::env::var("TRACKER_URL").ok().filter(|v| !v.is_empty());
    let token = std::env::var("TRACKER_TOKEN")
        .ok()
        .filter(|v| !v.is_empty());
    let no_cache = std::env::var("TRACK_NO_CACHE").ok().is_some_and(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "n" | "off"
        )
    });

    Some(Cli {
        format,
        select: None,
        verbose: false,
        color: ColorChoice::Auto,
        backend,
        config,
        url,
        token,
        no_cache,
        error_format,
        command: Commands::Prime(Box::new(track::cli::PrimeArgs {
            project: None,
            hook,
            max_values: track::cli::DEFAULT_PRIME_MAX_VALUES,
        })),
    })
}

fn cli_main() -> ExitCode {
    let quiet_hook = is_prime_hook_invocation(std::env::args());
    let hook_input = if quiet_hook {
        commands::prime::prepare_hook()
    } else {
        None
    };

    let cli = if let Some(fast_cli) = try_fast_parse_prime() {
        fast_cli
    } else {
        let (mut cli, matches) = match Cli::try_parse_args() {
            Ok(parsed) => parsed,
            Err(_) if quiet_hook => {
                commands::prime::print_empty_hook_output();
                return ExitCode::SUCCESS;
            }
            Err(e) => e.exit(),
        };

        if matches.value_source("format") != Some(clap::parser::ValueSource::CommandLine)
            && let Some(format) = value_enum_from_env::<CliFormat>(OUTPUT_ENV)
        {
            cli.format = format;
        }

        if matches.value_source("error_format") != Some(clap::parser::ValueSource::CommandLine) {
            let from_env = value_enum_from_env::<ErrorFormat>(ERROR_FORMAT_ENV);
            cli.error_format = from_env.unwrap_or(if cli.format.render_mode().is_json() {
                ErrorFormat::Json
            } else {
                ErrorFormat::Text
            });
        }
        cli
    };
    let error_format = cli.error_format;

    if cli.format.is_agent() {
        color::init(ColorChoice::Never);
    } else {
        color::init(cli.color);
    }

    let mut error_cache: Option<track::adapters::FsMetadataCache> = None;
    let mut use_system_certs = false;

    if let Err(err) = run(
        cli,
        hook_input.as_ref(),
        &mut error_cache,
        &mut use_system_certs,
    ) {
        if quiet_hook {
            commands::prime::print_empty_hook_output();
            return ExitCode::SUCCESS;
        }
        let known_project_keys: Vec<String> = error_cache
            .as_ref()
            .and_then(|c| match c.load_snapshot() {
                Ok(SnapshotLoad::Usable(snap)) => {
                    Some(snap.projects.into_iter().map(|p| p.key).collect())
                }
                _ => None,
            })
            .unwrap_or_default();
        let report = output_error(&err, error_format, &known_project_keys, use_system_certs);
        return ExitCode::from(report.exit_code);
    }

    ExitCode::SUCCESS
}

fn run(
    cli: Cli,
    hook_input: Option<&commands::prime::HookInput>,
    error_cache: &mut Option<track::adapters::FsMetadataCache>,
    use_system_certs: &mut bool,
) -> Result<()> {
    let mode = cli.format.render_mode();
    if mode.is_jsonl() && !command_supports_cli_jsonl(&cli.command) {
        return Err(CliError::new(
            CliCode::InvalidInput,
            "jsonl output is unsupported for this command: it does not print JSON",
        )
        .into());
    }

    let selection = if let Some(select) = cli.select.as_deref() {
        if !mode.is_json() {
            return Err(CliError::new(
                CliCode::InvalidInput,
                "--select needs JSON output: add -o json or -o jsonl",
            )
            .into());
        }
        let paths = parse_select_paths(select);
        if paths.is_empty() {
            return Err(CliError::new(
                CliCode::InvalidInput,
                "--select requires at least one field path",
            )
            .into());
        }
        Some(Selection {
            paths,
            must_match: is_read_only(&cli.command),
        })
    } else {
        None
    };

    let output_opts = OutputOpts::new(mode, selection).with_verbose(cli.verbose);
    let presenter = Presenter::new(&output_opts);

    // ------------------------------------------------------------------------
    // Stage 1: Completely offline commands (zero config, cache, or TLS init)
    // ------------------------------------------------------------------------
    match &cli.command {
        Commands::Completions { shell } => {
            Cli::generate_completions(*shell);
            return Ok(());
        }
        Commands::Agent { action } => {
            return commands::agent::handle_agent(action, &presenter);
        }
        Commands::Guide { topic } => {
            return commands::agent::handle_guide(topic.as_deref(), &presenter);
        }
        Commands::Init(args) => {
            return commands::init::handle_init(args, &presenter);
        }
        Commands::Config { action } => match action.as_ref() {
            ConfigCommands::Show
            | ConfigCommands::Clear { .. }
            | ConfigCommands::Path
            | ConfigCommands::Keys
            | ConfigCommands::Set { .. }
            | ConfigCommands::Get { .. }
            | ConfigCommands::Untrust => {
                return commands::config::handle_config_local(
                    action,
                    cli.config.as_deref(),
                    &presenter,
                );
            }
            ConfigCommands::Backend { backend } => {
                return commands::config::handle_config_backend(*backend, &presenter);
            }
            ConfigCommands::Project { .. } | ConfigCommands::Test | ConfigCommands::Trust => {}
        },
        Commands::External(args) => {
            commands::open::shortcut_issue_id(args)?;
        }
        _ => {}
    }

    // ------------------------------------------------------------------------
    // Stage 2: Load config + cache and dispatch offline config/cache commands
    // BEFORE initializing TLS or constructing HTTP backends (#20 §4.3).
    // ------------------------------------------------------------------------
    let raw_config = Config::load_raw(cli.config.clone());
    *use_system_certs = raw_config.as_ref().is_ok_and(Config::use_system_certs);

    if let Commands::Doctor(args) = &cli.command {
        check_mock_feature_guard()?;
        return commands::doctor::handle_doctor(&cli, args, &presenter);
    }

    let effective_backend = cli.backend.unwrap_or_else(|| {
        raw_config
            .as_ref()
            .map(Config::get_backend)
            .unwrap_or_default()
    });

    let mut config = raw_config?.for_backend(effective_backend);
    config.merge_with_cli(cli.url.clone(), cli.token.clone());

    if let Commands::Config { action } = &cli.command
        && matches!(action.as_ref(), ConfigCommands::Trust)
    {
        return commands::config::handle_config_trust(
            cli.config.as_deref(),
            effective_backend,
            cli.url.as_deref(),
            cli.token.as_deref(),
            &config,
            &presenter,
        );
    }

    let cache = open_cache(effective_backend, &config);
    *error_cache = Some(cache.clone());

    match &cli.command {
        Commands::Prime(args) => {
            #[cfg(feature = "mock")]
            let mock = track::adapters::mock::get_mock_dir().is_some();
            #[cfg(not(feature = "mock"))]
            let mock = false;

            if !mock {
                let configured_here = cli.config.is_some() || config::is_project_context();
                let valid = config.validate(effective_backend);
                if args.hook.is_some() && !(configured_here && valid.is_ok()) {
                    commands::prime::print_empty_hook_output();
                    return Ok(());
                }
                valid.map_err(|err| errors::coded(CliCode::NotConfigured, err))?;
            }
            return commands::prime::handle_prime(
                args,
                &cache,
                effective_backend,
                &config,
                cli.config.as_deref(),
                hook_input,
                &presenter,
            );
        }
        Commands::Workflow { action } => {
            return commands::workflow::handle_workflow(
                action,
                &cache,
                effective_backend,
                config.default_project.as_deref(),
                cli.config.as_deref(),
                &presenter,
            );
        }
        Commands::Cache { action }
            if matches!(
                action.as_ref(),
                CacheCommands::Status | CacheCommands::Show | CacheCommands::Path
            ) =>
        {
            return commands::cache::handle_cache_offline(action, &cache, &presenter);
        }
        _ => {}
    }

    // ------------------------------------------------------------------------
    // Stage 3: Online dispatch (mock guard -> backend construction -> AppContext)
    // ------------------------------------------------------------------------
    check_mock_feature_guard()?;

    let uses_workflow_pack = match &cli.command {
        Commands::Context(_) => true,
        Commands::Issue { action } => match action.as_ref() {
            IssueCommands::Search(args) => args.template.is_some(),
            IssueCommands::Inspect(args) => args.template.is_some(),
            _ => false,
        },
        _ => false,
    };

    let (workflow_pack, pack_default_project) = if uses_workflow_pack {
        match config::require_valid_workflow_pack(cli.config.as_deref())? {
            Some(loaded) => {
                let default_proj = loaded.pack.default_project.clone();
                (Some(loaded.pack.to_query_defs()), default_proj)
            }
            None => (None, None),
        }
    } else {
        (None, None)
    };

    #[cfg(feature = "mock")]
    let backend: Box<dyn BackendPort> =
        if let Some(mock_dir) = track::adapters::mock::get_mock_dir() {
            let mock = track::adapters::MockBackend::new(&mock_dir)
                .map_err(|e| anyhow::anyhow!("Failed to initialize mock backend: {e}"))?;
            Box::new(mock)
        } else {
            config
                .validate(effective_backend)
                .map_err(|err| errors::coded(CliCode::NotConfigured, err))?;
            token_guard::ensure_token_destination_allowed(
                cli.config.as_deref(),
                effective_backend,
                cli.url.as_deref(),
                cli.token.as_deref(),
                &config,
            )
            .map_err(|err| errors::coded(CliCode::TokenRefused, err))?;
            build_backend(effective_backend, &config)?
        };

    #[cfg(not(feature = "mock"))]
    let backend: Box<dyn BackendPort> = {
        config
            .validate(effective_backend)
            .map_err(|err| errors::coded(CliCode::NotConfigured, err))?;
        token_guard::ensure_token_destination_allowed(
            cli.config.as_deref(),
            effective_backend,
            cli.url.as_deref(),
            cli.token.as_deref(),
            &config,
        )
        .map_err(|err| errors::coded(CliCode::TokenRefused, err))?;
        build_backend(effective_backend, &config)?
    };

    let scope = cache_scope(effective_backend, &config);
    let base_url = config
        .token_endpoint(effective_backend)
        .unwrap_or_default()
        .to_string();

    let ctx = AppContext::new(
        backend.as_ref(),
        &cache,
        effective_backend.to_string(),
        base_url,
        scope,
    )
    .with_default_project(config.default_project.clone().or(pack_default_project))
    .with_workflow_pack(workflow_pack)
    .with_use_cache(!cli.no_cache)
    .with_validation_mode(ValidationMode::Default);

    dispatch_online(&ctx, &cli, &presenter)
}

fn dispatch_online(ctx: &AppContext<'_>, cli: &Cli, presenter: &Presenter<'_>) -> Result<()> {
    match &cli.command {
        Commands::Issue { action } => commands::issue::handle_issue(ctx, action, presenter),
        Commands::Apply(args) => commands::apply::handle_apply(ctx, args, presenter),
        Commands::Project { action } => commands::project::handle_project(ctx, action, presenter),
        Commands::Tags { action } => commands::tags::handle_tags(ctx, action, presenter),
        Commands::Article { action } => commands::article::handle_article(ctx, action, presenter),
        Commands::Field { action } => commands::field::handle_field(ctx, action, presenter),
        Commands::Bundle { action } => commands::bundle::handle_bundle(ctx, action, presenter),
        Commands::Cache { action } => match action.as_ref() {
            CacheCommands::Refresh { if_stale } => {
                commands::cache::handle_cache_refresh(ctx, if_stale.as_deref(), presenter)
            }
            _ => unreachable!("offline cache subcommands dispatched earlier"),
        },
        Commands::Context(args) => commands::context::handle_context(ctx, args, presenter),
        Commands::Config { action } => {
            commands::config::handle_config_online(ctx, action, presenter)
        }
        Commands::Open { id } => commands::open::handle_open(ctx, id.as_deref(), presenter),
        Commands::External(args) => commands::open::handle_issue_shortcut(ctx, args, presenter),
        Commands::Completions { .. }
        | Commands::Agent { .. }
        | Commands::Guide { .. }
        | Commands::Init(_)
        | Commands::Doctor(_)
        | Commands::Prime(_)
        | Commands::Workflow { .. } => {
            unreachable!("offline or special-case commands dispatched earlier")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn read_only(args: &[&str]) -> bool {
        let cli = Cli::try_parse_from(std::iter::once("track").chain(args.iter().copied()))
            .unwrap_or_else(|err| panic!("{args:?}: {err}"));
        is_read_only(&cli.command)
    }

    #[test]
    fn writes_are_told_apart_from_reads() {
        for args in [
            &["issue", "get", "X-1"][..],
            &["issue", "search", "q"],
            &["X-1"],
            &["article", "list"],
            &["apply", "plan.json", "--dry-run"],
            &["issue", "update", "X-1", "--title", "x", "--dry-run"],
            &["context"],
            &["config", "show"],
        ] {
            assert!(read_only(args), "{args:?} only reads");
        }
        for args in [
            &["issue", "create", "-s", "x"][..],
            &["issue", "update", "X-1", "--title", "x"],
            &["issue", "delete", "X-1"],
            &["issue", "comment", "X-1", "-m", "hi"],
            &["issue", "complete", "X-1"],
            &["article", "create", "-p", "KB", "-s", "x"],
            &["apply", "plan.json"],
            &["cache", "refresh"],
            &["config", "set", "url", "x"],
        ] {
            assert!(!read_only(args), "{args:?} writes");
        }
    }

    #[test]
    fn detects_prime_hook_invocations_from_raw_args() {
        let check = |args: &[&str]| is_prime_hook_invocation(args.iter().map(|s| (*s).to_string()));
        assert!(check(&["track", "prime", "--hook=claude"]));
        assert!(check(&["track", "prime", "--hook", "cursor"]));
        assert!(!check(&["track", "prime"]));
        assert!(!check(&["track", "issue", "get", "X-1"]));
    }
}
