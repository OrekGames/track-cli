//! Gemini CLI runner
//!
//! Invokes Gemini CLI as a subprocess and captures its behavior for evaluation.
//! This allows testing how Gemini performs on scenarios using the track CLI.
//! Gemini gets the same prompts as Claude Code, and its stream-json output is
//! parsed with the Claude Code event schema.

use crate::claude_code::run_stream_json_session;
use crate::permissions::format_allowed_bash_pattern;
use crate::runner::{RunnerConfig, SessionResult, build_system_prompt, build_task_prompt};
use crate::subprocess::route_track_to_mock;
use crate::tools::find_track_binary;
use anyhow::Result;
use colored::Colorize;
use std::process::Command;

/// Run Gemini against a scenario
pub fn run_gemini(config: &RunnerConfig) -> Result<SessionResult> {
    let track_bin = find_track_binary();

    if config.verbose {
        println!("\n{}", "Starting Gemini CLI session...".cyan());
        println!("{}: {}", "Scenario".dimmed(), config.scenario.scenario.name);
        println!("{}: {}", "Max turns".dimmed(), config.max_turns);
        println!("{}: {}", "Track binary".dimmed(), track_bin);
        println!();
    }

    let full_prompt = format!(
        "{}\n\n{}",
        build_system_prompt(&config.scenario, &config.run.reference),
        build_task_prompt(&config.scenario)
    );

    let mut cmd = Command::new("gemini");
    cmd.args([
        "-p", // Non-interactive prompt mode
        &full_prompt,
        "-o",
        "stream-json", // Structured JSON output
        "--yolo",      // Auto-approve all tools
        "--allowed-tools",
        &format_allowed_bash_pattern(&track_bin), // Only allow track CLI
    ]);

    route_track_to_mock(
        &mut cmd,
        &config.scenario_path,
        &track_bin,
        &config.run.track_env,
    );

    run_stream_json_session(
        cmd,
        "Gemini CLI",
        config.verbose,
        full_prompt.len(),
        Some(config.max_turns),
    )
}
