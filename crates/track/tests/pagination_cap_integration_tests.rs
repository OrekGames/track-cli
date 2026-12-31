//! `--all` stops at `TRACK_MAX_RESULTS`, and says so when that cut the
//! result short, in both `-o text` and `-o jsonl`.
//!
//! The `capped-pagination` scenario has three issues and three articles, each
//! with three comments, so a cap of 4 is above the result, 3 is exactly it
//! and 2 is below it.

use std::path::Path;

mod common;
use common::{copy_scenario, mock_calls, temp_dir};

/// The list commands whose `--all` honours the cap.
const LISTS: [&[&str]; 3] = [
    &["issue", "search", "project: DEMO", "--all"],
    &["article", "list", "-p", "DEMO", "--all"],
    &["article", "search", "docs", "--all"],
];

/// What `track -o <format> <list>` printed with `TRACK_MAX_RESULTS=<cap>`:
/// stdout and stderr.
fn run(scenario: &Path, dir: &Path, format: &str, list: &[&str], cap: usize) -> (String, String) {
    let output = common::track_mock(dir, scenario)
        .env("TRACKER_DEFAULT_PROJECT", "DEMO")
        .env("TRACK_MAX_RESULTS", cap.to_string())
        .args(["-o", format])
        .args(list)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{list:?} failed: {stderr}");
    (String::from_utf8(output.stdout).unwrap(), stderr)
}

/// How many items a list printed in `format`.
fn items_shown(format: &str, stdout: &str) -> usize {
    match format {
        "jsonl" => stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .inspect(|line| {
                let val: serde_json::Value = serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("invalid JSONL line ({e}): {line}"));
                assert!(val.is_object(), "expected JSON object line: {val}");
            })
            .count(),
        // Issue and article TSV rows, or comment header rows ("[date] author:").
        "text" => stdout
            .lines()
            .filter(|line| {
                line.starts_with("DEMO-") || line.starts_with("KB-A-") || line.starts_with('[')
            })
            .count(),
        _ => unreachable!(),
    }
}

const CAPPED_STDERR: &str = "warning: 2 results shown (cut at TRACK_MAX_RESULTS=2); more exist: narrow the query or raise TRACK_MAX_RESULTS";
const CAPPED_FOOTER: &str = "# 2 shown, cut at TRACK_MAX_RESULTS=2; more exist: narrow the query or raise TRACK_MAX_RESULTS";

#[test]
fn all_below_or_at_the_cap_is_complete() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in LISTS {
        for cap in [4, 3] {
            let (stdout, stderr) = run(&scenario, &dir, "text", list, cap);
            assert_eq!(
                stdout.lines().last(),
                Some("# 3 shown, complete"),
                "{list:?} cap {cap}: {stdout}"
            );
            assert_eq!(items_shown("text", &stdout), 3, "{list:?} cap {cap}");
            assert!(
                !stderr.contains("results shown"),
                "{list:?} -o text cap {cap}: {stderr}"
            );

            let (stdout, stderr) = run(&scenario, &dir, "jsonl", list, cap);
            assert!(
                !stderr.contains("results shown"),
                "{list:?} -o jsonl cap {cap}: {stderr}"
            );
            assert_eq!(items_shown("jsonl", &stdout), 3, "{list:?} -o jsonl");
        }
    }
}

#[test]
fn all_cut_at_the_cap_says_so_in_every_format() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in LISTS {
        let (stdout, stderr) = run(&scenario, &dir, "text", list, 2);
        assert_eq!(stdout.lines().last(), Some(CAPPED_FOOTER), "{list:?}");
        assert!(!stdout.contains("complete"), "{list:?}: {stdout}");
        assert_eq!(items_shown("text", &stdout), 2, "{list:?}");
        assert!(!stderr.contains("results shown"), "{list:?}: {stderr}");

        let (stdout, stderr) = run(&scenario, &dir, "jsonl", list, 2);
        assert!(
            stderr.contains(CAPPED_STDERR),
            "{list:?} -o jsonl: {stderr}"
        );
        // The warning stays off stdout, which remains pure JSONL holding exactly the cap.
        assert!(!stdout.contains("TRACK_MAX_RESULTS"), "{list:?} -o jsonl");
        assert_eq!(items_shown("jsonl", &stdout), 2, "{list:?} -o jsonl");
    }
}

