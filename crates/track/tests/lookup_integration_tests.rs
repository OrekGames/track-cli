//! Integration tests for read-through [`SchemaLookup`], default pre-write
//! validation with live schema retry, `start`/`complete` stage transitions,
//! and cache write-backs on the v3.0 2-file cache (`snapshot.json` / `runtime.json`).

use predicates::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};

mod common;
use common::{
    copy_dir_recursive, copy_scenario, mock_call_methods, read_json, temp_dir, track_mock_demo,
};

fn cache_root(dir: &Path) -> PathBuf {
    dir.join(".tracker-cli").join("cache").join("youtrack")
}

fn take_calls(scenario: &Path) -> Vec<String> {
    let methods = mock_call_methods(scenario);
    fs::write(track::mock::call_log_path(scenario), "").unwrap();
    methods
        .into_iter()
        .filter(|method| !method.starts_with("cache_"))
        .collect()
}

fn warm_cache(dir: &Path, scenario: &Path) {
    track_mock_demo(dir, scenario)
        .args(["cache", "refresh"])
        .assert()
        .success();
    take_calls(scenario);
}

fn create_args(priority: &str) -> Vec<&str> {
    vec![
        "issue",
        "create",
        "-p",
        "DEMO",
        "--title",
        "Fix login timeout bug",
        "--priority",
        priority,
        "--kind",
        "Bug",
    ]
}

/// Rewrite every `fetched_at` in a cache JSON file to `timestamp`.
fn backdate(path: &Path, timestamp: &str) {
    fn walk(value: &mut serde_json::Value, timestamp: &str) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map.iter_mut() {
                    if key == "fetched_at" {
                        *child = serde_json::Value::String(timestamp.to_string());
                    } else {
                        walk(child, timestamp);
                    }
                }
            }
            serde_json::Value::Array(items) => {
                items.iter_mut().for_each(|item| walk(item, timestamp))
            }
            _ => {}
        }
    }
    let mut value = read_json(path);
    walk(&mut value, timestamp);
    fs::write(path, serde_json::to_string(&value).unwrap()).unwrap();
}

fn answer_first(scenario: &Path, mapping: &str) {
    let manifest = scenario.join("manifest.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, format!("{mapping}\n\n{original}")).unwrap();
}

fn fail_with(scenario: &Path, method: &str, status: u16) {
    let file = format!("{method}_{status}.json");
    fs::write(
        scenario.join("responses").join(&file),
        format!(r#"{{"message": "HTTP {status} from {method}"}}"#),
    )
    .unwrap();
    answer_first(
        scenario,
        &format!("[[responses]]\nmethod = \"{method}\"\nfile = \"{file}\"\nstatus = {status}\n"),
    );
}

// =============================================================================
// Read-through lookups
// =============================================================================

#[test]
fn cold_create_looks_up_what_it_needs_and_no_more() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");

    track_mock_demo(&dir, &scenario)
        .args(create_args("Normal"))
        .assert()
        .success();

    assert_eq!(
        take_calls(&scenario),
        ["list_projects", "project_schema", "create_item"]
    );
}

#[test]
fn warm_create_makes_only_the_write() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    track_mock_demo(&dir, &scenario)
        .args(create_args("Normal"))
        .assert()
        .success();

    assert_eq!(take_calls(&scenario), ["create_item"]);
}

#[test]
fn no_cache_flag_and_env_look_everything_up_again() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);
    let live = ["list_projects", "project_schema", "create_item"];

    track_mock_demo(&dir, &scenario)
        .arg("--no-cache")
        .args(create_args("Normal"))
        .assert()
        .success();
    assert_eq!(take_calls(&scenario), live);

    track_mock_demo(&dir, &scenario)
        .env("TRACK_NO_CACHE", "1")
        .args(create_args("Normal"))
        .assert()
        .success();
    assert_eq!(take_calls(&scenario), live);
}

#[test]
fn an_expired_schema_is_fetched_again() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    let snap = cache_root(&dir).join("snapshot.json");
    backdate(&snap, "2020-01-01T00:00:00Z");

    track_mock_demo(&dir, &scenario)
        .args(create_args("Normal"))
        .assert()
        .success();
    assert_eq!(take_calls(&scenario), ["project_schema", "create_item"]);

    // With a long TRACK_SCHEMA_TTL, the backdated schema is still treated as fresh.
    backdate(&snap, "2020-01-01T00:00:00Z");
    track_mock_demo(&dir, &scenario)
        .env("TRACK_SCHEMA_TTL", "9999d")
        .args(create_args("Normal"))
        .assert()
        .success();
    assert_eq!(take_calls(&scenario), ["create_item"]);
}

