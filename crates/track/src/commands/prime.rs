//! `track prime`: a compact, offline briefing for an AI agent.
//!
//! Reads ONLY the local 2-file cache (`snapshot.json` / `runtime.json`) and
//! config via [`ContextPackService::build_prime_offline`], never touching the
//! network or initializing TLS.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Deserialize;

use crate::app::{ContextPackService, PrimeCacheStatus, PrimeContext, PrimeOpts};
use crate::cli::{AgentScope, AgentTool, Backend, HookAgent, PrimeArgs};
use crate::config::{Config, WorkflowPackState, load_workflow_pack};
use crate::output::{MAX_VALUE_CHARS, OUTPUT_ENV, OUTPUT_ENV_VALUE, Presenter, clean};
use crate::ports::MetadataCachePort;

/// Largest hook input read from stdin.
const MAX_HOOK_INPUT_BYTES: u64 = 1024 * 1024;
/// Maximum values listed per field before summarizing.
const MAX_PROJECTS_SHOWN: usize = 20;
const MAX_LABELS_SHOWN: usize = 20;
const MAX_USERS_SHOWN: usize = 15;

/// What the coding agent passed the session-start hook on stdin.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HookInput {
    /// The session's project folder: `cwd` (Claude Code, Codex, Gemini CLI),
    /// first of `workspace_roots` (Cursor), or first of `workspacePaths` (Antigravity).
    pub dir: Option<PathBuf>,
    /// True when Cursor runs a hook loaded from Claude Code's settings.
    pub from_cursor: bool,
}

#[derive(Deserialize)]
struct RawHookInput {
    #[serde(default)]
    cwd: Option<serde_json::Value>,
    #[serde(default)]
    workspace_roots: Option<serde_json::Value>,
    #[serde(default, rename = "workspacePaths")]
    workspace_paths: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    cursor_version: bool,
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
}

impl From<RawHookInput> for HookInput {
    fn from(raw: RawHookInput) -> Self {
        let first = |value: Option<serde_json::Value>| {
            value?.as_array()?.first()?.as_str().map(str::to_string)
        };
        let dir = raw
            .cwd
            .and_then(|cwd| cwd.as_str().map(str::to_string))
            .or_else(|| first(raw.workspace_roots))
            .or_else(|| first(raw.workspace_paths))
            .filter(|dir| !dir.is_empty())
            .map(|dir| PathBuf::from(dir.strip_prefix("file://").unwrap_or(&dir)));
        HookInput {
            dir,
            from_cursor: raw.cursor_version,
        }
    }
}

fn read_hook_input(reader: impl std::io::Read) -> HookInput {
    serde_json::Deserializer::from_reader(reader)
        .into_iter::<RawHookInput>()
        .next()
        .and_then(Result::ok)
        .map(HookInput::from)
        .unwrap_or_default()
}

/// Read the hook's stdin (when non-TTY, capped at 500 ms so an agent that sends
/// nothing cannot stall session start) and change into the session's project
/// directory. Returns [`HookInput`] by value (zero process-global state).
pub fn prepare_hook() -> Option<HookInput> {
    use std::io::{IsTerminal, Read};
    let input = if std::io::stdin().is_terminal() {
        return None;
    } else {
        let (sender, receiver) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().spawn(move || {
            let input = read_hook_input(std::io::stdin().lock().take(MAX_HOOK_INPUT_BYTES));
            let _ = sender.send(input);
        });
        receiver
            .recv_timeout(std::time::Duration::from_millis(500))
            .unwrap_or_default()
    };
    if let Some(dir) = &input.dir
        && dir.is_dir()
    {
        let _ = std::env::set_current_dir(dir);
    }
    Some(input)
}

/// Empty JSON object printed when a hook has nothing to inject.
pub fn print_empty_hook_output() {
    println!("{{}}");
}

/// Wrap the briefing text in the session-start JSON payload each agent reads.
pub fn hook_payload(agent: HookAgent, text: &str) -> String {
    let text = text.trim_end();
    let payload = match agent {
        HookAgent::Claude | HookAgent::Codex | HookAgent::Gemini | HookAgent::Orek => {
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": text,
                }
            })
        }
        HookAgent::Cursor => serde_json::json!({
            "additional_context": text,
            "env": { OUTPUT_ENV: OUTPUT_ENV_VALUE },
        }),
        HookAgent::Antigravity => serde_json::json!({
            "injectSteps": [{ "systemMessage": { "systemMessage": text } }],
        }),
    };
    payload.to_string()
}

