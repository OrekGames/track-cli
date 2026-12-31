//! YouTrack contracts that depend on project-specific field names, defaults and link IDs.
mod common;
use common::http::{MockHttp, Request, Response};
use common::{temp_dir, track_in};
use serde_json::{Value, json};
use std::path::Path;

fn fields() -> Value {
    json!([
        {"id":"1-1","canBeEmpty":false,"field":{"name":"Stage","fieldType":{"id":"state[1]"}},
         "bundle":{"values":[{"name":"Backlog"},{"name":"In Progress"},{"name":"Done","isResolved":true}]}},
        {"id":"1-2","canBeEmpty":false,"field":{"name":"Priority","fieldType":{"id":"enum[1]"}},
         "bundle":{"values":[{"name":"Critical"},{"name":"Major"},{"name":"Normal"},{"name":"Minor"}]}},
        {"id":"1-3","canBeEmpty":false,"field":{"name":"Kanban State","fieldType":{"id":"enum[1]"}},
         "bundle":{"values":[{"name":"Ready to pull"},{"name":"Blocked"}]},"defaultValues":[{"id":"3-4"}]},
        {"id":"1-4","canBeEmpty":true,"field":{"name":"TestBugStatus","fieldType":{"id":"state[1]"}},
         "bundle":{"values":[{"name":"Open"},{"name":"Closed"}]}}
    ])
}

fn issue(state: &str) -> Value {
    json!({"id":"2-7","idReadable":"LAB-7","summary":"QA","created":1000,"updated":1000,
    "project":{"id":"0-5","shortName":"LAB","name":"Lab"},
    "customFields":[
        {"$type":"StateIssueCustomField","name":"Stage","value":{"name":state,"isResolved":state=="Done"}},
        {"$type":"StateIssueCustomField","name":"TestBugStatus","value":null},
        {"$type":"SingleEnumIssueCustomField","name":"TestPhase","value":null},
        {"$type":"SingleEnumIssueCustomField","name":"Priority","value":{"name":"Minor"}}
    ]})
}

fn fixture(req: &Request) -> Response {
    let body = match (req.method.as_str(), req.path()) {
        ("GET", "/api/admin/projects") => {
            json!([{"id":"0-5","shortName":"LAB","name":"Lab","customFields":fields()}])
        }
        ("GET", "/api/admin/projects/0-5/customFields") => {
            assert!(req.target.contains("defaultValues("));
            fields()
        }
        ("GET", "/api/admin/projects/0-5/team") => json!({"users":[]}),
        ("POST", "/api/issues") | ("GET", "/api/issues/LAB-7") | ("POST", "/api/issues/LAB-7") => {
            issue("Backlog")
        }
        ("GET", "/api/issues") => json!([]),
        ("GET", "/api/issues/LAB-7/links") => json!([{"id":"4-1","direction":"INWARD",
            "linkType":{"id":"4-0","name":"Subtask"},"issues":[{"id":"2-1","idReadable":"LAB-1"}]}]),
        _ => return Response::not_found(),
    };
    Response::ok(body.to_string())
}

fn cli(dir: &Path, server: &MockHttp) -> assert_cmd::Command {
    let mut cmd = track_in(dir);
    cmd.env("YOUTRACK_URL", server.url())
        .env("YOUTRACK_TOKEN", "fixture")
        .args(["--no-cache", "-o", "jsonl"]);
    cmd
}

#[test]
fn native_issue_ids_use_the_owning_project_for_direct_and_planned_edits() {
    let dir = temp_dir();
    for plan in [false, true] {
        for (priority, preview, accepted) in [
            ("Major", true, true),
            ("Unknown", false, false),
            ("Major", false, true),
        ] {
            let server = MockHttp::start(24, |req| {
                if req.path() == "/api/issues/2-7" {
                    let mut item = issue("Backlog");
                    if req.method == "POST" {
                        item["customFields"][3]["value"]["name"] = json!("Major");
                    }
                    return Response::ok(item.to_string());
                }
                fixture(req)
            });
            let mut cmd = cli(&dir, &server);
            if plan {
                cmd.args(["apply", "-", "--validate"]).write_stdin(
                    json!({
                        "version":3, "defaults":{"project":"OTHER"},
                        "operations":[{"op":"patch_item","item":"2-7","priority":priority}]
                    })
                    .to_string(),
                );
            } else {
                cmd.args(["i", "u", "2-7", "--priority", priority, "--validate"]);
            }
            if preview {
                cmd.arg("--dry-run");
            }
            if accepted {
                cmd.assert().success();
            } else {
                let output = cmd.assert().failure().get_output().clone();
                let error = [output.stdout, output.stderr].concat();
                assert!(String::from_utf8_lossy(&error).contains("Unknown"));
            }
            let requests = server.requests();
            assert!(
                requests
                    .iter()
                    .any(|r| r.path() == "/api/admin/projects/0-5/customFields")
            );
            let writes: Vec<_> = requests.iter().filter(|r| r.method != "GET").collect();
            if preview || !accepted {
                assert!(writes.is_empty());
            } else {
                assert_eq!(writes.len(), 1);
                assert_eq!(writes[0].path(), "/api/issues/2-7");
                assert_eq!(
                    writes[0].body_json()["customFields"][0]["value"]["name"],
                    priority
                );
            }
        }
    }
}

