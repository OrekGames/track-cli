//! Assignee cardinality is a YouTrack project setting, independent of the input spelling.
mod common;
use common::http::{MockHttp, Response};
use common::{temp_dir, track_in};
use serde_json::{Value, json};
use std::path::Path;

fn server(multi: bool) -> MockHttp {
    let id = if multi { "user[*]" } else { "user[1]" };
    let fields = json!([
        {"id":"1-1","canBeEmpty":true,"field":{"name":"Assignee","fieldType":{"id":id}}},
        {"id":"1-2","canBeEmpty":false,"field":{"name":"State","fieldType":{"id":"state[1]"}},
         "bundle":{"values":[{"name":"Open"},{"name":"Done","isResolved":true}]}}
    ]);
    MockHttp::start(90, move |req| {
        let value = match (req.method.as_str(), req.path()) {
            ("GET", "/api/admin/projects") => json!([{"id":"0-5","shortName":"LAB","name":"Lab"}]),
            ("GET", "/api/admin/projects/0-5/customFields") => fields.clone(),
            ("GET", "/api/admin/projects/0-5/team") => json!({"users":[]}),
            ("POST", "/api/issues") | ("GET" | "POST", "/api/issues/LAB-7") => json!({
                "id":"2-7","idReadable":"LAB-7","summary":"Issue","created":1000,"updated":1000,
                "project":{"id":"0-5","shortName":"LAB","name":"Lab"},
                "customFields":[
                    {"$type":"StateIssueCustomField","name":"State","value":{"name":"Open"}},
                    {"$type":if multi {"MultiUserIssueCustomField"} else {"SingleUserIssueCustomField"},
                     "name":"Assignee","value":if multi {json!([])} else {Value::Null}}
                ]
            }),
            _ => return Response::not_found(),
        };
        Response::ok(value.to_string())
    })
}

fn cli(dir: &Path, server: &MockHttp) -> assert_cmd::Command {
    let mut command = track_in(dir);
    command
        .env("YOUTRACK_URL", server.url())
        .env("YOUTRACK_TOKEN", "fixture")
        .args(["--no-cache", "-o", "jsonl"]);
    command
}

fn writes(server: &MockHttp) -> Vec<Value> {
    server
        .requests()
        .iter()
        .filter(|req| req.method != "GET")
        .map(|req| req.body_json())
        .collect()
}

#[test]
fn named_field_flag_and_plan_write_the_same_native_user_type() {
    let dir = temp_dir();
    for multi in [false, true] {
        let server = server(multi);
        for args in [
            &[
                "i",
                "new",
                "-p",
                "LAB",
                "-s",
                "Issue",
                "-f",
                "Assignee=alex",
            ][..],
            &[
                "i",
                "new",
                "-p",
                "LAB",
                "-s",
                "Issue",
                "--assignee",
                "alex",
                "--no-validate",
            ],
            &["i", "u", "LAB-7", "-f", "ASSIGNEE=alex", "--validate"],
            &["i", "u", "LAB-7", "--assignee", "alex"],
        ] {
            cli(&dir, &server).args(args).assert().success();
        }
        cli(&dir, &server)
            .args(["apply", "-"])
            .write_stdin(
                json!({
                    "version":3,"defaults":{"project":"LAB"},"operations":[
                        {"op":"create_item","title":"Issue","assignees":["alex"]},
                        {"op":"patch_item","item":"LAB-7","assignees":["alex"]}
                    ]
                })
                .to_string(),
            )
            .assert()
            .success();

        let bodies = writes(&server);
        assert_eq!(bodies.len(), 6);
        let expected = if multi {
            json!([{"name":"Assignee","$type":"MultiUserIssueCustomField","value":[{"login":"alex"}]}])
        } else {
            json!([{"name":"Assignee","$type":"SingleUserIssueCustomField","value":{"login":"alex"}}])
        };
        for body in bodies {
            assert_eq!(body["customFields"], expected);
        }
    }
}

