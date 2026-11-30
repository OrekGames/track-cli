//! `--all` stops at `TRACK_MAX_RESULTS`, and says so when that cut the
//! result short, in every output format.
//!
//! The `capped-pagination` scenario has three issues and three articles, so
//! a cap of 4 is above the result, 3 is exactly it and 2 is below it.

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
        "agent" => stdout
            .lines()
            .filter(|line| line.starts_with("DEMO-") || line.starts_with("KB-A-"))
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