#[test]
fn defaulted_fields_are_optional_but_empty_defaults_still_require_input() {
    let dir = temp_dir();
    for (defaults, expected) in [(json!([{"id":"3-4"}]), 0), (json!([]), 5), (Value::Null, 5)] {
        let server = MockHttp::start(12, move |req| {
            if req.path().ends_with("/customFields") {
                assert!(req.target.contains("defaultValues("));
                let mut schema = fields();
                schema[2]["defaultValues"] = defaults.clone();
                return Response::ok(schema.to_string());
            }
            fixture(req)
        });
        let out = cli(&dir, &server)
            .args(["i", "new", "-p", "LAB", "-s", "QA", "--dry-run"])
            .assert()
            .code(expected);
        if expected != 0 {
            assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("Kanban State"));
        }
        assert!(server.requests().iter().all(|req| req.method == "GET"));
    }
}

#[test]
fn project_and_global_priorities_use_only_configured_names() {
    let server = MockHttp::start(60, fixture);
    let dir = temp_dir();
    for (flag, level, expected) in [
        ("--priority", "high", "Priority: Major"),
        ("--priority", "low", "Priority: Minor"),
        (
            "-T",
            "high_priority",
            "#Unresolved Priority: Critical, Major",
        ),
    ] {
        cli(&dir, &server)
            .args(["i", "s", "-p", "LAB", flag, level])
            .assert()
            .success();
        let reqs = server.requests();
        let q = reqs.last().unwrap().query_param("query").unwrap();
        assert_eq!(
            urlencoding::decode(q).unwrap(),
            format!("project: LAB {expected}")
        );
    }
    for scope in [&["-p", "LAB"][..], &[]] {
        cli(&dir, &server)
            .args(["i", "s", "--priority", "none"])
            .args(scope)
            .assert()
            .success()
            .stdout("");
    }
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.path() == "/api/issues")
            .count(),
        3
    );
}

#[test]
fn null_attribute_is_selectable_and_unknown_attribute_still_fails() {
    let server = MockHttp::start(5, fixture);
    let dir = temp_dir();
    let out = cli(&dir, &server)
        .args([
            "--select",
            "attributes.TestPhase.value,attributes.TestBugStatus.value",
            "LAB-7",
        ])
        .assert()
        .success();
    let row: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(
        row,
        json!({"attributes":{"TestPhase":{"value":null},"TestBugStatus":{"value":null}}})
    );
    cli(&dir, &server)
        .args(["--select", "attributes.Unknown.value", "LAB-7"])
        .assert()
        .code(5);
}

#[test]
fn labels_distinguish_zero_issues_from_an_unavailable_count() {
    let server = MockHttp::start(3, |req| {
        assert!(req.target.contains("issues(id)"));
        Response::ok(
            json!([
                {"id":"1","name":"used","issues":[{"id":"2-4"},{"id":"2-5"}]},
                {"id":"2","name":"unused","issues":[]},{"id":"3","name":"unknown"}
            ])
            .to_string(),
        )
    });
    let out = cli(&temp_dir(), &server)
        .args(["t", "ls"])
        .assert()
        .success();
    let rows: Vec<Value> = serde_json::Deserializer::from_slice(&out.get_output().stdout)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows[0]["issues_count"], 2);
    assert_eq!(rows[1]["issues_count"], 0);
    assert!(rows[2].get("issues_count").is_none());
}

