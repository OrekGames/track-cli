//! `-o agent`: compact text that never drops data without saying so, plus
//! v3.0 JSON `--select` and transition receipt output checks.

use predicates::prelude::*;
use std::fs;

mod common;
use common::{copy_scenario, mock_call_methods, stdout_of, temp_dir, track_in, track_mock_demo};

const SEARCH: [&str; 3] = ["issue", "search", "project: DEMO #Unresolved"];

#[test]
fn agent_search_is_one_line_per_issue_with_a_verdict_on_completeness() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    let stdout = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "agent"])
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

    // A full page is not presented as the whole result.
    let stdout = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "agent"])
            .args(SEARCH)
            .args(["--limit", "2"]),
    );
    assert_eq!(
        stdout.lines().last(),
        Some("# 2 shown; more may exist: --skip 2, or --all for everything")
    );
}

#[test]
fn agent_article_lists_are_one_line_each_with_a_verdict_on_completeness() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "article-workflow");

    let stdout = stdout_of(
        track_mock_demo(&dir, &scenario).args(["-o", "agent", "article", "list", "-p", "DEMO"]),
    );
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "KB-A-1  Getting Started | project: DEMO | created: 2024-01-01 | updated: 2024-01-15",
            "KB-A-2  API Reference | project: DEMO | created: 2024-01-05 | updated: 2024-01-10",
            "# 2 shown, complete",
        ]
    );

    for list in [
        &["article", "list", "-p", "DEMO", "--limit", "2"][..],
        &["article", "search", "docs", "--limit", "1"],
    ] {
        let stdout = stdout_of(
            track_mock_demo(&dir, &scenario)
                .args(["-o", "agent"])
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
}

#[test]
fn a_select_that_misses_after_a_write_does_not_fail_the_write() {
    let dir = temp_dir();

    let scenario = copy_scenario(&dir, "cache-efficiency");
    let output = track_mock_demo(&dir, &scenario)
        .args(["-o", "json", "--select", "idReadable"])
        .args(["issue", "create", "--title", "Fix login timeout bug"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--select matched nothing"), "{stderr}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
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
        .args(["-o", "json", "--select", "idReadable"])
        .args(["issue", "update", "DEMO-1", "--title", "x"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["key"], "DEMO-1", "{json}");

    // A read that selects nothing still fails: nothing was done.
    track_mock_demo(&dir, &scenario)
        .args([
            "-o",
            "json",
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
    let mut item: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    item["priority"] = serde_json::Value::Null;
    fs::write(&path, item.to_string()).unwrap();

    let get = ["-o", "json", "issue", "get", "DEMO-1", "--select"];
    let json: serde_json::Value = serde_json::from_str(&stdout_of(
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
fn agent_get_full_carries_everything_in_fewer_bytes() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-get-full");
    let full = ["issue", "get", "DEMO-1", "--full"];

    let agent = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "agent"])
            .args(full),
    );
    assert_eq!(
        agent.lines().collect::<Vec<_>>(),
        [
            "DEMO-1  Implement user authentication",
            "status: Open [todo] | priority: Normal [normal]",
            "project: DEMO | labels: backend | created: 2024-01-10 | updated: 2024-01-15",
            "body:",
            "Add login/logout functionality",
            "",
            "Relations:",
            "  [link-1] relates_to -> DEMO-2 - Related issue",
            "",
            "Comments (1):",
            "  [2024-01-12 10:00] john.doe: First comment",
        ]
    );

    let json = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "json"])
            .args(full),
    );
    assert!(
        agent.len() * 2 < json.len(),
        "agent {} bytes, json {} bytes",
        agent.len(),
        json.len()
    );
    assert!(!agent.contains('\u{1b}'), "no colour codes in agent output");
}

#[test]
fn agent_get_full_renders_all_comments_without_truncating_bodies() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-get-full");
    let comments: Vec<serde_json::Value> = (1..=25)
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

    let agent = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "agent"])
            .args(["issue", "get", "DEMO-1", "--full"]),
    );

    assert!(agent.contains("Comments (25):"), "{agent}");
    assert!(agent.contains("comment 25 line 1\nline 2\nline 3\nline 4\nline 5"));
}

