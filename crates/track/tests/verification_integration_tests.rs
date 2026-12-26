use predicates::prelude::*;
use std::path::Path;

mod common;
use common::http::{MockHttp, Response};
use common::{temp_dir, track_in};

fn yt_issue_json(id: &str, key: &str, summary: &str, updated: i64) -> String {
    serde_json::json!({
        "id": id,
        "idReadable": key,
        "summary": summary,
        "project": {
            "id": "0-1",
            "shortName": "PROJ"
        },
        "customFields": [],
        "tags": [],
        "created": 1640000000000i64,
        "updated": updated
    })
    .to_string()
}

fn start_yt_server(
    get_body: String,
    post_create_body: String,
    post_update_body: String,
) -> MockHttp {
    let projects_json = serde_json::json!([{
        "id": "0-1",
        "name": "Test Project",
        "shortName": "PROJ"
    }])
    .to_string();

    MockHttp::start(usize::MAX, move |req| {
        let path = req.target.split('?').next().unwrap_or(&req.target);
        match (req.method.as_str(), path) {
            ("GET", "/api/admin/projects") => Response::ok(projects_json.clone()),
            ("GET", p) if p.ends_with("/customFields") => Response::ok("[]"),
            ("GET", p) if p.starts_with("/api/admin/projects/") => {
                Response::ok(r#"{"id":"0-1","name":"Test Project","shortName":"PROJ"}"#)
            }
            ("GET", p) if p.starts_with("/api/issues/") => Response::ok(get_body.clone()),
            ("POST", "/api/issues") => Response::ok(post_create_body.clone()),
            ("POST", p) if p.starts_with("/api/issues/") => Response::ok(post_update_body.clone()),
            _ => Response::status(404, r#"{"error":"Not Found"}"#),
        }
    })
}

#[test]
fn test_issue_update_verification_warning() {
    let old = yt_issue_json("1-1", "PROJ-123", "Old Summary", 1640000000000);
    let server = start_yt_server(old.clone(), old.clone(), old);
    let port = server.port();
    let home = temp_dir();

    track_in(&home)
        .args(["issue", "update", "PROJ-123", "--title", "New Summary"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{port}"))
        .assert()
        .success()
        .stderr(predicate::str::contains("warning: "))
        .stderr(predicate::str::contains("⚠").not())
        .stderr(predicate::str::contains("\x1b").not())
        .stderr(predicate::str::contains("New Summary"))
        .stderr(predicate::str::contains("Old Summary"));
}

#[test]
fn test_issue_create_verification_warning() {
    let mismatched = yt_issue_json("1-2", "PROJ-124", "Mismatched Summary", 1640000000000);
    let server = start_yt_server(mismatched.clone(), mismatched.clone(), mismatched);
    let port = server.port();
    let home = temp_dir();

    track_in(&home)
        .args([
            "issue",
            "create",
            "--project",
            "PROJ",
            "--title",
            "Original Summary",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{port}"))
        .assert()
        .success()
        .stderr(predicate::str::contains("warning: "))
        .stderr(predicate::str::contains("⚠").not())
        .stderr(predicate::str::contains("\x1b").not())
        .stderr(predicate::str::contains("Original Summary"))
        .stderr(predicate::str::contains("Mismatched Summary"));
}

#[test]
fn test_issue_update_verbose_diff() {
    let old_issue = yt_issue_json("1-1", "PROJ-123", "Old Summary", 1640000000000);
    let new_issue = yt_issue_json("1-1", "PROJ-123", "New Summary", 1640000000001);
    let server = start_yt_server(old_issue, new_issue.clone(), new_issue);
    let port = server.port();
    let home = temp_dir();

    track_in(&home)
        .args([
            "-o",
            "text",
            "issue",
            "update",
            "PROJ-123",
            "--title",
            "New Summary",
            "--verbose",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{port}"))
        .assert()
        .success()
        .stdout(predicate::str::contains("--- Change Summary ---"))
        .stdout(predicate::str::contains("Old Summary -> New Summary"));
}

/// A fake GitHub API for issue #42 of `o/r`: GET returns it in `initial_state`,
/// PATCH returns it in `final_state`. [`MockHttp::requests`] holds every
/// request it answered.
fn start_github_issue_server(initial_state: &'static str, final_state: &'static str) -> MockHttp {
    let issue = |state: &str| {
        serde_json::json!({
            "id": 1042, "number": 42, "title": "Ship it", "body": "", "state": state,
            "labels": [], "assignee": null, "assignees": [], "milestone": null,
            "created_at": "2024-01-15T10:30:00Z", "updated_at": "2024-01-15T12:00:00Z",
            "closed_at": null, "user": {"login": "reporter", "id": 2}, "pull_request": null
        })
        .to_string()
    };

    MockHttp::start(usize::MAX, move |request| {
        match (request.method.as_str(), request.target.as_str()) {
            ("GET", "/repos/o/r/issues/42") => Response::ok(issue(initial_state)),
            ("PATCH", "/repos/o/r/issues/42") => Response::ok(issue(final_state)),
            _ => Response::status(404, r#"{"message":"Not Found"}"#),
        }
    })
}

/// [`common::track_in`] `home`, configured by the environment for GitHub at
/// `port`.
fn track_github(home: &Path, port: u16) -> assert_cmd::Command {
    let mut cmd = track_in(home);
    cmd.args(["-b", "github"])
        .env("GITHUB_TOKEN", "test-token")
        .env("GITHUB_OWNER", "o")
        .env("GITHUB_REPO", "r")
        .env("GITHUB_API_URL", format!("http://127.0.0.1:{port}"));
    cmd
}

/// Without --status, start/complete resolve to the backend's stage defaults
/// (`open` / `closed`), verifying cleanly without false warnings.
#[test]
fn test_github_start_and_complete_default_to_open_and_closed() {
    for (action, initial, expected, expected_stage) in [
        ("complete", "open", "closed", "done"),
        ("start", "closed", "open", "todo"),
    ] {
        let server = start_github_issue_server(initial, expected);
        let home = temp_dir();

        track_github(&home, server.port())
            .args(["issue", action, "42"])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "status: {expected} [{expected_stage}]"
            )))
            .stderr(predicate::str::contains("warning:").not());

        let patch = server
            .requests()
            .into_iter()
            .find(|request| request.method == "PATCH")
            .map(|request| {
                format!(
                    "{} {} {}",
                    request.method,
                    request.target,
                    request.body_text()
                )
            })
            .unwrap_or_else(|| panic!("{action} sent no PATCH"));
        let body: serde_json::Value =
            serde_json::from_str(patch.splitn(3, ' ').nth(2).unwrap()).unwrap();
        assert_eq!(body["state"], expected, "{action}: {patch}");
    }
}

/// State names are compared case-insensitively, as every backend matches them.
#[test]
fn test_state_verification_ignores_case() {
    let server = start_github_issue_server("open", "closed");
    let home = temp_dir();

    track_github(&home, server.port())
        .args(["issue", "complete", "42", "--status", "Closed"])
        .assert()
        .success()
        .stderr(predicate::str::contains("warning:").not());
}

/// A transition that did not happen still warns.
#[test]
fn test_state_verification_warns_when_state_did_not_change() {
    let server = start_github_issue_server("open", "open");
    let home = temp_dir();

    track_github(&home, server.port())
        .args(["issue", "complete", "42"])
        .assert()
        .success()
        .stderr(predicate::str::contains("warning: "))
        .stderr(predicate::str::contains("⚠").not())
        .stderr(predicate::str::contains("\x1b").not())
        .stderr(predicate::str::contains("open"));
}
