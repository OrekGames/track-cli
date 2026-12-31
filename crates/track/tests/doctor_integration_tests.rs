//! Integration tests for `track doctor`.
//!
//! All tests run offline: remote-capable paths go through the v3.0 `MockBackend`
//! (`TRACK_MOCK_DIR`), and failure paths use configs rejected before any backend
//! client is constructed.

use predicates::prelude::*;
use std::fs;
use std::path::Path;

mod common;
use common::{copy_scenario, temp_dir, track_in, track_mock};

fn doctor_json(dir: &Path, scenario: &Path, extra_args: &[&str]) -> serde_json::Value {
    let mut cmd = track_mock(dir, scenario);
    cmd.args(["-o", "jsonl", "doctor"]).args(extra_args);
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "doctor failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn check<'a>(
    report: &'a serde_json::Value,
    backend_idx: usize,
    name: &str,
) -> &'a serde_json::Value {
    report["backends"][backend_idx]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("check '{}' missing from report: {}", name, report))
}

#[test]
fn doctor_json_reports_per_check_statuses_against_mock() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let report = doctor_json(&dir, &scenario, &[]);

    assert_eq!(report["summary"]["backends_checked"], 1);
    assert_eq!(report["backends"][0]["backend"], "youtrack");
    assert!(report["backends"][0]["capabilities"].is_object());

    assert_eq!(check(&report, 0, "config_valid")["status"], "ok");
    assert_eq!(check(&report, 0, "auth_connectivity")["status"], "ok");
    assert_eq!(check(&report, 0, "project_resolution")["status"], "ok");
    assert_eq!(check(&report, 0, "item_search")["status"], "ok");
    assert!(
        check(&report, 0, "item_search")["sample_count"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert_eq!(check(&report, 0, "item_read")["status"], "ok");
    assert_eq!(check(&report, 0, "comments_read")["status"], "ok");
    assert_eq!(check(&report, 0, "relations_read")["status"], "ok");
    assert_eq!(check(&report, 0, "field_schema")["status"], "ok");

    // basic-workflow has no fixtures for list_field_definitions or list_docs -> 404 -> degraded.
    assert_eq!(check(&report, 0, "schema_admin")["status"], "degraded");
    assert_eq!(check(&report, 0, "knowledge_base")["status"], "degraded");

    assert_eq!(report["backends"][0]["status"], "degraded");
    assert!(
        report["backends"][0]["recommendation"]
            .as_str()
            .unwrap()
            .contains("Read/search workflows are usable")
    );
    assert_eq!(report["summary"]["degraded"], 1);
    assert_eq!(report["summary"]["failed"], 0);

    // Secrets must never appear in the report.
    assert!(!report.to_string().contains("mock-token"));
}

#[test]
fn doctor_write_check_validates_locally_without_mutations() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let report = doctor_json(&dir, &scenario, &["--write-check"]);
    let wv = check(&report, 0, "write_validation");
    assert_eq!(wv["status"], "ok");
    assert!(
        wv["message"]
            .as_str()
            .unwrap()
            .contains("local pre-write validation"),
        "write_validation must document local validation: {wv}"
    );

    // Assert no mutating v3.0 methods were called on the mock.
    let log = fs::read_to_string(track::mock::call_log_path(&scenario)).unwrap();
    for mutating in [
        "create_item",
        "patch_item",
        "transition_item",
        "delete_item",
        "add_comment",
        "add_relation",
        "create_doc",
    ] {
        assert!(
            !log.contains(&format!("\"method\":\"{mutating}\"")),
            "doctor must not call {mutating}: {log}"
        );
    }
}

#[test]
fn doctor_respects_project_flag() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let report = doctor_json(&dir, &scenario, &["--project", "DEMO"]);
    let resolution = check(&report, 0, "project_resolution");
    assert_eq!(resolution["status"], "ok");
    assert!(
        resolution["message"]
            .as_str()
            .unwrap()
            .contains("resolved 'DEMO'")
    );
}

