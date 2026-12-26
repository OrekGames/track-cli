//! Compact `-o text` (the default) and `-o jsonl` (`--select` + streaming
//! JSON Lines) output contract tests for `track-cli` v3.0.

use predicates::prelude::*;
use serde_json::Value;
use std::fs;

mod common;
use common::{copy_scenario, mock_call_methods, stdout_of, temp_dir, track_in, track_mock_demo};

const SEARCH: [&str; 3] = ["issue", "search", "project: DEMO #Unresolved"];

fn parse_jsonl(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("invalid JSONL line ({e}): {line}"))
        })
        .collect()
}

#[test]
fn text_search_is_one_line_per_issue_with_a_verdict_on_completeness() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    let stdout = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "text"])
            .args(SEARCH),
    );
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "# key\tstage\tstatus\tpriority\tassignee\ttitle",
            "DEMO-1\ttodo\tOpen\t-\t-\tImplement user authentication",
            "DEMO-2\ttodo\tOpen\t-\t-\tFix login timeout",
            "# 2 shown, complete",
        ]
    );

    // JSONL emits one JSON object per line with no wrapper array or footer.
    let jsonl = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "jsonl"])
            .args(SEARCH),
    );
    let rows = parse_jsonl(&jsonl);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["key"], "DEMO-1");
    assert_eq!(rows[1]["key"], "DEMO-2");

    // A full page is not presented as the whole result.
    let stdout = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "text"])
            .args(SEARCH)
            .args(["--limit", "2"]),
    );
    assert_eq!(
        stdout.lines().last(),
        Some("# 2 shown; more may exist: --skip 2, or --all for everything")
    );
}

#[test]
fn list_commands_emit_tsv_headers_and_footers_including_empty_lists() {
    let dir = temp_dir();
    let article_scenario = copy_scenario(&dir, "article-workflow");

    let articles = stdout_of(
        track_mock_demo(&dir, &article_scenario)
            .args(["-o", "text", "article", "list", "-p", "DEMO"]),
    );
    assert_eq!(
        articles.lines().collect::<Vec<_>>(),
        [
            "# key\tproject\tupdated\ttitle",
            "KB-A-1\tDEMO\t2024-01-15\tGetting Started",
            "KB-A-2\tDEMO\t2024-01-10\tAPI Reference",
            "# 2 shown, complete",
        ]
    );

    let articles_jsonl = stdout_of(
        track_mock_demo(&dir, &article_scenario)
            .args(["-o", "jsonl", "article", "list", "-p", "DEMO"]),
    );
    assert_eq!(parse_jsonl(&articles_jsonl).len(), 2);

    for list in [
        &["article", "list", "-p", "DEMO", "--limit", "2"][..],
        &["article", "search", "docs", "--limit", "1"],
    ] {
        let stdout = stdout_of(
            track_mock_demo(&dir, &article_scenario)
                .args(["-o", "text"])
                .args(list),
        );
        let skip = list.last().unwrap();
        assert_eq!(
            stdout.lines().last(),
            Some(
                format!("# {skip} shown; more may exist: --skip {skip}, or --all for everything")
                    .as_str()
            ),
            "{list:?}: {stdout}"
        );
        assert!(
            !stdout.contains("documentation"),
            "no article content in a list: {stdout}"
        );
    }

    let full_scenario = copy_scenario(&dir, "issue-get-full");
    let projects = stdout_of(track_mock_demo(&dir, &full_scenario).args(["project", "list"]));
    assert_eq!(
        projects.lines().collect::<Vec<_>>(),
        [
            "# key\tname\tdescription",
            "DEMO\tDemo Project\tA demo project for testing",
            "OTHER\tAnother Project\tAnother project",
            "# 2 shown, complete",
        ]
    );
    assert_eq!(
        parse_jsonl(&stdout_of(
            track_mock_demo(&dir, &full_scenario).args(["-o", "jsonl", "project", "list"])
        ))
        .len(),
        2
    );

    let tags = stdout_of(track_mock_demo(&dir, &full_scenario).args(["tags", "list"]));
    assert_eq!(
        tags.lines().collect::<Vec<_>>(),
        [
            "# name\tcolor\tdescription",
            "backend\t#4CAF50\t-",
            "frontend\t#2196F3\t-",
            "urgent\t#F44336\t-",
            "# 3 shown, complete",
        ]
    );

    let comments =
        stdout_of(track_mock_demo(&dir, &full_scenario).args(["issue", "comments", "DEMO-1"]));
    assert_eq!(
        comments.lines().collect::<Vec<_>>(),
        [
            "[2024-01-12 10:00] john.doe:",
            "  First comment",
            "# 1 shown, complete",
        ]
    );

    // Empty lists emit `# 0 shown, complete` in `-o text` and 0 lines in `-o jsonl`.
    fs::write(full_scenario.join("responses/list_tags.json"), "[]").unwrap();
    let empty_text = stdout_of(track_mock_demo(&dir, &full_scenario).args(["tags", "list"]));
    assert_eq!(empty_text, "# 0 shown, complete\n");
    let empty_jsonl =
        stdout_of(track_mock_demo(&dir, &full_scenario).args(["-o", "jsonl", "tags", "list"]));
    assert!(
        empty_jsonl.is_empty(),
        "expected 0 JSONL lines, got: {empty_jsonl:?}"
    );
}

