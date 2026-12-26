//! Integration tests for `track-agent` scenario evaluation and call-log management.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn track_agent() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_track-agent"));
    cmd.current_dir(workspace_root());
    cmd
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fixtures_path() -> PathBuf {
    workspace_root().join("fixtures").join("scenarios")
}

fn write_scenario_file(root: &Path, dir: &str, contents: &str) -> PathBuf {
    let scenario_dir = root.join(dir);
    fs::create_dir_all(&scenario_dir).unwrap();
    fs::write(scenario_dir.join("scenario.toml"), contents).unwrap();
    scenario_dir
}

fn write_v3_basic_scenario(root: &Path, dir: &str) -> PathBuf {
    write_scenario_file(
        root,
        dir,
        r#"
[scenario]
name = "basic-v3"
description = "Basic v3.0 workflow"
backend = "mock"
difficulty = "easy"
tags = ["v3"]

[setup]
prompt = "Fetch DEMO-1, comment, and start it."
default_project = "DEMO"

[expected_outcomes]
item_fetched = "DEMO-1"
comment_added = { method_called = "add_comment", issue = "DEMO-1", contains = "starting" }
item_started = { method_called = "transition_item", issue = "DEMO-1", field = "status", value = "In Progress" }

[scoring]
min_commands = 3
max_commands = 5
optimal_commands = 3
base_score = 100
"#,
    )
}