#[test]
fn doctor_all_backends_enumerates_configured_backends() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    fs::write(
        dir.join(".track.toml"),
        r#"
backend = "youtrack"

[youtrack]
url = "https://yt.mock.test"
token = "yt-token"

[gitlab]
url = "https://gitlab.mock.test/api/v4"
token = "gl-token"
project_id = "123"
"#,
    )
    .unwrap();

    let output = track_in(&dir)
        .env("TRACK_MOCK_DIR", scenario.to_str().unwrap())
        .args(["-o", "jsonl", "doctor", "--all-backends"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(report["summary"]["backends_checked"], 2);
    let backends: Vec<&str> = report["backends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["backend"].as_str().unwrap())
        .collect();
    assert_eq!(backends, vec!["youtrack", "gitlab"]);

    // Tokens must never leak into the report.
    let text = report.to_string();
    assert!(!text.contains("yt-token"));
    assert!(!text.contains("gl-token"));
}

#[test]
fn doctor_all_backends_scopes_cli_overrides_to_effective_backend() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    fs::write(
        dir.join(".track.toml"),
        r#"
backend = "youtrack"

[youtrack]
url = "https://yt.mock.test"
token = "yt-token"

[gitlab]
url = "https://gitlab.mock.test/api/v4"
token = "gl-token"
project_id = "123"
"#,
    )
    .unwrap();

    let output = track_in(&dir)
        .env("TRACK_MOCK_DIR", scenario.to_str().unwrap())
        .args([
            "--url",
            "https://override.test",
            "--token",
            "override-token",
        ])
        .args(["-o", "jsonl", "doctor", "--all-backends"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(report["backends"][0]["backend"], "youtrack");
    assert_eq!(check(&report, 0, "config_valid")["status"], "ok");
    assert_eq!(report["backends"][1]["backend"], "gitlab");
    assert_eq!(check(&report, 1, "config_valid")["status"], "ok");
    assert!(!report.to_string().contains("override-token"));
}

#[test]
fn doctor_all_backends_includes_explicit_backend_flag() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    fs::write(
        dir.join(".track.toml"),
        r#"
[youtrack]
url = "https://yt.mock.test"
token = "yt-token"
"#,
    )
    .unwrap();

    let output = track_in(&dir)
        .env("TRACK_MOCK_DIR", scenario.to_str().unwrap())
        .args(["-b", "gitlab"])
        .args([
            "--url",
            "https://gitlab.mock.test/api/v4",
            "--token",
            "gl-token",
        ])
        .args(["-o", "jsonl", "doctor", "--all-backends"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    let backends: Vec<&str> = report["backends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["backend"].as_str().unwrap())
        .collect();
    assert_eq!(backends, vec!["youtrack", "gitlab"]);
}

#[test]
fn doctor_uses_backend_named_in_explicit_config_file() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    let config_path = dir.join("gitlab.toml");
    fs::write(
        &config_path,
        r#"
backend = "gitlab"

[gitlab]
url = "https://gitlab.mock.test/api/v4"
token = "gl-token"
project_id = "123"
"#,
    )
    .unwrap();

    let output = track_in(&dir)
        .env("TRACK_MOCK_DIR", scenario.to_str().unwrap())
        .arg("--config")
        .arg(&config_path)
        .args(["-o", "jsonl", "doctor"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(report["backends"][0]["backend"], "gitlab");
    assert_eq!(check(&report, 0, "config_valid")["status"], "ok");
}

#[test]
fn doctor_accepts_numeric_values_from_env() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    fs::write(
        dir.join(".track.toml"),
        r#"
backend = "gitlab"

[gitlab]
url = "https://gitlab.mock.test/api/v4"
token = "gl-token"
"#,
    )
    .unwrap();

    let output = track_in(&dir)
        .env("TRACK_MOCK_DIR", scenario.to_str().unwrap())
        .env("GITLAB_PROJECT_ID", "123")
        .args(["-o", "jsonl", "doctor"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(report["backends"][0]["backend"], "gitlab");
    assert_eq!(
        check(&report, 0, "config_valid")["status"],
        "ok",
        "report: {report}"
    );
}

#[test]
fn doctor_invalid_config_fails_only_under_strict() {
    let dir = temp_dir();

    let output = track_in(&dir)
        .args(["-o", "jsonl", "doctor"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "doctor without --strict must exit 0 even when checks fail"
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["summary"]["failed"], 1);
    assert_eq!(report["backends"][0]["status"], "failed");

    let checks = report["backends"][0]["checks"].as_array().unwrap();
    let config_valid = checks.iter().find(|c| c["name"] == "config_valid").unwrap();
    assert_eq!(config_valid["status"], "failed");
    for c in checks.iter().filter(|c| c["name"] != "config_valid") {
        assert_eq!(c["status"], "skipped", "check {} should be skipped", c);
    }

    track_in(&dir)
        .args(["doctor", "--strict"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--strict"));
}

#[test]
fn doctor_strict_passes_when_only_degraded() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    track_mock(&dir, &scenario)
        .args(["doctor", "--strict"])
        .assert()
        .success();
}

#[test]
fn doctor_text_output_lists_checks() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");

    let output = track_mock(&dir, &scenario)
        .args(["doctor", "--write-check"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("backend: youtrack [degraded]"), "{stdout}");
    assert!(stdout.contains("  ok   auth_connectivity"), "{stdout}");
    assert!(stdout.contains("  ok   item_search"), "{stdout}");
    assert!(stdout.contains("  ok   write_validation"), "{stdout}");
    assert!(stdout.contains("# summary: 1 checked"), "{stdout}");
    assert!(!stdout.contains('\u{1b}'), "no ANSI colors: {stdout:?}");
    assert!(
        !stdout.contains('✓') && !stdout.contains('⚠'),
        "no unicode glyphs: {stdout}"
    );
}

#[test]
fn doctor_help_documents_flags() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["doctor", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--all-backends"))
        .stdout(predicate::str::contains("--write-check"))
        .stdout(predicate::str::contains("--strict"));
}

#[test]
fn doctor_write_check_reports_required_inputs_to_a_minimal_create() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    let path = scenario.join("responses/project_custom_fields.json");
    let mut schema: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    schema["fields"] = serde_json::json!([{
        "id":"42", "name":"Cost center", "value_type":"text", "required_on_create":true
    }]);
    fs::write(path, schema.to_string()).unwrap();
    let report = doctor_json(&dir, &scenario, &["--write-check"]);
    let result = check(&report, 0, "write_validation");
    assert_eq!(result["status"], "skipped");
    assert!(result["message"].as_str().unwrap().contains("Cost center"));
}
