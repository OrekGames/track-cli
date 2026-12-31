use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

mod common;
use common::{mock_call_methods, mock_calls, parse_json_bytes, temp_dir, track_mock};

fn write_scenario(dir: &Path, manifest: &str, responses: &[(&str, Value)]) -> PathBuf {
    let scenario = dir.join("scenario");
    let responses_dir = scenario.join("responses");
    fs::create_dir_all(&responses_dir).unwrap();
    fs::write(scenario.join("manifest.toml"), manifest).unwrap();
    fs::write(track::mock::call_log_path(&scenario), "").unwrap();
    for (name, value) in responses {
        fs::write(
            responses_dir.join(name),
            serde_json::to_string(value).unwrap(),
        )
        .unwrap();
    }
    scenario
}

fn base_manifest(extra: &str) -> String {
    format!(
        r#"
[[responses]]
method = "resolve_project_key"
file = "resolve_project_DEMO.json"
[responses.args]
key = "DEMO"

[[responses]]
method = "project_schema"
file = "project_schema.json"
[responses.args]
project = "*"

{extra}
"#
    )
}

fn project_schema() -> Value {
    json!({
        "project_key": "DEMO",
        "is_project_independent": false,
        "exhaustive_fields": true,
        "status_field_name": "State",
        "states": [
            { "name": "Open", "stage": "todo", "ordinal": 0, "is_default_for_stage": true },
            { "name": "In Progress", "stage": "in_progress", "ordinal": 1, "is_default_for_stage": true },
            { "name": "Done", "stage": "done", "ordinal": 2, "is_default_for_stage": true }
        ],
        "priorities": [
            { "name": "Major", "level": "high" },
            { "name": "Normal", "level": "normal" },
            { "name": "Minor", "level": "low" }
        ],
        "kinds": [],
        "fields": [
            {
                "id": "field-platform",
                "name": "Platform",
                "value_type": "multi_enum",
                "required_on_create": false,
                "allowed_values": ["macOS", "Linux"],
                "values_exhaustive": true
            }
        ],
        "assignable_users": [],
        "server_templates": []
    })
}

fn item_json(key: &str, title: &str, state: &str, priority: &str) -> Value {
    let stage = match state {
        "Done" => "done",
        "In Progress" => "in_progress",
        _ => "todo",
    };
    let level = match priority {
        "Major" => "high",
        "Minor" => "low",
        _ => "normal",
    };
    json!({
        "id": format!("internal-{key}"),
        "key": key,
        "project": {
            "id": "0-1",
            "key": "DEMO",
            "name": "Demo Project"
        },
        "kind": "Task",
        "milestone": null,
        "title": title,
        "body": "Item description",
        "body_lossy": false,
        "status": {
            "name": state,
            "stage": stage
        },
        "priority": {
            "name": priority,
            "level": level
        },
        "assignees": [],
        "labels": [],
        "parent_key": null,
        "attributes": {},
        "url": format!("https://mock.test/items/{key}"),
        "version": "1",
        "created_at": "2024-01-10T09:00:00Z",
        "updated_at": "2024-01-15T14:30:00Z",
        "resolved_at": null
    })
}

fn comment_json(id: &str, body: &str) -> Value {
    json!({
        "id": id,
        "body": body,
        "author": null,
        "created_at": null
    })
}

fn standard_responses() -> Vec<(&'static str, Value)> {
    vec![
        ("resolve_project_DEMO.json", json!("DEMO")),
        ("project_schema.json", project_schema()),
    ]
}

fn write_plan(dir: &Path, name: &str, plan: Value) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, serde_json::to_string_pretty(&plan).unwrap()).unwrap();
    path
}

fn method_count(methods: &[String], method: &str) -> usize {
    methods
        .iter()
        .filter(|actual| actual.as_str() == method)
        .count()
}

