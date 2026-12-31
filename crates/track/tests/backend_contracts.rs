//! Exercise the same operations through both parsers, the real adapters and
//! the JSONL presenter. Each path gets an independent copy of the same issue.
mod common;
#[path = "common/provider_wire.rs"]
mod wire;

use common::{parse_json_bytes, temp_dir};
use serde_json::{Value, json};
use wire::{Provider, Provider::*};

#[derive(Clone, Copy, Debug)]
enum Step {
    Create,
    Rename,
    Clear,
    Complete,
    Comment,
    Link,
}
use Step::*;

const STEPS: [Step; 6] = [Create, Rename, Clear, Complete, Comment, Link];

impl Step {
    fn inputs(self, backend: Provider) -> (Vec<&'static str>, Value, &'static str) {
        let (project, key, other, kind) = backend.scope();
        match self {
            Create => (
                vec!["new", "-p", project, "-s", "First", "-d", "Details"],
                json!({"op":"create_item","project":project,"title":"First","body":"Details"}),
                "created",
            ),
            Rename => (
                vec!["u", key, "-s", "Second"],
                json!({"op":"patch_item","item":key,"title":"Second"}),
                "updated",
            ),
            Clear => (
                vec!["u", key, "--body", ""],
                json!({"op":"patch_item","item":key,"body":null}),
                "updated",
            ),
            Complete => (
                vec!["done", key],
                json!({"op":"transition_item","item":key,"target":{"stage":"done"}}),
                "transitioned",
            ),
            Comment => (
                vec!["comment", key, "-m", "Ready"],
                json!({"op":"comment","item":key,"body":"Ready"}),
                "commented",
            ),
            Link => (
                vec!["link", key, other, "-t", kind],
                json!({"op":"link","from":key,"to":other,"kind":kind}),
                "linked",
            ),
        }
    }
}

fn assert_item(value: &Value, key: &str, step: Step) {
    assert_eq!(value["key"], key, "{value}");
    assert_eq!(
        value["title"],
        if matches!(step, Create) {
            "First"
        } else {
            "Second"
        }
    );
    let body = matches!(step, Create | Rename).then_some("Details");
    assert_eq!(value["body"], json!(body), "{value}");
    let stage = if matches!(step, Create | Rename | Clear) {
        "todo"
    } else {
        "done"
    };
    assert_eq!(value["status"]["stage"], stage, "{value}");
}

fn exercise(backend: Provider) {
    let (_, key, other, kind) = backend.scope();
    let expected = backend.writes();
    for apply in [false, true] {
        let dir = temp_dir();
        let server = backend.server();
        let cli = || backend.command(&dir, &server);
        for (index, step) in STEPS.into_iter().enumerate() {
            let (args, op, status) = step.inputs(backend);
            let operation = || {
                let mut cmd = cli();
                if apply {
                    cmd.args(["apply", "-", "--validate"])
                        .write_stdin(json!({"version":3,"operations":[op]}).to_string());
                } else {
                    cmd.arg("issue").args(&args);
                }
                cmd
            };
            let context = format!("{backend:?} {step:?} apply={apply}");
            // Direct comments and links have no preview. Use the equivalent
            // stage update to preview the direct completion shortcut.
            if apply || !matches!(step, Comment | Link) {
                let mut preview = if !apply && matches!(step, Complete) {
                    let mut cmd = cli();
                    cmd.args(["i", "u", key, "--stage", "done"]);
                    cmd
                } else {
                    operation()
                };
                let out = preview.arg("--dry-run").assert().success();
                let receipt = parse_json_bytes(&out.get_output().stdout);
                assert_eq!(receipt["dry_run"], true, "{context}: {receipt}");
                if apply {
                    assert_eq!(receipt["results"][0]["status"], "planned");
                }
                assert_eq!(
                    wire::writes(&server),
                    expected[..index],
                    "{context} preview"
                );
            }
            let result = operation().assert();
            assert_eq!(
                wire::writes(&server),
                expected[..=index],
                "{context}: {result:?}"
            );
            let receipt = parse_json_bytes(&result.success().get_output().stdout);
            let read = cli().args(["i", "get", key]).assert().success();
            let item = parse_json_bytes(&read.get_output().stdout);
            assert_item(&item, key, step);
            assert_eq!(wire::writes(&server), expected[..=index], "{context} read");
            if apply {
                let result = &receipt["results"][0];
                assert_eq!(result["status"], status, "{context}: {receipt}");
                assert_eq!(result["key"], key, "{context}: {receipt}");
            } else {
                match step {
                    Create | Rename | Clear => assert_item(&receipt, key, step),
                    Complete => {
                        assert_eq!(receipt["key"], key);
                        assert_eq!(receipt["status"], item["status"]);
                    }
                    Comment => assert_eq!(receipt["body"], "Ready"),
                    Link => assert_eq!(
                        receipt,
                        json!({"success":true,"from":key,"to":other,"kind":kind})
                    ),
                }
            }
        }
    }
}

