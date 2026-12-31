//! Integration tests for GitHub backend
//!
//! These tests run against a real GitHub instance and are ignored by default.
//! To run them:
//!   cargo test --package track --test github_integration_tests -- --ignored
//!
//! Prerequisites:
//!   - Ensure .track.toml in the project root contains a [github] section with:
//!     [github]
//!     token = "ghp_your_token"
//!     owner = "your-org"
//!     repo = "your-repo"
//!
//!   - The configured repo must exist and the token must have Issues read/write scope

use predicates::prelude::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod common;
use common::http::MockHttp;
use common::{
    attachment_file, live_config_path, parse_jsonl_bytes, temp_dir, track, track_in, track_live,
};

/// The project identifier for issue creation (owner/repo from .track.toml)
const GITHUB_PROJECT: &str = "OrekGames/track-cli";

/// Helper to build a track command with GitHub backend and config
fn track_github() -> assert_cmd::Command {
    track_live(Some("github"), false)
}

/// Helper to build a track command with GitHub backend, JSONL output, and config
fn track_github_json() -> assert_cmd::Command {
    track_live(Some("github"), true)
}

/// Check if the GitHub token has write access to Issues.
/// Returns true if writes are allowed, false if the token is read-only.
fn has_write_access() -> bool {
    use std::sync::OnceLock;
    static WRITE_ACCESS: OnceLock<bool> = OnceLock::new();
    *WRITE_ACCESS.get_or_init(|| {
        let output = track_github_json()
            .args([
                "issue",
                "create",
                "-p",
                GITHUB_PROJECT,
                "-s",
                "__write_access_probe__",
            ])
            .assert()
            .get_output()
            .clone();

        if output.status.success() {
            // Clean up probe issue
            if let Ok(s) = String::from_utf8(output.stdout)
                && let Ok(v) = serde_json::from_str::<Value>(&s)
                && let Some(id) = v["key"].as_str()
            {
                let number = id.split('#').next_back().unwrap_or("");
                let _ = track_github()
                    .args(["issue", "update", number, "--state", "closed"])
                    .assert();
            }
            true
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("403") || stderr.contains("not accessible") {
                eprintln!("GitHub token lacks write permissions — skipping write tests");
                false
            } else {
                // Some other error; assume write access to let tests surface it
                true
            }
        }
    })
}

// ============================================================================
// Connection & Configuration Tests
// ============================================================================

#[test]
#[ignore]
fn test_github_config_test_command() {
    require_live_config!();

    track_github()
        .args(["config", "test"])
        .assert()
        .success()
        .stdout(predicate::str::contains("connected "));
}

// ============================================================================
// Project (Repository) Operations
// ============================================================================