#[test]
fn a_select_that_misses_after_a_write_does_not_fail_the_write() {
    let dir = temp_dir();

    let scenario = copy_scenario(&dir, "cache-efficiency");
    let output = track_mock_demo(&dir, &scenario)
        .args(["-o", "jsonl", "--select", "idReadable"])
        .args(["issue", "create", "--title", "Fix login timeout bug"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("warning: --select matched nothing"),
        "{stderr}"
    );
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["key"], "DEMO-10", "{json}");
    assert_eq!(
        mock_call_methods(&scenario)
            .iter()
            .filter(|method| *method == "create_item")
            .count(),
        1
    );

    let scenario = copy_scenario(&dir, "basic-workflow");
    let output = track_mock_demo(&dir, &scenario)
        .args(["-o", "jsonl", "--select", "idReadable"])
        .args(["issue", "update", "DEMO-1", "--title", "x"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["key"], "DEMO-1", "{json}");

    // A read that selects nothing still fails: nothing was done.
    track_mock_demo(&dir, &scenario)
        .args([
            "-o",
            "jsonl",
            "--select",
            "idReadable",
            "issue",
            "get",
            "DEMO-1",
        ])
        .assert()
        .code(5)
        .stdout(predicate::str::is_empty());
}

#[test]
fn selecting_a_nullable_field_the_item_has_gives_null() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    let path = scenario.join("responses").join("get_issue_DEMO-1.json");
    let mut item: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    item["priority"] = Value::Null;
    fs::write(&path, item.to_string()).unwrap();

    let get = ["-o", "jsonl", "issue", "get", "DEMO-1", "--select"];
    let json: Value = serde_json::from_str(&stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(get)
            .arg("priority.name"),
    ))
    .unwrap();
    assert_eq!(json, serde_json::json!({"priority": null}));

    // A field the item does not have is still a miss.
    track_mock_demo(&dir, &scenario)
        .args(get)
        .arg("prioity.name")
        .assert()
        .code(5);
}

#[test]
fn text_get_full_and_inspect_render_fields_meta_and_indented_sections() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-get-full");
    let item_path = scenario.join("responses/get_issue_DEMO-1.json");
    let mut item: Value = serde_json::from_str(&fs::read_to_string(&item_path).unwrap()).unwrap();
    item["attributes"] = serde_json::json!({
        "Component": { "kind": "enum", "value": "Auth" }
    });
    fs::write(&item_path, item.to_string()).unwrap();

    let full = ["issue", "get", "DEMO-1", "--full"];
    let text = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "text"])
            .args(full),
    );
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        [
            "DEMO-1  Implement user authentication",
            "status: Open [todo] | priority: Normal [normal]",
            "fields: Component=Auth",
            "meta: project: DEMO | labels: backend | created: 2024-01-10 | updated: 2024-01-15",
            "body:",
            "  Add login/logout functionality",
            "relations (1):",
            "  [link-1] relates_to -> DEMO-2  Related issue",
            "comments (1):",
            "  [2024-01-12 10:00] john.doe:",
            "    First comment",
        ]
    );

    let jsonl = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "jsonl"])
            .args(full),
    );
    assert_eq!(jsonl.lines().count(), 1);
    assert!(
        text.len() < jsonl.len(),
        "text {} bytes, jsonl {} bytes",
        text.len(),
        jsonl.len()
    );
    assert!(!text.contains('\u{1b}'), "no colour codes in text output");

    // `issue inspect -o jsonl` streams 1 JSON object per item (without any --jsonl flag).
    let inspect_jsonl = stdout_of(track_mock_demo(&dir, &scenario).args([
        "-o",
        "jsonl",
        "issue",
        "inspect",
        "DEMO-1",
        "--include",
        "comments,relations",
    ]));
    let inspected = parse_jsonl(&inspect_jsonl);
    assert_eq!(inspected.len(), 1);
    assert_eq!(inspected[0]["success"], true);
    assert_eq!(inspected[0]["key"], "DEMO-1");
    assert_eq!(inspected[0]["comments"].as_array().unwrap().len(), 1);
}

