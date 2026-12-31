//! Linear contracts exercised through the CLI with a local GraphQL endpoint.
mod common;
use common::http::{MockHttp, Request, Response};
use common::{temp_dir, track_in};
use serde_json::{Value, json};
use std::path::Path;

fn cli(dir: &Path, server: &MockHttp) -> assert_cmd::Command {
    let mut cmd = track_in(dir);
    cmd.env("LINEAR_API_URL", server.url())
        .env("LINEAR_TOKEN", "fixture")
        .args(["-b", "linear", "--no-cache", "-o", "jsonl"]);
    cmd
}

fn connection(nodes: Value) -> Value {
    json!({"nodes":nodes,"pageInfo":{"hasNextPage":false,"endCursor":null}})
}

fn fixture(req: &Request) -> Response {
    let body = req.body_json();
    let query = body["query"].as_str().unwrap();
    let team = json!({"id":"team","key":"LAB","name":"Lab Team"});
    let states = json!([
        {"id":"a","name":"Backlog","type":"backlog","position":0},
        {"id":"b","name":"In Progress","type":"started","position":1},
        {"id":"c","name":"Review","type":"started","position":2},
        {"id":"d","name":"Shipped","type":"completed","position":3}
    ]);
    let user = json!({"id":"u","name":"Taylor","displayName":"Taylor"});
    let labels = json!([{"id":"bug","name":"Bug"},{"id":"ui","name":"User Interface"}]);
    let issue = |key: &str, status: usize| {
        json!({
            "id":format!("id-{key}"),"identifier":key,"title":"QA","team":team,
            "state":states[status],"priority":2,"priorityLabel":"High",
            "labels":connection(labels.clone()),"assignee":user,
            "createdAt":"2026-04-01T00:00:00Z","updatedAt":"2026-04-02T00:00:00Z"
        })
    };
    let variables = &body["variables"];
    let data = match query
        .split_whitespace()
        .nth(1)
        .unwrap()
        .split('(')
        .next()
        .unwrap()
    {
        "Team" => json!({"team":team}),
        "Teams" => json!({"teams":connection(json!([team]))}),
        "TeamDetails" => json!({"team":{"key":"LAB","states":connection(states.clone()),
            "members":connection(json!([user])),"projects":connection(json!([])),"labels":connection(labels.clone())}}),
        "TeamConn" => {
            let nodes = if query.contains("connection: states(") {
                states.clone()
            } else if query.contains("connection: members(") {
                json!([user])
            } else {
                json!([])
            };
            json!({"team":{"connection":connection(nodes)}})
        }
        "IssueLabels" => json!({"issueLabels":connection(labels.clone())}),
        "Viewer" => json!({"viewer":user}),
        "Issues" => json!({"issues":connection(json!([]))}),
        "SearchIssues" => json!({"searchIssues":connection(json!([]))}),
        "Issue" => json!({"issue":issue(variables["id"].as_str().unwrap(),0)}),
        "IssueCreate" | "IssueUpdate" => {
            let op = if query.contains("IssueCreate(") {
                "issueCreate"
            } else {
                "issueUpdate"
            };
            let status = states
                .as_array()
                .unwrap()
                .iter()
                .position(|s| s["id"] == variables["input"]["stateId"])
                .unwrap_or(0);
            let mut written = issue("LAB-1", status);
            if variables["input"]["priority"] == 0 {
                written["priority"] = json!(0);
                written["priorityLabel"] = json!("No priority");
            }
            json!({(op):{"success":true,"issue":written}})
        }
        "IssueRelationCreate" => json!({"issueRelationCreate":{"success":true,"issueRelation":{
            "id":"link","type":"blocks","issue":issue("LAB-1",0),"relatedIssue":issue("LAB-2",0)
        }}}),
        _ => return Response::not_found(),
    };
    Response::ok(json!({"data":data}).to_string())
}

fn mutation_variables(server: &MockHttp) -> Vec<Value> {
    server
        .requests()
        .iter()
        .map(Request::body_json)
        .filter(|r| {
            r["query"]
                .as_str()
                .unwrap()
                .trim_start()
                .starts_with("mutation")
        })
        .map(|r| r["variables"].clone())
        .collect()
}

fn mutations(server: &MockHttp) -> Vec<Value> {
    mutation_variables(server)
        .into_iter()
        .map(|v| v["input"].clone())
        .collect()
}