#[test]
fn all_asks_for_one_past_the_cap_to_learn_whether_more_exist() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    run(&scenario, &dir, "jsonl", LISTS[0], 2);
    let limits: Vec<_> = mock_calls(&scenario)
        .iter()
        .filter(|call| call["method"] == "search_items")
        .map(|call| call["args"]["limit"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(limits, ["3"]);
}

// =============================================================================
// Comments: no query to narrow
// =============================================================================

const COMMENT_LISTS: [&[&str]; 2] = [
    &["issue", "comments", "DEMO-1", "--all"],
    &["article", "comments", "KB-A-1", "--all"],
];

const CAPPED_COMMENTS_STDERR: &str =
    "warning: 2 results shown (cut at TRACK_MAX_RESULTS=2); more exist: raise TRACK_MAX_RESULTS";
const CAPPED_COMMENTS_FOOTER: &str =
    "# 2 shown, cut at TRACK_MAX_RESULTS=2; more exist: raise TRACK_MAX_RESULTS";

#[test]
fn comments_all_below_or_at_the_cap_is_complete() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in COMMENT_LISTS {
        for cap in [4, 3] {
            let (stdout, stderr) = run(&scenario, &dir, "text", list, cap);
            assert_eq!(
                stdout.lines().last(),
                Some("# 3 shown, complete"),
                "{list:?} -o text cap {cap}: {stdout}"
            );
            assert!(!stderr.contains("results shown"), "{stderr}");
            assert_eq!(items_shown("text", &stdout), 3, "{list:?} -o text");

            let (stdout, stderr) = run(&scenario, &dir, "jsonl", list, cap);
            assert!(
                !stdout.contains("TRACK_MAX_RESULTS") && !stderr.contains("results shown"),
                "{list:?} -o jsonl cap {cap}: {stdout}{stderr}"
            );
            assert_eq!(items_shown("jsonl", &stdout), 3, "{list:?} -o jsonl");
        }
    }
}

#[test]
fn comments_all_cut_at_the_cap_says_so_in_every_format() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in COMMENT_LISTS {
        let (stdout, stderr) = run(&scenario, &dir, "text", list, 2);
        assert_eq!(
            stdout.lines().last(),
            Some(CAPPED_COMMENTS_FOOTER),
            "{list:?}"
        );
        assert_eq!(items_shown("text", &stdout), 2, "{list:?}");
        assert!(!stderr.contains("results shown"), "{list:?}: {stderr}");

        let (stdout, stderr) = run(&scenario, &dir, "jsonl", list, 2);
        assert!(
            stderr.contains(CAPPED_COMMENTS_STDERR),
            "{list:?} -o jsonl: {stderr}"
        );
        assert!(!stdout.contains("TRACK_MAX_RESULTS"), "{list:?} -o jsonl");
        assert_eq!(items_shown("jsonl", &stdout), 2, "{list:?} -o jsonl");
    }
}

// =============================================================================
// issue inspect: the issue set and each issue's comments
// =============================================================================

const INSPECT: [&str; 7] = [
    "issue",
    "inspect",
    "--query",
    "project: DEMO",
    "--all",
    "--include",
    "comments",
];

const INSPECT_TEXT_FOOTER: &str =
    "# cut at TRACK_MAX_RESULTS=2; more exist: narrow the query or raise TRACK_MAX_RESULTS";
const COMMENTS_WARNING: &str = "comments truncated at cap (2); raise TRACK_MAX_RESULTS for more";

#[test]
fn inspect_all_below_or_at_the_cap_reports_no_cap() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for cap in [4, 3] {
        let (stdout, stderr) = run(&scenario, &dir, "jsonl", &INSPECT, cap);
        let lines: Vec<serde_json::Value> = stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 3, "cap {cap}");
        for item in &lines {
            assert_eq!(item["success"], true, "cap {cap}: {item}");
            assert_eq!(item["comments"].as_array().unwrap().len(), 3);
            assert!(item.get("warnings").is_none(), "cap {cap}: {item}");
        }
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");

        let (stdout, stderr) = run(&scenario, &dir, "text", &INSPECT, cap);
        assert!(
            stdout.contains("# inspected 3 (3 ok, 0 failed)"),
            "cap {cap}: {stdout}"
        );
        assert!(!stdout.contains("TRACK_MAX_RESULTS"), "cap {cap}: {stdout}");
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");
    }
}

