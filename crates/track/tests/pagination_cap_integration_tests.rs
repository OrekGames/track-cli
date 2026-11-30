//! `--all` stops at `TRACK_MAX_RESULTS`, and says so when that cut the
//! result short, in every output format.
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
        "json" => serde_json::from_str::<serde_json::Value>(stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        "jsonl" => stdout.lines().count(),
        // Issue and article rows, or comment rows ("[date] author: text").
        "agent" => stdout
            .lines()
            .filter(|line| {
                line.starts_with("DEMO-") || line.starts_with("KB-A-") || line.starts_with('[')
            })
            .count(),
        _ => unreachable!(),
    }
}

const CAPPED_HINT: &str = "--all stopped at the 2-result cap)  ·  more exist: narrow the query or raise TRACK_MAX_RESULTS";
const CAPPED_FOOTER: &str = "# 2 shown, cut at TRACK_MAX_RESULTS=2; more exist: narrow the query or raise TRACK_MAX_RESULTS";

#[test]
fn all_below_or_at_the_cap_is_complete() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in LISTS {
        for cap in [4, 3] {
            // Agent mode keeps its verdict.
            let (stdout, _) = run(&scenario, &dir, "agent", list, cap);
            assert_eq!(
                stdout.lines().last(),
                Some("# 3 shown, complete"),
                "{list:?} cap {cap}"
            );
            assert_eq!(items_shown("agent", &stdout), 3);

            // Every other format is silent on stderr, as before.
            for format in ["text", "json", "jsonl"] {
                let (stdout, stderr) = run(&scenario, &dir, format, list, cap);
                assert!(
                    !stderr.contains("results shown"),
                    "{list:?} -o {format} cap {cap}: {stderr}"
                );
                if format != "text" {
                    assert_eq!(items_shown(format, &stdout), 3, "{list:?} -o {format}");
                }
            }
        }
    }
}

#[test]
fn all_cut_at_the_cap_says_so_in_every_format() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in LISTS {
        let (stdout, stderr) = run(&scenario, &dir, "agent", list, 2);
        assert_eq!(stdout.lines().last(), Some(CAPPED_FOOTER), "{list:?}");
        assert!(!stdout.contains("complete"), "{list:?}: {stdout}");
        assert_eq!(items_shown("agent", &stdout), 2, "{list:?}");
        assert!(!stderr.contains("results shown"), "{list:?}: {stderr}");

        for format in ["text", "json", "jsonl"] {
            let (stdout, stderr) = run(&scenario, &dir, format, list, 2);
            assert!(
                stderr.contains("2 results shown (") && stderr.contains(CAPPED_HINT),
                "{list:?} -o {format}: {stderr}"
            );
            // The hint stays off stdout, which holds exactly the cap.
            assert!(
                !stdout.contains("TRACK_MAX_RESULTS"),
                "{list:?} -o {format}"
            );
            if format != "text" {
                assert_eq!(items_shown(format, &stdout), 2, "{list:?} -o {format}");
            }
        }
    }
}

#[test]
fn all_asks_for_one_past_the_cap_to_learn_whether_more_exist() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    run(&scenario, &dir, "json", LISTS[0], 2);
    let limits: Vec<_> = mock_calls(&scenario)
        .iter()
        .filter(|call| call["method"] == "search_issues")
        .map(|call| call["args"]["limit"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(limits, ["3"]);
}

// =============================================================================
// Comments: no page hint of their own, and no query to narrow
// =============================================================================

const COMMENT_LISTS: [&[&str]; 2] = [
    &["issue", "comments", "DEMO-1", "--all"],
    &["article", "comments", "KB-A-1", "--all"],
];

const CAPPED_COMMENTS_HINT: &str =
    "--all stopped at the 2-result cap)  ·  more exist: raise TRACK_MAX_RESULTS";
const CAPPED_COMMENTS_FOOTER: &str =
    "# 2 shown, cut at TRACK_MAX_RESULTS=2; more exist: raise TRACK_MAX_RESULTS";

#[test]
fn comments_all_below_or_at_the_cap_prints_what_it_did_before() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in COMMENT_LISTS {
        for cap in [4, 3] {
            for format in ["agent", "text", "json", "jsonl"] {
                let (stdout, stderr) = run(&scenario, &dir, format, list, cap);
                assert!(
                    !stdout.contains("TRACK_MAX_RESULTS") && !stderr.contains("results shown"),
                    "{list:?} -o {format} cap {cap}: {stdout}{stderr}"
                );
                if format != "text" {
                    assert_eq!(items_shown(format, &stdout), 3, "{list:?} -o {format}");
                }
            }
        }
    }
}