#[test]
fn history_native_and_portable_filters_exclude_the_secondary_state() {
    let server =
        MockHttp::start(24, |req| {
            if req.path().ends_with("/activities") {
                return Response::ok(json!([
                {"timestamp":1000,"field":{"name":"Stage"},"added":[{"name":"Done"}]},
                {"timestamp":2000,"field":{"name":"TestBugStatus"},"added":[{"name":"Closed"}]}
            ]).to_string());
            }
            fixture(req)
        });
    for field in ["status", "Stage", "STATE", "TestBugStatus"] {
        let out = cli(&temp_dir(), &server)
            .args(["i", "history", "LAB-7", "--field", field])
            .assert()
            .success();
        let row: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(
            row["field"],
            if field == "TestBugStatus" {
                field
            } else {
                "Stage"
            }
        );
    }
}

#[test]
fn parent_clear_uses_the_internal_target_id_and_a_missing_link_is_not_a_missing_item() {
    let server = MockHttp::start(20, |req| {
        if req.method == "DELETE" {
            assert_eq!(req.path(), "/api/issues/LAB-7/links/4-1/issues/2-1");
            return Response::ok("");
        }
        fixture(req)
    });
    let dir = temp_dir();
    cli(&dir, &server)
        .args(["i", "u", "LAB-7", "--parent", ""])
        .assert()
        .success();
    let out = cli(&dir, &server)
        .args(["i", "ul", "LAB-7", "4-1/LAB-8"])
        .assert()
        .code(3);
    let error: Value = serde_json::from_slice(&out.get_output().stderr).unwrap();
    assert_eq!(error["error"]["code"], "not_found");
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .count(),
        1
    );
}