#[test]
fn text_get_full_renders_all_comments_without_truncating_bodies() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-get-full");
    let comments: Vec<Value> = (1..=25)
        .map(|n| {
            serde_json::json!({
                "id": format!("c{n}"),
                "body": format!("comment {n} line 1\nline 2\nline 3\nline 4\nline 5"),
                "author": {"id": null, "handle": "john.doe", "name": "John Doe"},
                "created_at": "2024-01-12T10:00:00Z"
            })
        })
        .collect();
    for entry in fs::read_dir(scenario.join("responses")).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains("comments"))
        {
            fs::write(&path, serde_json::to_string(&comments).unwrap()).unwrap();
        }
    }

    let text = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "text"])
            .args(["issue", "get", "DEMO-1", "--full"]),
    );

    assert!(text.contains("comments (25):"), "{text}");
    assert!(
        text.contains("    comment 25 line 1\n    line 2\n    line 3\n    line 4\n    line 5"),
        "{text}"
    );
}

#[test]
fn text_writes_are_acknowledged_in_one_line() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");

    let stdout = stdout_of(track_mock_demo(&dir, &scenario).args([
        "-o",
        "text",
        "issue",
        "create",
        "--title",
        "Fix login timeout bug",
        "--priority",
        "Normal",
        "--kind",
        "Bug",
    ]));

    assert!(
        stdout.starts_with("created DEMO-10  Fix login timeout bug | status: "),
        "{stdout}"
    );
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
}

#[test]
fn project_fields_include_the_values_in_text_and_jsonl() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-get-full");

    let text = stdout_of(track_mock_demo(&dir, &scenario).args(["project", "fields", "DEMO"]));
    assert!(
        text.starts_with("# field\ttype\trequired\tvalues\n") || text == "# 0 shown, complete\n",
        "{text}"
    );
    assert!(
        text.lines().last().unwrap().ends_with("shown, complete"),
        "{text}"
    );

    let stdout = stdout_of(
        track_mock_demo(&dir, &scenario).args(["-o", "jsonl", "project", "fields", "DEMO"]),
    );
    let schema: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(schema["project_key"], "DEMO");
    assert!(
        schema["states"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "Done" && s["stage"] == "done")
    );
    assert!(
        schema["priorities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Critical")
    );
}

#[test]
fn default_equals_text_format_and_track_output_env_precedence() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    let bare = stdout_of(track_mock_demo(&dir, &scenario).args(SEARCH));
    let explicit_text = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "text"])
            .args(SEARCH),
    );
    let env_text = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "text")
            .args(SEARCH),
    );
    assert_eq!(bare, explicit_text);
    assert_eq!(bare, env_text);
    assert!(!bare.contains('\u{1b}'), "{bare:?}");

    // `TRACK_OUTPUT=jsonl` selects JSONL when `-o` is omitted.
    let env_jsonl = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "jsonl")
            .args(SEARCH),
    );
    assert_eq!(parse_jsonl(&env_jsonl).len(), 2);

    // CLI `-o` flag overrides `TRACK_OUTPUT` in both directions.
    let text_overrides_jsonl = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "jsonl")
            .args(["-o", "text"])
            .args(SEARCH),
    );
    assert_eq!(text_overrides_jsonl, bare);

    let jsonl_overrides_text = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "text")
            .args(["-o", "jsonl"])
            .args(SEARCH),
    );
    assert_eq!(jsonl_overrides_text, env_jsonl);

    // Empty or unrecognized TRACK_OUTPUT values fall back to default (`text`).
    for value in ["", "nonsense"] {
        let out = stdout_of(
            track_mock_demo(&dir, &scenario)
                .env("TRACK_OUTPUT", value)
                .args(SEARCH),
        );
        assert_eq!(out, bare, "TRACK_OUTPUT={value:?}");
    }
}