#[test]
fn spaced_query_filters_do_not_become_full_text() {
    let dir = temp_dir();
    let server = MockHttp::start(12, fixture);
    for q in [
        r#"project: LAB priority: {No priority} state: "In Progress" #Unresolved"#,
        "team:LAB priority:'No priority' status:{In Progress} #Open",
    ] {
        cli(&dir, &server).args(["i", "s", q]).assert().success();
    }
    let searches: Vec<_> = server
        .requests()
        .iter()
        .map(Request::body_json)
        .filter(|r| r["variables"].get("filter").is_some())
        .collect();
    assert_eq!(searches.len(), 2);
    for r in searches {
        assert!(r["query"].as_str().unwrap().contains("query Issues("));
        assert_eq!(
            r["variables"]["filter"],
            json!({"and":[
                {"team":{"id":{"eq":"team"}}},{"state":{"name":{"eqIgnoreCase":"In Progress"}}},
                {"state":{"type":{"nin":["completed","canceled"]}}},{"priority":{"eq":0}}
            ]})
        );
    }
}

#[test]
fn mixed_text_labels_and_assignee_keep_only_the_text_as_search_term() {
    let dir = temp_dir();
    let server = MockHttp::start(12, fixture);
    cli(&dir, &server)
        .args([
            "i",
            "s",
            r#"team: {Lab Team} tag: "User Interface" label:Bug assignee: me "search phrase""#,
        ])
        .assert()
        .success();
    let req = server.requests().last().unwrap().body_json();
    assert_eq!(req["variables"]["term"], "search phrase");
    assert_eq!(
        req["variables"]["filter"],
        json!({"and":[
            {"team":{"id":{"eq":"team"}}},{"labels":{"name":{"eqIgnoreCase":"User Interface"}}},
            {"labels":{"name":{"eqIgnoreCase":"Bug"}}},{"assignee":{"id":{"eq":"u"}}}
        ]})
    );
}

#[test]
fn legacy_fields_and_aliases_use_typed_create_and_update_inputs() {
    let dir = temp_dir();
    let server = MockHttp::start(65, fixture);
    for (cmd, status, labels) in [
        (
            &["new", "-p", "LAB", "-s", "QA"][..],
            "Stage=Develop",
            "Tags=Bug, User Interface",
        ),
        (
            &["u", "LAB-1"],
            "State=Started",
            "Labels=Bug, User Interface",
        ),
        (
            &["u", "LAB-1"],
            "Status=In Progress",
            "Tag=Bug, User Interface",
        ),
    ] {
        cli(&dir, &server)
            .arg("i")
            .args(cmd)
            .args([
                "--validate",
                "-f",
                status,
                "-f",
                labels,
                "-f",
                "Priority=2",
                "-f",
                "Assignee=Taylor",
            ])
            .assert()
            .success()
            .stderr("");
    }
    let writes = mutations(&server);
    assert_eq!(writes.len(), 3);
    for input in writes {
        assert_eq!(input["stateId"], "b");
        assert_eq!(input["labelIds"], json!(["bug", "ui"]));
        assert_eq!(input["assigneeId"], "u");
        assert_eq!(input["priority"], 2);
    }
}

#[test]
fn invalid_label_cannot_leave_a_successful_status_change() {
    let dir = temp_dir();
    let server = MockHttp::start(20, fixture);
    cli(&dir, &server)
        .args([
            "i",
            "u",
            "LAB-1",
            "--state",
            "In Progress",
            "--tag",
            "Missing",
        ])
        .assert()
        .code(5);
    assert!(mutations(&server).is_empty());
    cli(&dir, &server)
        .args(["i", "u", "LAB-1", "--state", "Review", "--title", "QA"])
        .assert()
        .success();
    assert_eq!(mutations(&server), [json!({"title":"QA","stateId":"c"})]);
}

#[test]
fn state_shortcuts_accept_the_status_field_and_resolve_team_aliases() {
    let dir = temp_dir();
    let server = MockHttp::start(30, fixture);
    for (verb, state) in [("start", "progress"), ("done", "closed")] {
        cli(&dir, &server)
            .args(["i", verb, "LAB-1", "--field", "Status", "--state", state])
            .assert()
            .success()
            .stderr("");
    }
    assert_eq!(
        mutations(&server),
        [json!({"stateId":"b"}), json!({"stateId":"d"})]
    );
}