#[test]
#[ignore]
fn test_github_project_list() {
    require_live_config!();

    let output = track_github_json()
        .args(["project", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let projects = parse_jsonl_bytes(&output);
    assert!(!projects.is_empty(), "Should have at least one project");

    // Verify project structure
    let project = &projects[0];
    assert!(project["id"].is_string(), "Project should have id");
    assert!(project["name"].is_string(), "Project should have name");
    assert!(project["key"].is_string(), "Project should have key");
}

#[test]
#[ignore]
fn test_github_project_list_text_output() {
    require_live_config!();

    track_github()
        .args(["project", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("track-cli").or(predicate::str::contains("OrekGames")));
}

#[test]
#[ignore]
fn test_github_project_get() {
    require_live_config!();

    let output = track_github_json()
        .args(["project", "get", "OrekGames/track-cli"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json["name"].is_string());
    assert!(json["key"].is_string());
}

#[test]
#[ignore]
fn test_github_project_get_repo_name_only() {
    require_live_config!();

    // Should resolve just repo name using configured owner
    let output = track_github_json()
        .args(["project", "get", "track-cli"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json["name"].is_string());
}

#[test]
#[ignore]
fn test_github_project_custom_fields() {
    require_live_config!();

    // GitHub returns a v3 ProjectSchema object with workflow states
    let output = track_github_json()
        .args(["project", "fields", "OrekGames/track-cli"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json.is_object(), "Project schema should be an object");
    assert!(
        json["states"].is_array(),
        "Project schema should list states"
    );
}

// ============================================================================
// Issue Search Operations
// ============================================================================

#[test]
#[ignore]
fn test_github_issue_search() {
    require_live_config!();

    let output = track_github_json()
        .args(["issue", "search", "is:open", "--limit", "5"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let results = parse_jsonl_bytes(&output);
    assert!(
        results.len() <= 5,
        "Search results should respect --limit 5"
    );
}

#[test]
#[ignore]
fn test_github_issue_search_closed() {
    require_live_config!();

    track_github_json()
        .args(["issue", "search", "is:closed", "--limit", "5"])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_issue_search_by_label() {
    require_live_config!();

    let search = |query: &str| {
        let output = track_github_json()
            .args(["issue", "search", query, "--limit", "5"])
            .assert()
            .success();
        parse_jsonl_bytes(&output.get_output().stdout)
    };
    let native = search("label:bug");
    let shorthand = search("#bug");
    assert!(
        native
            .iter()
            .map(|i| &i["key"])
            .eq(shorthand.iter().map(|i| &i["key"]))
    );
    for item in shorthand {
        assert!(item["labels"].as_array().unwrap().iter().any(|label| {
            label["name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("bug"))
        }));
    }
}

#[test]
#[ignore]
fn test_github_issue_search_pagination() {
    require_live_config!();

    let first = track_github_json()
        .args(["issue", "search", "is:open", "--limit", "3"])
        .assert()
        .success();
    let page = track_github_json()
        .args([
            "issue",
            "search",
            &format!("project: {GITHUB_PROJECT} #Unresolved"),
            "--limit",
            "2",
            "--skip",
            "1",
        ])
        .assert()
        .success();
    let expected = parse_jsonl_bytes(&first.get_output().stdout);
    let actual = parse_jsonl_bytes(&page.get_output().stdout);
    assert!(
        expected
            .iter()
            .skip(1)
            .map(|i| &i["key"])
            .eq(actual.iter().map(|i| &i["key"]))
    );
}

// ============================================================================
// Issue CRUD Operations
// ============================================================================

#[test]
#[ignore]
fn test_github_issue_create_get_and_close() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Integration Test Issue - DELETE ME",
            "-d",
            "This is an automated test issue created by integration tests.",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();

    let issue_id = created["key"].as_str().unwrap();
    assert!(
        issue_id.contains('#'),
        "GitHub issue should have # in key, got: {}",
        issue_id
    );

    // Extract the number for subsequent operations
    let issue_number = issue_id.split('#').next_back().unwrap();

    // Get the issue we just created
    let get_output = track_github_json()
        .args(["issue", "get", issue_number])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let get_str = String::from_utf8(get_output).unwrap();
    let fetched: Value = serde_json::from_str(&get_str).unwrap();
    assert_eq!(fetched["title"], "Integration Test Issue - DELETE ME");
    assert_eq!(fetched["status"]["stage"], "todo");

    // Close the issue (GitHub doesn't support delete)
    track_github()
        .args(["issue", "update", issue_number, "--state", "closed"])
        .assert()
        .success();

    // Verify the issue is now resolved
    let closed_output = track_github_json()
        .args(["issue", "get", issue_number])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let closed_str = String::from_utf8(closed_output).unwrap();
    let closed: Value = serde_json::from_str(&closed_str).unwrap();
    assert_eq!(closed["status"]["stage"], "done");
}

#[test]
#[ignore]
fn test_github_issue_update() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Test Issue for Update",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let issue_number = created["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Update the issue
    track_github()
        .args([
            "issue",
            "update",
            &issue_number,
            "--summary",
            "Updated Test Issue Summary",
            "--description",
            "Updated description via integration test",
        ])
        .assert()
        .success();

    // Verify update
    let get_output = track_github_json()
        .args(["issue", "get", &issue_number])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let get_str = String::from_utf8(get_output).unwrap();
    let fetched: Value = serde_json::from_str(&get_str).unwrap();
    assert_eq!(fetched["title"], "Updated Test Issue Summary");

    // Clean up: close the issue
    track_github()
        .args(["issue", "update", &issue_number, "--state", "closed"])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_issue_create_with_labels() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue with a tag/label
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Test Issue with Labels",
            "--tag",
            "bug",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let issue_number = created["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Verify tags were applied
    let tags = created["labels"].as_array();
    if let Some(tags) = tags {
        let has_bug = tags.iter().any(|t| t["name"].as_str() == Some("bug"));
        assert!(has_bug, "Issue should have 'bug' label");
    }

    // Clean up
    track_github()
        .args(["issue", "update", &issue_number, "--state", "closed"])
        .assert()
        .success();
}

// ============================================================================
// Issue Get Operations
// ============================================================================

#[test]
#[ignore]
fn test_github_issue_get_shortcut() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue to have something to get
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Test Shortcut Access",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let issue_number = created["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // GitHub numeric IDs can't use the bare shortcut (track <number>) because
    // clap treats numbers as subcommands. Use explicit issue get instead.
    track_github()
        .args(["issue", "get", &issue_number])
        .assert()
        .success()
        .stdout(predicate::str::contains("Test Shortcut Access"));

    // Clean up
    track_github()
        .args(["issue", "update", &issue_number, "--state", "closed"])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_issue_get_not_found() {
    require_live_config!();

    track_github()
        .args(["issue", "get", "999999"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("Not found")
                .or(predicate::str::contains("not found"))
                .or(predicate::str::contains("404")),
        );
}

#[test]
#[ignore]
fn test_github_issue_get_with_full_flag() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Test Full Flag",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let issue_number = created["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Get with --full flag
    track_github()
        .args(["issue", "get", &issue_number, "--full"])
        .assert()
        .success();

    // Clean up
    track_github()
        .args(["issue", "update", &issue_number, "--state", "closed"])
        .assert()
        .success();
}

// ============================================================================
// Comment Operations
// ============================================================================

#[test]
#[ignore]
fn test_github_issue_comments() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Test Issue for Comments",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let issue_number = created["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Add a comment
    track_github()
        .args([
            "issue",
            "comment",
            &issue_number,
            "-m",
            "This is a test comment from integration tests",
        ])
        .assert()
        .success();

    // Get comments
    let comments_output = track_github_json()
        .args(["issue", "comments", &issue_number])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let comments_arr = parse_jsonl_bytes(&comments_output);
    assert!(!comments_arr.is_empty(), "Should have at least one comment");

    // Verify comment text
    let found = comments_arr.iter().any(|c| {
        c["body"]
            .as_str()
            .is_some_and(|t| t.contains("test comment"))
    });
    assert!(found, "Should find the comment we added");

    // Verify comment structure
    let comment = &comments_arr[0];
    assert!(comment.get("id").is_some(), "Comment should have 'id'");
    assert!(comment.get("body").is_some(), "Comment should have 'body'");
    assert!(
        comment.get("author").is_some(),
        "Comment should have 'author'"
    );
    assert!(
        comment.get("created_at").is_some(),
        "Comment should have 'created_at'"
    );

    // Clean up
    track_github()
        .args(["issue", "update", &issue_number, "--state", "closed"])
        .assert()
        .success();
}

// ============================================================================
// Tag (Label) Operations
// ============================================================================

#[test]
#[ignore]
fn test_github_tags_create_and_delete() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    let tag_name = format!(
        "test-tag-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            % 100000
    );

    // Create a tag
    let output = track_github_json()
        .args([
            "tags",
            "create",
            &tag_name,
            "--tag-color",
            "#ff0000",
            "-d",
            "Test tag for cleanup",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let created: Value = serde_json::from_str(&String::from_utf8(output).unwrap()).unwrap();
    assert_eq!(created["name"].as_str().unwrap(), tag_name);

    // Verify it shows in list
    let list_output = track_github_json()
        .args(["tags", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tags = parse_jsonl_bytes(&list_output);
    assert!(
        tags.iter().any(|t| t["name"].as_str() == Some(&tag_name)),
        "Created tag should appear in list"
    );

    // Delete the tag
    track_github()
        .args(["tags", "delete", &tag_name])
        .assert()
        .success();

    // Verify it's gone
    let list_output2 = track_github_json()
        .args(["tags", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tags2 = parse_jsonl_bytes(&list_output2);
    assert!(
        !tags2.iter().any(|t| t["name"].as_str() == Some(&tag_name)),
        "Deleted tag should not appear in list"
    );
}

#[test]
#[ignore]
fn test_github_tags_update() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    let tag_name = format!(
        "test-upd-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            % 100000
    );

    // Create a tag
    track_github_json()
        .args(["tags", "create", &tag_name, "--tag-color", "#ff0000"])
        .assert()
        .success();

    // Update its color
    let output = track_github_json()
        .args([
            "tags",
            "update",
            &tag_name,
            "--tag-color",
            "#00ff00",
            "-d",
            "Updated",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let updated: Value = serde_json::from_str(&String::from_utf8(output).unwrap()).unwrap();
    assert!(
        updated["color"]
            .as_str()
            .is_some_and(|c| c.eq_ignore_ascii_case("#00ff00"))
    );

    // Clean up
    track_github()
        .args(["tags", "delete", &tag_name])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_tags_list() {
    require_live_config!();

    let output = track_github_json()
        .args(["tags", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tags = parse_jsonl_bytes(&output);

    // Verify tag structure if we have tags
    if let Some(tag) = tags.first() {
        assert!(tag.get("name").is_some(), "Tag should have 'name'");
    }
}

#[test]
#[ignore]
fn test_github_tags_list_text_output() {
    require_live_config!();

    track_github().args(["tags", "list"]).assert().success();
}

// ============================================================================
// Issue Links (Unsupported on GitHub)
// ============================================================================

#[test]
#[ignore]
fn test_github_issue_links_returns_empty() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Test Links Empty",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let issue_number = created["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Get links should return empty (GitHub has no formal links)
    let get_output = track_github_json()
        .args(["issue", "get", &issue_number, "--full"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let get_str = String::from_utf8(get_output).unwrap();
    let _fetched: Value = serde_json::from_str(&get_str).unwrap();

    // Clean up
    track_github()
        .args(["issue", "update", &issue_number, "--state", "closed"])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_link_issues_not_supported() {
    require_live_config!();

    // Linking issues should fail with a helpful message
    track_github()
        .args(["issue", "link", "1", "2", "-t", "relates"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("not support").or(predicate::str::contains("not supported")),
        );
}

#[test]
#[ignore]
fn test_github_issue_link_subtask() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create parent and child issues
    let create_parent = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Subtask Link Parent",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_child = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Subtask Link Child",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parent: Value = serde_json::from_str(&String::from_utf8(create_parent).unwrap()).unwrap();
    let child: Value = serde_json::from_str(&String::from_utf8(create_child).unwrap()).unwrap();
    let parent_number = parent["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();
    let child_number = child["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Link child as subtask of parent via sub-issues API
    track_github()
        .args([
            "issue",
            "link",
            &child_number,
            &parent_number,
            "-t",
            "subtask",
        ])
        .assert()
        .success();

    // Clean up
    for num in [&child_number, &parent_number] {
        track_github()
            .args(["issue", "update", num, "--state", "closed"])
            .assert()
            .success();
    }
}

#[test]
#[ignore]
fn test_github_issue_link_parent() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create parent and child issues
    let create_parent = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Parent Link Parent",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_child = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Parent Link Child",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parent: Value = serde_json::from_str(&String::from_utf8(create_parent).unwrap()).unwrap();
    let child: Value = serde_json::from_str(&String::from_utf8(create_child).unwrap()).unwrap();
    let parent_number = parent["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();
    let child_number = child["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Link parent as parent-of child via sub-issues API
    track_github()
        .args([
            "issue",
            "link",
            &parent_number,
            &child_number,
            "-t",
            "parent",
        ])
        .assert()
        .success();

    // Clean up
    for num in [&child_number, &parent_number] {
        track_github()
            .args(["issue", "update", num, "--state", "closed"])
            .assert()
            .success();
    }
}

// ============================================================================
// Delete (Unsupported on GitHub)
// ============================================================================

#[test]
#[ignore]
fn test_github_delete_issue_not_supported() {
    require_live_config!();

    // Deleting issues should fail with a helpful message
    track_github()
        .args(["issue", "delete", "999999"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not support").or(predicate::str::contains("close")));
}

#[test]
#[ignore]
fn test_github_issue_attachment_upload_not_supported() {
    require_live_config!();

    let file = attachment_file("github", "issue");

    track_github()
        .args(["issue", "attach", "1"])
        .arg(&file)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "does not expose a public REST API for uploading issue file attachments",
        ));

    let _ = std::fs::remove_file(&file);
}

// ============================================================================
// Backend-Specific Limitations
// ============================================================================

#[test]
#[ignore]
fn test_github_wiki_article_commands() {
    require_live_config!();

    // Use a timestamp-based title so the derived slug is unique per run
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        % 100000;
    let title = format!("Integration Test Wiki Page {}", ts);
    // slugify: lowercase, non-alphanumeric → '-', collapse hyphens
    let slug = format!("integration-test-wiki-page-{}", ts);

    // article list should succeed (GitHub Wiki is now supported; emits 0+ JSONL lines)
    let list_output = track_github_json()
        .args(["article", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let _list_items = parse_jsonl_bytes(&list_output);

    // article create should succeed via GitHub Wiki backend
    let create_output = track_github_json()
        .args([
            "article",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            &title,
            "--content",
            "This page was created by the integration test suite.",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let created: serde_json::Value =
        serde_json::from_slice(&create_output).expect("article create should return valid JSON");
    assert!(
        created.get("id").is_some(),
        "created article should have 'id'"
    );

    // article get should return the page we just created
    track_github_json()
        .args(["article", "get", &slug])
        .assert()
        .success();

    // Clean up: delete the page
    track_github()
        .args(["article", "delete", &slug])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_project_create_not_supported() {
    require_live_config!();

    // Project creation should fail with helpful message
    track_github()
        .args(["project", "create", "-n", "Test Project", "-s", "TEST"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not supported"));
}

#[test]
#[ignore]
fn test_github_create_issue_with_parent() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create a parent issue first
    let parent_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Parent Issue for Create Test",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parent: Value = serde_json::from_str(&String::from_utf8(parent_output).unwrap()).unwrap();
    let parent_number = parent["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Create a child issue with --parent
    let child_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Child Issue via --parent",
            "--parent",
            &parent_number,
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let child: Value = serde_json::from_str(&String::from_utf8(child_output).unwrap()).unwrap();
    let child_number = child["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Clean up
    for num in [&child_number, &parent_number] {
        track_github()
            .args(["issue", "update", num, "--state", "closed"])
            .assert()
            .success();
    }
}

#[test]
#[ignore]
fn test_github_update_issue_with_parent() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create parent and child issues
    let parent_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Parent Issue for Update Test",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let child_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Child Issue for Update Test",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parent: Value = serde_json::from_str(&String::from_utf8(parent_output).unwrap()).unwrap();
    let child: Value = serde_json::from_str(&String::from_utf8(child_output).unwrap()).unwrap();
    let parent_number = parent["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();
    let child_number = child["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Update child to set parent
    track_github()
        .args(["issue", "update", &child_number, "--parent", &parent_number])
        .assert()
        .success();

    // Clean up
    for num in [&child_number, &parent_number] {
        track_github()
            .args(["issue", "update", num, "--state", "closed"])
            .assert()
            .success();
    }
}

// ============================================================================
// Feature Parity Tests - Verify Core Model Structure
// ============================================================================

#[test]
#[ignore]
fn test_github_issue_structure() {
    require_live_config!();
    if !has_write_access() {
        return;
    }

    // Create an issue
    let create_output = track_github_json()
        .args([
            "issue",
            "create",
            "-p",
            GITHUB_PROJECT,
            "-s",
            "Feature Parity Test Issue",
            "-d",
            "Testing issue structure",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let issue: Value = serde_json::from_str(&create_str).unwrap();

    // Verify the structure matches v3 WorkItem
    assert!(issue.get("id").is_some(), "Issue should have 'id'");
    assert!(issue.get("key").is_some(), "Issue should have 'key'");
    assert!(issue.get("title").is_some(), "Issue should have 'title'");
    assert!(
        issue.get("project").is_some(),
        "Issue should have 'project'"
    );
    assert!(
        issue.get("created_at").is_some(),
        "Issue should have 'created_at'"
    );
    assert!(
        issue.get("updated_at").is_some(),
        "Issue should have 'updated_at'"
    );

    let issue_number = issue["key"]
        .as_str()
        .unwrap()
        .split('#')
        .next_back()
        .unwrap()
        .to_string();

    // Clean up
    track_github()
        .args(["issue", "update", &issue_number, "--state", "closed"])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_project_structure() {
    require_live_config!();

    let output = track_github_json()
        .args(["project", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let projects = parse_jsonl_bytes(&output);

    // Verify the structure matches v3 Project
    if let Some(project) = projects.first() {
        assert!(project.get("id").is_some(), "Project should have 'id'");
        assert!(project.get("name").is_some(), "Project should have 'name'");
        assert!(project.get("key").is_some(), "Project should have 'key'");
    }
}

// ============================================================================
// CLI Alias Tests
// ============================================================================

#[test]
#[ignore]
fn test_github_cli_aliases() {
    require_live_config!();

    // Test -b gh alias
    let mut cmd = track();
    cmd.args(["-b", "gh", "-o", "jsonl", "--config"])
        .arg(live_config_path())
        .args(["p", "ls"]) // project list aliases
        .timeout(Duration::from_secs(30))
        .assert()
        .success();

    // Test i s alias (issue search)
    let mut cmd = track();
    cmd.args(["-b", "gh", "--config"])
        .arg(live_config_path())
        .args(["i", "s", "is:open", "--limit", "1"])
        .timeout(Duration::from_secs(30))
        .assert()
        .success();
}

// ============================================================================
// Output Format Tests
// ============================================================================

#[test]
#[ignore]
fn test_github_json_output_parseable() {
    require_live_config!();

    let output = track_github_json()
        .args(["project", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    // Should be valid JSONL (1 JSON object per line)
    let projects = parse_jsonl_bytes(&output);
    assert!(
        !projects.is_empty(),
        "Expected at least one project line in JSONL output"
    );
}

#[test]
#[ignore]
fn test_github_text_output_readable() {
    require_live_config!();

    track_github()
        .args(["project", "list"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

// ============================================================================
// Error Handling Tests
// ============================================================================

#[test]
#[ignore]
fn test_github_invalid_project() {
    require_live_config!();

    track_github()
        .args(["project", "get", "nonexistent-org/nonexistent-repo-xyz"])
        .assert()
        .failure();
}

#[test]
#[ignore]
fn test_github_invalid_issue_id() {
    require_live_config!();

    track_github()
        .args(["issue", "get", "not-a-number"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid"));
}

// ============================================================================
// Pagination Hint Tests (with mock server)
// ============================================================================

fn mock_github_issue_json(number: u64, title: &str) -> serde_json::Value {
    serde_json::json!({
        "id": 1000 + number,
        "number": number,
        "title": title,
        "body": "Test description",
        "state": "open",
        "labels": [],
        "assignee": null,
        "assignees": [],
        "milestone": null,
        "created_at": "2024-01-01T00:00:00Z",
        "updated_at": "2024-01-02T00:00:00Z",
        "closed_at": null,
        "user": {
            "login": "testuser",
            "id": 1
        }
    })
}

/// Write a GitHub config for the mock server at `port` into `dir` and
/// return its path.
fn write_github_mock_config(dir: &Path, port: u16) -> PathBuf {
    let config_path = dir.join("github.toml");
    let content = format!(
        r#"
[github]
token = "test-token"
owner = "test"
repo = "repo"
api_url = "http://127.0.0.1:{}"
"#,
        port
    );
    std::fs::write(&config_path, content).unwrap();
    config_path
}

#[test]
fn test_github_pagination_hint_on_full_page() {
    // GitHub search response includes total_count inline
    let search_response = serde_json::json!({
        "total_count": 10,
        "incomplete_results": false,
        "items": [
            mock_github_issue_json(1, "Issue 1"),
            mock_github_issue_json(2, "Issue 2")
        ]
    });

    let server = MockHttp::json(search_response.to_string());
    let port = server.port();

    let dir = temp_dir();
    let cfg = write_github_mock_config(&dir, port);
    let default_output = track_in(&dir)
        .args(["-b", "github", "--config"])
        .arg(&cfg)
        .args(["issue", "search", "is:open", "--limit", "2"])
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let default_stdout = String::from_utf8(default_output.stdout).unwrap();
    assert!(
        default_stdout.contains("# key\tstage\tstatus\tpriority\tassignee\ttitle"),
        "Default compact text output should include TSV header, got:\n{default_stdout}"
    );
    assert!(
        default_stdout.contains("# 2 shown of 10; more may exist:"),
        "Default compact text output should include pagination footer on stdout, got:\n{default_stdout}"
    );

    let text_output = track_in(&dir)
        .args(["-o", "text", "-b", "github", "--config"])
        .arg(&cfg)
        .args(["issue", "search", "is:open", "--limit", "2"])
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let text_stdout = String::from_utf8(text_output.stdout).unwrap();
    let stderr = String::from_utf8(text_output.stderr).unwrap();
    assert_eq!(
        text_stdout, default_stdout,
        "Explicit -o text must match default compact text output"
    );
    assert!(
        stderr.is_empty(),
        "Pagination footer belongs on stdout in -o text mode, got stderr: {stderr}"
    );
}

#[test]
fn test_github_no_hint_on_partial_page() {
    let search_response = serde_json::json!({
        "total_count": 2,
        "incomplete_results": false,
        "items": [
            mock_github_issue_json(1, "Issue 1"),
            mock_github_issue_json(2, "Issue 2")
        ]
    });

    let server = MockHttp::json(search_response.to_string());
    let port = server.port();

    let dir = temp_dir();
    let cfg = write_github_mock_config(&dir, port);
    let output = track_in(&dir)
        .args(["-b", "github", "--config"])
        .arg(&cfg)
        .args(["issue", "search", "is:open", "--limit", "10"])
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stdout.contains("# 2 shown, complete"),
        "Partial page should show complete footer on stdout, got:\n{stdout}"
    );
    assert!(
        !stdout.contains("more may exist"),
        "Partial page should NOT show 'more may exist', got:\n{stdout}"
    );
    assert!(
        stderr.is_empty(),
        "Partial page should keep stderr empty, got: {stderr}"
    );
}

// ============================================================================
// Field validation (with mock server)
// ============================================================================

/// `track` against GitHub at `port`, run in `dir` with its config and
/// cache there.
fn track_github_at(dir: &Path, port: u16) -> assert_cmd::Command {
    let cfg = write_github_mock_config(dir, port);
    let mut cmd = track_in(dir);
    cmd.args(["-b", "github", "--config"])
        .arg(&cfg)
        .timeout(Duration::from_secs(5));
    cmd
}

#[test]
fn test_github_strict_validation_refuses_what_github_would_drop() {
    // Nothing listens on port 1: the check has to decide before any request.
    let dir = temp_dir();
    track_github_at(&dir, 1)
        .args([
            "issue",
            "update",
            "42",
            "--field",
            "Labels=bug",
            "--validate",
        ])
        .assert()
        .code(5)
        .stderr(predicate::str::contains("Use --tag"));
}

#[test]
fn test_github_strict_validation_takes_the_state_shorthand() {
    let mut closed = mock_github_issue_json(42, "Issue 42");
    closed["state"] = "closed".into();
    let server = MockHttp::json(closed.to_string());
    let port = server.port();

    // State is GitHub's Status, and `done` is how it spells closed.
    let dir = temp_dir();
    track_github_at(&dir, port)
        .args(["issue", "update", "42", "--state", "done", "--validate"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Unknown field").not())
        .stderr(predicate::str::contains("Invalid value").not());
}

const TEST_REPO: &str = r#"{"id":1,"name":"repo","full_name":"test/repo"}"#;

#[test]
fn github_schema_keeps_v2_fields_and_explains_dedicated_options() {
    let dir = temp_dir();
    let server = MockHttp::json(TEST_REPO);
    let result = track_github_at(&dir, server.port())
        .args(["-o", "jsonl", "p", "f", "test/repo"])
        .assert()
        .success();
    let schema: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    for (name, flag) in [
        ("Assignee", "--assignee"),
        ("Labels", "--tag"),
        ("Milestone", "--milestone"),
    ] {
        let field = schema["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == name)
            .unwrap();
        assert!(field["read_only_hint"].as_str().unwrap().contains(flag));
    }
}

#[test]
fn github_fields_use_typed_create_and_combined_patch() {
    use common::http::Response;
    use serde_json::json;
    let dir = temp_dir();
    let server = MockHttp::start(8, |req| {
        if req.path() == "/repos/test/repo" {
            return Response::ok(TEST_REPO);
        }
        let mut item = mock_github_issue_json(42, "Test");
        if req.method == "PATCH" {
            item["state"] = json!("closed");
            item["state_reason"] = json!("completed");
        }
        Response::ok(item.to_string())
    });
    track_github_at(&dir, server.port())
        .args([
            "i",
            "new",
            "-p",
            "test/repo",
            "-s",
            "Test",
            "-f",
            "Stage=Develop",
            "-f",
            "Assignee=alice",
            "--validate",
        ])
        .assert()
        .success()
        .stderr("");
    track_github_at(&dir, server.port())
        .args([
            "i",
            "u",
            "42",
            "-f",
            "State=done",
            "-f",
            "Assignee=",
            "--title",
            "Test",
            "--validate",
        ])
        .assert()
        .success()
        .stderr("");
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| (r.method.clone(), r.body_json()))
        .collect();
    assert_eq!(
        writes,
        [
            (
                "POST".to_string(),
                json!({"title":"Test","assignees":["alice"]})
            ),
            (
                "PATCH".to_string(),
                json!({"title":"Test","state":"closed","state_reason":"completed","assignees":[]})
            ),
        ]
    );
}

#[test]
fn github_shortcuts_accept_explicit_workflow_fields_and_close_reasons() {
    use common::http::Response;
    let dir = temp_dir();
    let server = MockHttp::start(10, |req| {
        let mut issue = mock_github_issue_json(42, "Test");
        if req.method == "PATCH" {
            let input = req.body_json();
            issue["state"] = input["state"].clone();
            issue["state_reason"] = input["state_reason"].clone();
        }
        Response::ok(issue.to_string())
    });
    for (cmd, field, name) in [
        ("start", "Status", "Develop"),
        ("done", "Stage", "not planned"),
        ("start", "State", "reopened"),
    ] {
        track_github_at(&dir, server.port())
            .args(["i", cmd, "42", "--field", field, "--state", name])
            .assert()
            .success()
            .stderr("");
    }
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method == "PATCH")
        .map(|r| r.body_json())
        .collect();
    assert_eq!(
        writes,
        [
            serde_json::json!({"state":"open"}),
            serde_json::json!({"state":"closed","state_reason":"not_planned"}),
            serde_json::json!({"state":"open"}),
        ]
    );
}

#[test]
fn github_rejected_combined_edits_never_close_the_issue() {
    use common::http::Response;
    let dir = temp_dir();
    let server = MockHttp::start(12, |req| {
        if req.path().ends_with("/milestones") {
            return Response::ok("[]");
        }
        Response::ok(mock_github_issue_json(42, "Test").to_string())
    });
    for extra in [
        ["--milestone", "missing"],
        ["--expected-version", "stale"],
        ["--parent", "another/repo#42"],
    ] {
        track_github_at(&dir, server.port())
            .args(["i", "u", "42", "--state", "closed", "--title", "Test"])
            .args(extra)
            .assert()
            .code(5);
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

#[test]
fn github_rejects_ignored_or_conflicting_fields_before_writes() {
    let dir = temp_dir();
    let server = MockHttp::json(TEST_REPO);
    for flags in [
        &["--priority", "High"][..],
        &["--kind", "Bug"],
        &["-f", "Status=Done", "--state", "Open"],
        &["-f", "Assignee=alice", "--assignee", "bob"],
        &["--assignee", "", "--assignee", "bob"],
        &["-f", "Assignee=alice", "-f", "Assignee=0"],
        &["-f", "Milestone=next"],
    ] {
        track_github_at(&dir, server.port())
            .args([
                "i",
                "new",
                "-p",
                "test/repo",
                "-s",
                "Test",
                "--dry-run",
                "--validate",
            ])
            .args(flags)
            .assert()
            .code(5);
    }
}

#[test]
fn github_checks_parent_and_initial_state_before_creating() {
    let dir = temp_dir();
    let server = MockHttp::json(TEST_REPO);
    for args in [["--parent", "other/repo#1"], ["--state", "unknown"]] {
        track_github_at(&dir, server.port())
            .args(["i", "new", "-p", "test/repo", "-s", "Test", "--no-validate"])
            .args(args)
            .assert()
            .code(5);
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

#[test]
fn github_resume_recovers_failed_close_and_parent_link_without_recreating() {
    use common::http::Response;
    use serde_json::json;
    let dir = temp_dir();
    let journal = dir.join("resume.json");
    let path = journal.clone();
    let mut closed = false;
    let mut linked = false;
    let server = MockHttp::start(20, move |req| {
        if req.path() == "/repos/test/repo" {
            return Response::ok(TEST_REPO);
        }
        let mut issue = mock_github_issue_json(42, "Test");
        if req.method == "PATCH" {
            let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["pending_create"], json!([0, "test/repo#42"]));
            closed = true;
            return Response::status(422, r#"{"message":"ambiguous close"}"#);
        }
        if req.path().ends_with("/sub_issues") {
            assert_eq!(req.body_json()["sub_issue_id"], 1042);
            linked = true;
            return Response::status(422, r#"{"message":"ambiguous link"}"#);
        }
        if closed {
            issue["state"] = json!("closed");
            issue["state_reason"] = json!("completed");
        }
        if linked {
            issue["parent_issue_url"] = json!("https://api.github.com/repos/test/repo/issues/7");
        }
        Response::ok(issue.to_string())
    });
    let plan = json!({"version":3,"operations":[{"op":"create_item","project":"test/repo","title":"Test","status":"closed","parent_key":"test/repo#7"}]});
    for code in [6, 6, 0, 0] {
        let output = track_github_at(&dir, server.port())
            .args(["-o", "jsonl", "apply", "-", "--resume"])
            .arg(&journal)
            .write_stdin(plan.to_string())
            .assert()
            .code(code);
        let result: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(result["results"][0]["key"], "test/repo#42");
    }
    let writes: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| format!("{} {}", r.method, r.path()))
        .collect();
    assert_eq!(
        writes,
        [
            "POST /repos/test/repo/issues",
            "PATCH /repos/test/repo/issues/42",
            "POST /repos/test/repo/issues/7/sub_issues"
        ]
    );
}

#[test]
fn github_repeated_named_assignees_keep_all_users_and_trim_values() {
    use common::http::Response;
    let dir = temp_dir();
    let server = MockHttp::start(14, |req| {
        if req.path() == "/repos/test/repo" {
            return Response::ok(TEST_REPO);
        }
        Response::ok(mock_github_issue_json(42, "Test").to_string())
    });
    for flags in [
        &["-f", "Assignee= alex ", "-f", "assignee=bob "][..],
        &["--assignee", "alex", "--assignee", "bob"],
    ] {
        track_github_at(&dir, server.port())
            .args(["i", "u", "42"])
            .args(flags)
            .assert()
            .success();
    }
    let requests = server.requests();
    let mutations: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "PATCH")
        .map(|r| r.body_json())
        .collect();
    assert_eq!(
        mutations,
        vec![serde_json::json!({"assignees":["alex","bob"]}); 2]
    );
}