#[test]
fn clap_rejects_removed_formats_and_flags_and_error_format_accepts_jsonl_alias() {
    let dir = temp_dir();

    // Removed `-o json`, `-o agent`, `--color`, and `issue inspect --jsonl` exit 2.
    for bad_args in [
        &["-o", "json", "workflow", "list"][..],
        &["-o", "agent", "workflow", "list"],
        &["--color", "always", "workflow", "list"],
        &["issue", "inspect", "DEMO-1", "--jsonl"],
    ] {
        track_in(&dir).args(bad_args).assert().code(2);
    }

    // `--error-format` accepts `text`, `json`, and alias `jsonl`, and defaults to JSON under `-o jsonl`.
    let text_err = track_in(&dir)
        .args(["--error-format", "text", "guide", "nope"])
        .output()
        .unwrap();
    assert_eq!(text_err.status.code(), Some(3));
    let stderr_str = String::from_utf8(text_err.stderr).unwrap();
    assert!(stderr_str.contains("Code: unknown_topic"), "{stderr_str}");

    for json_err_args in [
        &["--error-format", "json", "guide", "nope"][..],
        &["--error-format", "jsonl", "guide", "nope"],
        &["-o", "jsonl", "guide", "nope"],
    ] {
        let out = track_in(&dir).args(json_err_args).output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{json_err_args:?}");
        let err_json: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(
            err_json["error"]["code"], "unknown_topic",
            "{json_err_args:?}"
        );
    }
}

#[test]
fn select_is_refused_for_text_output() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    track_mock_demo(&dir, &scenario)
        .args(["--select", "key"])
        .args(SEARCH)
        .assert()
        .code(5)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "--select needs JSON output: add -o jsonl",
        ));

    track_mock_demo(&dir, &scenario)
        .args(["-o", "text", "--select", "key"])
        .args(SEARCH)
        .assert()
        .code(5)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "--select needs JSON output: add -o jsonl",
        ));
}

#[test]
fn transition_jsonl_reports_what_the_tracker_did() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-start-complete");

    let output = track_mock_demo(&dir, &scenario)
        .args(["-o", "jsonl", "issue", "complete", "DEMO-3"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(json["success"], true);
    assert_eq!(json["key"], "DEMO-3");
    assert!(
        json.get("idReadable").is_none() && json.get("id_readable").is_none(),
        "legacy keys are gone in v3.0: {json}"
    );
    assert_eq!(json["action"], "completed");
    assert_eq!(json["status"]["name"], "Done");
    assert_eq!(json["status"]["stage"], "done");
}

#[test]
fn subcommand_help_lists_its_own_options_only() {
    let dir = temp_dir();

    let help = stdout_of(track_in(&dir).args(["cache", "-h"]));
    assert!(help.contains("refresh"));
    assert!(!help.contains("--token <TOKEN>"), "{help}");
    assert!(
        help.contains(
            "Global options (-o, --select, -v, -b, --config, --url, --token, --no-cache, --error-format)"
        ),
        "{help}"
    );
    assert!(help.len() < 700, "cache -h is {} bytes", help.len());

    let top = stdout_of(track_in(&dir).arg("--help"));
    for flag in ["--format", "--backend", "--select", "--no-cache", "--token"] {
        assert!(top.contains(flag), "top-level help must list {flag}");
    }
    track_in(&dir)
        .args(["workflow", "list", "-o", "jsonl", "-b", "github"])
        .assert()
        .success();

    let init = stdout_of(track_in(&dir).args(["init", "-h"]));
    assert!(init.contains("--url") && init.contains("--token"), "{init}");
}
