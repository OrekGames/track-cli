//! Integration tests for the config, init, open, and issue-shortcut commands.
//!
//! These test the command handlers extracted during the main.rs refactoring.
//! All tests use temp directories for isolation and don't require a real backend.

use predicates::prelude::*;
use std::fs;
use std::io::Write;
use std::path::Path;

mod common;
use common::http::{MockHttp, Response};
use common::{
    copy_scenario, mock_call_methods, mock_calls, parse_json_stdout, temp_dir, track, track_in,
    track_mock,
};

// =============================================================================
// Helpers
// =============================================================================

/// Write a minimal .track.toml in the given directory.
fn write_config(dir: &Path, content: &str) {
    fs::write(dir.join(".track.toml"), content).unwrap();
}

fn add_second_basic_issue(scenario: &Path) {
    fs::copy(
        scenario.join("responses/get_issue_DEMO-1.json"),
        scenario.join("responses/get_issue_DEMO-2.json"),
    )
    .unwrap();

    let mut manifest = fs::OpenOptions::new()
        .append(true)
        .open(scenario.join("manifest.toml"))
        .unwrap();
    writeln!(
        manifest,
        r#"
[[responses]]
method = "get_item"
file = "get_issue_DEMO-2.json"
[responses.args]
key = "DEMO-2"
"#
    )
    .unwrap();
}

fn write_comments_response(scenario: &Path, count: usize) {
    let comments: Vec<_> = (1..=count)
        .map(|index| {
            serde_json::json!({
                "id": format!("comment-{index}"),
                "body": format!("Comment {index}"),
                "author": null,
                "created_at": null
            })
        })
        .collect();
    fs::write(
        scenario.join("responses/get_comments_DEMO-1.json"),
        serde_json::to_string(&comments).unwrap(),
    )
    .unwrap();
}

fn write_paginated_comments_response(scenario: &Path, page1_count: usize, page2_count: usize) {
    let make_items = |start: usize, count: usize| -> Vec<serde_json::Value> {
        (start..start + count)
            .map(|index| {
                serde_json::json!({
                    "id": format!("comment-{index}"),
                    "body": format!("Comment {index}"),
                    "author": null,
                    "created_at": null
                })
            })
            .collect()
    };
    let page1 = serde_json::json!({
        "items": make_items(1, page1_count),
        "next_cursor": "page-2",
        "total": (page1_count + page2_count) as u64
    });
    let page2 = serde_json::json!({
        "items": make_items(1 + page1_count, page2_count),
        "next_cursor": null,
        "total": (page1_count + page2_count) as u64
    });
    fs::write(
        scenario.join("responses/comments_page1.json"),
        serde_json::to_string(&page1).unwrap(),
    )
    .unwrap();
    fs::write(
        scenario.join("responses/comments_page2.json"),
        serde_json::to_string(&page2).unwrap(),
    )
    .unwrap();

    let manifest_path = scenario.join("manifest.toml");
    let original = fs::read_to_string(&manifest_path).unwrap();
    fs::write(
        &manifest_path,
        format!(
            "[[responses]]\nmethod = \"list_comments\"\nfile = \"comments_page2.json\"\n[responses.args]\nkey = \"DEMO-1\"\ncursor = \"page-2\"\n\n[[responses]]\nmethod = \"list_comments\"\nfile = \"comments_page1.json\"\n[responses.args]\nkey = \"DEMO-1\"\n\n{original}"
        ),
    )
    .unwrap();
}

fn parse_jsonl_stdout(output: &std::process::Output) -> Vec<serde_json::Value> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|e| {
                panic!("each JSONL line must be one JSON value ({e}): {line:?}\n{stdout}")
            })
        })
        .collect()
}

// =============================================================================
// config keys
// =============================================================================

#[test]
fn test_config_keys_text_output() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["config", "keys"])
        .assert()
        .success()
        .stdout(predicate::str::contains("# key\ttype\tdescription"))
        .stdout(predicate::str::contains("backend"))
        .stdout(predicate::str::contains("url"))
        .stdout(predicate::str::contains("token"))
        .stdout(predicate::str::contains("default_project"))
        .stdout(predicate::str::contains("youtrack.url"))
        .stdout(predicate::str::contains("jira.url"))
        .stdout(predicate::str::contains("github.token"))
        .stdout(predicate::str::contains("gitlab.token"))
        .stdout(predicate::str::contains("linear.token"))
        .stdout(predicate::str::contains("linear.default_linear_project"));
}

#[test]
fn test_config_backend_accepts_linear_alias() {
    let dir = temp_dir();
    write_config(&dir, "backend = \"youtrack\"\n");

    track_in(&dir)
        .args(["config", "backend", "lin"])
        .assert()
        .success()
        .stdout(predicate::str::contains("updated backend = linear"));

    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(content.contains("backend = \"linear\""));
}

#[test]
fn test_linear_init_writes_backend_specific_config_without_api_validation() {
    let dir = temp_dir();

    track_in(&dir)
        .args([
            "init",
            "-b",
            "linear",
            "--url",
            "https://linear.app/acme",
            "--token",
            "lin-token",
        ])
        .assert()
        .success();

    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(content.contains("backend = \"linear\""));
    assert!(content.contains("[linear]"));
    assert!(content.contains("url = \"https://linear.app/acme\""));
    assert!(content.contains("token = \"lin-token\""));
}

#[test]
fn test_issue_comments_all_fetches_multiple_pages() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    write_paginated_comments_response(&scenario, 100, 50);

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "issue", "comments", "DEMO-1", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let comments = parse_jsonl_stdout(&output);
    assert_eq!(comments.len(), 150);

    let methods = mock_call_methods(&scenario);
    let list_comments_calls = methods
        .iter()
        .filter(|method| method.as_str() == "list_comments")
        .count();
    assert_eq!(
        list_comments_calls, 2,
        "--all should request comment pages until next_cursor is null, got methods: {methods:?}"
    );
}