#[test]
fn inspect_all_cut_at_the_cap_says_so_for_issues_and_comments() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    // Streamed JSON Lines (`-o jsonl`): warnings ride on each line, cap warning on stderr.
    let (stdout, stderr) = run(&scenario, &dir, "jsonl", &INSPECT, 2);
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    for item in &lines {
        assert_eq!(item["success"], true);
        assert_eq!(item["comments"].as_array().unwrap().len(), 2);
        assert_eq!(
            item["warnings"],
            serde_json::json!([{"include": "comments", "message": COMMENTS_WARNING}])
        );
    }
    assert!(stderr.contains(CAPPED_STDERR), "{stderr}");
    assert!(!stdout.contains("cut at TRACK_MAX_RESULTS"), "{stdout}");

    // Compact text (`-o text`): the report says so on stdout, nothing on stderr.
    let (stdout, stderr) = run(&scenario, &dir, "text", &INSPECT, 2);
    assert!(
        stdout.contains("# inspected 2 (2 ok, 0 failed)"),
        "{stdout}"
    );
    assert!(stdout.contains(INSPECT_TEXT_FOOTER), "{stdout}");
    assert_eq!(stdout.matches(COMMENTS_WARNING).count(), 2, "{stdout}");
    assert!(!stderr.contains("results shown"), "{stderr}");
}

// =============================================================================
// issue get --full: comments and cap reporting
// =============================================================================

/// The `issue-get-full` scenario with 25 v3.0 `Comment` entries on DEMO-1.
fn full_scenario(dir: &Path) -> std::path::PathBuf {
    let scenario = copy_scenario(dir, "issue-get-full");
    let comments: Vec<serde_json::Value> = (1..=25)
        .map(|n| {
            serde_json::json!({
                "id": format!("c{n}"),
                "body": format!("comment {n}"),
                "author": {"handle": "john.doe", "name": "John Doe"},
                "created_at": "2024-01-12T10:00:00Z"
            })
        })
        .collect();
    for entry in std::fs::read_dir(scenario.join("responses")).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains("comments"))
        {
            std::fs::write(&path, serde_json::to_string(&comments).unwrap()).unwrap();
        }
    }
    scenario
}

const FULL: [&str; 4] = ["issue", "get", "DEMO-1", "--full"];

#[test]
fn get_full_below_or_at_the_cap_shows_the_newest_comments() {
    let dir = temp_dir();
    let scenario = full_scenario(&dir);

    for cap in [26, 25] {
        let (stdout, stderr) = run(&scenario, &dir, "text", &FULL, cap);
        assert!(stdout.contains("comments (25):"), "cap {cap}: {stdout}");
        assert!(
            stdout.contains("  [2024-01-12 10:00] john.doe:\n    comment 25"),
            "cap {cap}: {stdout}"
        );
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");

        let (stdout, stderr) = run(&scenario, &dir, "jsonl", &FULL, cap);
        let full: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(full["comments"]["items"].as_array().unwrap().len(), 25);
        assert_eq!(full["comments"]["capped"], false, "cap {cap}: {full}");
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");
    }
}

#[test]
fn get_full_cut_at_the_cap_does_not_call_its_comments_the_newest() {
    let dir = temp_dir();
    let scenario = full_scenario(&dir);
    let stderr_warning = "warning: 24 results shown (cut at TRACK_MAX_RESULTS=24); more exist: raise TRACK_MAX_RESULTS";

    let (stdout, stderr) = run(&scenario, &dir, "text", &FULL, 24);
    assert!(stdout.contains("comments (24):"), "{stdout}");
    assert!(
        stdout.contains(
            "# 24 shown, cut at TRACK_MAX_RESULTS=24; more exist: raise TRACK_MAX_RESULTS"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("comment 25"), "{stdout}");
    assert!(!stderr.contains("results shown"), "{stderr}");

    let (stdout, stderr) = run(&scenario, &dir, "jsonl", &FULL, 24);
    let full: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(full["comments"]["items"].as_array().unwrap().len(), 24);
    assert_eq!(full["comments"]["capped"], true, "{full}");
    assert!(stderr.contains(stderr_warning), "{stderr}");
}
