//! GitLab CLI regressions exercised against an isolated REST / GraphQL server.
mod common;

use common::http::{MockHttp, Request, Response};
use common::{temp_dir, track_in};
use serde_json::{Value, json};
use std::path::Path;

fn gitlab(dir: &Path, server: &MockHttp) -> assert_cmd::Command {
    let mut cmd = track_in(dir);
    cmd.env("GITLAB_URL", format!("{}/api/v4", server.url()))
        .env("GITLAB_PROJECT_ID", "1")
        .env("GITLAB_TOKEN", "fixture")
        .args(["-b", "gitlab", "-o", "jsonl", "--no-cache"]);
    cmd
}

fn ok(value: Value) -> Response {
    Response::ok(value.to_string())
}

fn issue(iid: u64) -> Value {
    json!({
        "id":1000+iid, "iid":iid,"project_id":1,"title":"Example","state":"opened",
        "created_at":"2025-01-01T00:00:00Z","updated_at":"2025-01-02T00:00:00Z"
    })
}

fn fixture(req: &Request) -> Response {
    if req.path().ends_with("/users") || req.path().ends_with("/members/all") {
        return ok(json!([{"username":"alex","name":"Alex","id":85}]));
    }
    if req.path().ends_with("/milestones") || req.path().ends_with("/labels") {
        return ok(json!([]));
    }
    ok(issue(42))
}

#[test]
fn gitlab_native_search_preserves_tokens_and_repeated_url_parameters() {
    let dir = temp_dir();
    let server = MockHttp::start(10, |_| ok(json!([])));
    for query in [
        "project:1 #OpEnEd label:bug label:todo #Case",
        "search=one&search=&search=two%20words&sort=asc&sort=&assignee_username=alex&assignee_username[]=",
    ] {
        gitlab(&dir, &server)
            .args(["i", "s", query])
            .assert()
            .success();
    }
    gitlab(&dir, &server)
        .args(["i", "s", "state=closed&custom_filter=ignored"])
        .assert()
        .success()
        .stderr(predicates::str::contains(
            "unsupported filter 'custom_filter'",
        ));
    let reqs = server.requests();
    let q = reqs[0].query().unwrap();
    assert!(
        q.contains("state=opened") && q.contains("labels=bug%2Ctodo"),
        "{q}"
    );
    assert_eq!(reqs[0].query_param("search"), Some("%23Case"));
    let q = reqs
        .iter()
        .find(|r| r.query_param("sort") == Some("asc"))
        .unwrap();
    assert_eq!(q.query_param("search"), Some("one%20two%20words"));
    assert!(q.query().unwrap().contains("assignee_username[]=alex"));
    assert!(reqs.iter().all(|r| !r.target.contains("custom_filter")));
}