#[test]
fn test_config_keys_json_output() {
    let dir = temp_dir();
    let output = track_in(&dir)
        .args(["-o", "jsonl", "config", "keys"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let keys = parse_jsonl_stdout(&output);
    assert!(keys.len() >= 10, "Should list many config keys");

    // Verify structure
    let first = &keys[0];
    assert!(first.get("key").is_some());
    assert!(first.get("type").is_some());
    assert!(first.get("description").is_some());
}

// =============================================================================
// config set / get round-trip
// =============================================================================

#[test]
fn test_config_set_and_get_round_trip() {
    let dir = temp_dir();
    // Create a minimal .track.toml so set can update it
    write_config(&dir, "");

    // Set a value
    track_in(&dir)
        .args(["config", "set", "default_project", "MYPROJ"])
        .assert()
        .success()
        .stdout(predicate::str::contains("updated default_project = MYPROJ"));

    // Get the value back
    track_in(&dir)
        .args(["config", "get", "default_project"])
        .assert()
        .success()
        .stdout(predicate::str::contains("MYPROJ"));
}

#[test]
fn test_config_set_and_get_json_output() {
    let dir = temp_dir();
    write_config(&dir, "");

    // Set
    let set_output = track_in(&dir)
        .args(["-o", "jsonl", "config", "set", "url", "https://example.com"])
        .output()
        .unwrap();
    assert!(set_output.status.success());
    let set_json = parse_json_stdout(&set_output);
    assert_eq!(set_json["success"], true);

    // Get
    let output = track_in(&dir)
        .args(["-o", "jsonl", "config", "get", "url"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["key"], "url");
    assert_eq!(json["value"], "https://example.com");
    assert_eq!(json["is_set"], true);
}

#[test]
fn test_config_get_unset_key() {
    let dir = temp_dir();
    write_config(&dir, "");

    track_in(&dir)
        .args(["config", "get", "default_project"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not set"));
}

#[test]
fn test_config_get_invalid_key() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["config", "get", "nonexistent_key"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid configuration key"));
}

#[test]
fn test_config_set_invalid_key() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["config", "set", "bogus_key", "value"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid configuration key"));
}

// =============================================================================
// config set backend
// =============================================================================

#[test]
fn test_config_set_backend_value() {
    let dir = temp_dir();
    write_config(&dir, "");

    track_in(&dir)
        .args(["config", "set", "backend", "jira"])
        .assert()
        .success();

    // Verify via get
    track_in(&dir)
        .args(["config", "get", "backend"])
        .assert()
        .success()
        .stdout(predicate::str::contains("jira"));
}

#[test]
fn test_config_set_backend_invalid_value() {
    let dir = temp_dir();
    write_config(&dir, "");

    track_in(&dir)
        .args(["config", "set", "backend", "nosuchbackend"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid backend"));
}

// =============================================================================
// config secret masking
// =============================================================================

#[test]
fn test_config_get_masks_token_in_text() {
    let dir = temp_dir();
    write_config(&dir, "token = \"super-secret-token\"\n");

    // Text output should mask the token
    track_in(&dir)
        .args(["config", "get", "token"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hidden"))
        .stdout(predicate::str::contains("super-secret").not());
}

#[test]
fn test_config_get_shows_token_in_json() {
    let dir = temp_dir();
    write_config(&dir, "token = \"super-secret-token\"\n");

    // JSONL output should mask the actual value
    let output = track_in(&dir)
        .args(["-o", "jsonl", "config", "get", "token"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["value"], "(set - hidden)");
}

// =============================================================================
// config show
// =============================================================================

#[test]
fn test_config_show_with_config() {
    let dir = temp_dir();
    write_config(
        &dir,
        "backend = \"youtrack\"\nurl = \"https://yt.example.com\"\ndefault_project = \"DEMO\"\n",
    );

    track_in(&dir)
        .args(["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("youtrack"))
        .stdout(predicate::str::contains("DEMO"))
        .stdout(predicate::str::contains("yt.example.com"));
}

#[test]
fn test_config_show_no_config() {
    let dir = temp_dir();

    track_in(&dir)
        .args(["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No configuration found"));
}

#[test]
fn test_config_show_json_output() {
    let dir = temp_dir();
    write_config(
        &dir,
        "backend = \"jira\"\nurl = \"https://jira.example.com\"\ndefault_project = \"SMS\"\n",
    );

    let output = track_in(&dir)
        .args(["-o", "jsonl", "config", "show"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // New format: { "config": [{ "key": "...", "value": "...", "source": "..." }, ...] }
    let config = json["config"]
        .as_array()
        .expect("config should be an array");
    let find_val = |key: &str| -> Option<String> {
        config
            .iter()
            .find(|e| e["key"] == key)
            .and_then(|e| e["value"].as_str().map(|s| s.to_string()))
    };
    assert_eq!(find_val("backend"), Some("jira".to_string()));
    assert_eq!(find_val("default_project"), Some("SMS".to_string()));
    assert_eq!(
        find_val("url"),
        Some("https://jira.example.com".to_string())
    );
}

// =============================================================================
// config clear
// =============================================================================

#[test]
fn test_config_clear_removes_defaults() {
    let dir = temp_dir();
    write_config(
        &dir,
        "backend = \"youtrack\"\nurl = \"https://yt.example.com\"\ntoken = \"tok\"\ndefault_project = \"DEMO\"\n",
    );

    track_in(&dir)
        .args(["config", "clear"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cleared"));

    // Verify default_project and backend are gone but url/token remain
    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(
        !content.contains("default_project"),
        "default_project should be cleared"
    );
    assert!(
        content.contains("url"),
        "url should be preserved after clear"
    );
    assert!(
        content.contains("token"),
        "token should be preserved after clear"
    );
}

#[test]
fn test_config_clear_no_config() {
    let dir = temp_dir();

    track_in(&dir)
        .args(["config", "clear"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No .track.toml"));
}

// =============================================================================
// config path
// =============================================================================

#[test]
fn test_config_path_output() {
    let dir = temp_dir();

    let output = track_in(&dir).args(["config", "path"]).output().unwrap();
    assert!(output.status.success());
    let path_str = String::from_utf8(output.stdout).unwrap();
    // Output now shows both global and project paths
    assert!(
        path_str.contains("Global:") && path_str.contains("Project:"),
        "config path should show Global and Project lines, got: {}",
        path_str.trim()
    );
    assert!(
        path_str.contains(".track.toml"),
        "config path should reference .track.toml, got: {}",
        path_str.trim()
    );
}

// =============================================================================
// config backend subcommand
// =============================================================================

#[test]
fn test_config_backend_subcommand() {
    let dir = temp_dir();
    write_config(&dir, "backend = \"youtrack\"\n");

    track_in(&dir)
        .args(["config", "backend", "github"])
        .assert()
        .success()
        .stdout(predicate::str::contains("github"));

    // Verify it was persisted
    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(
        content.contains("github"),
        "Backend should be updated to github"
    );
}

// =============================================================================
// config does not need API
// =============================================================================

#[test]
fn test_config_commands_work_without_url_or_token() {
    let dir = temp_dir();

    // These should all succeed even without any URL/token configured
    track_in(&dir).args(["config", "keys"]).assert().success();
    track_in(&dir).args(["config", "show"]).assert().success();
    track_in(&dir).args(["config", "path"]).assert().success();
}

// =============================================================================
// init command
// =============================================================================

#[test]
fn test_init_creates_config_and_guide() {
    let dir = temp_dir();

    track_in(&dir)
        .args([
            "init",
            "--url",
            "https://youtrack.example.com",
            "--token",
            "perm:test-token",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(".track.toml"))
        .stdout(predicate::str::contains("AGENT_GUIDE.md"));

    // Verify files were created
    assert!(dir.join(".track.toml").exists(), ".track.toml should exist");
    assert!(
        !dir.join(".gitignore").exists(),
        "init should not create .gitignore when one is not already present"
    );
    assert!(
        dir.join("AGENT_GUIDE.md").exists(),
        "AGENT_GUIDE.md should exist"
    );

    // Verify config content
    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(content.contains("youtrack.example.com"));
    assert!(content.contains("perm:test-token"));
}

#[test]
fn test_init_updates_existing_gitignore() {
    let dir = temp_dir();
    fs::write(dir.join(".gitignore"), "target/\n").unwrap();

    track_in(&dir)
        .args([
            "init",
            "--url",
            "https://youtrack.example.com",
            "--token",
            "perm:test-token",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(".gitignore"));

    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert!(content.contains("target/"));
    assert!(content.lines().any(|line| line == ".track.toml"));
    assert!(content.lines().any(|line| line == ".tracker-cache/"));
}

#[test]
fn test_init_does_not_duplicate_gitignore_entries() {
    let dir = temp_dir();
    fs::write(dir.join(".gitignore"), ".track.toml\n.tracker-cache/\n").unwrap();

    track_in(&dir)
        .args([
            "init",
            "--url",
            "https://youtrack.example.com",
            "--token",
            "perm:test-token",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(".gitignore").not());

    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert_eq!(
        content
            .lines()
            .filter(|line| *line == ".track.toml")
            .count(),
        1
    );
    assert_eq!(
        content
            .lines()
            .filter(|line| line.trim_end_matches('/') == ".tracker-cache")
            .count(),
        1
    );
}

#[test]
fn test_init_json_output() {
    let dir = temp_dir();

    let output = track_in(&dir)
        .args([
            "-o",
            "jsonl",
            "init",
            "--url",
            "https://yt.test",
            "--token",
            "tok",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["success"], true);
    assert_eq!(json["backend"], "youtrack");
    assert!(
        json["config_path"]
            .as_str()
            .unwrap()
            .contains(".track.toml")
    );
}

#[test]
fn test_init_fails_if_config_exists() {
    let dir = temp_dir();
    write_config(&dir, "url = \"https://existing.com\"\n");

    track_in(&dir)
        .args(["init", "--url", "https://new.com", "--token", "tok"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));
}

#[test]
fn test_init_rejects_invalid_url() {
    let dir = temp_dir();

    track_in(&dir)
        .args(["init", "--url", "not-a-url", "--token", "tok"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid --url"));
}

#[test]
fn test_init_with_backend_flag() {
    let dir = temp_dir();

    track_in(&dir)
        .args([
            "init",
            "--url",
            "https://company.atlassian.net",
            "--token",
            "jira-tok",
            "-b",
            "jira",
            "-e",
            "user@company.com",
        ])
        .assert()
        .success();

    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(content.contains("jira"), "Config should have jira backend");
    assert!(
        content.contains("company.atlassian.net"),
        "Config should have the URL"
    );
}

#[test]
fn test_init_jira_requires_email() {
    let dir = temp_dir();

    track_in(&dir)
        .args([
            "init",
            "--url",
            "https://company.atlassian.net",
            "--token",
            "tok",
            "-b",
            "jira",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("email"));
}

#[test]
fn test_init_github_requires_project() {
    let dir = temp_dir();

    track_in(&dir)
        .args([
            "init",
            "--url",
            "https://api.github.com",
            "--token",
            "tok",
            "-b",
            "github",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("GitHub setup requires --project"));
}

#[test]
fn test_init_github_writes_backend_specific_config() {
    let dir = temp_dir();
    let server = MockHttp::once(Response::ok(
        r#"{"id":1,"name":"repo","full_name":"owner/repo","description":null,"owner":{"login":"owner","id":2}}"#,
    ));
    let url = server.url();

    track_in(&dir)
        .args([
            "init",
            "--url",
            &url,
            "--token",
            "ghp-token",
            "-b",
            "github",
            "--project",
            "owner/repo",
        ])
        .assert()
        .success();
    server.join();

    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(content.contains("backend = \"github\""));
    assert!(content.contains("[github]"));
    assert!(content.contains("token = \"ghp-token\""));
    assert!(content.contains("owner = \"owner\""));
    assert!(content.contains("repo = \"repo\""));
    assert!(content.contains(&format!("api_url = \"{}\"", url)));
}

#[test]
fn test_init_gitlab_requires_project() {
    let dir = temp_dir();

    track_in(&dir)
        .args([
            "init",
            "--url",
            "https://gitlab.com/api/v4",
            "--token",
            "tok",
            "-b",
            "gitlab",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("GitLab init requires --project"));
}

#[test]
fn test_init_gitlab_writes_backend_specific_config() {
    let dir = temp_dir();
    let server = MockHttp::once(Response::ok(
        r#"{"id":42,"name":"project","name_with_namespace":"group / project","path":"project","path_with_namespace":"group/project","description":null,"web_url":"https://gitlab.example/group/project"}"#,
    ));
    let url = server.url();

    track_in(&dir)
        .args([
            "init",
            "--url",
            &url,
            "--token",
            "glpat-token",
            "-b",
            "gitlab",
            "--project",
            "group/project",
        ])
        .assert()
        .success();
    server.join();

    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(content.contains("backend = \"gitlab\""));
    assert!(content.contains("[gitlab]"));
    assert!(content.contains("url = \""));
    assert!(content.contains("token = \"glpat-token\""));
    assert!(content.contains("project_id = \"42\""));
}

// =============================================================================
// init --skills
// =============================================================================

#[test]
fn test_init_skills_only_mode() {
    let dir = temp_dir();

    // --skills without --url/--token should install skills and succeed
    track_in(&dir)
        .args(["init", "--skills"])
        .assert()
        .success()
        .stdout(predicate::str::contains("skill").or(predicate::str::contains("Installed")));

    // Should NOT create .track.toml
    assert!(
        !dir.join(".track.toml").exists(),
        ".track.toml should not be created in skills-only mode"
    );
}

#[test]
fn test_init_with_skills_json_is_one_document() {
    // Used to print the skills JSON and the config JSON as two documents.
    let dir = temp_dir();

    let output = track_in(&dir)
        .args([
            "-o",
            "jsonl",
            "init",
            "--url",
            "https://yt.test",
            "--token",
            "tok",
            "--skills",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout must be one JSON document ({e}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(json["success"], true);
    assert!(
        json["config_path"]
            .as_str()
            .unwrap()
            .contains(".track.toml")
    );
    let skills = json["skills_installed"].as_array().unwrap();
    assert!(!skills.is_empty());
    for skill in skills {
        let path = skill["path"].as_str().unwrap();
        assert!(Path::new(path).exists(), "skill file should exist: {path}");
    }
}

// =============================================================================
// open command help
// =============================================================================

#[test]
fn test_open_command_help() {
    track()
        .args(["open", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Open"))
        .stdout(predicate::str::contains("browser"));
}

// =============================================================================
// Command help tests for new commands
// =============================================================================

#[test]
fn test_config_command_help() {
    track()
        .args(["config", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("set"))
        .stdout(predicate::str::contains("get"))
        .stdout(predicate::str::contains("show"))
        .stdout(predicate::str::contains("keys"))
        .stdout(predicate::str::contains("clear"))
        .stdout(predicate::str::contains("path"))
        .stdout(predicate::str::contains("test"))
        .stdout(predicate::str::contains("backend"))
        .stdout(predicate::str::contains("project"));
}

#[test]
fn test_config_alias_cfg() {
    track()
        .args(["cfg", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("set"))
        .stdout(predicate::str::contains("show"));
}

#[test]
fn test_init_command_help() {
    track()
        .args(["init", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--url"))
        .stdout(predicate::str::contains("--token"))
        .stdout(predicate::str::contains("--project"))
        .stdout(predicate::str::contains("--backend"))
        .stdout(predicate::str::contains("--skills"));
}

#[test]
fn test_cache_command_help() {
    track()
        .args(["cache", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("refresh"))
        .stdout(predicate::str::contains("status"))
        .stdout(predicate::str::contains("show"))
        .stdout(predicate::str::contains("path"));
}

#[test]
fn test_eval_subcommand_removed_from_track_in_v3() {
    // Evaluation commands moved to `track-agent` (crates/agent-harness) in v3.0.
    track()
        .args(["eval", "--help"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

// =============================================================================
// Issue shortcut (External subcommand)
// =============================================================================

#[test]
fn test_issue_shortcut_with_mock() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .arg("DEMO-1")
        .assert()
        .success()
        .stdout(predicate::str::contains("DEMO-1"))
        .stdout(predicate::str::contains("Implement user authentication"));
}

#[test]
fn test_issue_shortcut_with_full_flag() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args(["DEMO-1", "--full"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DEMO-1"));
}

#[test]
fn test_issue_shortcut_json_output() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl"])
        .arg("DEMO-1")
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["key"], "DEMO-1");
}

// =============================================================================
// Invalid subcommand rejection
// =============================================================================

#[test]
fn test_non_issue_id_rejected() {
    track()
        .arg("foobar")
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

#[test]
fn test_bare_number_rejected() {
    track()
        .arg("123")
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

// =============================================================================
// config set with backend-specific keys
// =============================================================================

#[test]
fn test_config_set_nested_backend_keys() {
    let dir = temp_dir();
    write_config(&dir, "");

    // Set github.owner
    track_in(&dir)
        .args(["config", "set", "github.owner", "myorg"])
        .assert()
        .success();

    // Set github.repo
    track_in(&dir)
        .args(["config", "set", "github.repo", "myrepo"])
        .assert()
        .success();

    // Verify via get
    track_in(&dir)
        .args(["config", "get", "github.owner"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myorg"));

    track_in(&dir)
        .args(["config", "get", "github.repo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myrepo"));

    // Verify the TOML file has the [github] section
    let content = fs::read_to_string(dir.join(".track.toml")).unwrap();
    assert!(content.contains("[github]"), "Should have [github] section");
    assert!(content.contains("myorg"));
    assert!(content.contains("myrepo"));
}

#[test]
fn test_config_set_gitlab_keys() {
    let dir = temp_dir();
    write_config(&dir, "");

    track_in(&dir)
        .args(["config", "set", "gitlab.url", "https://gitlab.example.com"])
        .assert()
        .success();

    track_in(&dir)
        .args(["config", "set", "gitlab.project_id", "42"])
        .assert()
        .success();

    let output = track_in(&dir)
        .args(["-o", "jsonl", "config", "get", "gitlab.project_id"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["value"], "42");
}

// =============================================================================
// config show with backend-specific sections
// =============================================================================

#[test]
fn test_config_show_with_github_section() {
    let dir = temp_dir();
    write_config(
        &dir,
        r#"
backend = "github"

[github]
owner = "myorg"
repo = "myrepo"
token = "ghp_secret"
"#,
    );

    track_in(&dir)
        .args(["config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("github"))
        .stdout(predicate::str::contains("myorg"))
        .stdout(predicate::str::contains("myrepo"));
}

#[test]
fn test_config_show_json_with_backend_sections() {
    let dir = temp_dir();
    write_config(
        &dir,
        r#"
backend = "github"

[github]
owner = "org"
repo = "repo"
token = "ghp_tok"
"#,
    );

    let output = track_in(&dir)
        .args(["-o", "jsonl", "config", "show"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // New format: { "config": [{ "key": "...", "value": "...", "source": "..." }, ...] }
    let config = json["config"]
        .as_array()
        .expect("config should be an array");
    let find_entry =
        |key: &str| -> Option<&serde_json::Value> { config.iter().find(|e| e["key"] == key) };
    assert_eq!(find_entry("backend").unwrap()["value"], "github");
    assert_eq!(find_entry("github.owner").unwrap()["value"], "org");
    assert_eq!(find_entry("github.repo").unwrap()["value"], "repo");
    // Token should be hidden
    assert_eq!(
        find_entry("github.token").unwrap()["value"],
        "(set - hidden)"
    );
}

// =============================================================================
// init does not need API
// =============================================================================

#[test]
fn test_init_does_not_need_existing_config() {
    let dir = temp_dir();

    // init should work even without any existing config
    track_in(&dir)
        .args(["init", "--url", "https://yt.test", "--token", "tok"])
        .assert()
        .success();
}

// =============================================================================
// config clear JSON output
// =============================================================================

#[test]
fn test_config_clear_json_output() {
    let dir = temp_dir();
    write_config(&dir, "backend = \"youtrack\"\ndefault_project = \"PROJ\"\n");

    let output = track_in(&dir)
        .args(["-o", "jsonl", "config", "clear"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["success"], true);
}

// =============================================================================
// --body-file Tests
// =============================================================================

#[test]
fn test_body_file_appears_in_issue_create_help() {
    track()
        .args(["issue", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"))
        .stdout(predicate::str::contains("stdin"));
}

#[test]
fn test_body_file_appears_in_issue_update_help() {
    track()
        .args(["issue", "update", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_body_file_appears_in_issue_comment_help() {
    track()
        .args(["issue", "comment", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_body_file_appears_in_project_create_help() {
    track()
        .args(["project", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_body_file_appears_in_tag_create_help() {
    track()
        .args(["tags", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_body_file_appears_in_tag_update_help() {
    track()
        .args(["tags", "update", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_body_file_appears_in_article_create_help() {
    track()
        .args(["article", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_body_file_appears_in_article_update_help() {
    track()
        .args(["article", "update", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_body_file_appears_in_article_comment_help() {
    track()
        .args(["article", "comment", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--body-file"));
}

#[test]
fn test_content_file_hidden_from_article_help() {
    // --content-file should be hidden (backward compat only)
    track()
        .args(["article", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--content-file").not());
}

#[test]
fn test_body_file_conflicts_with_description() {
    track()
        .args([
            "issue",
            "create",
            "-p",
            "PROJ",
            "-s",
            "Title",
            "-d",
            "inline desc",
            "--body-file",
            "/tmp/desc.md",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn test_body_file_conflicts_with_json_on_update() {
    track()
        .args([
            "issue",
            "update",
            "PROJ-1",
            "--json",
            "{\"summary\":\"test\"}",
            "--body-file",
            "/tmp/desc.md",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn test_comment_requires_message_or_body_file() {
    track()
        .args(["issue", "comment", "PROJ-1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--message").or(predicate::str::contains("--body-file")));
}

#[test]
fn test_body_file_reads_file_via_mock() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let body = dir.join("comment.md");
    fs::write(&body, "Comment from file\n").unwrap();

    track_mock(&dir, &scenario)
        .args([
            "issue",
            "comment",
            "DEMO-1",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();

    let calls = mock_calls(&scenario);
    assert!(
        calls
            .iter()
            .any(|c| c["method"] == "add_comment" && c["args"]["body"] == "Comment from file"),
        "expected add_comment with file body, got: {calls:?}"
    );
}

#[test]
fn test_body_file_error_on_missing_file() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args([
            "issue",
            "update",
            "DEMO-1",
            "--body-file",
            "/tmp/track-nonexistent-file-xyz.md",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not exist"));
}

#[test]
fn test_body_file_reads_multiline_markdown() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let body = dir.join("complex.md");
    fs::write(
        &body,
        "## Overview\n\n```rust\nfn main() -> Result<String> {\n    Ok(\"hello\".into())\n}\n```\n\n- Item 1\n- Item 2\n",
    )
    .unwrap();

    track_mock(&dir, &scenario)
        .args([
            "issue",
            "comment",
            "DEMO-1",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();
}

#[test]
fn test_body_file_stdin_via_pipe() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args(["issue", "comment", "DEMO-1", "--body-file", "-"])
        .write_stdin("Comment from stdin")
        .assert()
        .success();

    let calls = mock_calls(&scenario);
    assert!(
        calls
            .iter()
            .any(|c| c["method"] == "add_comment" && c["args"]["body"] == "Comment from stdin"),
        "expected add_comment with stdin body, got: {calls:?}"
    );
}

#[test]
fn test_body_file_update_satisfies_required_fields() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let body = dir.join("desc.md");
    fs::write(&body, "Updated description\n").unwrap();

    track_mock(&dir, &scenario)
        .args([
            "issue",
            "update",
            "DEMO-1",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();
}

#[test]
fn test_issue_update_validate_dry_run_does_not_update_single_issue() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args([
            "issue",
            "update",
            "DEMO-1",
            "--title",
            "Dry run summary",
            "--body",
            "Dry run description",
            "--status",
            "Done",
            "--label",
            "triage",
            "--parent",
            "DEMO-99",
            "--validate",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("dry-run update DEMO-1  ok"));

    let methods = mock_call_methods(&scenario);
    assert!(
        !methods
            .iter()
            .any(|method| method == "patch_item" || method == "transition_item"),
        "dry-run update must not call patch_item or transition_item, got methods: {methods:?}"
    );
}

#[test]
fn test_issue_update_validate_dry_run_does_not_update_batch() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    add_second_basic_issue(&scenario);

    let output = track_mock(&dir, &scenario)
        .args([
            "-o",
            "jsonl",
            "issue",
            "update",
            "DEMO-1,DEMO-2",
            "--title",
            "Batch dry run summary",
            "--status",
            "Done",
            "--label",
            "triage",
            "--parent",
            "DEMO-99",
            "--validate",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json = parse_json_stdout(&output);
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["valid"], true);
    assert_eq!(json["succeeded"], 2);

    let methods = mock_call_methods(&scenario);
    assert!(
        !methods
            .iter()
            .any(|method| method == "patch_item" || method == "transition_item"),
        "batch dry-run update must not call patch_item or transition_item, got methods: {methods:?}"
    );
}

#[test]
fn test_content_file_backward_compat_still_parses() {
    // --content-file should still be accepted on article commands (hidden alias).
    // We verify the CLI does not reject the flag at parse time.
    // The actual API call may fail (mock may not support update_article),
    // so we only check that the error is NOT a parse/usage error.
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let body = dir.join("article.md");
    fs::write(&body, "Article content from file\n").unwrap();

    let output = track_mock(&dir, &scenario)
        .args([
            "article",
            "update",
            "DEMO-A-1",
            "--content-file",
            body.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    // Should NOT be a CLI parse error — any API-level error is fine
    assert!(
        !stderr.contains("unrecognized")
            && !stderr.contains("not expected in this context")
            && !stderr.contains("invalid value"),
        "--content-file should be accepted as a hidden flag, got: {}",
        stderr
    );
}

// =============================================================================
// issue inspect
// =============================================================================

#[test]
fn test_issue_inspect_positional_ids_json_shape() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "DEMO-1",
            "--include",
            "comments,links",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 1);
    let item = &rows[0];
    assert_eq!(item["success"], true);
    assert_eq!(item["key"], "DEMO-1");
    assert_eq!(item["title"], "Implement user authentication");
    assert_eq!(item["comments"].as_array().unwrap().len(), 1);
    assert_eq!(item["relations"].as_array().unwrap().len(), 1);
    assert!(item.get("subtasks").is_none());
    assert!(item.get("history").is_none());
}

#[test]
fn test_issue_inspect_ids_file() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    add_second_basic_issue(&scenario);
    let demo2 = scenario.join("responses/get_issue_DEMO-2.json");
    let patched = fs::read_to_string(&demo2)
        .unwrap()
        .replace("\"DEMO-1\"", "\"DEMO-2\"");
    fs::write(&demo2, patched).unwrap();

    let ids_file = dir.join("ids.txt");
    fs::write(&ids_file, "DEMO-1\n\n# comment line\n  DEMO-2  \nDEMO-1\n").unwrap();

    let output = track_mock(&dir, &scenario)
        .args(["issue", "inspect", "--ids"])
        .arg(&ids_file)
        .args(["-o", "jsonl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["key"], "DEMO-1");
    assert_eq!(rows[1]["success"], true);
    assert_eq!(rows[1]["key"], "DEMO-2");
}

#[test]
fn test_issue_inspect_positional_ids_combine_with_ids_file() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    add_second_basic_issue(&scenario);
    let demo2 = scenario.join("responses/get_issue_DEMO-2.json");
    let patched = fs::read_to_string(&demo2)
        .unwrap()
        .replace("\"DEMO-1\"", "\"DEMO-2\"");
    fs::write(&demo2, patched).unwrap();

    let ids_file = dir.join("ids.txt");
    fs::write(&ids_file, "DEMO-2\nDEMO-1\n").unwrap();

    let output = track_mock(&dir, &scenario)
        .args(["issue", "inspect", "DEMO-1", "--ids"])
        .arg(&ids_file)
        .args(["-o", "jsonl"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "positional IDs must combine with --ids: {output:?}"
    );

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["key"], "DEMO-1");
    assert_eq!(rows[1]["success"], true);
    assert_eq!(rows[1]["key"], "DEMO-2");
}

#[test]
fn test_issue_inspect_ids_stdin() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["issue", "inspect", "--ids", "-", "-o", "jsonl"])
        .write_stdin("DEMO-1\n")
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["key"], "DEMO-1");
}

#[test]
fn test_issue_inspect_query_uses_search_not_get() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "--query",
            "project: DEMO",
            "--limit",
            "10",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["key"], "DEMO-1");
    assert_eq!(rows[1]["success"], true);
    assert_eq!(rows[1]["key"], "DEMO-2");

    let methods = mock_call_methods(&scenario);
    assert!(methods.iter().any(|m| m == "search_items"));
    assert!(
        !methods.iter().any(|m| m == "get_item"),
        "query mode must not re-fetch items via get_item, got: {methods:?}"
    );
}

#[test]
fn test_issue_inspect_query_paged_response_streams_items_and_text_footer() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let search = scenario.join("responses/search_issues_DEMO.json");
    let items: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&search).unwrap()).unwrap();
    fs::write(
        &search,
        serde_json::json!({ "items": items, "next_cursor": null, "total": 42 }).to_string(),
    )
    .unwrap();

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "--query",
            "project: DEMO",
            "--limit",
            "2",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["key"], "DEMO-1");
    assert_eq!(rows[1]["success"], true);
    assert_eq!(rows[1]["key"], "DEMO-2");

    track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "--query",
            "project: DEMO",
            "--limit",
            "2",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("# inspected 2 (2 ok, 0 failed)"));
}

#[test]
fn test_issue_inspect_partial_failure_exits_zero() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["issue", "inspect", "DEMO-1,NOTFOUND-999", "-o", "jsonl"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "partial failure must exit 0 without --strict: {output:?}"
    );

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["key"], "DEMO-1");

    assert_eq!(rows[1]["success"], false);
    assert_eq!(rows[1]["key"], "NOTFOUND-999");
    assert!(
        rows[1]["error"].as_str().unwrap().contains("not found")
            || rows[1]["error"].as_str().unwrap().contains("404"),
        "error should describe the failure: {}",
        rows[1]["error"]
    );
}

#[test]
fn test_issue_inspect_strict_reports_all_then_fails() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "DEMO-1,NOTFOUND-999",
            "--strict",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "--strict with a failed item must exit non-zero"
    );

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["key"], "DEMO-1");
    assert_eq!(rows[1]["success"], false);
    assert_eq!(rows[1]["key"], "NOTFOUND-999");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("1 of 2 items failed to inspect"),
        "stderr should explain the strict failure: {stderr}"
    );
}

#[test]
fn test_issue_inspect_strict_succeeds_when_all_pass() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args(["issue", "inspect", "DEMO-1", "--strict", "-o", "jsonl"])
        .assert()
        .success();
}

#[test]
fn test_issue_inspect_jsonl_one_line_per_result() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "DEMO-1,NOTFOUND-999",
            "--include",
            "comments",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 2, "expected one JSONL line per item: {stdout}");

    let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["success"], true);
    assert_eq!(first["key"], "DEMO-1");
    assert_eq!(first["comments"].as_array().unwrap().len(), 1);

    let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second["success"], false);
    assert_eq!(second["key"], "NOTFOUND-999");
    assert!(second["error"].is_string());
}

#[test]
fn test_issue_search_select_jsonl_projects_fields() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "search",
            "project: DEMO",
            "--select",
            "key,title,not_a_field",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "issue search --select -o jsonl should succeed: {output:?}"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    assert!(
        !trimmed.is_empty(),
        "jsonl stdout must contain item records"
    );
    assert!(
        !trimmed.starts_with('['),
        "jsonl must print one object per item, not a wrapping array: {stdout}"
    );

    let lines: Vec<&str> = stdout.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(lines.len(), 2, "expected one JSON object per hit: {stdout}");

    let expected = [
        ("DEMO-1", "Implement user authentication"),
        ("DEMO-2", "Add password reset feature"),
    ];
    for (line, (key, title)) in lines.iter().zip(expected) {
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("each jsonl line must be one JSON object ({e}): {line}"));
        let obj = value.as_object().unwrap();

        assert_eq!(obj["key"], key);
        assert_eq!(obj["title"], title);
        assert!(!obj.contains_key("not_a_field"));
        assert_eq!(
            obj.len(),
            2,
            "--select must project only key & title: {line}"
        );
    }
}

#[test]
fn test_non_json_command_rejects_jsonl_format() {
    let dir = temp_dir();

    let output = track_in(&dir)
        .args(["completions", "bash", "-o", "jsonl"])
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "completions -o jsonl must fail, not print a shell script: {output:?}"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let err = format!("{stdout}{stderr}").to_ascii_lowercase();
    assert!(err.contains("jsonl"), "stdout={stdout:?} stderr={stderr:?}");
    assert!(
        err.contains("unsupported"),
        "stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout}");
}

#[test]
fn test_select_projects_any_json_command() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["project", "list", "--select", "id", "-o", "jsonl"])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let projects = parse_jsonl_stdout(&output);
    assert!(!projects.is_empty());
    for project in &projects {
        let keys: Vec<&String> = project.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["id"], "only the selected field: {project}");
    }
}

#[test]
fn test_select_matching_nothing_is_an_error() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args([
            "issue",
            "get",
            "DEMO-1",
            "--select",
            "no_such_field",
            "-o",
            "jsonl",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "--select matched nothing: no 'no_such_field'",
        ));
}

#[test]
fn test_select_reaches_nested_fields_inside_full_envelope() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-get-full");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "get",
            "DEMO-1",
            "--full",
            "--select",
            "item.key,item.priority.name,comments.items.body",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let json = parse_json_stdout(&output);
    assert_eq!(json["item"]["key"], "DEMO-1");
    assert_eq!(json["item"]["priority"]["name"], "Normal");
    assert!(json["item"].get("title").is_none());
    assert_eq!(json["comments"]["items"][0]["body"], "First comment");
    assert!(json["comments"]["items"][0].get("author").is_none());
    assert!(json.get("relations").is_none());
}

#[test]
fn test_text_mode_rejects_select() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["issue", "search", "project: DEMO", "--select", "key"])
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "text-mode --select must fail: {output:?}"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let err = format!("{stdout}{stderr}").to_ascii_lowercase();
    assert!(
        err.contains("select"),
        "stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        !stdout
            .to_ascii_lowercase()
            .contains("implement user authentication"),
        "stdout must not be the usual human search table: {stdout}"
    );
}

#[test]
fn test_empty_select_paths_are_rejected() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    for select in ["", "  ", " , "] {
        let output = track_mock(&dir, &scenario)
            .args([
                "issue",
                "search",
                "project: DEMO",
                "--select",
                select,
                "-o",
                "jsonl",
            ])
            .output()
            .unwrap();

        assert!(
            !output.status.success(),
            "empty --select {select:?} must fail: {output:?}"
        );

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let err = format!("{stdout}{stderr}").to_ascii_lowercase();
        assert!(
            err.contains("select"),
            "rejection must name select ({select:?}): stdout={stdout:?} stderr={stderr:?}"
        );
    }
}

#[test]
fn test_issue_inspect_subtasks_derived_from_relations() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "DEMO-1",
            "--include",
            "subtasks",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 1);
    let item = &rows[0];
    assert_eq!(item["success"], true);
    let subtasks = item["subtasks"].as_array().unwrap();
    assert_eq!(subtasks.len(), 1);
    assert_eq!(subtasks[0]["kind"], "parent_of");
    assert!(item.get("relations").is_none());
}

#[test]
fn test_issue_inspect_include_fetch_failure_records_warning() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "DEMO-1",
            "--include",
            "history",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["success"], true);
    let warnings = rows[0]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["include"], "history");
}

#[test]
fn test_issue_inspect_rejects_query_only_flags_in_id_mode() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let limit_output = track_mock(&dir, &scenario)
        .args(["issue", "inspect", "DEMO-1", "--limit", "1"])
        .output()
        .unwrap();
    assert!(!limit_output.status.success());
    let stderr = String::from_utf8_lossy(&limit_output.stderr);
    assert!(
        stderr.contains("only valid with --query or --template"),
        "should reject query-only --limit in ID mode: {stderr}"
    );

    let all_output = track_mock(&dir, &scenario)
        .args(["issue", "inspect", "DEMO-1", "--all"])
        .output()
        .unwrap();
    assert!(!all_output.status.success());
    let stderr = String::from_utf8_lossy(&all_output.stderr);
    assert!(
        stderr.contains("only valid with --query or --template"),
        "should reject query-only --all in ID mode: {stderr}"
    );
}

#[test]
fn test_issue_inspect_repeated_include_flags() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "inspect",
            "DEMO-1",
            "--include",
            "comments",
            "--include",
            "links",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let rows = parse_jsonl_stdout(&output);
    assert_eq!(rows.len(), 1);
    let item = &rows[0];
    assert_eq!(item["success"], true);
    assert!(item["comments"].is_array());
    assert!(item["relations"].is_array());
}

#[test]
fn test_issue_inspect_ix_alias_and_text_output() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args(["i", "ix", "DEMO-1,NOTFOUND-999", "--include", "comments"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DEMO-1"))
        .stdout(predicate::str::contains("NOTFOUND-999"))
        .stdout(predicate::str::contains("# inspected 2 (1 ok, 1 failed)"));
}

#[test]
fn test_issue_inspect_no_input_mode_errors() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["issue", "inspect"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("No work item keys given"),
        "should explain input modes: {stderr}"
    );
}

#[test]
fn test_issue_inspect_unknown_include_errors() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["issue", "inspect", "DEMO-1", "--include", "attachments"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Unknown --include value 'attachments'"),
        "should reject unknown include: {stderr}"
    );
}

// =============================================================================
// issue start/complete transitions (v3.0 transition_item)
// =============================================================================

fn copy_state_field_scenario(dir: &Path) -> std::path::PathBuf {
    let scenario = copy_scenario(dir, "state-field-resolution");
    let manifest_path = scenario.join("manifest.toml");
    let original = fs::read_to_string(&manifest_path)
        .unwrap()
        .replace("project = \"0-10\"", "project = \"ALPHA\"")
        .replace("project = \"0-20\"", "project = \"BETA\"")
        .replace("target = \"Done\"", "target = \"*\"");
    let patched = format!(
        "[[responses]]\nmethod = \"transition_item\"\nfile = \"update_issue_BETA-1_develop.json\"\n[responses.args]\nkey = \"BETA-1\"\ntarget = \"Develop\"\n\n{original}"
    );
    fs::write(&manifest_path, patched).unwrap();
    scenario
}

fn transition_calls(scenario: &Path) -> Vec<(String, String)> {
    mock_calls(scenario)
        .iter()
        .filter(|entry| entry["method"] == "transition_item")
        .map(|entry| {
            (
                entry["args"]["key"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                entry["args"]["target"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect()
}

#[test]
fn test_issue_complete_transitions_alpha_item() {
    let dir = temp_dir();
    let scenario = copy_state_field_scenario(&dir);

    track_mock(&dir, &scenario)
        .args(["issue", "complete", "ALPHA-1", "--status", "Done"])
        .assert()
        .success()
        .stdout(predicate::str::contains("completed"))
        .stdout(predicate::str::contains("Done"));

    assert_eq!(
        transition_calls(&scenario),
        vec![("ALPHA-1".to_string(), "Done".to_string())]
    );
}

#[test]
fn test_issue_complete_transitions_beta_item_by_stage() {
    let dir = temp_dir();
    let scenario = copy_state_field_scenario(&dir);

    track_mock(&dir, &scenario)
        .args(["issue", "complete", "BETA-1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("completed"))
        .stdout(predicate::str::contains("Done"));

    assert_eq!(
        transition_calls(&scenario),
        vec![("BETA-1".to_string(), "Done".to_string())]
    );
}

#[test]
fn test_issue_complete_batch_resolves_per_project_with_cached_schema() {
    let dir = temp_dir();
    let scenario = copy_state_field_scenario(&dir);

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "issue", "complete", "ALPHA-1,BETA-1,ALPHA-2"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json = parse_json_stdout(&output);
    assert_eq!(json["succeeded"], 3);
    assert_eq!(json["failed"], 0);

    assert_eq!(
        transition_calls(&scenario),
        vec![
            ("ALPHA-1".to_string(), "Done".to_string()),
            ("BETA-1".to_string(), "Done".to_string()),
            ("ALPHA-2".to_string(), "Done".to_string()),
        ]
    );
}

#[test]
fn test_issue_start_transitions_explicit_status() {
    let dir = temp_dir();
    let scenario = copy_state_field_scenario(&dir);

    track_mock(&dir, &scenario)
        .args(["issue", "start", "BETA-1", "--status", "Develop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("started"))
        .stdout(predicate::str::contains("Develop"));
}

#[test]
fn test_issue_complete_json_output_is_valid_json() {
    let dir = temp_dir();
    let scenario = copy_state_field_scenario(&dir);

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "issue", "complete", "ALPHA-1"])
        .output()
        .unwrap();

    assert!(output.status.success(), "expected success: {output:?}");
    let json = parse_json_stdout(&output);
    assert_eq!(json["success"], true);
    assert_eq!(json["action"], "completed");
    assert_eq!(json["status"]["name"], "Done");
    assert_eq!(json["status"]["stage"], "done");
}

// =============================================================================
// batch issue operations
// =============================================================================

#[test]
fn test_issue_batch_partial_failure_reports_all_then_fails() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "-o",
            "jsonl",
            "issue",
            "update",
            "DEMO-1,MISSING-1",
            "--title",
            "Renamed",
        ])
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "a partially failed batch must exit non-zero: {output:?}"
    );
    let report = parse_json_stdout(&output);
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["items"][0]["key"], "DEMO-1");
    assert_eq!(report["errors"][0]["key"], "MISSING-1");
}

#[test]
fn test_issue_batch_ignores_blank_ids_and_succeeds_when_all_pass() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-batch-operations");

    track_mock(&dir, &scenario)
        .args(["issue", "delete", "DEMO-1, DEMO-2,"])
        .assert()
        .success()
        .stdout(predicate::str::contains("deleted DEMO-1"))
        .stdout(predicate::str::contains("deleted DEMO-2"));

    let deleted: Vec<String> = mock_calls(&scenario)
        .iter()
        .filter(|entry| entry["method"] == "delete_item")
        .map(|entry| {
            entry["args"]["key"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    assert_eq!(deleted, vec!["DEMO-1", "DEMO-2"]);
}

#[test]
fn test_issue_batch_commands_require_an_id() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-batch-operations");

    for args in [
        vec!["issue", "start"],
        vec!["issue", "complete", ","],
        vec!["issue", "delete"],
        vec!["issue", "update", "--title", "Renamed"],
    ] {
        track_mock(&dir, &scenario).args(&args).assert().failure();
    }
    assert!(mock_call_methods(&scenario).is_empty());
}

// =============================================================================
// issue link JSON output
// =============================================================================

#[test]
fn test_issue_link_json_output_escapes_values() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-linking");
    let link_type = r#"Custom "quoted" \ type"#;

    let output = track_mock(&dir, &scenario)
        .args([
            "-o", "jsonl", "issue", "link", "DEMO-1", "DEMO-2", "--type", link_type,
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "expected success: {output:?}");
    let json = parse_json_stdout(&output);
    assert_eq!(json["success"], true);
    assert_eq!(json["from"], "DEMO-1");
    assert_eq!(json["to"], "DEMO-2");
    assert_eq!(json["kind"], link_type);
}

// =============================================================================
// context --include-issues
// =============================================================================

#[test]
fn test_context_include_issues_on_gitlab_needs_no_default_project() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["-b", "gitlab", "-o", "jsonl", "context", "--include-issues"])
        .output()
        .unwrap();

    assert!(output.status.success(), "expected success: {output:?}");
    let json = parse_json_stdout(&output);
    let items = json["items"].as_array().unwrap_or_else(|| {
        panic!(
            "context should include items; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert!(!items.is_empty(), "expected open items: {json}");
}

#[test]
fn test_context_include_issues_succeeds_with_portable_filter() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "context-aggregation");

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "context", "--include-issues"])
        .output()
        .unwrap();

    assert!(output.status.success(), "expected success: {output:?}");
    let json = parse_json_stdout(&output);
    assert!(json["projects"].is_array());
}

// =============================================================================
// project create --leader
// =============================================================================

#[test]
fn test_project_create_rejects_empty_leader_naming_the_flag() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "project-operations");

    track_mock(&dir, &scenario)
        .args([
            "project", "create", "-n", "Test", "-s", "TEST", "--leader", " ",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--leader must not be empty"))
        .stderr(predicate::str::contains("omit --leader"));
    assert!(
        !mock_call_methods(&scenario)
            .iter()
            .any(|method| method == "create_project")
    );
}

// =============================================================================
// JSONL-mode stdout holds only JSON
// =============================================================================

#[test]
fn test_issue_update_verbose_json_stdout_is_only_the_issue() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "update",
            "DEMO-1",
            "--title",
            "Verbose summary",
            "-v",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with('{'),
        "JSONL stdout must start with the document, not a blank line: {stdout:?}"
    );
    assert_eq!(parse_json_stdout(&output)["key"], "DEMO-1");
}

// =============================================================================
// -o jsonl & -o text 2-format contract
// =============================================================================

fn run_jsonl(dir: &Path, scenario: &Path, args: &[&str]) -> Vec<serde_json::Value> {
    let jsonl = track_mock(dir, scenario)
        .args(args)
        .args(["-o", "jsonl"])
        .output()
        .unwrap();
    assert!(jsonl.status.success(), "-o jsonl failed: {jsonl:?}");

    let stdout = String::from_utf8_lossy(&jsonl.stdout);
    assert!(
        !stdout.contains("\n  "),
        "{args:?}: -o jsonl must be compact, never pretty-printed: {stdout}"
    );
    assert!(
        !stdout.trim_start().starts_with('['),
        "{args:?}: -o jsonl must never wrap output in a JSON array: {stdout}"
    );

    // Confirm TRACK_OUTPUT=jsonl produces the exact same output when -o is omitted.
    let via_env = track_mock(dir, scenario)
        .env("TRACK_OUTPUT", "jsonl")
        .args(args)
        .output()
        .unwrap();
    assert!(
        via_env.status.success(),
        "TRACK_OUTPUT=jsonl failed: {via_env:?}"
    );
    assert_eq!(
        via_env.stdout, jsonl.stdout,
        "{args:?}: TRACK_OUTPUT=jsonl must match -o jsonl"
    );

    parse_jsonl_stdout(&jsonl)
}

#[test]
fn test_jsonl_list_commands_emit_one_record_per_element() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let cases: [(&[&str], Option<&str>); 4] = [
        (&["project", "list"], Some("# key\tname\tdescription")),
        (&["tags", "list"], Some("# name\tcolor\tdescription")),
        (
            &["issue", "search", "project: DEMO"],
            Some("# key\tstage\tstatus\tpriority\tassignee\ttitle"),
        ),
        (&["issue", "comments", "DEMO-1"], None),
    ];
    for (args, expected_header) in cases {
        let records = run_jsonl(&dir, &scenario, args);
        assert!(!records.is_empty(), "{args:?} fixture should not be empty");
        for record in &records {
            assert!(
                record.is_object(),
                "{args:?}: each JSONL line must be a JSON object: {record}"
            );
        }

        // Also verify default -o text mode is uncolored and emits compact footer.
        let text_out = track_mock(&dir, &scenario).args(args).output().unwrap();
        assert!(text_out.status.success(), "{args:?} -o text failed");
        let text_stdout = String::from_utf8_lossy(&text_out.stdout);
        assert!(
            !text_stdout.contains('\x1b'),
            "{args:?} -o text must be uncolored: {text_stdout:?}"
        );
        if let Some(header) = expected_header {
            assert!(
                text_stdout.starts_with(header),
                "{args:?} -o text should start with TSV header {header:?}, got:\n{text_stdout}"
            );
        }
        assert!(
            text_stdout.contains(&format!("# {} shown", records.len())),
            "{args:?} -o text should include '# N shown' footer, got:\n{text_stdout}"
        );
    }
}

#[test]
fn test_jsonl_empty_list_prints_nothing() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    write_comments_response(&scenario, 0);

    let jsonl = track_mock(&dir, &scenario)
        .args(["issue", "comments", "DEMO-1", "-o", "jsonl"])
        .output()
        .unwrap();
    assert!(jsonl.status.success(), "{jsonl:?}");
    assert!(
        jsonl.stdout.is_empty(),
        "empty list in -o jsonl must emit empty stdout, got: {:?}",
        String::from_utf8_lossy(&jsonl.stdout)
    );
    assert!(parse_jsonl_stdout(&jsonl).is_empty());

    let text = track_mock(&dir, &scenario)
        .args(["issue", "comments", "DEMO-1"])
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    assert_eq!(
        String::from_utf8_lossy(&text.stdout).trim(),
        "# 0 shown, complete"
    );
}

#[test]
fn test_jsonl_single_object_commands_emit_one_line() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let cases: [&[&str]; 2] = [
        &["issue", "get", "DEMO-1"],
        &["issue", "get", "DEMO-1", "--full"],
    ];
    for args in cases {
        let records = run_jsonl(&dir, &scenario, args);
        assert_eq!(records.len(), 1, "{args:?}: exactly one line");
        assert!(
            records[0].is_object(),
            "{args:?} -o jsonl should print an object"
        );
    }
}

#[test]
fn test_jsonl_batch_update_emits_one_summary_line() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-batch-operations");

    let records = run_jsonl(
        &dir,
        &scenario,
        &["issue", "update", "DEMO-1,DEMO-2", "--title", "Batch"],
    );
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["succeeded"], 2);
    assert_eq!(records[0]["items"].as_array().unwrap().len(), 2);
}

#[test]
fn test_jsonl_verbose_update_emits_only_the_issue() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let records = run_jsonl(
        &dir,
        &scenario,
        &["issue", "update", "DEMO-1", "--title", "Verbose", "-v"],
    );
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["key"], "DEMO-1");
}

#[test]
fn test_jsonl_works_for_offline_commands() {
    let dir = temp_dir();

    let output = track_in(&dir)
        .args(["config", "keys", "-o", "jsonl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");
    let records = parse_jsonl_stdout(&output);
    assert!(records.len() > 1, "config keys is a list: {records:?}");

    let output = track_in(&dir)
        .args([
            "-o",
            "jsonl",
            "init",
            "--url",
            "https://yt.test",
            "--token",
            "tok",
            "--skills",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "expected success: {output:?}");
    let records = parse_jsonl_stdout(&output);
    assert_eq!(records.len(), 1, "init prints one document: {records:?}");
    assert!(records[0]["skills_installed"].is_array());
}

#[test]
fn test_select_applies_to_jsonl_of_any_command() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["project", "list", "--select", "id", "-o", "jsonl"])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let lines = parse_jsonl_stdout(&output);
    assert!(!lines.is_empty());
    for line in &lines {
        let keys: Vec<&String> = line.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["id"]);
    }
}