#[test]
fn apply_runs_create_transition_comment_and_link_plan() {
    let dir = temp_dir();
    let manifest = base_manifest(
        r#"
[[responses]]
method = "create_item"
file = "create_parent.json"
[responses.args]
project = "DEMO"
title = "Parent issue"

[[responses]]
method = "create_item"
file = "create_child.json"
[responses.args]
project = "DEMO"
title = "Child issue"

[[responses]]
method = "transition_item"
file = "update_parent.json"
[responses.args]
key = "DEMO-100"

[[responses]]
method = "add_comment"
file = "comment_parent.json"
[responses.args]
key = "DEMO-100"

[[responses]]
method = "add_relation"
file = "ok.json"
[responses.args]
from = "DEMO-100"
kind = "parent_of"
to = "DEMO-101"
"#,
    );
    let mut responses = standard_responses();
    responses.extend([
        (
            "create_parent.json",
            item_json("DEMO-100", "Parent issue", "Open", "Major"),
        ),
        (
            "create_child.json",
            item_json("DEMO-101", "Child issue", "Open", "Normal"),
        ),
        (
            "update_parent.json",
            item_json("DEMO-100", "Parent issue", "In Progress", "Major"),
        ),
        (
            "comment_parent.json",
            comment_json("comment-1", "Created from apply"),
        ),
        ("ok.json", Value::Null),
    ]);
    let scenario = write_scenario(&dir, &manifest, &responses);
    let plan = write_plan(
        &dir,
        "plan.json",
        json!({
            "version": 3,
            "defaults": {"project": "DEMO", "validate": true},
            "operations": [
                {
                    "ref": "parent",
                    "op": "create_item",
                    "title": "Parent issue",
                    "priority": "Major"
                },
                {
                    "ref": "child",
                    "op": "create_item",
                    "title": "Child issue",
                    "parent_key": "$parent"
                },
                {
                    "op": "transition_item",
                    "item": "$parent",
                    "target": "In Progress"
                },
                {
                    "op": "comment",
                    "item": "$parent",
                    "body": "Created from apply"
                },
                {
                    "op": "link",
                    "from": "$parent",
                    "kind": "parent_of",
                    "to": "$child"
                }
            ]
        }),
    );

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], true);
    assert_eq!(json["refs"]["parent"], "DEMO-100");
    assert_eq!(json["refs"]["child"], "DEMO-101");
    assert_eq!(json["summary"]["total"], 5);
    assert_eq!(json["results"][0]["status"], "created");
    assert_eq!(json["results"][2]["status"], "transitioned");
    assert_eq!(json["results"][4]["status"], "linked");

    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "create_item"), 2);
    assert_eq!(method_count(&methods, "transition_item"), 1);
    assert_eq!(method_count(&methods, "add_comment"), 1);
    assert_eq!(method_count(&methods, "add_relation"), 1);
}

#[test]
fn ordinary_graph_uses_default_aliases_for_direct_and_planned_links() {
    for (name, expected) in [
        ("depends", "blocks"),
        ("required", "blocked_by"),
        ("Custom Link", "Custom Link"),
    ] {
        for direct in [true, false] {
            let dir = temp_dir();
            let manifest = r#"
[[responses]]
method = "add_relation"
file = "ok.json"
"#;
            let scenario = write_scenario(&dir, manifest, &[("ok.json", json!({}))]);
            let mut command = track_mock(&dir, &scenario);
            if direct {
                command.args(["issue", "link", "DEMO-1", "DEMO-2", "-t", name]);
            } else {
                let plan = json!({"version":3,"operations":[
                    {"op":"link","from":"DEMO-1","to":"DEMO-2","kind":name}
                ]});
                command.args(["apply", "-"]).write_stdin(plan.to_string());
            }
            command.assert().success();
            let writes = log_entries(&scenario, "add_relation");
            assert_eq!(writes.len(), 1);
            assert_eq!(
                writes[0]["args"],
                json!({"from":"DEMO-1","to":"DEMO-2","kind":expected})
            );
        }
    }
}