#[test]
fn agent_writes_are_acknowledged_in_one_line() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "cache-efficiency");

    let stdout = stdout_of(track_mock_demo(&dir, &scenario).args([
        "-o",
        "agent",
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
        stdout.starts_with("created DEMO-10") && stdout.contains("Fix login timeout bug"),
        "{stdout}"
    );
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
}

#[test]
fn agent_project_fields_include_the_values() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-get-full");

    let stdout = stdout_of(
        track_mock_demo(&dir, &scenario).args(["-o", "json", "project", "fields", "DEMO"]),
    );
    let schema: serde_json::Value = serde_json::from_str(&stdout).unwrap();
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
fn bare_invocation_defaults_to_agent_output_without_color() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    // Bare `track` (no -o and no TRACK_OUTPUT) emits compact agent TSV + footer
    // and suppresses ANSI color codes even when --color always is passed.
    let search_stdout = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["--color", "always"])
            .args(SEARCH),
    );
    assert_eq!(
        search_stdout.lines().collect::<Vec<_>>(),
        [
            "# key\tstage\tstatus\tpriority\tassignee\ttitle",
            "DEMO-1\ttodo\tOpen\t-\t-\tImplement user authentication",
            "DEMO-2\ttodo\tOpen\t-\t-\tFix login timeout",
            "# 2 shown, complete",
        ]
    );
    assert!(
        !search_stdout.contains('\u{1b}'),
        "default agent output must disable ANSI color: {search_stdout:?}"
    );

    // Compact detail view is also active by default on `issue get --full`.
    let detail_dir = temp_dir();
    let detail_scenario = copy_scenario(&detail_dir, "issue-get-full");
    let detail_stdout = stdout_of(
        track_mock_demo(&detail_dir, &detail_scenario)
            .args(["--color", "always", "issue", "get", "DEMO-1", "--full"]),
    );
    assert_eq!(
        detail_stdout.lines().collect::<Vec<_>>(),
        [
            "DEMO-1  Implement user authentication",
            "status: Open [todo] | priority: Normal [normal]",
            "project: DEMO | labels: backend | created: 2024-01-10 | updated: 2024-01-15",
            "body:",
            "Add login/logout functionality",
            "",
            "Relations:",
            "  [link-1] relates_to -> DEMO-2 - Related issue",
            "",
            "Comments (1):",
            "  [2024-01-12 10:00] john.doe: First comment",
        ]
    );
    assert!(
        !detail_stdout.contains('\u{1b}'),
        "default agent detail output must disable ANSI color: {detail_stdout:?}"
    );
}

#[test]
fn text_format_opt_in_via_flag_or_env_and_precedence() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    // `-o text` switches to human-oriented output (no TSV header or agent footer)
    // and honors `--color always`.
    let from_flag = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "text"])
            .args(SEARCH),
    );
    assert!(from_flag.starts_with("DEMO-1"), "{from_flag}");
    assert!(!from_flag.contains("# key\tstage\tstatus"), "{from_flag}");
    assert!(!from_flag.contains("# 2 shown, complete"), "{from_flag}");

    let colored_text = stdout_of(
        track_mock_demo(&dir, &scenario)
            .args(["-o", "text", "--color", "always"])
            .args(SEARCH),
    );
    assert!(
        colored_text.contains('\u{1b}'),
        "-o text --color always should emit ANSI color codes: {colored_text:?}"
    );

    // `TRACK_OUTPUT=text` switches to human-oriented text when `-o` is omitted.
    let from_env = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "text")
            .args(SEARCH),
    );
    assert!(from_env.starts_with("DEMO-1"), "{from_env}");
    assert!(!from_env.contains("# key\tstage\tstatus"), "{from_env}");

    // CLI `-o text` overrides `TRACK_OUTPUT=agent`.
    let text_flag_overrides_agent_env = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "agent")
            .args(["-o", "text"])
            .args(SEARCH),
    );
    assert!(
        text_flag_overrides_agent_env.starts_with("DEMO-1"),
        "{text_flag_overrides_agent_env}"
    );
    assert!(
        !text_flag_overrides_agent_env.contains("# key\tstage\tstatus"),
        "{text_flag_overrides_agent_env}"
    );

    // CLI `-o agent` overrides `TRACK_OUTPUT=text`.
    let agent_flag_overrides_text_env = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "text")
            .args(["-o", "agent"])
            .args(SEARCH),
    );
    assert!(
        agent_flag_overrides_text_env.starts_with("# key\tstage\tstatus"),
        "{agent_flag_overrides_text_env}"
    );
}

#[test]
fn track_output_env_sets_the_default_and_the_flag_wins() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    let from_env = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "text")
            .args(SEARCH),
    );
    assert!(from_env.starts_with("DEMO-1"), "{from_env}");

    let flag_wins = stdout_of(
        track_mock_demo(&dir, &scenario)
            .env("TRACK_OUTPUT", "agent")
            .args(["-o", "json"])
            .args(SEARCH),
    );
    assert!(flag_wins.trim_start().starts_with('['), "{flag_wins}");

    // Empty or unknown TRACK_OUTPUT values are ignored and fall back to the default (agent).
    for value in ["", "nonsense"] {
        let out = stdout_of(
            track_mock_demo(&dir, &scenario)
                .env("TRACK_OUTPUT", value)
                .args(SEARCH),
        );
        assert!(
            out.starts_with("# key\tstage\tstatus"),
            "TRACK_OUTPUT={value:?}: {out}"
        );
    }
}

#[test]
fn select_is_refused_for_text_output_including_agent() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-search-templates");

    for format in ["text", "agent"] {
        track_mock_demo(&dir, &scenario)
            .args(["-o", format, "--select", "id"])
            .args(SEARCH)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("--select needs JSON output"));
    }
}

#[test]
fn transition_json_reports_what_the_tracker_did() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "issue-start-complete");

    let output = track_mock_demo(&dir, &scenario)
        .args(["-o", "json", "issue", "complete", "DEMO-3"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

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
            "Global options (-o, --select, -v, --color, -b, --config, --url, --token, --no-cache, --error-format)"
        ),
        "{help}"
    );
    assert!(help.len() < 700, "cache -h is {} bytes", help.len());

    let top = stdout_of(track_in(&dir).arg("--help"));
    for flag in ["--format", "--backend", "--select", "--no-cache", "--token"] {
        assert!(top.contains(flag), "top-level help must list {flag}");
    }
    track_in(&dir)
        .args(["workflow", "list", "-o", "json", "-b", "github"])
        .assert()
        .success();

    let init = stdout_of(track_in(&dir).args(["init", "-h"]));
    assert!(init.contains("--url") && init.contains("--token"), "{init}");
}