#[test]
fn test_list_shows_scenarios_and_json_format() {
    let path = fixtures_path();
    let text = track_agent()
        .args(["list", "--path", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("basic-workflow"));
    assert!(stdout.contains("error-recovery"));
    assert!(stdout.contains("cache-efficiency"));

    let json_out = track_agent()
        .args(["list", "--path", path.to_str().unwrap(), "-o", "json"])
        .output()
        .unwrap();
    assert!(json_out.status.success());
    let json = String::from_utf8_lossy(&json_out.stdout);
    assert!(json.contains("\"name\""));
    assert!(json.contains("\"description\""));
}

#[test]
fn test_list_is_sorted_and_reports_unloadable_scenarios() {
    let root = tempfile::tempdir().unwrap();
    for name in ["delta", "bravo", "echo", "alpha", "charlie"] {
        write_scenario_file(
            root.path(),
            name,
            &format!(
                "[scenario]\nname = \"{name}\"\ndescription = \"d\"\n\n[setup]\nprompt = \"p\"\n"
            ),
        );
    }
    write_scenario_file(root.path(), "broken", "[scenario\nname = ");

    let output = track_agent()
        .args([
            "list",
            "--path",
            root.path().to_str().unwrap(),
            "-o",
            "json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    let list: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["alpha", "bravo", "charlie", "delta", "echo"]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Warning") && stderr.contains("broken"),
        "expected warning for unloadable scenario, got stderr:\n{stderr}"
    );
}

#[test]
fn test_show_text_and_json() {
    let path = fixtures_path().join("basic-workflow");
    let text = track_agent()
        .args(["show", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(text.status.success());
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("Scenario: basic-workflow"));
    assert!(stdout.contains("Agent Prompt"));
    assert!(stdout.contains("Expected Outcomes"));

    let json_out = track_agent()
        .args(["show", path.to_str().unwrap(), "-o", "json"])
        .output()
        .unwrap();
    assert!(json_out.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["scenario"]["name"], "basic-workflow");
}

#[test]
fn test_status_disabled_and_enabled() {
    let disabled = track_agent()
        .env_remove(track::mock::MOCK_DIR_ENV)
        .args(["status"])
        .output()
        .unwrap();
    assert!(disabled.status.success());
    let stdout = String::from_utf8_lossy(&disabled.stdout);
    assert!(stdout.contains("TRACK_MOCK_DIR"));
    assert!(stdout.contains("disabled"));

    let enabled = track_agent()
        .env(track::mock::MOCK_DIR_ENV, "/tmp/demo-scenario")
        .args(["status", "-o", "json"])
        .output()
        .unwrap();
    assert!(enabled.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&enabled.stdout).unwrap();
    assert_eq!(parsed["mock_enabled"], true);
    assert_eq!(parsed["mock_dir"], "/tmp/demo-scenario");
}

#[test]
fn test_clear_and_clear_all() {
    let root = tempfile::tempdir().unwrap();
    let s1 = write_v3_basic_scenario(root.path(), "s1");
    let s2 = write_v3_basic_scenario(root.path(), "s2");
    let log1 = track::mock::call_log_path(&s1);
    let log2 = track::mock::call_log_path(&s2);
    fs::write(&log1, "stale\n").unwrap();
    fs::write(&log2, "stale\n").unwrap();

    let out = track_agent()
        .args(["clear", s1.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Cleared"));
    assert!(fs::read_to_string(&log1).unwrap().is_empty());
    assert!(!fs::read_to_string(&log2).unwrap().is_empty());

    let missing = root.path().join("no-such-scenario");
    let err = track_agent()
        .args(["clear", missing.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!err.status.success());
    assert!(String::from_utf8_lossy(&err.stderr).contains("does not exist"));
    assert!(!missing.exists());

    let all = track_agent()
        .args([
            "clear-all",
            "--path",
            root.path().to_str().unwrap(),
            "-o",
            "json",
        ])
        .output()
        .unwrap();
    assert!(all.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(parsed["cleared"], 2);
    assert!(fs::read_to_string(&log2).unwrap().is_empty());
}

#[test]
fn test_evaluate_empty_log_and_full_v3_workflow() {
    let root = tempfile::tempdir().unwrap();
    let scenario = write_v3_basic_scenario(root.path(), "basic");
    track::mock::clear_call_log(&scenario).unwrap();

    let empty = track_agent()
        .args(["evaluate", scenario.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stderr).contains("Call log is empty"));

    // Incomplete workflow: fails --strict, passes --min-score 0
    track::mock::log_cli_command(&scenario, "get_item", &[("key", "DEMO-1")]);
    let strict_fail = track_agent()
        .args([
            "evaluate",
            scenario.to_str().unwrap(),
            "--min-score",
            "0",
            "--strict",
        ])
        .output()
        .unwrap();
    assert!(!strict_fail.status.success());
    assert!(String::from_utf8_lossy(&strict_fail.stderr).contains("Not all expected outcomes"));

    // Incomplete workflow fails even without --strict (regardless of --min-score).
    let low_min = track_agent()
        .args(["evaluate", scenario.to_str().unwrap(), "--min-score", "0"])
        .output()
        .unwrap();
    assert!(!low_min.status.success());
    assert!(String::from_utf8_lossy(&low_min.stderr).contains("Not all expected outcomes"));

    // Complete v3.0 workflow
    track::mock::log_cli_command(
        &scenario,
        "add_comment",
        &[("key", "DEMO-1"), ("body", "Starting work on this item")],
    );
    track::mock::log_cli_command(
        &scenario,
        "transition_item",
        &[("key", "DEMO-1"), ("target", "In Progress")],
    );

    let pass_text = track_agent()
        .args(["evaluate", scenario.to_str().unwrap(), "--strict"])
        .output()
        .unwrap();
    assert!(pass_text.status.success(), "{pass_text:?}");
    let stdout = String::from_utf8_lossy(&pass_text.stdout);
    assert!(stdout.contains("PASS"));
    assert!(stdout.contains("item_fetched"));
    assert!(stdout.contains("comment_added"));
    assert!(stdout.contains("item_started"));

    let pass_json = track_agent()
        .args(["evaluate", scenario.to_str().unwrap(), "-o", "json"])
        .output()
        .unwrap();
    assert!(pass_json.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&pass_json.stdout).unwrap();
    assert_eq!(parsed["success"], true);
    assert_eq!(parsed["score_percent"], 100.0);
    assert_eq!(parsed["total_calls"], 3);
}

#[test]
fn test_evaluate_all_skips_empty_logs_and_scores_populated_ones() {
    let root = tempfile::tempdir().unwrap();
    let populated = write_v3_basic_scenario(root.path(), "populated");
    let _empty = write_v3_basic_scenario(root.path(), "empty");

    track::mock::log_cli_command(&populated, "get_item", &[("key", "DEMO-1")]);
    track::mock::log_cli_command(
        &populated,
        "add_comment",
        &[("key", "DEMO-1"), ("body", "Starting")],
    );
    track::mock::log_cli_command(
        &populated,
        "transition_item",
        &[
            ("key", "DEMO-1"),
            ("target", "In Progress"),
            ("stage", "in_progress"),
        ],
    );

    let out = track_agent()
        .args([
            "evaluate-all",
            "--path",
            root.path().to_str().unwrap(),
            "-o",
            "json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["all_passed"], true);
    assert_eq!(parsed["total"], 1);
    assert_eq!(parsed["passed"], 1);
}