#[test]
fn closed_graph_rejects_custom_names_before_contacting_the_server() {
    let dir = temp_dir();
    let server = common::http::MockHttp::json("{}".to_string());
    let config = dir.join("github.toml");
    fs::write(
        &config,
        format!(
            r#"[github]
token = "fixture"
owner = "test"
repo = "repo"
api_url = "{}"
"#,
            server.url()
        ),
    )
    .unwrap();
    let plan = json!({"version":3, "operations":[
        {"op":"link","from":"1","kind":"parent_of","to":"2"},
        {"op":"link","from":"2","kind":"custom","to":"3"}
    ]});
    let output = common::track_in(&dir)
        .args(["-b", "github", "-o", "jsonl", "--config"])
        .arg(config)
        .args(["apply", "-"])
        .write_stdin(plan.to_string())
        .assert()
        .failure();
    let result = parse_json_bytes(&output.get_output().stdout);
    assert_eq!(result["results"][0]["index"], 1);
    assert!(
        result["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("custom")
    );
    assert!(server.requests().is_empty());
}

#[test]
fn unsupported_later_link_stops_the_entire_plan_before_any_writes() {
    for dry_run in [false, true] {
        let dir = temp_dir();
        let manifest = r#"
[capabilities]
relation_kinds = ["blocks"]

[[responses]]
method = "add_relation"
file = "ok.json"
"#;
        let scenario = write_scenario(&dir, manifest, &[("ok.json", json!({}))]);
        let plan = json!({"version":3,"operations":[
            {"op":"link","from":"DEMO-1","kind":"depends","to":"DEMO-2"},
            {"op":"link","from":"DEMO-2","kind":"required","to":"DEMO-3"}
        ]});
        let mut command = track_mock(&dir, &scenario);
        command
            .args(["-o", "jsonl", "apply", "-"])
            .write_stdin(plan.to_string());
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.assert().failure();
        let result = parse_json_bytes(&output.get_output().stdout);
        assert_eq!(result["results"][0]["index"], 1);
        assert!(
            result["results"][0]["error"]
                .as_str()
                .unwrap()
                .contains("blocked_by")
        );
        assert!(log_entries(&scenario, "add_relation").is_empty());
    }
}

#[test]
fn apply_dry_run_does_not_call_mutating_methods() {
    let dir = temp_dir();
    let scenario = write_scenario(&dir, &base_manifest(""), &standard_responses());
    let plan = write_plan(
        &dir,
        "plan.json",
        json!({
            "version": 3,
            "defaults": {"project": "DEMO", "validate": true},
            "operations": [
                {
                    "ref": "parent",
                    "op": "create_item",
                    "title": "Parent issue",
                    "priority": "Major"
                }
            ]
        }),
    );

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .arg("--dry-run")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], true);
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["results"][0]["status"], "planned");

    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "create_item"), 0);
    assert_eq!(method_count(&methods, "patch_item"), 0);
    assert_eq!(method_count(&methods, "transition_item"), 0);
    assert_eq!(method_count(&methods, "add_comment"), 0);
    assert_eq!(method_count(&methods, "add_relation"), 0);
    assert_eq!(method_count(&methods, "delete_item"), 0);
}

#[test]
fn apply_reads_plan_from_stdin() {
    let dir = temp_dir();
    let scenario = write_scenario(&dir, &base_manifest(""), &standard_responses());
    let plan = json!({
        "version": 3,
        "defaults": {"project": "DEMO"},
        "operations": [
            {
                "ref": "parent",
                "op": "create_item",
                "title": "Parent from stdin"
            }
        ]
    });

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply", "-", "--dry-run"])
        .write_stdin(serde_json::to_string(&plan).unwrap())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], true);
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["refs"]["parent"], "<dry-run:parent>");

    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "create_item"), 0);
}

#[test]
fn apply_validation_failure_stops_before_mutation() {
    let dir = temp_dir();
    let scenario = write_scenario(&dir, &base_manifest(""), &standard_responses());
    let plan = write_plan(
        &dir,
        "plan.json",
        json!({
            "version": 3,
            "defaults": {"project": "DEMO", "validate": true},
            "operations": [
                {
                    "op": "create_item",
                    "title": "Invalid priority",
                    "priority": "Impossible"
                }
            ]
        }),
    );

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .assert()
        .failure()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], false);
    assert_eq!(json["results"][0]["status"], "failed");
    assert!(
        json["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("Invalid value")
    );

    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "create_item"), 0);
}