pub fn handle_prime(
    args: &PrimeArgs,
    cache: &dyn MetadataCachePort,
    backend: Backend,
    config: &Config,
    explicit_config: Option<&Path>,
    hook_input: Option<&HookInput>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    #[cfg(feature = "mock")]
    if let Some(mock_dir) = crate::adapters::mock::get_mock_dir() {
        crate::adapters::mock::log_cli_command(&mock_dir, "prime", &[]);
    }

    if args.hook == Some(HookAgent::Claude) && claude_session_in_cursor(hook_input) {
        print_empty_hook_output();
        return Ok(());
    }

    let workflow_pack = if config.workflow_pack.is_some() || explicit_config.is_some() {
        match load_workflow_pack(explicit_config) {
            Ok(WorkflowPackState::Valid(loaded)) => Some(loaded.pack.to_query_defs()),
            _ => None,
        }
    } else {
        None
    };

    let backend_name = backend.to_string();
    let base_url = config.url.as_deref().unwrap_or("unknown");
    let opts = PrimeOpts {
        project: args.project.clone(),
        max_values: args.max_values,
    };
    let context = ContextPackService::build_prime_offline(
        cache,
        &backend_name,
        base_url,
        config.default_project.as_deref(),
        workflow_pack.as_deref(),
        &opts,
    );

    if let Some(agent) = args.hook {
        if agent == HookAgent::Claude {
            let _ = export_to_claude_env_file();
        }
        println!("{}", hook_payload(agent, &render_prime_text(&context)));
        return Ok(());
    }

    if presenter.is_json() {
        presenter.render_json(&context)
    } else {
        presenter.render_text(&render_prime_text(&context))
    }
}

/// Render a [`PrimeContext`] into compact, agent-friendly plain text.
pub fn render_prime_text(ctx: &PrimeContext) -> String {
    let mut out = String::with_capacity(1024);
    let header_url = if ctx.base_url.is_empty() || ctx.base_url == "unknown" {
        String::new()
    } else {
        format!(" ({})", clean(&ctx.base_url, 120))
    };
    out.push_str(&format!("track prime: {}{header_url}\n", ctx.backend));

    if let Some(user) = &ctx.current_user {
        out.push_str(&format!("user: {}\n", clean(&user.handle, MAX_VALUE_CHARS)));
    }
    if let Some(default_proj) = &ctx.default_project {
        out.push_str(&format!(
            "default project: {}\n",
            clean(default_proj, MAX_VALUE_CHARS)
        ));
    }

    match &ctx.cache_status {
        PrimeCacheStatus::Usable => {}
        PrimeCacheStatus::Stale { age_seconds } => {
            out.push_str(&format!(
                "warning: cache is stale ({}): run `track cache refresh`\n",
                age_label(*age_seconds)
            ));
        }
        PrimeCacheStatus::ScopeMismatch { found_backend } => {
            out.push_str(&format!(
                "warning: the cache here is for another {} instance than this config: run `track cache refresh` to rebuild it\n",
                clean(found_backend, MAX_VALUE_CHARS)
            ));
        }
        PrimeCacheStatus::IncompatibleVersion => {
            out.push_str(
                "warning: the cache here is from an older track version: run `track cache refresh` to rebuild it\n",
            );
        }
        PrimeCacheStatus::Missing => {
            out.push_str(
                "warning: no cached project data yet: run `track cache refresh` once, then `track prime`\n",
            );
        }
    }

    for warning in &ctx.warnings {
        out.push_str(&format!("warning: {warning}\n"));
    }

    if ctx.projects.len() > 1 {
        let keys: Vec<String> = ctx
            .projects
            .iter()
            .take(MAX_PROJECTS_SHOWN)
            .map(|p| clean(&p.key, MAX_VALUE_CHARS))
            .collect();
        let extra = ctx.projects.len().saturating_sub(MAX_PROJECTS_SHOWN);
        if extra > 0 {
            out.push_str(&format!("projects: {} (+{extra} more)\n", keys.join(", ")));
        } else {
            out.push_str(&format!("projects: {}\n", keys.join(", ")));
        }
    }

    for proj in &ctx.projects {
        out.push_str(&format!(
            "project: {} ({})\n",
            clean(&proj.key, MAX_VALUE_CHARS),
            clean(&proj.name, MAX_VALUE_CHARS)
        ));
        if !proj.states.is_empty() {
            let states: Vec<String> = proj
                .states
                .iter()
                .map(|s| {
                    let marker = if s.stage.is_terminal() { "*" } else { "" };
                    format!(
                        "{}{marker} [{}]",
                        clean(&s.name, MAX_VALUE_CHARS),
                        s.stage.as_str()
                    )
                })
                .collect();
            out.push_str(&format!(
                "  {}: {} (* = terminal)\n",
                clean(&proj.status_field_name, MAX_VALUE_CHARS),
                states.join(", ")
            ));
        }
        if !proj.priorities.is_empty() {
            let prios: Vec<String> = proj
                .priorities
                .iter()
                .map(|p| clean(&p.name, MAX_VALUE_CHARS))
                .collect();
            out.push_str(&format!("  priorities: {}\n", prios.join(", ")));
        }
        if !proj.kinds.is_empty() {
            let kinds: Vec<String> = proj
                .kinds
                .iter()
                .map(|k| clean(k, MAX_VALUE_CHARS))
                .collect();
            out.push_str(&format!("  kinds: {}\n", kinds.join(", ")));
        }
        for field in &proj.fields {
            let req = if field.required_on_create { " *" } else { "" };
            let vals = if field.allowed_values.is_empty() {
                String::new()
            } else {
                let items: Vec<String> = field
                    .allowed_values
                    .iter()
                    .map(|v| clean(v, MAX_VALUE_CHARS))
                    .collect();
                format!(" [{}]", items.join(", "))
            };
            out.push_str(&format!(
                "  field {}: {:?}{req}{vals}\n",
                clean(&field.name, MAX_VALUE_CHARS),
                field.value_type
            ));
        }
        if proj.truncated_values > 0 {
            out.push_str(&format!(
                "  (+{} more field values omitted; pass --max-values to expand)\n",
                proj.truncated_values
            ));
        }
        if !proj.assignable_users.is_empty() {
            let users: Vec<String> = proj
                .assignable_users
                .iter()
                .take(MAX_USERS_SHOWN)
                .map(|u| clean(&u.handle, MAX_VALUE_CHARS))
                .collect();
            let extra = proj.assignable_users.len().saturating_sub(MAX_USERS_SHOWN);
            if extra > 0 {
                out.push_str(&format!("  users: {} (+{extra} more)\n", users.join(", ")));
            } else {
                out.push_str(&format!("  users: {}\n", users.join(", ")));
            }
        }
    }

    if !ctx.labels.is_empty() {
        let labels: Vec<String> = ctx
            .labels
            .iter()
            .take(MAX_LABELS_SHOWN)
            .map(|l| clean(&l.name, MAX_VALUE_CHARS))
            .collect();
        let extra = ctx.labels.len().saturating_sub(MAX_LABELS_SHOWN);
        if extra > 0 {
            out.push_str(&format!("labels: {} (+{extra} more)\n", labels.join(", ")));
        } else {
            out.push_str(&format!("labels: {}\n", labels.join(", ")));
        }
    }

    if !ctx.link_types.is_empty() {
        let names: Vec<String> = ctx
            .link_types
            .iter()
            .map(|lt| clean(&lt.name, MAX_VALUE_CHARS))
            .collect();
        out.push_str(&format!("link types: {}\n", names.join(", ")));
    }

    if !ctx.templates.is_empty() {
        let names: Vec<String> = ctx
            .templates
            .iter()
            .map(|t| clean(&t.name, MAX_VALUE_CHARS))
            .collect();
        out.push_str(&format!("templates (-T): {}\n", names.join(", ")));
    }

    out.push_str(
        "commands: track i s -T unresolved | track i create -p <KEY> --title \"...\" | track guide\n",
    );
    out
}

