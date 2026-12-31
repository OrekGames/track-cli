//! Jira REST contracts exercised through the CLI, without live project writes.
mod common;
use common::http::{MockHttp, Request, Response};
use common::{temp_dir, track_in};
use serde_json::{Value, json};
use std::path::Path;

fn cli(dir: &Path, server: &MockHttp) -> assert_cmd::Command {
    let mut cmd = track_in(dir);
    cmd.env("JIRA_URL", server.url())
        .env("JIRA_EMAIL", "tester@example.invalid")
        .env("JIRA_TOKEN", "fixture")
        .args(["-b", "jira", "--no-cache", "-o", "jsonl"]);
    cmd
}

fn fixture(req: &Request, in_progress: bool) -> Response {
    let project = json!({"id":"101","key":"LAB","name":"Lab"});
    let todo = json!({"id":"1","name":"To Do","statusCategory":{"key":"new","name":"To Do"}});
    let active = json!({"id":"2","name":"In Progress","statusCategory":{"key":"indeterminate","name":"In Progress"}});
    let done = json!({"id":"3","name":"Done","statusCategory":{"key":"done","name":"Done"}});
    let statuses = json!([todo, active, done]);
    let body = match (
        req.method.as_str(),
        req.path().strip_prefix("/rest/api/3").unwrap(),
    ) {
        ("GET", "/project") => json!([project]),
        ("GET", "/project/LAB") => project,
        ("GET", "/project/LAB/statuses" | "/project/101/statuses") => json!([
            {"id":"10","name":"Task","statuses":statuses},
            {"id":"11","name":"Bug","statuses":statuses}
        ]),
        ("GET", "/priority") => {
            json!([{"id":"1","name":"Highest"},{"id":"2","name":"P1"},{"id":"3","name":"Medium"}])
        }
        ("GET", "/field") => {
            json!([{"id":"customfield_10016","name":"Story Points","custom":true,"schema":{"type":"number"}}])
        }
        (
            "GET",
            "/user/assignable/search" | "/project/LAB/components" | "/project/101/components",
        ) => json!([]),
        ("GET", "/issue/LAB-1") => json!({"id":"200","key":"LAB-1","fields":{
            "project":project,"summary":"Test","issuetype":{"id":"10","name":"Task"},
            "priority":{"id":"2","name":"P1"},"status":if in_progress {active} else {todo},
            "customfield_10016":3,"created":"2025-06-01T00:11:12.000+0000","updated":"2025-06-01T01:02:03.000+0000"
        }}),
        ("GET", "/issue/LAB-1/transitions") => json!({"transitions":[
            {"id":"11","name":"Start work","to":active},
            {"id":"12","name":"Close","to":done}
        ]}),
        ("GET", "/search/jql") => json!({"issues":[],"isLast":true}),
        ("POST", "/issue") => json!({"id":"200","key":"LAB-1"}),
        ("POST", "/issue/LAB-1/transitions" | "/issueLink") | ("PUT", "/issue/LAB-1") => {
            return Response::status(204, "");
        }
        _ => return Response::not_found(),
    };
    Response::ok(body.to_string())
}

#[test]
fn strict_core_field_and_custom_id_writes_use_jira_shapes() {
    let dir = temp_dir();
    let server = MockHttp::start(60, |req| fixture(req, false));
    for command in [&["new", "-p", "LAB", "-s", "Test"][..], &["u", "LAB-1"]] {
        cli(&dir, &server)
            .arg("i")
            .args(command)
            .args([
                "--validate",
                "-f",
                "Priority=P1",
                "-f",
                "Issue Type=Bug",
                "-f",
                "Assignee=abc",
                "-f",
                "Labels=red, blue",
                "-f",
                "customfield_10016=3",
            ])
            .assert()
            .success();
    }
    cli(&dir, &server)
        .args(["i", "u", "LAB-1", "-f", "Assignee=", "-f", "Labels="])
        .assert()
        .success();
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| r.body_json()["fields"].clone())
        .collect();
    assert_eq!(writes.len(), 3);
    for fields in &writes[..2] {
        assert_eq!(fields["priority"], json!({"name":"P1"}));
        assert_eq!(fields["issuetype"], json!({"name":"Bug"}));
        assert_eq!(fields["assignee"], json!({"accountId":"abc"}));
        assert_eq!(fields["labels"], json!(["red", "blue"]));
        assert_eq!(fields["customfield_10016"], 3);
    }
    assert_eq!(writes[2], json!({"assignee":null,"labels":[]}));
}