#[test]
fn apply_dedupe_reuse_skips_create_and_populates_refs() {
    let dir = temp_dir();
    let manifest = base_manifest(
        r#"
[[responses]]
method = "search_items"
file = "search_existing.json"
[responses.args]
query = "project: DEMO summary: {Existing}"

[[responses]]
method = "add_comment"
file = "comment_existing.json"
[responses.args]
key = "DEMO-9"
"#,
    );
    let mut responses = standard_responses();
    responses.extend([
        (
            "search_existing.json",
            json!([item_json("DEMO-9", "Existing", "Open", "Normal")]),
        ),
        (
            "comment_existing.json",
            comment_json("comment-9", "Reused issue"),
        ),
    ]);
    let scenario = write_scenario(&dir, &manifest, &responses);
    let plan = write_plan(
        &dir,
        "plan.json",
        json!({
            "version": 3,
            "defaults": {"project": "DEMO"},
            "operations": [
                {
                    "ref": "existing",
                    "op": "create_item",
                    "title": "Existing",
                    "dedupe": {
                        "query": "project: DEMO summary: {Existing}",
                        "on_match": "reuse"
                    }
                },
                {
                    "op": "comment",
                    "item": "$existing",
                    "body": "Reused issue"
                }
            ]
        }),
    );

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], true);
    assert_eq!(json["refs"]["existing"], "DEMO-9");
    assert_eq!(json["results"][0]["status"], "reused");

    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "create_item"), 0);
    assert_eq!(method_count(&methods, "add_comment"), 1);
}

#[test]
fn apply_has_no_implicit_journal_and_a_dry_run_never_creates_one() {
    let fixtures = temp_dir();
    let dir = temp_dir();
    let scenario = write_scenario(
        &fixtures,
        &base_manifest(
            r#"
[[responses]]
method = "create_item"
file = "created.json"
[responses.args]
project = "DEMO"
title = "Disposable"
"#,
        ),
        &[
            ("resolve_project_DEMO.json", json!("DEMO")),
            ("project_schema.json", project_schema()),
            (
                "created.json",
                item_json("DEMO-1", "Disposable", "Open", "Normal"),
            ),
        ],
    );
    let plan = r#"{"version":3,"operations":[{"op":"create_item","project":"DEMO","title":"Disposable"}]}"#;
    for args in [&["--dry-run", "--resume", "nested/resume.json"][..], &[]] {
        track_mock(&dir, &scenario)
            .args(["--no-cache", "-o", "jsonl", "apply", "-"])
            .args(args)
            .write_stdin(plan)
            .assert()
            .success();
        assert_eq!(fs::read_dir(&*dir).unwrap().count(), 0);
    }
    assert_eq!(
        method_count(&mock_call_methods(&scenario), "create_item"),
        1
    );
}

#[test]
fn apply_resume_skips_completed_operations() {
    let dir = temp_dir();
    let failing_manifest = base_manifest(
        r#"
[[responses]]
method = "create_item"
file = "create_resume.json"
[responses.args]
project = "DEMO"
title = "Resume parent"

[[responses]]
method = "patch_item"
file = "update_error.json"
status = 500
[responses.args]
key = "DEMO-200"
"#,
    );
    let mut responses = standard_responses();
    responses.extend([
        (
            "create_resume.json",
            item_json("DEMO-200", "Resume parent", "Open", "Normal"),
        ),
        ("update_error.json", json!({"message": "temporary failure"})),
    ]);
    let scenario = write_scenario(&dir, &failing_manifest, &responses);
    let plan = write_plan(
        &dir,
        "plan.json",
        json!({
            "version": 3,
            "defaults": {"project": "DEMO"},
            "operations": [
                {
                    "ref": "parent",
                    "op": "create_item",
                    "title": "Resume parent"
                },
                {
                    "op": "patch_item",
                    "item": "$parent",
                    "title": "Resume parent updated"
                }
            ]
        }),
    );
    let resume = dir.join("state.json");

    track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .arg("--resume")
        .arg(&resume)
        .assert()
        .failure();

    let state: Value = serde_json::from_str(&fs::read_to_string(&resume).unwrap()).unwrap();
    assert_eq!(state["completed"][0], 0);
    assert_eq!(state["refs"]["parent"], "DEMO-200");

    let passing_manifest = base_manifest(
        r#"
[[responses]]
method = "create_item"
file = "create_resume.json"
[responses.args]
project = "DEMO"
title = "Resume parent"

[[responses]]
method = "patch_item"
file = "update_resume.json"
[responses.args]
key = "DEMO-200"
"#,
    );
    fs::write(scenario.join("manifest.toml"), passing_manifest).unwrap();
    fs::write(
        scenario.join("responses/update_resume.json"),
        serde_json::to_string(&item_json(
            "DEMO-200",
            "Resume parent updated",
            "Open",
            "Normal",
        ))
        .unwrap(),
    )
    .unwrap();

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .arg("--resume")
        .arg(&resume)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], true);
    assert_eq!(json["resumed"], true);
    assert_eq!(json["results"][0]["status"], "skipped");
    assert_eq!(json["results"][1]["status"], "updated");

    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "create_item"), 1);
    assert_eq!(method_count(&methods, "patch_item"), 2);
}