#[test]
fn a_cache_from_another_instance_is_not_used() {
    let dir = temp_dir();
    let first = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &first);

    let second = dir.join("other-instance");
    copy_dir_recursive(&first, &second);
    fs::write(track::mock::call_log_path(&second), "").unwrap();

    track_mock_demo(&dir, &second)
        .args(create_args("Normal"))
        .assert()
        .success();

    assert_eq!(
        take_calls(&second),
        ["list_projects", "project_schema", "create_item"]
    );
}

#[test]
fn reading_fields_refreshes_the_cached_schema() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    let snap = cache_root(&dir).join("snapshot.json");
    let before = fs::read_to_string(&snap).unwrap();

    let fields = scenario.join("responses/project_custom_fields.json");
    let mut schema = read_json(&fields);
    schema["priorities"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({ "name": "Blocker", "level": "urgent" }));
    fs::write(&fields, serde_json::to_string_pretty(&schema).unwrap()).unwrap();

    track_mock_demo(&dir, &scenario)
        .args(["project", "fields", "DEMO"])
        .assert()
        .success();

    let after = fs::read_to_string(&snap).unwrap();
    assert_ne!(before, after);
    assert!(after.contains("Blocker"));
}

// =============================================================================
// Validation on by default + live schema retry on stale rejections
// =============================================================================

#[test]
fn an_invalid_priority_is_refused_before_the_write_after_live_recheck() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    track_mock_demo(&dir, &scenario)
        .args(create_args("Normall"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Invalid value 'Normall' for field 'Priority'. Did you mean 'Normal'?",
        ));

    // Cached schema said no, so SchemaLookup re-fetched live once before failing;
    // nothing was created.
    assert_eq!(take_calls(&scenario), ["project_schema"]);
}

#[test]
fn an_unknown_attribute_is_rejected_before_create() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");

    track_mock_demo(&dir, &scenario)
        .args([
            "issue",
            "create",
            "-p",
            "DEMO",
            "--title",
            "x",
            "--field",
            "Prio=High",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Unknown field 'Prio'"));

    assert!(!take_calls(&scenario).contains(&"create_item".to_string()));
}

#[test]
fn a_value_added_after_caching_is_accepted_after_one_refetch() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    let fields = scenario.join("responses/project_custom_fields.json");
    let mut schema = read_json(&fields);
    schema["priorities"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({ "name": "Blocker", "level": "urgent" }));
    fs::write(&fields, serde_json::to_string_pretty(&schema).unwrap()).unwrap();

    track_mock_demo(&dir, &scenario)
        .args(create_args("Blocker"))
        .assert()
        .success();
    assert_eq!(take_calls(&scenario), ["project_schema", "create_item"]);

    // The refetch was written back: the next create needs only create_item.
    track_mock_demo(&dir, &scenario)
        .args(create_args("Blocker"))
        .assert()
        .success();
    assert_eq!(take_calls(&scenario), ["create_item"]);
}

#[test]
fn no_validate_sends_fields_as_given() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");

    let output = track_mock_demo(&dir, &scenario)
        .args([
            "issue",
            "create",
            "-p",
            "DEMO",
            "--title",
            "x",
            "--field",
            "Prio=High",
            "--no-validate",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(take_calls(&scenario).contains(&"create_item".to_string()));
}

#[test]
fn dry_run_validates_without_writing() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");

    track_mock_demo(&dir, &scenario)
        .args(create_args("Normal"))
        .arg("--dry-run")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "dry-run create DEMO  Fix login timeout bug | ok",
        ));
    assert!(!take_calls(&scenario).contains(&"create_item".to_string()));

    track_mock_demo(&dir, &scenario)
        .args(create_args("Nope"))
        .arg("--dry-run")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid value 'Nope'"));
}

// =============================================================================
// start / complete stage transitions
// =============================================================================

#[test]
fn warm_start_with_stage_or_explicit_status_is_one_call() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-start-complete");
    warm_cache(&dir, &scenario);

    track_mock_demo(&dir, &scenario)
        .args(["issue", "start", "DEMO-1", "--status", "In Progress"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("started DEMO-1")
                .and(predicate::str::contains("status: In Progress")),
        );

    assert_eq!(take_calls(&scenario), ["transition_item"]);
}