#[test]
fn gitlab_extra_fields_survive_get_and_search_without_transport_noise() {
    let dir = temp_dir();
    let server = MockHttp::start(5, |req| {
        let mut item = issue(42);
        item.as_object_mut().unwrap().extend(
            json!({
                "severity":"high","issue_type":"task","has_tasks":true,"lock_version":4,
                "closed_by":{"username":"alex","id":85,"name":"Alex"},
                "iteration":{"title":"Sprint","id":33},"category":{"name":"backend"},
                "regions":["eu","us"],"missing":null,"_links":{"self":"noise"},"upvotes":55,
                "time_stats":{"time_estimate":3600}
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        if req.path().ends_with("/issues") {
            ok(json!([item]))
        } else {
            ok(item)
        }
    });
    for args in [["i", "get", "#42"], ["i", "s", "state=all"]] {
        let output = gitlab(&dir, &server).args(args).assert().success();
        let item: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        let a = &item["attributes"];
        assert_eq!(item["kind"], "task");
        assert_eq!(a["issue_type"]["value"], "task");
        assert_eq!(a["severity"]["value"], "high");
        assert_eq!(a["has_tasks"]["value"], true);
        assert_eq!(a["lock_version"]["value"], 4);
        assert_eq!(a["closed_by"]["value"]["handle"], "alex");
        assert_eq!(a["iteration"]["value"], json!({"title":"Sprint","id":33}));
        assert_eq!(a["category"]["value"], "backend");
        assert_eq!(a["regions"]["value"], json!(["eu", "us"]));
        assert_eq!(a["Time Stats"]["value"]["time_estimate"], 3600);
        for noise in ["missing", "_links", "upvotes"] {
            assert!(a.get(noise).is_none());
        }
    }
}

#[test]
fn gitlab_field_aliases_flow_through_validation_and_the_same_put() {
    let dir = temp_dir();
    let server = MockHttp::start(35, fixture);
    let out = gitlab(&dir, &server)
        .args(["p", "f", "1"])
        .assert()
        .success();
    let schema: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    for name in ["Assignee", "Labels", "Milestone"] {
        assert!(
            schema["fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["name"] == name)
        );
    }
    gitlab(&dir, &server)
        .args([
            "i",
            "c",
            "-p",
            "1",
            "-s",
            "A",
            "-f",
            "State=opened",
            "-f",
            "Assignee=@alex",
            "--validate",
        ])
        .assert()
        .success();
    gitlab(&dir, &server)
        .args([
            "i",
            "u",
            "42",
            "-f",
            "Status=done",
            "-s",
            "B",
            "-f",
            "Assignee=alex",
            "--validate",
            "--expected-version",
            "2025-01-02T00:00:00+00:00",
        ])
        .assert()
        .success();
    gitlab(&dir, &server)
        .args([
            "i",
            "u",
            "42",
            "-f",
            "Stage=develop",
            "-f",
            "Assignee=@0",
            "--validate",
        ])
        .assert()
        .success();
    gitlab(&dir, &server)
        .args(["i", "done", "42", "--field", "Status"])
        .assert()
        .success();
    gitlab(&dir, &server)
        .args(["i", "start", "42", "--field", "State"])
        .assert()
        .success();
    let bodies: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(Request::body_json)
        .collect();
    assert_eq!(
        bodies,
        [
            json!({"title":"A","assignee_ids":[85]}),
            json!({"title":"B","state_event":"close","assignee_ids":[85]}),
            json!({"state_event":"reopen","assignee_ids":[]}),
            json!({"state_event":"close"}),
            json!({"state_event":"reopen"}),
        ]
    );
}

#[test]
fn gitlab_rejected_edits_leave_the_status_unchanged() {
    let dir = temp_dir();
    let server = MockHttp::start(35, fixture);
    for flags in [
        vec!["--milestone", "missing"],
        vec!["--parent", "#42"],
        vec!["--label", "bad,label"],
        vec!["--expected-version", "stale", "-s", "Edit"],
        vec!["--kind", "task", "--dry-run"],
        vec!["--priority", "high", "--dry-run"],
        vec!["-f", "Assignee=missing", "--dry-run", "--validate"],
        vec!["-f", "Stage=develop"],
    ] {
        gitlab(&dir, &server)
            .args(["i", "u", "42", "--state", "Closed"])
            .args(flags)
            .assert()
            .failure();
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

fn hierarchy(parent: bool) -> Response {
    let widget = if parent {
        json!({"parent":{"id":"gid://gitlab/Issue/1007","iid":"7"}})
    } else {
        json!({"children":{"nodes":[{"id":"gid://gitlab/WorkItem/1042","iid":"42"}]}})
    };
    ok(json!({"data":{"workItem":{"widgets":[widget]}}}))
}

fn linked() -> Response {
    ok(json!({"data":{"workItemUpdate":{"workItem":{"id":"gid://gitlab/Issue/1042"},"errors":[]}}}))
}

#[test]
fn gitlab_unlink_checks_the_edge_and_detaches_the_child_from_either_end() {
    let dir = temp_dir();
    let server = MockHttp::start(30, |req| match req.path() {
        "/api/graphql" => {
            let q = req.body_json()["query"].as_str().unwrap().to_owned();
            if q.starts_with("mutation") {
                assert!(
                    q.contains("Issue/1042\"") && q.contains("parentId: null"),
                    "{q}"
                );
                linked()
            } else {
                hierarchy(q.contains("Issue/1042"))
            }
        }
        "/api/v4/projects/1/issues/7" => ok(issue(7)),
        _ => fixture(req),
    });
    for (from, id) in [
        ("#42", "hierarchy:child_of:7"),
        ("#7", "hierarchy:parent_of:42"),
    ] {
        gitlab(&dir, &server)
            .args(["i", "unlink", from, id])
            .assert()
            .success();
    }
    gitlab(&dir, &server)
        .args(["i", "unlink", "7", "hierarchy:parent_of:99"])
        .assert()
        .failure();
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.method == "POST" && r.body_text().contains("mutation"))
            .count(),
        2
    );
}

#[test]
fn gitlab_explicit_project_scopes_labels_members_milestones_and_parent_ids() {
    let dir = temp_dir();
    let server = MockHttp::start(25, |req| match req.path() {
        "/api/v4/projects/2/issues/7" => {
            ok(json!({"id":2007,"iid":7,"project_id":2,"title":"Parent","state":"opened"}))
        }
        "/api/v4/projects/2/milestones" => ok(json!([{"id":210,"iid":10,"title":"Release"}])),
        "/api/v4/projects/2/issues" => {
            let body = req.body_json();
            assert_eq!(body["assignee_ids"], json!([85]));
            assert_eq!(body["milestone_id"], 210);
            assert_eq!(body["issue_type"], "task");
            let mut child = issue(42);
            child["project_id"] = json!(2);
            ok(child)
        }
        "/api/graphql" => {
            assert!(
                req.body_json()["query"]
                    .as_str()
                    .unwrap()
                    .contains("Issue/2007")
            );
            linked()
        }
        _ => fixture(req),
    });
    gitlab(&dir, &server)
        .args(["t", "ls", "-p", "2"])
        .assert()
        .success();
    gitlab(&dir, &server)
        .args([
            "i",
            "c",
            "-p",
            "2",
            "-s",
            "Test",
            "--parent",
            "#7",
            "--milestone",
            "Release",
            "--assignee",
            "alex",
        ])
        .assert()
        .success();
    let paths = server.targets();
    assert!(
        paths
            .iter()
            .any(|p| p.starts_with("/api/v4/projects/2/labels"))
    );
    assert!(
        paths.iter().all(|p| !p.starts_with("/api/v4/projects/1/")),
        "{paths:?}"
    );
}

#[test]
fn gitlab_link_mappings_honor_legacy_keys_and_prefer_canonical_keys() {
    let dir = temp_dir();
    let server = MockHttp::start(10, |_| ok(json!({})));
    let path = dir.join("links.toml");
    std::fs::write(
        &path,
        r#"[gitlab.link_mappings]
depends = "is_blocked_by"
required = "blocks"
relates = "blocks"
relates_to = "is_blocked_by"
duplicated-by = "blocks"
"#,
    )
    .unwrap();
    for name in ["depends", "required", "relates", "duplicated-by"] {
        gitlab(&dir, &server)
            .arg("--config")
            .arg(&path)
            .args(["i", "link", "1", "2", "-t", name])
            .assert()
            .success();
    }
    let kinds: Vec<_> = server
        .requests()
        .iter()
        .map(|r| r.body_json()["link_type"].clone())
        .collect();
    assert_eq!(
        kinds,
        ["is_blocked_by", "blocks", "is_blocked_by", "blocks"]
    );
}

#[test]
fn gitlab_resume_checks_the_saved_task_before_retrying_parent_or_close() {
    let dir = temp_dir();
    let journal = dir.join("resume.json");
    let path = journal.clone();
    let mut closed = false;
    let server = MockHttp::start(50, move |req| {
        if req.path() == "/api/v4/projects/1/issues/7" {
            return ok(issue(7));
        }
        if req.path() == "/api/graphql" {
            if req.body_text().contains("mutation") {
                let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                assert_eq!(saved["pending_create"], json!([0, "#42"]));
                // GitLab applied the change, but the response omitted confirmation.
                return ok(json!({"data":{"workItemUpdate":null}}));
            }
            return hierarchy(true);
        }
        if req.method == "PUT" {
            assert_eq!(req.body_json()["state_event"], "close");
            closed = true;
            return Response::status(422, r#"{"message":"ambiguous close"}"#);
        }
        if closed && req.path().ends_with("/issues/42") {
            let mut item = issue(42);
            item["state"] = json!("closed");
            return ok(item);
        }
        fixture(req)
    });
    let plan = json!({"version":3,"operations":[{"op":"create_item","project":"1","title":"Example","status":"closed","parent_key":"#7"}]});
    for code in [6, 6, 0, 0] {
        let output = gitlab(&dir, &server)
            .args(["apply", "-", "--resume"])
            .arg(&journal)
            .write_stdin(plan.to_string())
            .assert()
            .code(code);
        let result: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(result["results"][0]["key"], "#42");
    }
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| {
            r.method != "GET" && (r.path() != "/api/graphql" || r.body_text().contains("mutation"))
        })
        .map(|r| format!("{} {}", r.method, r.path()))
        .collect();
    assert_eq!(
        writes,
        [
            "POST /api/v4/projects/1/issues",
            "POST /api/graphql",
            "PUT /api/v4/projects/1/issues/42"
        ]
    );
}

#[test]
fn gitlab_templates_restore_v2_filters_without_shadowing_workflow_packs() {
    let dir = temp_dir();
    let server = MockHttp::start(30, |_| ok(json!([])));
    for (name, filter) in [
        ("recent", "order_by=updated_at&sort=desc"),
        ("high_priority", "labels=priority%3A%3Ahigh"),
        ("no_assignee", "assignee_id=None"),
        ("bugs", "labels=bug"),
        ("my_issues", "scope=assigned_to_me"),
    ] {
        gitlab(&dir, &server)
            .args(["i", "s", "-T", name, "-p", "1"])
            .assert()
            .success();
        let last = server.targets().pop().unwrap();
        assert!(
            last.contains(filter)
                && last.contains("state=opened")
                && !last.contains("updated_after="),
            "{last}"
        );
    }
    gitlab(&dir, &server)
        .args(["i", "s", "state=opened&assignee_id=None"])
        .assert()
        .success();
    assert!(
        server
            .targets()
            .last()
            .unwrap()
            .contains("assignee_id=None")
    );
    let cfg = dir.join("pack.toml");
    std::fs::write(
        &cfg,
        r#"backend="gitlab"
[workflow_pack]
name="Test"
[[workflow_pack.queries]]
name="recent"
description="Only closed issues"
query="state=closed"
"#,
    )
    .unwrap();
    gitlab(&dir, &server)
        .arg("--config")
        .arg(&cfg)
        .args(["i", "s", "-T", "recent"])
        .assert()
        .success();
    assert!(server.targets().last().unwrap().contains("state=closed"));
    let count = server.requests().len();
    for cmd in [vec!["workflow", "list"], vec!["prime", "-p", "1"]] {
        let output = gitlab(&dir, &server).args(cmd).assert().success();
        let text = String::from_utf8_lossy(&output.get_output().stdout);
        assert!(
            text.contains("priority::high") && text.contains("no_assignee"),
            "{text}"
        );
    }
    assert_eq!(server.requests().len(), count);
}

#[test]
fn read_only_core_fields_cannot_partially_apply_a_plan() {
    let dir = temp_dir();
    let server = MockHttp::start(5, fixture);
    for (field, value) in [("kind", json!("Task")), ("priority", Value::Null)] {
        for args in [
            &["apply", "-", "--dry-run"][..],
            &["apply", "-", "--no-validate"],
        ] {
            let out = gitlab(&dir, &server)
                .args(args)
                .write_stdin(
                    json!({"version":3,"operations":[
                        {"op":"patch_item","item":"42","title":"do not send"},
                        {"op":"patch_item","item":"42", (field):value}
                    ]})
                    .to_string(),
                )
                .assert()
                .failure();
            let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
            assert_eq!(report["results"][0]["index"], 1);
            assert!(
                report["results"][0]["error"]
                    .as_str()
                    .unwrap()
                    .contains("cannot write")
            );
        }
    }
    assert!(server.requests().is_empty());
}

#[test]
fn gitlab_native_query_warns_once_across_pages() {
    let dir = temp_dir();
    let server = MockHttp::start(2, |req| {
        let issues = match req.query_param("page") {
            Some("1") => (1..=100).map(issue).collect(),
            Some("2") => vec![issue(101)],
            other => panic!("unexpected page {other:?}"),
        };
        ok(Value::Array(issues))
    });
    let output = gitlab(&dir, &server)
        .args(["i", "s", "--all", "state=opened&unknown=ignored"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert_eq!(
        stderr.matches("unsupported filter 'unknown'").count(),
        1,
        "{stderr}"
    );
    assert_eq!(common::parse_jsonl_stdout(output.get_output()).len(), 101);
    assert_eq!(server.requests().len(), 2);
    for req in server.requests() {
        assert_eq!(req.query_param("state"), Some("opened"));
        assert_eq!(req.query_param("unknown"), None);
    }
}

#[test]
fn gitlab_rejects_explicit_unsupported_filters_before_search() {
    let dir = temp_dir();
    let server = MockHttp::start(4, |_| ok(json!([])));
    std::fs::write(
        dir.join(".track.toml"),
        r#"[workflow_pack]
name = "Explicit predicates"

[[workflow_pack.queries]]
name = "bugs"
description = "A real issue kind, not a label"
filter = { kinds_in = ["Bug"] }

[[workflow_pack.queries]]
name = "ordered"
description = "Order by priority"
filter = { sort = "priority_desc" }
"#,
    )
    .unwrap();
    for (args, reason) in [
        (&["-T", "bugs"][..], "kind/type filtering"),
        (&["title", "--text", "different"], "conflicting --text"),
        (&["-T", "ordered"], "priority sorting"),
        (
            &["-T", "high_priority", "--priority", "high"],
            "priority filtering",
        ),
    ] {
        let output = gitlab(&dir, &server)
            .args(["i", "s"])
            .args(args)
            .assert()
            .failure();
        assert!(
            String::from_utf8_lossy(&output.get_output().stderr).contains(reason),
            "{output:?}"
        );
    }
    assert!(server.requests().is_empty());
}