#[test]
fn strict_dry_run_checks_priority_aliases_assignment_and_unsupported_fields() {
    let dir = temp_dir();
    let server = MockHttp::start(65, fixture);
    for priority in ["0", "1", "2", "3", "4", "normal", "none"] {
        cli(&dir, &server)
            .args([
                "i",
                "u",
                "LAB-1",
                "--validate",
                "--dry-run",
                "--priority",
                priority,
            ])
            .assert()
            .success();
    }
    for args in [
        ["--priority", "5"],
        ["--assignee", "missing"],
        ["-f", "Label=missing"],
        ["--kind", "Bug"],
        ["--state", "missing"],
    ] {
        cli(&dir, &server)
            .args([
                "i",
                "new",
                "-p",
                "LAB",
                "-s",
                "QA",
                "--validate",
                "--dry-run",
            ])
            .args(args)
            .assert()
            .code(5);
    }
    assert!(mutations(&server).is_empty());
}

#[test]
fn field_clears_and_conflicting_writes() {
    let dir = temp_dir();
    let server = MockHttp::start(18, fixture);
    cli(&dir, &server)
        .args([
            "i",
            "u",
            "LAB-1",
            "-f",
            "Tags=",
            "-f",
            "Assignee=",
            "-f",
            "Priority=",
        ])
        .assert()
        .success()
        .stderr("");
    for args in [
        ["-f", "State=Review", "--state", "progress"],
        ["--tag", "Bug", "-f", "Label=Bug"],
        ["-f", "Assignee=u", "--assignee", "Taylor"],
    ] {
        cli(&dir, &server)
            .args(["i", "u", "LAB-1"])
            .args(args)
            .assert()
            .failure();
    }
    assert_eq!(
        mutations(&server),
        [json!({"priority":0,"labelIds":[],"assigneeId":null})]
    );
}

#[test]
fn labels_in_team_schema_have_the_v2_display_names() {
    let dir = temp_dir();
    let server = MockHttp::start(5, fixture);
    let out = cli(&dir, &server)
        .args(["p", "f", "LAB"])
        .assert()
        .success();
    let schema: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let labels = schema["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Labels")
        .unwrap();
    assert_eq!(labels["allowed_values"], json!(["Bug", "User Interface"]));
}

fn check_link(
    name: Option<&str>,
    canonical: &str,
    native: &str,
    from: &str,
    to: &str,
    config: Option<&str>,
) {
    check_link_write(
        name,
        canonical,
        config,
        json!({"input":{
          "issueId":format!("id-{from}"), "relatedIssueId":format!("id-{to}"), "type":native
        }}),
    );
}

fn check_link_write(name: Option<&str>, canonical: &str, config: Option<&str>, expected: Value) {
    for path in ["direct", "apply", "dry-run"] {
        let dir = temp_dir();
        let server = MockHttp::start(6, fixture);
        let mut command = cli(&dir, &server);
        if let Some(config) = config {
            let file = dir.join("linear.toml");
            std::fs::write(&file, config).unwrap();
            command.arg("--config").arg(file);
        }
        if path == "direct" {
            command.args(["issue", "link", "LAB-1", "LAB-2"]);
            if let Some(name) = name {
                command.args(["-t", name]);
            }
        } else {
            let mut op = json!({"op":"link", "from":"LAB-1", "to":"LAB-2"});
            if let Some(name) = name {
                op["kind"] = json!(name);
            }
            command
                .args(["apply", "-"])
                .write_stdin(json!({"version":3, "operations":[op]}).to_string());
            if path == "dry-run" {
                command.arg("--dry-run");
            }
        }
        let output = command.assert().success();
        let result: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        if path == "direct" {
            assert_eq!(result["kind"], canonical);
        } else if path == "dry-run" {
            assert_eq!(result["results"][0]["status"], "planned");
            assert!(mutations(&server).is_empty());
            continue;
        } else {
            assert_eq!(result["results"][0]["status"], "linked");
        }
        assert_eq!(
            mutation_variables(&server),
            std::slice::from_ref(&expected),
            "{path} with {name:?}"
        );
    }
}

#[test]
fn dependency_aliases_preserve_v2_direction() {
    for name in ["depends", "depend", "dep", " DePeNdS "] {
        check_link(Some(name), "blocked_by", "blocks", "LAB-2", "LAB-1", None);
    }
}

#[test]
fn required_alias_preserves_v2_direction() {
    for name in ["required", " ReQuIrEd ", "required-for"] {
        check_link(Some(name), "blocks", "blocks", "LAB-1", "LAB-2", None);
    }
}

#[test]
fn canonical_custom_and_omitted_kinds_agree_across_entry_points() {
    check_link(Some("blocks"), "blocks", "blocks", "LAB-1", "LAB-2", None);
    check_link(
        Some("blocked_by"),
        "blocked_by",
        "blocks",
        "LAB-2",
        "LAB-1",
        None,
    );
    check_link(
        Some("similar"),
        "similar",
        "similar",
        "LAB-1",
        "LAB-2",
        None,
    );
    check_link(None, "relates_to", "related", "LAB-1", "LAB-2", None);
}