#[test]
fn comments_all_cut_at_the_cap_says_so_in_every_format() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for list in COMMENT_LISTS {
        let (stdout, stderr) = run(&scenario, &dir, "agent", list, 2);
        assert_eq!(
            stdout.lines().last(),
            Some(CAPPED_COMMENTS_FOOTER),
            "{list:?}"
        );
        assert_eq!(items_shown("agent", &stdout), 2, "{list:?}");
        assert!(!stderr.contains("results shown"), "{list:?}: {stderr}");

        for format in ["text", "json", "jsonl"] {
            let (stdout, stderr) = run(&scenario, &dir, format, list, 2);
            assert!(
                stderr.contains(CAPPED_COMMENTS_HINT),
                "{list:?} -o {format}: {stderr}"
            );
            assert!(
                !stdout.contains("TRACK_MAX_RESULTS"),
                "{list:?} -o {format}"
            );
            if format != "text" {
                assert_eq!(items_shown(format, &stdout), 2, "{list:?} -o {format}");
            }
        }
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

const INSPECT_HINT: &str = "--all stopped at the 2-result cap)  ·  more exist: narrow the query or raise TRACK_MAX_RESULTS";
const INSPECT_NOTE: &str = "--all stopped at the 2-issue cap; more issues match: \
                            narrow the query or raise TRACK_MAX_RESULTS";
const COMMENTS_WARNING: &str =
    "cut at TRACK_MAX_RESULTS=2; more comments exist: raise TRACK_MAX_RESULTS to fetch them";

#[test]
fn inspect_all_below_or_at_the_cap_reports_no_cap() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    for cap in [4, 3] {
        let (stdout, stderr) = run(&scenario, &dir, "json", &INSPECT, cap);
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(report["total"], 3, "cap {cap}");
        assert!(report.get("capped_at").is_none(), "cap {cap}: {report}");
        for issue in report["issues"].as_array().unwrap() {
            assert_eq!(issue["comments"].as_array().unwrap().len(), 3);
            assert!(issue.get("warnings").is_none(), "cap {cap}: {issue}");
        }
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");

        let (stdout, stderr) = run(&scenario, &dir, "text", &INSPECT, cap);
        assert!(!stdout.contains("TRACK_MAX_RESULTS"), "cap {cap}: {stdout}");
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");
    }
}

#[test]
fn inspect_all_cut_at_the_cap_says_so_for_issues_and_comments() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "capped-pagination");

    // JSON: the report carries the cap, each issue a warning, stderr the hint.
    let (stdout, stderr) = run(&scenario, &dir, "json", &INSPECT, 2);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["total"], 2);
    assert_eq!(report["capped_at"], 2);
    for issue in report["issues"].as_array().unwrap() {
        assert_eq!(issue["comments"].as_array().unwrap().len(), 2);
        assert_eq!(
            issue["warnings"],
            serde_json::json!([{"include": "comments", "message": COMMENTS_WARNING}])
        );
    }
    assert!(stderr.contains(INSPECT_HINT), "{stderr}");

    // Streamed JSON Lines: the warnings ride on each line, the hint on stderr.
    let mut streamed = INSPECT.to_vec();
    streamed.push("--jsonl");
    let (stdout, stderr) = run(&scenario, &dir, "json", &streamed, 2);
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines
            .iter()
            .all(|line| line["warnings"][0]["message"] == COMMENTS_WARNING)
    );
    assert!(stderr.contains(INSPECT_HINT), "{stderr}");

    // Text and agent: the report says so on stdout.
    for format in ["text", "agent"] {
        let (stdout, _) = run(&scenario, &dir, format, &INSPECT, 2);
        assert!(stdout.contains(INSPECT_NOTE), "-o {format}: {stdout}");
        assert_eq!(
            stdout.matches(COMMENTS_WARNING).count(),
            2,
            "-o {format}: {stdout}"
        );
    }
}

// =============================================================================
// issue get --full: the newest comments, or a header saying they may not be
// =============================================================================

/// The `issue-get-full` scenario with 25 comments on DEMO-1.
fn full_scenario(dir: &Path) -> std::path::PathBuf {
    let scenario = copy_scenario(dir, "issue-get-full");
    let comments: Vec<serde_json::Value> = (1..=25)
        .map(|n| {
            serde_json::json!({
                "id": format!("c{n}"),
                "text": format!("comment {n}"),
                "author": {"login": "john.doe", "name": "John Doe"},
                "created": "2024-01-12T10:00:00Z"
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
        let (stdout, stderr) = run(&scenario, &dir, "agent", &FULL, cap);
        assert!(
            stdout.contains("comments (last 20 of 25; all: track i comments DEMO-1 --all):"),
            "cap {cap}: {stdout}"
        );
        assert!(stdout.contains("john.doe: comment 25"), "cap {cap}");
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");

        let (stdout, stderr) = run(&scenario, &dir, "json", &FULL, cap);
        let full: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(full["comments"].as_array().unwrap().len(), 25);
        assert!(full.get("comments_capped_at").is_none(), "cap {cap}");
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");

        let (stdout, stderr) = run(&scenario, &dir, "text", &FULL, cap);
        assert!(stdout.contains("(25 total):"), "cap {cap}: {stdout}");
        assert!(!stderr.contains("results shown"), "cap {cap}: {stderr}");
    }
}

#[test]
fn get_full_cut_at_the_cap_does_not_call_its_comments_the_newest() {
    let dir = temp_dir();
    let scenario = full_scenario(&dir);
    let hint = "--all stopped at the 24-result cap)  ·  more exist: raise TRACK_MAX_RESULTS";

    let (stdout, stderr) = run(&scenario, &dir, "agent", &FULL, 24);
    assert!(
        stdout.contains(
            "comments (20 of the first 24; more exist past TRACK_MAX_RESULTS=24, \
             so these are not the newest: raise TRACK_MAX_RESULTS):"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("comment 25"), "{stdout}");
    assert!(!stderr.contains("results shown"), "{stderr}");

    let (stdout, stderr) = run(&scenario, &dir, "json", &FULL, 24);
    let full: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(full["comments"].as_array().unwrap().len(), 24);
    assert_eq!(full["comments_capped_at"], 24);
    assert!(stderr.contains(hint), "{stderr}");

    let (stdout, stderr) = run(&scenario, &dir, "text", &FULL, 24);
    assert!(
        stdout.contains("(5 of the first 24; more exist past the cap):"),
        "{stdout}"
    );
    assert!(!stdout.contains("total):"), "{stdout}");
    assert!(stderr.contains(hint), "{stderr}");
}