#[test]
fn apply_delete_requires_allow_delete_for_real_execution() {
    let dir = temp_dir();
    let manifest = base_manifest(
        r#"
[[responses]]
method = "delete_item"
file = "ok.json"
[responses.args]
key = "DEMO-1"
"#,
    );
    let mut responses = standard_responses();
    responses.push(("ok.json", Value::Null));
    let scenario = write_scenario(&dir, &manifest, &responses);
    let plan = write_plan(
        &dir,
        "plan.json",
        json!({
            "version": 3,
            "operations": [
                {"op": "delete_item", "item": "DEMO-1"}
            ]
        }),
    );

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .assert()
        .failure()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);
    assert_eq!(json["success"], false);
    assert!(
        json["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("--allow-delete")
    );
    assert_eq!(
        method_count(&mock_call_methods(&scenario), "delete_item"),
        0
    );

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .arg("--allow-delete")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);
    assert_eq!(json["success"], true);
    assert_eq!(json["results"][0]["status"], "deleted");
    assert_eq!(
        method_count(&mock_call_methods(&scenario), "delete_item"),
        1
    );
}

fn log_entries(scenario: &Path, method: &str) -> Vec<Value> {
    mock_calls(scenario)
        .into_iter()
        .filter(|entry| entry["method"].as_str() == Some(method))
        .collect()
}

#[test]
fn apply_forwards_assignees_and_clear_to_create_and_patch() {
    let dir = temp_dir();
    let manifest = base_manifest(
        r#"[[responses]]
method = "create_item"
file = "create_assigned.json"

[[responses]]
method = "patch_item"
file = "update_assigned.json"
[responses.args]
key = "DEMO-1"
"#,
    );
    let mut responses = standard_responses();
    responses.push((
        "create_assigned.json",
        item_json("DEMO-100", "Assigned", "Open", "Major"),
    ));
    responses.push((
        "update_assigned.json",
        item_json("DEMO-1", "Updated", "Open", "Major"),
    ));
    let scenario = write_scenario(&dir, &manifest, &responses);

    let plan = write_plan(
        &dir,
        "plan.json",
        json!({
            "version": 3,
            "operations": [
                {
                    "op": "create_item",
                    "project": "DEMO",
                    "title": "Assigned issue",
                    "assignees": ["@alice"]
                },
                {
                    "op": "patch_item",
                    "item": "DEMO-1",
                    "assignees": ["7"]
                },
                {
                    "op": "patch_item",
                    "item": "DEMO-1",
                    "assignees": null
                }
            ]
        }),
    );

    track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .assert()
        .success();

    assert_eq!(log_entries(&scenario, "create_item").len(), 1);
    assert_eq!(log_entries(&scenario, "patch_item").len(), 2);
}

fn create_then_patch_plan(priority: &str) -> Value {
    json!({
        "version": 3,
        "defaults": {"project": "DEMO", "validate": true},
        "operations": [
            {"ref": "parent", "op": "create_item", "title": "Parent issue"},
            {"op": "patch_item", "item": "$parent", "priority": priority}
        ]
    })
}

#[test]
fn apply_dry_run_validates_planned_item_without_fetching_it() {
    let dir = temp_dir();
    let scenario = write_scenario(&dir, &base_manifest(""), &standard_responses());
    let plan = write_plan(&dir, "plan.json", create_then_patch_plan("Major"));

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .arg("--dry-run")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], true);
    assert_eq!(json["results"][1]["op"], "patch_item");
    assert_eq!(json["results"][1]["status"], "planned");
    assert_eq!(json["results"][1]["key"], "<dry-run:parent>");

    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "get_item"), 0);
    assert_eq!(method_count(&methods, "create_item"), 0);
    assert_eq!(method_count(&methods, "patch_item"), 0);
}