#[test]
fn youtrack() {
    exercise(YouTrack);
}

#[test]
fn jira() {
    exercise(Jira);
}

#[test]
fn github() {
    exercise(GitHub);
}

#[test]
fn gitlab() {
    exercise(GitLab);
}

#[test]
fn linear() {
    exercise(Linear);
}

#[test]
fn unsupported_requests_fail_before_a_search_or_an_earlier_write() {
    for backend in [YouTrack, Jira, GitHub, GitLab, Linear] {
        let (project, key, other, _) = backend.scope();
        let dir = temp_dir();
        std::fs::write(
            dir.join(".track.toml"),
            r#"
[workflow_pack]
name = "Contracts"
[[workflow_pack.queries]]
name = "available"
description = "No dependencies"
filter = { is_ready = true }
"#,
        )
        .unwrap();
        let server = backend.server();
        let cli = || backend.command(&dir, &server);
        let search = cli().args(["i", "s", "-T", "available"]).assert().failure();
        assert_eq!(
            parse_json_bytes(&search.get_output().stderr)["error"]["code"],
            "unsupported_filter"
        );
        assert!(server.requests().is_empty(), "{backend:?} searched");
        let (args, op, error, reason) = match backend {
            YouTrack => (
                vec!["u", key, "--milestone", "M"],
                json!({"op":"patch_item","item":key,"milestone":"M"}),
                "unsupported",
                "milestone",
            ),
            Jira => (
                vec!["u", key, "--kind", ""],
                json!({"op":"patch_item","item":key,"kind":null}),
                "invalid_input",
                "issue type",
            ),
            GitHub => (
                vec!["link", key, other, "-t", "blocks"],
                json!({"op":"link","from":key,"to":other,"kind":"blocks"}),
                "unsupported",
                "blocks",
            ),
            GitLab | Linear => (
                vec!["u", key, "--kind", "Bug"],
                json!({"op":"patch_item","item":key,"kind":"Bug"}),
                "unsupported",
                "type",
            ),
        };
        let bad = cli().arg("issue").args(args).assert().failure();
        assert_eq!(
            parse_json_bytes(&bad.get_output().stderr)["error"]["code"],
            error,
            "{backend:?}"
        );
        let filter = json!({"op":"create_item","project":project,"title":"Invalid",
            "dedupe":{"query":{"is_ready":true},"on_match":"reuse"}});
        for (bad_op, cause, category) in [
            (filter, "is_ready", "unsupported_filter"),
            (op, reason, error),
        ] {
            let plan = json!({"version":3,"operations":[Comment.inputs(backend).1,bad_op]});
            for preview in [true, false] {
                let mut cmd = cli();
                cmd.args(["apply", "-"]).write_stdin(plan.to_string());
                if preview {
                    cmd.arg("--dry-run");
                }
                let out = cmd.assert().failure();
                let result = parse_json_bytes(&out.get_output().stdout);
                let failure = &result["results"][0];
                assert_eq!(failure["index"], 1, "{backend:?}: {result}");
                assert_eq!(failure["status"], "failed");
                assert_eq!(failure["error_code"], category, "{backend:?}: {result}");
                assert!(
                    failure["error"].as_str().unwrap().contains(cause),
                    "{backend:?}: {result}"
                );
            }
        }
        assert!(wire::writes(&server).is_empty(), "{backend:?}");
    }
}

#[test]
fn unavailable_ports_are_reported_without_requests() {
    for (backend, args) in [
        (Linear, ["wiki", "get", "1"]),
        (Jira, ["tags", "create", "Urgent"]),
    ] {
        let dir = temp_dir();
        let server = backend.server();
        let out = backend.command(&dir, &server).args(args).assert().code(5);
        assert_eq!(
            parse_json_bytes(&out.get_output().stderr)["error"]["code"],
            "unsupported"
        );
        assert!(server.requests().is_empty(), "{backend:?}");
    }
}
