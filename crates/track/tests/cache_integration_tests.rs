//! Integration tests for the v3.0 2-file flat JSON cache (`version: 4`:
//! `.tracker-cache/<backend>/{snapshot.json, runtime.json}`).

use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};

mod common;
use common::{copy_scenario, fixtures_path, read_json, temp_dir};

fn cache_scenario() -> PathBuf {
    fixtures_path().join("cache-operations")
}

fn ensure_project_context(dir: &Path) {
    let track_toml = dir.join(".track.toml");
    if !track_toml.exists() {
        fs::write(&track_toml, "# test project context\n").unwrap();
    }
}

fn track_in(dir: &Path) -> Command {
    ensure_project_context(dir);
    let mut cmd = common::track_mock(dir, &cache_scenario());
    cmd.env("TRACKER_DEFAULT_PROJECT", "DEMO");
    cmd
}

fn track_in_no_mock(dir: &Path) -> Command {
    ensure_project_context(dir);
    let mut cmd = common::track_in(dir);
    cmd.args(["--url", "https://mock.test", "--token", "mock-token"]);
    cmd
}

fn populate_cache(dir: &Path) {
    track_in(dir).args(["cache", "refresh"]).assert().success();
}

fn warm_cache(dir: &Path) -> PathBuf {
    ensure_project_context(dir);
    let scenario = copy_scenario(dir, "cache-operations");
    common::track_mock(dir, &scenario)
        .env("TRACKER_DEFAULT_PROJECT", "DEMO")
        .args(["cache", "refresh"])
        .assert()
        .success();
    track::mock::clear_call_log(&scenario).unwrap();
    scenario
}

fn assert_answered_from_cache(scenario: &Path) {
    let calls: Vec<String> = common::mock_call_methods(scenario)
        .into_iter()
        .filter(|m| m != "context")
        .collect();
    assert!(
        calls.is_empty(),
        "context fetched from the backend despite a fresh cache for this instance: {calls:?}"
    );
}

fn cache_root(dir: &Path) -> PathBuf {
    dir.join(".tracker-cache").join("youtrack")
}

fn snapshot_json(dir: &Path) -> serde_json::Value {
    read_json(&cache_root(dir).join("snapshot.json"))
}

fn mark_cache_as_another_instance(dir: &Path) -> PathBuf {
    let snap = cache_root(dir).join("snapshot.json");
    let mut json = read_json(&snap);
    json["scope"] = "https://elsewhere.test|".into();
    fs::write(&snap, serde_json::to_string_pretty(&json).unwrap()).unwrap();
    snap
}