#[test]
fn legacy_status_assignments_and_shortcuts_transition_instead_of_patching() {
    let dir = temp_dir();
    let server = MockHttp::start(100, |req| fixture(req, false));
    for args in [
        &["u", "LAB-1", "-f", "Status=Done"][..],
        &["u", "LAB-1", "-f", "State=In Progress"],
        &["u", "LAB-1", "-f", "Stage=Done"],
        &[
            "start",
            "LAB-1",
            "--field",
            "Status",
            "--state",
            "In Progress",
        ],
        &["done", "LAB-1", "--field", "Status", "--state", "Done"],
    ] {
        cli(&dir, &server).arg("i").args(args).assert().success();
    }
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| {
            assert!(r.path().ends_with("/transitions"));
            r.body_json()["transition"]["id"].clone()
        })
        .collect();
    assert_eq!(writes, ["12", "11", "12", "11", "12"]);
}

#[test]
fn real_custom_stage_is_not_a_transition() {
    let dir = temp_dir();
    let server = MockHttp::start(20, |req| {
        if req.path().ends_with("/field") {
            return Response::ok(json!([{"id":"customfield_77","name":"Stage","custom":true,"schema":{"type":"string"}}]).to_string());
        }
        fixture(req, false)
    });
    cli(&dir, &server)
        .args(["i", "u", "LAB-1", "--validate", "-f", "Stage=Alpha"])
        .assert()
        .success();
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(Request::body_json)
        .collect();
    assert_eq!(writes, [json!({"fields":{"customfield_77":"Alpha"}})]);
}

#[test]
fn named_actions_validate_and_verify_the_destination_before_combined_writes() {
    let dir = temp_dir();
    let mut active = false;
    let server = MockHttp::start(45, move |req| {
        if req.method == "POST" && req.path().ends_with("/transitions") {
            assert_eq!(req.body_json()["transition"]["id"], "11");
            active = true;
        }
        fixture(req, active)
    });
    cli(&dir, &server)
        .args([
            "i",
            "u",
            "LAB-1",
            "--state",
            "Missing action",
            "--title",
            "Bad",
        ])
        .assert()
        .code(5);
    let plan = json!({"version":3, "operations":[
        {"op":"transition_item","item":"LAB-1","target":"Start work"}
    ]});
    cli(&dir, &server)
        .args(["apply", "-", "--dry-run"])
        .write_stdin(plan.to_string())
        .assert()
        .success();
    cli(&dir, &server)
        .args(["i", "u", "LAB-1", "--state", "Start work"])
        .assert()
        .success()
        .stderr("");
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| r.path().to_owned())
        .collect();
    assert_eq!(writes, ["/rest/api/3/issue/LAB-1/transitions"]);
}

#[test]
fn link_aliases_and_canonical_kinds_place_the_target_on_the_correct_side() {
    let dir = temp_dir();
    let server = MockHttp::start(6, |req| fixture(req, false));
    for (alias, name, forward) in [
        ("depends", "Blocks", true),
        ("required", "Blocks", false),
        ("blocks", "Blocks", true),
        ("blocked_by", "Blocks", false),
        ("duplicates", "Duplicate", true),
        ("duplicated_by", "Duplicate", false),
    ] {
        cli(&dir, &server)
            .args(["i", "link", "LAB-1", "LAB-2", "-t", alias])
            .assert()
            .success();
        let (outward, inward) = if forward {
            ("LAB-2", "LAB-1")
        } else {
            ("LAB-1", "LAB-2")
        };
        assert_eq!(
            server.requests().last().unwrap().body_json(),
            json!({"type":{"name":name},"outwardIssue":{"key":outward},"inwardIssue":{"key":inward}}),
            "{alias}"
        );
    }
}