#[test]
fn apply_dry_run_rejects_invalid_patch_of_planned_item() {
    let dir = temp_dir();
    let scenario = write_scenario(&dir, &base_manifest(""), &standard_responses());
    let plan = write_plan(&dir, "plan.json", create_then_patch_plan("Impossible"));

    let output = track_mock(&dir, &scenario)
        .args(["-o", "jsonl", "apply"])
        .arg(&plan)
        .arg("--dry-run")
        .assert()
        .failure()
        .get_output()
        .stdout
        .clone();
    let json = parse_json_bytes(&output);

    assert_eq!(json["success"], false);
    assert_eq!(json["results"][1]["status"], "failed");
    let error = json["results"][1]["error"].as_str().unwrap();
    assert!(
        error.contains("Invalid value 'Impossible'"),
        "planned patch must still be validated, got: {error}"
    );
}

#[test]
fn apply_text_output_renders_compact_uncolored_summary() {
    let dir = temp_dir();
    let scenario = write_scenario(&dir, &base_manifest(""), &standard_responses());
    let plan = write_plan(&dir, "plan.json", create_then_patch_plan("Major"));

    let output = track_mock(&dir, &scenario)
        .arg("apply")
        .arg(&plan)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "dry-run (ok): 2 total, 2 succeeded, 0 skipped, 0 failed",
            "  [0] create_item [planned ($parent)]",
            "  [1] patch_item [planned] -> <dry-run:parent>",
        ]
    );
    assert!(!stdout.contains('\u{1b}'), "{stdout:?}");
    assert!(!stdout.contains('✓') && !stdout.contains('⚠'), "{stdout}");
}

#[test]
fn opaque_item_keys_use_the_actual_project_for_direct_and_planned_validation() {
    let dir = temp_dir();
    let mut responses = standard_responses();
    responses.push((
        "opaque.json",
        item_json("opaque~47", "Example", "Open", "Normal"),
    ));
    let scenario = write_scenario(
        &dir,
        &base_manifest(
            r#"
[[responses]]
method = "get_item"
file = "opaque.json"
[responses.args]
key = "opaque~47"
"#,
        ),
        &responses,
    );
    for (priority, valid) in [("Impossible", false), ("Major", true)] {
        let mut direct = track_mock(&dir, &scenario);
        direct.args([
            "--no-cache",
            "-o",
            "jsonl",
            "i",
            "u",
            "opaque~47",
            "--priority",
            priority,
            "--validate",
            "--dry-run",
        ]);
        let mut plan = track_mock(&dir, &scenario);
        plan.args([
            "--no-cache",
            "-o",
            "jsonl",
            "apply",
            "-",
            "--validate",
            "--dry-run",
        ])
        .write_stdin(
            json!({"version": 3, "operations": [
                {"op": "patch_item", "item": "opaque~47", "priority": priority}
            ]})
            .to_string(),
        );
        for cmd in [&mut direct, &mut plan] {
            if valid {
                cmd.assert().success();
            } else {
                let output = cmd.assert().failure().get_output().clone();
                let error = [output.stdout, output.stderr].concat();
                assert!(String::from_utf8_lossy(&error).contains("Impossible"));
            }
        }
    }
    // A failed project lookup must not turn validation off for an actual write.
    track_mock(&dir, &scenario)
        .args([
            "--no-cache",
            "i",
            "u",
            "unknown~1",
            "--title",
            "Rejected",
            "--validate",
        ])
        .assert()
        .failure();
    track_mock(&dir, &scenario)
        .args(["--no-cache", "apply", "-", "--validate"])
        .write_stdin(r#"{"version":3,"operations":[{"op":"patch_item","item":"unknown~1","title":"Rejected"}]}"#)
        .assert()
        .failure();
    let methods = mock_call_methods(&scenario);
    assert_eq!(method_count(&methods, "get_item"), 6);
    assert_eq!(method_count(&methods, "patch_item"), 0);
}