fn claude_session_in_cursor(hook_input: Option<&HookInput>) -> bool {
    hook_input.is_some_and(|input| input.from_cursor)
        && [AgentScope::User, AgentScope::Project]
            .into_iter()
            .any(|scope| super::agent::hook_installed(scope, AgentTool::Cursor))
}

fn export_to_claude_env_file() -> std::io::Result<()> {
    let Some(path) = crate::config::env_path("CLAUDE_ENV_FILE") else {
        return Ok(());
    };
    let line = format!("export {OUTPUT_ENV}={OUTPUT_ENV_VALUE}");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == line) {
        return Ok(());
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    if !existing.is_empty() && !existing.ends_with('\n') {
        writeln!(file)?;
    }
    writeln!(file, "{line}")
}

fn age_label(seconds: i64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hook_input_for_claude_cursor_and_antigravity() {
        let claude = read_hook_input(br#"{"cwd":"/repo"}"#.as_slice());
        assert_eq!(claude.dir, Some(PathBuf::from("/repo")));
        assert!(!claude.from_cursor);

        let cursor = read_hook_input(
            br#"{"workspace_roots":["file:///work"],"cursor_version":"1.0"}"#.as_slice(),
        );
        assert_eq!(cursor.dir, Some(PathBuf::from("/work")));
        assert!(cursor.from_cursor);

        let ag = read_hook_input(br#"{"workspacePaths":["/ag/repo"]}"#.as_slice());
        assert_eq!(ag.dir, Some(PathBuf::from("/ag/repo")));
    }

    #[test]
    fn hook_payload_matches_agent_protocols() {
        let claude: serde_json::Value =
            serde_json::from_str(&hook_payload(HookAgent::Claude, "hi\n")).unwrap();
        assert_eq!(
            claude["hookSpecificOutput"]["additionalContext"],
            serde_json::json!("hi")
        );
        let cursor: serde_json::Value =
            serde_json::from_str(&hook_payload(HookAgent::Cursor, "hi")).unwrap();
        assert_eq!(cursor["additional_context"], "hi");
        assert_eq!(cursor["env"][OUTPUT_ENV], OUTPUT_ENV_VALUE);
        let ag: serde_json::Value =
            serde_json::from_str(&hook_payload(HookAgent::Antigravity, "hi")).unwrap();
        assert_eq!(ag["injectSteps"][0]["systemMessage"]["systemMessage"], "hi");
    }
}