#[test]
fn legacy_duplicate_aliases_preserve_endpoint_order() {
    check_link(
        Some("duplicate"),
        "duplicates",
        "duplicate",
        "LAB-1",
        "LAB-2",
        None,
    );
    check_link(
        Some("duplicated-by"),
        "duplicated_by",
        "duplicate",
        "LAB-2",
        "LAB-1",
        None,
    );
}

#[test]
fn hierarchy_aliases_update_the_correct_child() {
    for (name, canonical, child, parent) in [
        ("subtask-of", "child_of", "id-LAB-1", "id-LAB-2"),
        ("parent-of", "parent_of", "id-LAB-2", "id-LAB-1"),
    ] {
        check_link_write(
            Some(name),
            canonical,
            None,
            json!({"id": child, "input":{"parentId":parent}}),
        );
    }
}

#[test]
fn legacy_link_mappings_apply_to_the_correct_direction() {
    let config = r#"[linear.link_mappings]
depends = "related"
required = "duplicate"
blocks = "blocks"
design-related = "similar"
"#;
    check_link(
        Some("depends"),
        "blocked_by",
        "related",
        "LAB-2",
        "LAB-1",
        Some(config),
    );
    check_link(
        Some("design-related"),
        "design-related",
        "similar",
        "LAB-1",
        "LAB-2",
        Some(config),
    );
    // A canonical override takes precedence over the alias.
    check_link(
        Some("required"),
        "blocks",
        "blocks",
        "LAB-1",
        "LAB-2",
        Some(config),
    );
}

#[test]
fn stale_version_prevents_both_the_status_and_the_field_mutation() {
    let dir = temp_dir();
    let server = MockHttp::start(12, fixture);
    cli(&dir, &server)
        .args([
            "i",
            "u",
            "LAB-1",
            "--state",
            "Review",
            "--title",
            "New title",
            "--expected-version",
            "2026-04-01T00:00:00+00:00",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("conflict"));
    assert!(mutations(&server).is_empty());

    let server = MockHttp::start(12, fixture);
    let output = cli(&dir, &server)
        .args(["apply", "-"])
        .write_stdin(
            json!({
                "version":3, "operations":[{
                    "op":"patch_item", "item":"LAB-1", "title":"New title",
                    "expected_version":"2026-04-01T00:00:00+00:00"
                }]
            })
            .to_string(),
        )
        .assert()
        .code(5)
        .get_output()
        .clone();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["results"][0]["error_code"], "conflict");
    assert!(report["results"][0]["error"].is_string());
    assert!(output.stderr.is_empty());
    assert!(mutations(&server).is_empty());
}

#[test]
fn issue_and_comment_limits_span_connections_without_skipping_the_tail() {
    let dir = temp_dir();
    let server = MockHttp::start(10, |req| {
        let body = req.body_json();
        let q = body["query"].as_str().unwrap();
        let comments = q.contains("query IssueComments(");
        if !comments && !q.contains("query Issues(") {
            return fixture(req);
        }
        let offset = match body["variables"]["after"].as_str() {
            Some("initial") => 0,
            Some("next") => 100,
            other => panic!("unexpected cursor {other:?}"),
        };
        let first = body["variables"]["first"].as_u64().unwrap();
        assert_eq!(first, if offset == 0 { 100 } else { 5 });
        let nodes = (offset..offset + first)
            .map(|i| {
                if comments {
                    json!({"id":i.to_string(),"body":"plain","createdAt":"2026-01-01T00:00:00Z"})
                } else {
                    json!({"id":i.to_string(),"identifier":format!("LAB-{i}"),"title":"Test",
                    "createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z",
                    "team":{"id":"team","key":"LAB","name":"Lab"},"labels":connection(json!([]))})
                }
            })
            .collect::<Vec<_>>();
        let page = json!({"nodes":nodes,"pageInfo":{"hasNextPage":true,"endCursor":if offset==0 {"next"} else {"tail"}}});
        let data = if comments {
            json!({"issue":{"comments":page}})
        } else {
            json!({"issues":page})
        };
        Response::ok(json!({"data":data}).to_string())
    });
    for command in [["s", "team:LAB"], ["comments", "LAB-1"]] {
        let out = cli(&dir, &server)
            .arg("i")
            .args(command)
            .args(["--limit", "105", "--cursor", "initial"])
            .assert()
            .success();
        let rows = common::parse_jsonl_bytes(&out.get_output().stdout);
        assert_eq!(rows.len(), 105);
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row["id"], index.to_string());
        }
    }
}