fn cache_scope_in(snap: &Path) -> String {
    read_json(snap)["scope"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

// =============================================================================
// cache refresh
// =============================================================================

#[test]
fn test_cache_refresh_creates_two_file_flat_layout() {
    let dir = temp_dir();
    populate_cache(&dir);

    let cache_dir = cache_root(&dir);
    assert!(
        cache_dir.join("snapshot.json").is_file(),
        "snapshot.json should exist"
    );
    assert!(
        !cache_dir.join("index.json").exists(),
        "legacy index.json should not be created"
    );
    assert!(
        !cache_dir.join("projects").exists(),
        "legacy projects/ shard directory should not be created"
    );
}

#[test]
fn test_cache_refresh_snapshot_contains_version_and_metadata() {
    let dir = temp_dir();
    populate_cache(&dir);

    let snap = snapshot_json(&dir);
    assert_eq!(snap["version"], 4);
    assert!(snap["updated_at"].is_string());
    assert_eq!(snap["backend"], "youtrack");
    assert!(snap["scope"].as_str().unwrap().starts_with("mock:"));
}

#[test]
fn test_cache_refresh_snapshot_content() {
    let dir = temp_dir();
    populate_cache(&dir);

    let snap = snapshot_json(&dir);

    let projects = snap["projects"].as_array().unwrap();
    assert!(projects.len() >= 2);
    let demo = projects.iter().find(|p| p["key"] == "DEMO").unwrap();
    assert_eq!(demo["name"], "Demo Project");
    assert_eq!(demo["id"], "0-1");

    // Default project schema is populated inside snapshot.schemas["DEMO"]
    let demo_schema = &snap["schemas"]["DEMO"]["schema"];
    assert_eq!(demo_schema["project_key"], "DEMO");
    assert!(!demo_schema["states"].as_array().unwrap().is_empty());
    assert!(!demo_schema["priorities"].as_array().unwrap().is_empty());

    // Labels
    let label_names: Vec<&str> = snap["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(label_names.contains(&"backend"));
    assert!(label_names.contains(&"frontend"));
    assert!(label_names.contains(&"urgent"));

    // Link types & docs
    assert!(!snap["link_types"].as_array().unwrap().is_empty());
    assert!(!snap["docs"].as_array().unwrap().is_empty());
}

#[test]
fn test_cache_refresh_text_output() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["cache", "refresh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("refreshed cache"))
        .stdout(predicate::str::contains("backend: youtrack"))
        .stdout(predicate::str::contains("projects:"))
        .stdout(predicate::str::contains("labels:"));
}

#[test]
fn test_cache_refresh_jsonl_output() {
    let dir = temp_dir();
    let output = track_in(&dir)
        .args(["-o", "jsonl", "cache", "refresh"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["success"], true);
}

// =============================================================================
// cache status
// =============================================================================

#[test]
fn test_cache_status_empty() {
    let dir = temp_dir();

    track_in_no_mock(&dir)
        .args(["cache", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cache: empty"));
}

#[test]
fn test_cache_status_after_refresh() {
    let dir = temp_dir();
    populate_cache(&dir);

    track_in(&dir)
        .args(["cache", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cache: usable"))
        .stdout(predicate::str::contains("projects:"))
        .stdout(predicate::str::contains("labels:"));
}

#[test]
fn test_cache_status_jsonl_output() {
    let dir = temp_dir();
    populate_cache(&dir);

    let output = track_in(&dir)
        .args(["-o", "jsonl", "cache", "status"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(json["exists"], true);
    assert_eq!(json["status"], "usable");
    assert!(json["updated_at"].is_string());
    assert!(json["age_seconds"].is_number());
    assert!(json["projects_count"].as_u64().unwrap() >= 2);
    assert!(json["labels_count"].as_u64().unwrap() >= 3);
}

// =============================================================================
// cache show
// =============================================================================

#[test]
fn test_cache_show_jsonl_contains_snapshot_and_runtime() {
    let dir = temp_dir();
    populate_cache(&dir);

    let output = track_in(&dir)
        .args(["-o", "jsonl", "cache", "show"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    let snap = &json["snapshot"];
    let projects = snap["projects"].as_array().unwrap();
    assert!(projects.len() >= 2);
    let project_keys: Vec<&str> = projects
        .iter()
        .map(|p| p["key"].as_str().unwrap())
        .collect();
    assert!(project_keys.contains(&"DEMO"));
    assert!(project_keys.contains(&"OTHER"));

    assert!(snap["labels"].as_array().unwrap().len() >= 3);
    assert!(!snap["link_types"].as_array().unwrap().is_empty());
    assert!(!snap["docs"].as_array().unwrap().is_empty());
    assert!(json["runtime"].is_object());
}

#[test]
fn test_cache_show_text_output() {
    let dir = temp_dir();
    populate_cache(&dir);

    track_in(&dir)
        .args(["cache", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cache: youtrack"))
        .stdout(predicate::str::contains("DEMO (Demo Project)"));
}

// =============================================================================
// cache path
// =============================================================================

#[test]
fn test_cache_path_reports_directory() {
    let dir = temp_dir();

    let output = track_in_no_mock(&dir)
        .args(["cache", "path"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let path_str = String::from_utf8(output.stdout).unwrap();
    let path_str = path_str.trim();

    assert!(
        std::path::Path::new(path_str).ends_with(".tracker-cache/youtrack"),
        "cache path should end with .tracker-cache/youtrack, got: {path_str}"
    );
}

#[test]
fn test_cache_dir_env_overrides_project_and_global_cache() {
    let dir = temp_dir();
    ensure_project_context(&dir);
    let cache_dir = dir.join("elsewhere");

    track_in(&dir)
        .env("TRACK_CACHE_DIR", &cache_dir)
        .args(["cache", "refresh"])
        .assert()
        .success();

    assert!(cache_dir.join("youtrack/snapshot.json").is_file());
    assert!(
        !dir.join(".tracker-cache").exists(),
        "the project cache must stay untouched when TRACK_CACHE_DIR is set"
    );

    let output = track_in_no_mock(&dir)
        .env("TRACK_CACHE_DIR", &cache_dir)
        .args(["cache", "path"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        cache_dir.join("youtrack").to_string_lossy()
    );
}

#[test]
fn test_cache_path_jsonl_output() {
    let dir = temp_dir();

    let output = track_in_no_mock(&dir)
        .args(["cache", "path", "-o", "jsonl"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("cache path -o jsonl must print JSON ({e}): {output:?}"));
    let path = json["path"].as_str().unwrap();
    assert!(
        std::path::Path::new(path).ends_with(".tracker-cache/youtrack"),
        "cache path should end with .tracker-cache/youtrack, got: {path}"
    );
}

// =============================================================================
// cache refresh --if-stale
// =============================================================================

#[test]
fn test_cache_refresh_if_stale_skips_fresh_cache() {
    let dir = temp_dir();
    populate_cache(&dir);

    track_in(&dir)
        .args(["cache", "refresh", "--if-stale", "1d"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cache: fresh"))
        .stdout(predicate::str::contains("skipped refresh"));
}

#[test]
fn test_cache_refresh_if_stale_jsonl_output() {
    let dir = temp_dir();
    populate_cache(&dir);

    let output = track_in(&dir)
        .args(["-o", "jsonl", "cache", "refresh", "--if-stale", "1d"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(json["skipped"], true);
    assert!(json["age_seconds"].is_number());
}

#[test]
fn test_cache_refresh_if_stale_refreshes_a_cache_for_another_instance() {
    let dir = temp_dir();
    populate_cache(&dir);
    let snap = mark_cache_as_another_instance(&dir);

    let output = track_in(&dir)
        .args(["-o", "jsonl", "cache", "refresh", "--if-stale", "1d"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json.get("skipped").is_none(), "{json}");
    assert!(cache_scope_in(&snap).starts_with("mock:"));
}

// =============================================================================
// context command
// =============================================================================

#[test]
fn test_context_loads_from_cache() {
    let dir = temp_dir();
    let scenario = warm_cache(&dir);

    // Both default and explicit `-o text` render the compact prime briefing from cache.
    let default_out = common::stdout_of(
        common::track_mock(&dir, &scenario)
            .env("TRACKER_DEFAULT_PROJECT", "DEMO")
            .args(["context"]),
    );
    assert!(
        default_out.contains("track prime: youtrack"),
        "{default_out}"
    );
    assert!(default_out.contains("project: DEMO"), "{default_out}");

    let text_out = common::stdout_of(
        common::track_mock(&dir, &scenario)
            .env("TRACKER_DEFAULT_PROJECT", "DEMO")
            .args(["-o", "text", "context"]),
    );
    assert_eq!(default_out, text_out);
    assert_answered_from_cache(&scenario);
}

#[test]
fn test_context_jsonl_output_from_cache() {
    let dir = temp_dir();
    let scenario = warm_cache(&dir);

    let output = common::track_mock(&dir, &scenario)
        .env("TRACKER_DEFAULT_PROJECT", "DEMO")
        .args(["-o", "jsonl", "context"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_answered_from_cache(&scenario);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert!(json["projects"].as_array().unwrap().len() >= 2);
    assert!(json["schemas"]["DEMO"].is_object());
    assert!(!json["labels"].as_array().unwrap().is_empty());
    assert!(!json["query_templates"].as_array().unwrap().is_empty());
}

#[test]
fn test_context_project_filter() {
    let dir = temp_dir();
    let scenario = warm_cache(&dir);

    let output = common::track_mock(&dir, &scenario)
        .env("TRACKER_DEFAULT_PROJECT", "DEMO")
        .args(["-o", "jsonl", "context", "--project", "DEMO"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_answered_from_cache(&scenario);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    let projects = json["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["key"], "DEMO");
}

#[test]
fn test_context_refetches_a_cache_written_for_another_instance() {
    let dir = temp_dir();
    populate_cache(&dir);
    let snap = mark_cache_as_another_instance(&dir);

    let output = track_in(&dir)
        .args(["-o", "jsonl", "context"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["backend"], "youtrack");
    assert!(cache_scope_in(&snap).starts_with("mock:"));
}

// =============================================================================
// Runtime file isolation & corruption resilience
// =============================================================================

#[test]
fn test_issue_access_updates_runtime_without_modifying_snapshot() {
    let dir = temp_dir();
    ensure_project_context(&dir);
    let scenario = copy_scenario(&dir, "basic-workflow");

    common::track_mock(&dir, &scenario)
        .env("TRACKER_DEFAULT_PROJECT", "DEMO")
        .args(["cache", "refresh"])
        .assert()
        .success();

    let snapshot_before = fs::read_to_string(cache_root(&dir).join("snapshot.json")).unwrap();

    common::track_mock(&dir, &scenario)
        .args(["issue", "get", "DEMO-1"])
        .assert()
        .success();

    let snapshot_after = fs::read_to_string(cache_root(&dir).join("snapshot.json")).unwrap();
    assert_eq!(
        snapshot_before, snapshot_after,
        "snapshot.json should not be rewritten on ordinary item access"
    );

    let runtime = read_json(&cache_root(&dir).join("runtime.json"));
    let recent = runtime["recent_items"].as_array().unwrap();
    assert!(!recent.is_empty(), "recent_items should contain DEMO-1");
    assert_eq!(recent[0]["key"], "DEMO-1");

    let output = common::track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "cache", "show"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let loaded: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(loaded["runtime"]["recent_items"][0]["key"], "DEMO-1");
}

#[test]
fn test_corrupted_snapshot_does_not_crash_status_or_show() {
    let dir = temp_dir();
    populate_cache(&dir);

    fs::write(cache_root(&dir).join("snapshot.json"), "not valid json {{{").unwrap();

    let status = track_in(&dir)
        .args(["-o", "jsonl", "cache", "status"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["exists"], false);

    track_in(&dir)
        .args(["-o", "jsonl", "cache", "show"])
        .assert()
        .success();
}

#[test]
fn test_missing_cache_directory_shows_empty() {
    let dir = temp_dir();

    track_in_no_mock(&dir)
        .args(["cache", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cache: empty"));
}