#[test]
fn legacy_core_fields_and_shortcuts_route_to_the_primary_workflow() {
    let mut state = "Backlog".to_owned();
    let server = MockHttp::start(70, move |req| {
        if req.path() == "/api/commands" {
            let body = req.body_json();
            state = body["query"]
                .as_str()
                .unwrap()
                .strip_prefix("Stage: ")
                .unwrap()
                .to_owned();
            return Response::ok("");
        }
        if req.path() == "/api/issues/LAB-7" && req.method == "GET" {
            return Response::ok(issue(&state).to_string());
        }
        fixture(req)
    });
    let dir = temp_dir();
    cli(&dir, &server)
        .args([
            "i",
            "new",
            "-p",
            "LAB",
            "-s",
            "QA",
            "--field",
            "Priority=Minor",
            "--field",
            "Stage=In Progress",
        ])
        .assert()
        .success();
    cli(&dir, &server)
        .args([
            "i",
            "u",
            "LAB-7",
            "--field",
            "Priority=Minor",
            "--field",
            "Stage=Done",
        ])
        .assert()
        .success();
    cli(&dir, &server)
        .args([
            "i",
            "start",
            "LAB-7",
            "--field",
            "Stage",
            "--state",
            "In Progress",
        ])
        .assert()
        .success();
    cli(&dir, &server)
        .args(["i", "done", "LAB-7", "--field", "Stage"])
        .assert()
        .success();
    cli(&dir, &server)
        .args([
            "i",
            "u",
            "LAB-7",
            "-f",
            "Priority=Major",
            "--priority",
            "Minor",
        ])
        .assert()
        .code(5);
    let requests = server.requests();
    let commands: Vec<_> = requests
        .iter()
        .filter(|r| r.path() == "/api/commands")
        .map(|r| r.body_json()["query"].clone())
        .collect();
    assert_eq!(
        commands,
        [
            "Stage: In Progress",
            "Stage: Done",
            "Stage: In Progress",
            "Stage: Done"
        ]
    );
    let writes: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path().starts_with("/api/issues"))
        .collect();
    assert_eq!(writes.len(), 2);
    for write in writes {
        let body = write.body_json();
        assert_eq!(body["customFields"][0]["name"], "Priority");
        assert_eq!(body["customFields"][0]["value"]["name"], "Minor");
        assert_eq!(body["customFields"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn failed_post_create_steps_return_a_non_retryable_error_with_the_created_key() {
    let dir = temp_dir();
    let server = MockHttp::start(35, |req| {
        if req.path() == "/api/commands" || req.path().ends_with("/links/4-1/issues") {
            return Response::status(400, r#"{"error":"workflow rejected"}"#);
        }
        fixture(req)
    });
    for (arg, val, step) in [
        ("--status", "In Progress", "initial transition"),
        ("--parent", "LAB-1", "parent link"),
    ] {
        let out = cli(&dir, &server)
            .args(["i", "new", "-p", "LAB", "-s", "QA", arg, val])
            .assert()
            .code(6);
        let report: Value = serde_json::from_slice(&out.get_output().stderr).unwrap();
        let error = &report["error"];
        assert_eq!(error["code"], "partial_failure");
        assert_eq!(error["key"], "LAB-7");
        assert_eq!(error["step"], step);
        assert_eq!(error["retryable"], false);
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("workflow rejected")
        );
    }
}

#[test]
fn resume_checkpoints_before_link_and_transition_and_never_creates_a_second_item() {
    let dir = temp_dir();
    let path = dir.join("resume.json");
    let journal = path.clone();
    let mut linked = false;
    let mut transitioned = false;
    let mut links = 0;
    let mut commands = 0;
    let server = MockHttp::start(75, move |req| {
        if req.path().ends_with("/links/4-1/issues") || req.path() == "/api/commands" {
            let saved: Value = serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
            assert_eq!(saved["pending_create"], json!([0, "LAB-7"]));
            assert_eq!(saved["completed"], json!([]));
            if req.path() == "/api/commands" {
                commands += 1;
                transitioned = commands == 2;
                if transitioned {
                    return Response::ok("");
                }
            } else {
                links += 1;
                linked = links == 2;
                if linked {
                    return Response::ok("");
                }
            }
            return Response::status(400, r#"{"error":"try after changing workflow"}"#);
        }
        if req.path() == "/api/issues/LAB-7" {
            let mut item = issue(if transitioned {
                "In Progress"
            } else {
                "Backlog"
            });
            if linked {
                item["parent"] = json!({"issues":[{"idReadable":"LAB-1"}]});
            }
            return Response::ok(item.to_string());
        }
        fixture(req)
    });
    // Neither a ref nor a dedupe query should be necessary to recover.
    let plan = json!({"version":3,"operations":[{"op":"create_item","project":"LAB",
        "title":"QA","parent_key":"LAB-1","status":"In Progress"}]});
    for expected in [6, 6, 0, 0] {
        let out = cli(&dir, &server)
            .args(["apply", "-", "--resume"])
            .arg(&path)
            .write_stdin(plan.to_string())
            .assert()
            .code(expected);
        let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(report["results"][0]["key"], "LAB-7");
        assert_eq!(report["success"], expected == 0);
    }
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(saved.get("pending_create").is_none());
    assert_eq!(saved["completed"], json!([0]));
    let posts: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method == "POST")
        .map(|r| r.path().to_string())
        .collect();
    assert_eq!(
        posts,
        [
            "/api/issues",
            "/api/issues/LAB-7/links/4-1/issues",
            "/api/issues/LAB-7/links/4-1/issues",
            "/api/commands",
            "/api/commands"
        ]
    );
}

#[test]
fn workflow_commands_preserve_spaces_and_reject_control_characters() {
    let server = MockHttp::start(24, move |req| match req.path() {
        "/api/admin/projects/0-5/customFields" => {
            let mut schema = fields();
            schema[0]["field"]["name"] = json!("Workflow Stage");
            Response::ok(schema.to_string())
        }
        "/api/issues/LAB-7" => {
            let mut item = issue("Backlog");
            item["customFields"][0]["name"] = json!("Workflow Stage");
            Response::ok(item.to_string())
        }
        "/api/commands" => Response::ok(""),
        _ => fixture(req),
    });
    let dir = temp_dir();
    for (name, code) in [("In Progress", 0), ("Bad\nValue", 5), ("{Done}", 5)] {
        cli(&dir, &server)
            .args(["i", "u", "LAB-7", "--no-validate", "--status", name])
            .assert()
            .code(code);
    }
    let commands: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.path() == "/api/commands")
        .map(|r| r.body_json()["query"].clone())
        .collect();
    assert_eq!(commands, ["Workflow Stage: In Progress"]);
}

#[test]
fn resume_after_a_lost_transition_response_recognizes_the_finished_status() {
    let dir = temp_dir();
    let mut accepted = false;
    let server = MockHttp::start(32, move |req| match req.path() {
        "/api/commands" => {
            accepted = true;
            Response::status(400, r#"{"error":"response lost after acceptance"}"#)
        }
        "/api/issues/LAB-7" if accepted => Response::ok(issue("Done").to_string()),
        _ => fixture(req),
    });
    let plan = json!({"version":3,"operations":[{"op":"create_item","project":"LAB",
        "title":"QA","ref":"task","status":"Done"}]});
    for expected in [6, 0] {
        let out = cli(&dir, &server)
            .args(["apply", "-", "--resume", "resume.json"])
            .write_stdin(plan.to_string())
            .assert()
            .code(expected);
        let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(report["refs"]["task"], "LAB-7");
    }
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.method == "POST")
            .count(),
        2
    );
}

#[test]
fn explicit_secondary_state_does_not_transition_the_primary_field() {
    let server = MockHttp::start(18, |req| {
        if req.method == "POST" {
            assert_eq!(req.path(), "/api/issues/LAB-7");
            let mut updated = issue("Backlog");
            updated["customFields"][1]["value"] = json!({"name":"Open","isResolved":false});
            return Response::ok(updated.to_string());
        }
        fixture(req)
    });
    cli(&temp_dir(), &server)
        .args([
            "i",
            "start",
            "LAB-7",
            "--field",
            "TestBugStatus",
            "--state",
            "Open",
        ])
        .assert()
        .success()
        .stderr("");
    let reqs = server.requests();
    let updates: Vec<_> = reqs.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(updates.len(), 1);
    let body = updates[0].body_json();
    assert_eq!(
        body["customFields"],
        json!([{"name":"TestBugStatus","$type":"StateIssueCustomField","value":{"name":"Open"}}])
    );
}

#[test]
fn mixed_primary_and_secondary_workflow_fields_are_rejected_before_any_write() {
    let mut other_fields = fields();
    other_fields.as_array_mut().unwrap().swap(0, 3);
    let server = MockHttp::start(18, move |req| match req.path() {
        "/api/admin/projects" => Response::ok(
            json!([
                {"id":"0-5","shortName":"LAB","name":"Lab","customFields":fields()},
                {"id":"0-6","shortName":"DEV","name":"Dev","customFields":other_fields}
            ])
            .to_string(),
        ),
        "/api/admin/projects/0-6/customFields" => Response::ok(other_fields.to_string()),
        "/api/admin/projects/0-6/team" => Response::ok(json!({"users":[]}).to_string()),
        _ => fixture(req),
    });
    cli(&temp_dir(), &server)
        .args([
            "i",
            "start",
            "LAB-7,DEV-8",
            "--field",
            "TestBugStatus",
            "--state",
            "Open",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("different roles across projects"));
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

/// A real project field takes precedence over a portable status alias.
fn colliding_fields(primary: &'static str, secondary: &'static str, required: bool) -> MockHttp {
    MockHttp::start(80, move |req| {
        let mut schema = fields();
        schema[0]["field"]["name"] = json!(primary);
        schema[3]["field"]["name"] = json!(secondary);
        schema[3]["canBeEmpty"] = json!(!required);
        let response = match req.path() {
            "/api/admin/projects" => {
                json!([{"id":"0-5","shortName":"LAB","name":"Lab","customFields":schema}])
            }
            "/api/admin/projects/0-5/customFields" => schema,
            "/api/issues/LAB-7" => {
                let mut item = issue("Backlog");
                item["customFields"][0]["name"] = json!(primary);
                item["customFields"][1]["name"] = json!(secondary);
                item["customFields"][1]["value"] = json!({"name":"Closed","isResolved":true});
                item
            }
            "/api/issues/LAB-7/activities" => json!([
                {"timestamp":1000,"field":{"name":primary},"added":[{"name":"Done"}]},
                {"timestamp":2000,"field":{"name":secondary},"added":[{"name":"Closed"}]}
            ]),
            "/api/commands" => return Response::ok(""),
            _ => return fixture(req),
        };
        Response::ok(response.to_string())
    })
}

#[test]
fn explicit_native_fields_win_over_state_aliases_on_every_write_path() {
    for (primary, secondary) in [
        ("Workflow", "Stage"),
        ("Stage", "State"),
        ("Workflow", "Status"),
    ] {
        let server = colliding_fields(primary, secondary, false);
        let dir = temp_dir();
        let plan = json!({"version":3,"operations":[
            {"op":"patch_item","item":"LAB-7","attributes":{(secondary):"Closed"}}
        ]});
        cli(&dir, &server)
            .args(["apply", "-", "--dry-run", "--validate"])
            .write_stdin(plan.to_string())
            .assert()
            .success();
        assert!(server.requests().iter().all(|r| r.method == "GET"));
        cli(&dir, &server)
            .args([
                "i", "done", "LAB-7", "--field", secondary, "--state", "Closed",
            ])
            .assert()
            .success();
        cli(&dir, &server)
            .args(["i", "u", "LAB-7", "-f", &format!("{secondary}=Closed")])
            .assert()
            .success();
        cli(&dir, &server)
            .args(["apply", "-", "--validate"])
            .write_stdin(plan.to_string())
            .assert()
            .success();
        let requests = server.requests();
        let writes: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
        assert_eq!(writes.len(), 3);
        for r in writes {
            assert_eq!(r.path(), "/api/issues/LAB-7");
            assert_eq!(
                r.body_json()["customFields"],
                json!([{"name":secondary,"$type":"StateIssueCustomField","value":{"name":"Closed"}}])
            );
        }
    }
}

#[test]
fn history_uses_native_field_identity_before_folding_aliases() {
    for (primary, secondary, alias) in [
        ("Workflow", "Stage", "State"),
        ("Stage", "State", "Status"),
        ("State", "Status", "Stage"),
    ] {
        let server = colliding_fields(primary, secondary, false);
        let history = cli(&temp_dir(), &server)
            .args(["i", "history", "LAB-7"])
            .assert()
            .success();
        let entries: Vec<Value> =
            serde_json::Deserializer::from_slice(&history.get_output().stdout)
                .into_iter::<Value>()
                .map(Result::unwrap)
                .collect();
        let inspect = cli(&temp_dir(), &server)
            .args(["i", "ix", "LAB-7", "-I", "history"])
            .assert()
            .success();
        let item: Value = serde_json::from_slice(&inspect.get_output().stdout).unwrap();
        assert_eq!(item["history"], json!(entries));
        assert_eq!(entries[0]["field"], secondary);
        assert_eq!(
            entries[1]["field"],
            if primary == "State" {
                "status"
            } else {
                primary
            }
        );
        for (field, expected) in [(primary, "Done"), (secondary, "Closed"), (alias, "Done")] {
            let out = cli(&temp_dir(), &server)
                .args(["i", "history", "LAB-7", "--field", field])
                .assert()
                .success();
            let event: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
            assert_eq!(
                event["to"], expected,
                "{primary}, {secondary}, filter {field}"
            );
        }
    }
}

#[test]
fn a_required_secondary_stage_cannot_be_satisfied_by_the_primary_workflow() {
    let server = colliding_fields("Workflow", "Stage", true);
    cli(&temp_dir(), &server)
        .args([
            "i",
            "new",
            "-p",
            "LAB",
            "-s",
            "QA",
            "--state",
            "Done",
            "--validate",
            "--dry-run",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("Missing required field 'Stage'"));
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

#[test]
fn unsupported_milestones_never_leave_a_status_or_earlier_patch_behind() {
    let server = MockHttp::start(18, fixture);
    let dir = temp_dir();
    for preview in [true, false] {
        let mut cmd = cli(&dir, &server);
        cmd.args(["i", "u", "LAB-7", "--state", "Done", "--milestone", "v4"]);
        if preview {
            cmd.arg("--dry-run");
        }
        cmd.assert()
            .failure()
            .stderr(predicates::str::contains("milestone"));
        for op in [
            json!({"op":"patch_item","item":"LAB-7","milestone":null}),
            json!({"op":"create_item","title":"Test","project":"LAB","milestone":"v4"}),
        ] {
            let mut cmd = cli(&dir, &server);
            cmd.args(["apply", "-", "--no-validate"]);
            if preview {
                cmd.arg("--dry-run");
            }
            let out = cmd
                .write_stdin(
                    json!({"version":3,"operations":[
                        {"op":"patch_item","item":"LAB-7","title":"unchanged"},op
                    ]})
                    .to_string(),
                )
                .assert()
                .failure();
            let result: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
            assert_eq!(result["results"][0]["index"], 1);
        }
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

/// The server returns its primary workflow second in issue payloads.
fn reordered_issue(primary_status: &str) -> Value {
    let mut item = issue(primary_status);
    let custom = item["customFields"].as_array_mut().unwrap();
    custom[0]["name"] = json!("Workflow");
    custom[1]["name"] = json!("Stage");
    custom[1]["value"] = json!({"name":"Closed","isResolved":true});
    custom.swap(0, 1);
    item
}

fn reordered_fields() -> Value {
    let mut schema = fields();
    schema[0]["field"]["name"] = json!("Workflow");
    schema[3]["field"]["name"] = json!("Stage");
    let list = schema.as_array_mut().unwrap();
    for (name, kind) in [
        ("Release", "version[1]"),
        ("Versions", "version[*]"),
        ("Build", "build[1]"),
        ("Reviewers", "user[*]"),
        ("Notes", "string"),
        ("Builds", "build[*]"),
        ("Team", "ownedField[1]"),
        ("Assignee", "user[1]"),
    ] {
        list.push(json!({"id":format!("1-{}", list.len()+1),"canBeEmpty":true,
            "field":{"name":name,"fieldType":{"id":kind}}}));
    }
    schema
}

fn reordered_server() -> MockHttp {
    let mut state = "Backlog";
    MockHttp::start(100, move |req| {
        let response = match (req.method.as_str(), req.path()) {
            ("GET", "/api/admin/projects/0-5/customFields") => reordered_fields(),
            ("GET", "/api/issues/LAB-7") | ("POST", "/api/issues") => reordered_issue(state),
            ("GET", "/api/issues") => json!([reordered_issue(state), reordered_issue(state)]),
            ("POST", "/api/commands") => {
                if req.body_json()["query"] == "Workflow: Done" {
                    state = "Done";
                }
                return Response::ok("");
            }
            _ => return fixture(req),
        };
        Response::ok(response.to_string())
    })
}

#[test]
fn native_create_kinds_survive_direct_and_plan_preparation() {
    let dir = temp_dir();
    let server = reordered_server();
    let args = [
        "i",
        "new",
        "-p",
        "LAB",
        "-s",
        "QA",
        "-f",
        "Stage=Closed",
        "-f",
        "Release=v2",
        "-f",
        "Versions=a,b",
        "-f",
        "Build=one",
        "-f",
        "Reviewers=alex",
        "-f",
        "Builds=one,two",
        "-f",
        "Team=QA",
        "-f",
        "Notes=trial",
    ];
    let plan = json!({"version":3,"operations":[{
        "op":"create_item","project":"LAB","title":"QA",
        "attributes":{"Stage":"Closed","Release":"v2","Reviewers":["alex"],
        "Versions":["a","b"], "Build":"one",
        "Builds":["one","two"],"Team":"QA","Notes":"trial"}
    }]});
    cli(&dir, &server)
        .args(args)
        .args(["--dry-run", "--validate"])
        .assert()
        .success();
    cli(&dir, &server)
        .args(["apply", "-", "--dry-run", "--validate"])
        .write_stdin(plan.to_string())
        .assert()
        .success();
    assert!(server.requests().iter().all(|r| r.method == "GET"));

    cli(&dir, &server).args(args).assert().success();
    cli(&dir, &server)
        .args(args)
        .args(["--assignee", "alex", "--no-validate"])
        .assert()
        .success();
    cli(&dir, &server)
        .args(["apply", "-", "--validate"])
        .write_stdin(plan.to_string())
        .assert()
        .success();

    let requests = server.requests();
    let writes: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(writes.len(), 3);
    for req in writes {
        assert_eq!(req.path(), "/api/issues");
        let body = req.body_json();
        let custom = body["customFields"].as_array().unwrap();
        for (name, kind, value) in [
            ("Stage", "StateIssueCustomField", json!({"name":"Closed"})),
            (
                "Release",
                "SingleVersionIssueCustomField",
                json!({"name":"v2"}),
            ),
            (
                "Versions",
                "MultiVersionIssueCustomField",
                json!([{"name":"a"},{"name":"b"}]),
            ),
            (
                "Build",
                "SingleBuildIssueCustomField",
                json!({"name":"one"}),
            ),
            (
                "Reviewers",
                "MultiUserIssueCustomField",
                json!([{"login":"alex"}]),
            ),
            (
                "Builds",
                "MultiBuildIssueCustomField",
                json!([{"name":"one"},{"name":"two"}]),
            ),
            ("Team", "SingleOwnedIssueCustomField", json!({"name":"QA"})),
            ("Notes", "SimpleIssueCustomField", json!("trial")),
        ] {
            let field = custom.iter().find(|f| f["name"] == name).unwrap();
            assert_eq!(field, &json!({"name":name,"$type":kind,"value":value}));
        }
    }
    // One live metadata read per process already needed for coercion.
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path().ends_with("/customFields"))
            .count(),
        5
    );
}

#[test]
fn native_transition_and_read_back_use_schema_order_not_issue_order() {
    let dir = temp_dir();
    for args in [
        &[
            "i", "done", "LAB-7", "--field", "Workflow", "--state", "Done",
        ][..],
        &["i", "u", "LAB-7", "-f", "Workflow=Done"],
        &["i", "u", "LAB-7", "--status", "Done", "--no-validate"],
        &["apply", "-"],
    ] {
        let server = reordered_server();
        let mut command = cli(&dir, &server);
        command.args(args);
        if args[0] == "apply" {
            command.write_stdin(
                json!({"version":3,"operations":[
                    {"op":"transition_item","item":"LAB-7","target":"Done"}
                ]})
                .to_string(),
            );
        }
        let result = command.assert().success();
        let writes: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .collect();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].path(), "/api/commands");
        assert_eq!(writes[0].body_json()["query"], "Workflow: Done");
        if args[0] != "apply" {
            let row = common::parse_json_stdout(result.get_output());
            assert_eq!(row["status"]["name"], "Done");
            if args[1] == "u" {
                assert_eq!(row["attributes"]["Stage"]["value"], "Closed");
            }
        }
        let output = cli(&dir, &server).arg("LAB-7").assert().success();
        let row = common::parse_json_stdout(output.get_output());
        assert_eq!(row["status"]["name"], "Done");
        assert_eq!(row["attributes"]["Stage"]["value"], "Closed");
    }
}

#[test]
fn native_search_uses_one_schema_for_reordered_issues_in_a_project() {
    let server = reordered_server();
    let output = cli(&temp_dir(), &server)
        .args(["i", "s", "qa"])
        .assert()
        .success();
    let rows = common::parse_jsonl_stdout(output.get_output());
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["status"]["name"], "Backlog");
        assert_eq!(row["attributes"]["Stage"]["value"], "Closed");
    }
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.path().ends_with("/customFields"))
            .count(),
        1
    );
}