#[test]
fn repeated_graphql_cursor_fails_instead_of_replaying_the_page() {
    let dir = temp_dir();
    let server = MockHttp::start(4, |req| {
        if req.body_json()["query"]
            .as_str()
            .unwrap()
            .contains("query Issues(")
        {
            return Response::ok(
                json!({"data":{"issues":{"nodes":[],"pageInfo":{
                    "hasNextPage":true,"endCursor":"repeated"
                }}}})
                .to_string(),
            );
        }
        fixture(req)
    });
    cli(&dir, &server)
        .args([
            "i", "s", "team:LAB", "--limit", "105", "--cursor", "repeated",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("pagination_stalled"));
}

#[test]
fn typed_writes_reject_unsupported_kinds_before_any_mutation() {
    let dir = temp_dir();
    let server = MockHttp::start(45, fixture);
    for args in [
        &[
            "i",
            "create",
            "--json",
            r#"{"project_key":"LAB","title":"QA","kind":"Bug"}"#,
        ][..],
        &[
            "i",
            "update",
            "LAB-1",
            "--json",
            r#"{"title":"QA","kind":"Bug"}"#,
        ],
    ] {
        cli(&dir, &server).args(args).assert().code(5);
    }
    assert!(mutations(&server).is_empty());
}

#[test]
fn plan_rejects_late_unsupported_kinds_before_the_first_operation() {
    let dir = temp_dir();
    let server = MockHttp::start(45, fixture);
    for unsupported in [
        json!({"op":"create_item","project":"LAB","title":"QA","kind":"Bug"}),
        json!({"op":"patch_item","item":"LAB-1","kind":null}),
    ] {
        for flag in ["--dry-run", "--no-validate"] {
            let out = cli(&dir, &server)
                .args(["apply", "-", flag])
                .write_stdin(
                    json!({"version":3,"operations":[
                        {"op":"patch_item","item":"LAB-1","title":"change"},unsupported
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
                    .contains("issue types")
            );
        }
    }
    assert!(server.requests().is_empty());
}

#[test]
fn priority_alias_is_normalized_before_validation_in_json_and_plans() {
    let dir = temp_dir();
    let server = MockHttp::start(55, fixture);
    let plan = json!({"version":3,"operations":[
        {"op":"create_item","project":"LAB","title":"QA","priority":"2"},
        {"op":"patch_item","item":"LAB-1","priority":"2"}
    ]})
    .to_string();
    cli(&dir, &server)
        .args(["apply", "-", "--validate", "--dry-run"])
        .write_stdin(plan.clone())
        .assert()
        .success();
    assert!(mutations(&server).is_empty());
    cli(&dir, &server)
        .args(["apply", "-", "--validate"])
        .write_stdin(plan)
        .assert()
        .success();
    cli(&dir, &server)
        .args(["i", "u", "LAB-1", "--json", r#"{"priority":"2"}"#])
        .assert()
        .success()
        .stderr("");
    let inputs = mutations(&server);
    assert_eq!(inputs.len(), 3);
    for input in inputs {
        assert_eq!(input["priority"], 2);
    }
}

#[test]
fn milestone_and_project_attribute_cannot_compete_for_one_native_field() {
    let server = MockHttp::start(30, fixture);
    let dir = temp_dir();
    for preview in [true, false] {
        let mut cmd = cli(&dir, &server);
        cmd.args(["i", "u", "LAB-1", "--milestone", "Alpha", "-f", "Project="]);
        if preview {
            cmd.arg("--dry-run");
        }
        cmd.assert()
            .failure()
            .stderr(predicates::str::contains("Project"));
        for op in [
            json!({"op":"create_item","project":"LAB","title":"QA","milestone":"Alpha","attributes":{"Project":"Beta"}}),
            json!({"op":"patch_item","item":"LAB-1","milestone":null,"attributes":{"project":"Beta"}}),
        ] {
            let mut cmd = cli(&dir, &server);
            cmd.args(["apply", "-", "--no-validate"]);
            if preview {
                cmd.arg("--dry-run");
            }
            let out = cmd
                .write_stdin(
                    json!({"version":3,"operations":[
                        {"op":"patch_item","item":"LAB-1","title":"unchanged"},op
                    ]})
                    .to_string(),
                )
                .assert()
                .failure();
            let result: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
            assert_eq!(result["results"][0]["index"], 1);
            assert!(
                result["results"][0]["error"]
                    .as_str()
                    .unwrap()
                    .contains("Project")
            );
        }
    }
    assert!(mutations(&server).is_empty());
}