#[test]
fn complete_validates_against_project_states_and_rejects_unknown_explicit_state() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-start-complete");

    let fields = scenario.join("responses/project_custom_fields.json");
    let updated = fs::read_to_string(&fields)
        .unwrap()
        .replace("\"Done\"", "\"Fixed\"");
    fs::write(&fields, updated).unwrap();

    track_mock_demo(&dir, &scenario)
        .args(["issue", "complete", "DEMO-3"])
        .assert()
        .success();

    // Explicit unknown state is refused before transitioning.
    track_mock_demo(&dir, &scenario)
        .args(["issue", "complete", "DEMO-3", "--status", "Done"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Open, In Progress, Fixed"));
}

// =============================================================================
// Writes keep the cache in step
// =============================================================================

#[test]
fn label_list_keeps_snapshot_labels_intact() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "tags-operations");
    track_mock_demo(&dir, &scenario)
        .args(["cache", "refresh"])
        .assert()
        .success();
    let snap = cache_root(&dir).join("snapshot.json");
    let before = read_json(&snap)["labels"].as_array().unwrap().len();

    track_mock_demo(&dir, &scenario)
        .args(["tags", "list"])
        .assert()
        .success();

    let after = read_json(&snap)["labels"].as_array().unwrap().len();
    assert_eq!(after, before);
}

#[test]
fn a_plan_resolves_each_project_once() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    let plan = dir.join("plan.json");
    let create = |title: &str| {
        serde_json::json!({
            "op": "create_item",
            "title": title,
            "priority": "Normal",
            "kind": "Bug"
        })
    };
    fs::write(
        &plan,
        serde_json::json!({
            "version": 3,
            "defaults": {"project": "DEMO"},
            "operations": [
                create("Fix login timeout bug"),
                create("Add remember me checkbox"),
                create("Update password validation"),
            ]
        })
        .to_string(),
    )
    .unwrap();

    // Even with --no-cache, in-run memoization resolves project & schema once for the batch.
    track_mock_demo(&dir, &scenario)
        .arg("--no-cache")
        .arg("apply")
        .arg(&plan)
        .assert()
        .success();

    let calls = take_calls(&scenario);
    assert_eq!(
        calls.iter().filter(|m| *m == "create_item").count(),
        3,
        "calls: {calls:?}"
    );
}

#[test]
fn no_cache_env_values_that_mean_off_keep_the_cache() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    for value in ["0", "false", "off", ""] {
        track_mock_demo(&dir, &scenario)
            .env("TRACK_NO_CACHE", value)
            .args(create_args("Normal"))
            .assert()
            .success();
        assert_eq!(
            take_calls(&scenario),
            ["create_item"],
            "TRACK_NO_CACHE={value:?}"
        );
    }
}

#[test]
fn changes_reach_the_cache_even_without_cached_lookups() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "project-operations");
    warm_cache(&dir, &scenario);

    track_mock_demo(&dir, &scenario)
        .args([
            "--no-cache",
            "project",
            "create",
            "-n",
            "Test Project",
            "-s",
            "TEST",
        ])
        .assert()
        .success();

    let snap = read_json(&cache_root(&dir).join("snapshot.json"));
    let created = snap["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["key"] == "TEST")
        .expect("newly created TEST project must be recorded in snapshot.json");
    assert_eq!(created["id"], "0-3");
}

#[test]
fn project_fields_uses_the_cached_project_key() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    track_mock_demo(&dir, &scenario)
        .args(["project", "fields", "DEMO"])
        .assert()
        .success();

    assert_eq!(take_calls(&scenario), ["project_schema"]);
}

#[test]
fn a_dry_run_that_cannot_read_the_schema_fails_instead_of_passing() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    fail_with(&scenario, "project_schema", 403);

    let output = track_mock_demo(&dir, &scenario)
        .args(create_args("Normal"))
        .arg("--dry-run")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{stdout}");
    assert!(!stdout.contains("dry-run create"), "{stdout}");
    assert!(!take_calls(&scenario).contains(&"create_item".to_string()));
}

#[test]
fn a_failed_patch_on_server_error_does_not_retry() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");
    warm_cache(&dir, &scenario);

    fail_with(&scenario, "patch_item", 503);
    track_mock_demo(&dir, &scenario)
        .args(["issue", "update", "DEMO-10", "--priority", "High"])
        .assert()
        .code(7);
    assert_eq!(take_calls(&scenario), ["patch_item"]);
}