#[test]
fn native_ambiguous_workflows_do_not_write_without_matching_metadata() {
    for problem in [
        "forbidden",
        "missing",
        "duplicate schema",
        "duplicate issue",
    ] {
        let server = MockHttp::start(12, move |req| {
            let body = match req.path() {
                "/api/admin/projects/0-5/customFields" if problem == "forbidden" => {
                    return Response::status(403, r#"{"error":"forbidden"}"#);
                }
                "/api/admin/projects/0-5/customFields" => {
                    let mut schema = reordered_fields();
                    if problem == "missing" {
                        schema[0]["field"]["name"] = json!("Other");
                    } else if problem == "duplicate schema" {
                        schema[3]["field"]["name"] = json!("workflow");
                    }
                    schema
                }
                "/api/issues/LAB-7" => {
                    let mut item = reordered_issue("Backlog");
                    if problem == "duplicate issue" {
                        item["customFields"][0]["name"] = json!("workflow");
                    }
                    item
                }
                _ => return fixture(req),
            };
            Response::ok(body.to_string())
        });
        cli(&temp_dir(), &server)
            .args(["i", "u", "LAB-7", "--no-validate", "--status", "Done"])
            .assert()
            .failure();
        assert!(server.requests().iter().all(|r| r.method == "GET"));
    }
}

#[test]
fn native_create_metadata_failure_prevents_writes_or_reports_the_created_key() {
    let server = MockHttp::start(24, |req| {
        if req.path().ends_with("/customFields") {
            return Response::status(403, r#"{"error":"forbidden"}"#);
        }
        fixture(req)
    });
    let dir = temp_dir();
    let args = ["i", "new", "-p", "LAB", "-s", "QA", "--no-validate"];
    cli(&dir, &server)
        .args(args)
        .args(["-f", "TestBugStatus=Closed"])
        .assert()
        .failure();
    cli(&dir, &server)
        .args(["apply", "-", "--no-validate"])
        .write_stdin(
            json!({"version":3,"operations":[{
                "op":"create_item","project":"LAB","title":"QA",
                "attributes":{"TestBugStatus":"Closed"}
            }]})
            .to_string(),
        )
        .assert()
        .failure();
    assert!(server.requests().iter().all(|r| r.method == "GET"));

    // A plain unvalidated create needs no metadata until the response reveals
    // more than one state. Preserve the created key so a retry cannot duplicate it.
    let output = cli(&dir, &server).args(args).assert().code(6);
    let report: Value = serde_json::from_slice(&output.get_output().stderr).unwrap();
    assert_eq!(report["error"]["code"], "partial_failure");
    assert_eq!(report["error"]["key"], "LAB-7");
    assert_eq!(report["error"]["retryable"], false);
    assert_eq!(report["error"]["step"], "created issue metadata");
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.method == "POST")
            .count(),
        1
    );
}

#[test]
fn native_single_state_read_needs_no_project_metadata() {
    let server = MockHttp::start(3, |req| {
        assert_eq!(req.path(), "/api/issues/LAB-7");
        let mut one = issue("Backlog");
        one["customFields"].as_array_mut().unwrap().remove(1);
        Response::ok(one.to_string())
    });
    let out = cli(&temp_dir(), &server).arg("LAB-7").assert().success();
    assert_eq!(
        common::parse_json_stdout(out.get_output())["status"]["name"],
        "Backlog"
    );
    assert_eq!(server.requests().len(), 1);
}