#[test]
fn explicit_clear_uses_native_empty_value_and_omission_leaves_assignment_alone() {
    let dir = temp_dir();
    for multi in [false, true] {
        let server = server(multi);
        for args in [["-f", "Assignee="], ["--assignee", ""], ["--assignee", "0"]] {
            cli(&dir, &server)
                .args(["i", "u", "LAB-7"])
                .args(args)
                .assert()
                .success();
        }
        cli(&dir, &server)
            .args(["apply", "-"])
            .write_stdin(
                json!({
                    "version":3, "operations":[
                        {"op":"patch_item","item":"LAB-7","assignees":null},
                        {"op":"patch_item","item":"LAB-7","assignees":[]},
                        {"op":"patch_item","item":"LAB-7","title":"Renamed"}
                    ]
                })
                .to_string(),
            )
            .assert()
            .success();
        let bodies = writes(&server);
        assert_eq!(bodies.len(), 6);
        let expected = if multi {
            json!([{"name":"Assignee","$type":"MultiUserIssueCustomField","value":[]}])
        } else {
            json!([{"name":"Assignee","$type":"SingleUserIssueCustomField","value":null}])
        };
        for body in &bodies[..5] {
            assert_eq!(body["customFields"], expected);
        }
        assert_eq!(bodies[5], json!({"summary":"Renamed"}));
    }
}

#[test]
fn repeated_logins_survive_create_and_update_on_multi_user_projects() {
    let dir = temp_dir();
    let server = server(true);
    for args in [
        &["i", "new", "-p", "LAB", "-s", "Issue"][..],
        &["i", "u", "LAB-7"],
    ] {
        cli(&dir, &server)
            .args(args)
            .args(["--assignee", "alex", "--assignee", "sam"])
            .assert()
            .success();
    }
    let bodies = writes(&server);
    assert_eq!(bodies.len(), 2);
    for body in bodies {
        assert_eq!(
            body["customFields"],
            json!([{
                "name":"Assignee","$type":"MultiUserIssueCustomField",
                "value":[{"login":"alex"},{"login":"sam"}]
            }])
        );
    }
}

#[test]
fn conflicting_named_and_dedicated_assignees_do_not_write() {
    let dir = temp_dir();
    let server = server(true);
    for extra in [["-f", "assignee=sam"], ["--assignee", "sam"]] {
        cli(&dir, &server)
            .args(["i", "u", "LAB-7", "-f", "Assignee=alex"])
            .args(extra)
            .assert()
            .failure()
            .stderr(predicates::str::contains("Duplicate value"));
    }
    assert!(writes(&server).is_empty());
}

#[test]
fn too_many_assignees_fail_before_create_patch_or_transition() {
    let dir = temp_dir();
    let server = server(false);
    for args in [
        &["i", "new", "-p", "LAB", "-s", "Issue"][..],
        &["i", "u", "LAB-7", "--status", "Done"],
    ] {
        for flags in [&[][..], &["--no-validate"], &["--validate", "--dry-run"]] {
            cli(&dir, &server)
                .args(args)
                .args(["--assignee", "alex", "--assignee", "sam"])
                .args(flags)
                .assert()
                .failure()
                .stderr(predicates::str::contains("only one user"));
        }
    }
    for operation in [
        json!({"op":"create_item","title":"Issue","assignees":["alex","sam"]}),
        json!({"op":"patch_item","item":"LAB-7","assignees":["alex","sam"]}),
    ] {
        let plan = json!({"version":3,"defaults":{"project":"LAB"},"operations":[operation]});
        for flags in [&[][..], &["--dry-run"]] {
            cli(&dir, &server)
                .args(["apply", "-"])
                .args(flags)
                .write_stdin(plan.to_string())
                .assert()
                .failure()
                .stdout(predicates::str::contains("only one user"));
        }
    }
    assert!(writes(&server).is_empty());
}