#[test]
fn conflicting_or_empty_workflow_inputs_do_not_write() {
    let dir = temp_dir();
    let server = MockHttp::start(20, |req| fixture(req, false));
    for args in [
        &["-f", "Priority=P1", "--priority", "Medium"][..],
        &["-f", "State=Done", "-f", "Status=In Progress"],
        &["-f", "Status="],
        &["-f", "Stage=Done", "--stage", "todo"],
        &["-f", "Labels=one", "--add-label", "two"],
        &["-f", "Assignee=abc", "--assignee", "xyz"],
    ] {
        cli(&dir, &server)
            .args(["i", "u", "LAB-1"])
            .args(args)
            .assert()
            .failure();
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

#[test]
fn priority_metadata_failure_uses_standard_names_without_aliases() {
    let dir = temp_dir();
    let server = MockHttp::start(10, |req| {
        if req.path().ends_with("/priority") {
            return Response::status(403, "{}");
        }
        fixture(req, false)
    });
    cli(&dir, &server)
        .args(["i", "s", "-p", "LAB", "--priority", "high,urgent"])
        .assert()
        .success();
    let requests = server.requests();
    let query = requests.iter().find_map(|r| r.query_param("jql")).unwrap();
    assert!(
        urlencoding::decode(query)
            .unwrap()
            .replace('+', " ")
            .contains(r#"priority IN ("Highest", "High")"#)
    );
}

#[test]
fn priority_filters_only_query_names_offered_by_jira() {
    let dir = temp_dir();
    let server = MockHttp::start(25, |req| fixture(req, false));
    for args in [["-T", "high_priority"], ["--priority", "low"]] {
        cli(&dir, &server)
            .args(["i", "s", "-p", "LAB"])
            .args(args)
            .assert()
            .success()
            .stdout("");
    }
    let searches: Vec<_> = server
        .requests()
        .iter()
        .filter_map(|r| {
            r.query_param("jql")
                .map(|q| urlencoding::decode(q).unwrap().replace('+', " "))
        })
        .collect();
    assert_eq!(searches.len(), 1);
    assert!(
        searches[0].contains("priority IN (\"Highest\", \"P1\")"),
        "{searches:?}"
    );
}

#[test]
fn failed_read_after_creation_reports_the_key_and_disables_blind_retries() {
    let dir = temp_dir();
    let server = MockHttp::start(20, |req| {
        if req.path().ends_with("/issue/LAB-1") {
            return Response::status(403, r#"{"errorMessages":["no read permission"]}"#);
        }
        fixture(req, false)
    });
    let out = cli(&dir, &server)
        .args(["i", "new", "-p", "LAB", "-s", "Test"])
        .assert()
        .code(6);
    let report: Value = serde_json::from_slice(&out.get_output().stderr).unwrap();
    let err = &report["error"];
    assert_eq!(err["code"], "partial_failure");
    assert_eq!(err["key"], "LAB-1");
    assert_eq!(err["step"], "read-back");
    assert_eq!(err["retryable"], false);
}

#[test]
fn resume_checkpoints_before_read_and_recovers_without_duplicate_issues_or_transitions() {
    let dir = temp_dir();
    let path = dir.join("journal.json");
    let journal = path.clone();
    let mut reads = 0;
    let mut transitions = 0;
    let server = MockHttp::start(75, move |req| {
        if req.path().ends_with("/issue/LAB-1") {
            reads += 1;
            if reads == 1 {
                let saved: Value =
                    serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
                assert_eq!(saved["pending_create"], json!([0, "LAB-1"]));
                return Response::status(403, r#"{"errorMessages":["cannot read yet"]}"#);
            }
        }
        if req.method == "POST" && req.path().ends_with("/transitions") {
            transitions += 1;
            if transitions == 1 {
                return Response::status(400, r#"{"errorMessages":["blocked by workflow"]}"#);
            }
            // The second transition took effect, but its response wasn't usable.
            return Response::status(400, r#"{"errorMessages":["ambiguous result"]}"#);
        }
        fixture(req, transitions >= 2)
    });
    let plan = json!({"version":3,"operations":[{"op":"create_item","project":"LAB","title":"Test","status":"In Progress"}]});
    for expected in [6, 6, 6, 0, 0] {
        let out = cli(&dir, &server)
            .args(["apply", "-", "--resume"])
            .arg(&path)
            .write_stdin(plan.to_string())
            .assert()
            .code(expected);
        let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(report["results"][0]["key"], "LAB-1");
        assert_eq!(report["success"], expected == 0);
    }
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(saved.get("pending_create").is_none());
    assert_eq!(saved["completed"], json!([0]));
    let posts: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method == "POST")
        .map(|r| r.path().to_owned())
        .collect();
    assert_eq!(
        posts,
        [
            "/rest/api/3/issue",
            "/rest/api/3/issue/LAB-1/transitions",
            "/rest/api/3/issue/LAB-1/transitions"
        ]
    );
}

#[test]
fn conflicting_custom_fields_and_core_aliases_fail_without_writes() {
    let dir = temp_dir();
    let server = MockHttp::start(12, |req| fixture(req, false));
    for fields in [
        ["Type=Bug", "Issue Type=Task"],
        ["Story Points=3", "story points=5"],
    ] {
        cli(&dir, &server)
            .args(["i", "u", "LAB-1", "-f", fields[0], "-f", fields[1]])
            .assert()
            .failure()
            .stderr(predicates::str::contains("Duplicate value"));
    }
    assert!(server.requests().is_empty());
}

#[test]
fn canonical_attribute_conflicts_reject_sets_and_clears_before_transition() {
    let dir = temp_dir();
    let server = MockHttp::start(120, |req| fixture(req, false));
    for mode in ["--validate", "--no-validate"] {
        cli(&dir, &server)
            .args([
                "i",
                "u",
                "LAB-1",
                mode,
                "--state",
                "In Progress",
                "-f",
                "customfield_10016=3",
                "-f",
                "Story Points=5",
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains("Duplicate value"));
        for op in [
            json!({"op":"patch_item","item":"LAB-1","attributes":{"Story Points":3,"customfield_10016":null}}),
            json!({"op":"patch_item","item":"LAB-1","attributes":{"Story Points":3,"story points":5}}),
            json!({"op":"create_item","project":"LAB","title":"QA","attributes":{"Story Points":3,"customfield_10016":5}}),
        ] {
            for preview in [true, false] {
                let mut command = cli(&dir, &server);
                command.args(["apply", "-", mode]);
                if preview {
                    command.arg("--dry-run");
                }
                let out = command
                    .write_stdin(json!({"version":3,"operations":[op]}).to_string())
                    .assert()
                    .failure();
                let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
                assert!(
                    report["results"][0]["error"]
                        .as_str()
                        .unwrap()
                        .contains("Duplicate value"),
                    "{report}"
                );
            }
        }
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

#[test]
fn unsupported_assignments_or_fix_versions_never_transition_the_issue() {
    let server = MockHttp::start(95, |r| {
        let mut res = fixture(r, false);
        if r.method == "GET" && r.path().ends_with("/issue/LAB-1") {
            let mut issue: Value = serde_json::from_slice(&res.body).unwrap();
            issue["fields"]["fixVersions"] =
                json!([{"id":"501","name":"Alpha"},{"id":"502","name":"Beta"}]);
            res.body = serde_json::to_vec(&issue).unwrap();
        }
        res
    });
    let dir = temp_dir();
    for preview in [true, false] {
        for (flags, reason) in [
            (
                &["--assignee", "alex", "--assignee", "bob"][..],
                "at most one assignee",
            ),
            (&["--kind", ""], "cannot clear issue type"),
            (&["--milestone", "New"], "multiple fixVersions"),
        ] {
            let mut cmd = cli(&dir, &server);
            cmd.args(["i", "u", "LAB-1", "--state", "In Progress", "--validate"])
                .args(flags);
            if preview {
                cmd.arg("--dry-run");
            }
            cmd.assert()
                .failure()
                .stderr(predicates::str::contains(reason));
        }
        let mut cmd = cli(&dir, &server);
        cmd.args(["apply", "-", "--no-validate"]);
        if preview {
            cmd.arg("--dry-run");
        }
        let out = cmd
            .write_stdin(
                json!({"version":3,"operations":[
                   {"op":"patch_item","item":"LAB-1","title":"unchanged"},
                   {"op":"create_item","title":"Test","project":"LAB","assignees":["alex","bob"]}
                ]})
                .to_string(),
            )
            .assert()
            .failure();
        let result: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(result["results"][0]["index"], 1);
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}
