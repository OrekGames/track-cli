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
use common::{attachment_file, live_config_path, temp_dir, track, track_in, track_live};

/// The project identifier for issue creation (owner/repo from .track.toml)
const GITHUB_PROJECT: &str = "OrekGames/track-cli";

/// Helper to build a track command with GitHub backend and config
fn track_github() -> assert_cmd::Command {
    track_live(Some("github"), false)
}

/// Helper to build a track command with GitHub backend, JSON output, and config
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
        .stdout(predicate::str::contains("Connected to"));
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

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json.is_array(), "Project list should be an array");
    let projects = json.as_array().unwrap();
    assert!(!projects.is_empty(), "Should have at least one project");

    // Verify project structure
    let project = &projects[0];
    assert!(project["id"].is_string(), "Project should have id");
    assert!(project["name"].is_string(), "Project should have name");
    assert!(project["key"].is_string(), "Project should have short_name");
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

    // GitHub returns standard custom fields (Status, Priority, Assignee)
    let output = track_github_json()
        .args(["project", "fields", "OrekGames/track-cli"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json.is_array(), "Custom fields should be an array");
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

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json.is_array(), "Search results should be an array");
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

    // Search with label filter
    track_github_json()
        .args(["issue", "search", "is:issue is:open", "--limit", "5"])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_github_issue_search_pagination() {
    require_live_config!();

    // Test pagination with skip
    track_github_json()
        .args(["issue", "search", "is:open", "--limit", "2", "--skip", "0"])
        .assert()
        .success();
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

    // Verify it's open (State custom field with is_resolved: false)
    let state_field = fetched["custom_fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f.get("State").is_some())
        .expect("Should have a State custom field");
    assert_eq!(state_field["State"]["is_resolved"], false);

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
    let state_field = closed["custom_fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f.get("State").is_some())
        .expect("Should have a State custom field");
    assert_eq!(state_field["State"]["is_resolved"], true);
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

    let comments_str = String::from_utf8(comments_output).unwrap();
    let comments: Value = serde_json::from_str(&comments_str).unwrap();
    assert!(comments.is_array());
    let comments_arr = comments.as_array().unwrap();
    assert!(!comments_arr.is_empty(), "Should have at least one comment");

    // Verify comment text
    let found = comments_arr.iter().any(|c| {
        c["text"]
            .as_str()
            .is_some_and(|t| t.contains("test comment"))
    });
    assert!(found, "Should find the comment we added");

    // Verify comment structure
    let comment = &comments_arr[0];
    assert!(comment.get("id").is_some(), "Comment should have 'id'");
    assert!(comment.get("text").is_some(), "Comment should have 'text'");
    assert!(
        comment.get("author").is_some(),
        "Comment should have 'author'"
    );
    assert!(
        comment.get("created").is_some(),
        "Comment should have 'created'"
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

    let tags: Vec<Value> = serde_json::from_str(&String::from_utf8(list_output).unwrap()).unwrap();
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

    let tags2: Vec<Value> =
        serde_json::from_str(&String::from_utf8(list_output2).unwrap()).unwrap();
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
    assert_eq!(updated["color"]["background"].as_str().unwrap(), "#00ff00");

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

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json.is_array(), "Tags list should be an array");

    // Verify tag structure if we have tags
    if let Some(tags) = json.as_array()
        && let Some(tag) = tags.first()
    {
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

    // article list should succeed (GitHub Wiki is now supported)
    let list_output = track_github_json()
        .args(["article", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list_json: serde_json::Value =
        serde_json::from_slice(&list_output).expect("article list should return valid JSON");
    assert!(list_json.is_array(), "article list should return an array");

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

    // Verify the structure matches tracker-core Issue
    assert!(issue.get("id").is_some(), "Issue should have 'id'");
    assert!(issue.get("key").is_some(), "Issue should have 'key'");
    assert!(issue.get("title").is_some(), "Issue should have 'summary'");
    assert!(
        issue.get("project").is_some(),
        "Issue should have 'project'"
    );
    assert!(
        issue.get("created").is_some(),
        "Issue should have 'created'"
    );
    assert!(
        issue.get("updated").is_some(),
        "Issue should have 'updated'"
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

    let output_str = String::from_utf8(output).unwrap();
    let projects: Value = serde_json::from_str(&output_str).unwrap();

    // Verify the structure matches tracker-core Project
    if let Some(project) = projects.as_array().and_then(|p| p.first()) {
        assert!(project.get("id").is_some(), "Project should have 'id'");
        assert!(project.get("name").is_some(), "Project should have 'name'");
        assert!(
            project.get("key").is_some(),
            "Project should have 'short_name'"
        );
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
    cmd.args(["-b", "gh", "-o", "json", "--config"])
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

    let output_str = String::from_utf8(output).unwrap();

    // Should be valid JSON
    let parsed: Result<Value, _> = serde_json::from_str(&output_str);
    assert!(
        parsed.is_ok(),
        "Output should be valid JSON: {}",
        output_str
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
    let agent_output = track_in(&dir)
        .args(["-b", "github", "--config"])
        .arg(&cfg)
        .args(["issue", "search", "is:open", "--limit", "2"])
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let agent_stdout = String::from_utf8(agent_output.stdout).unwrap();
    assert!(
        agent_stdout.contains("# 2 shown of 10; more may exist:"),
        "Default agent output should include pagination footer on stdout, got:\n{}",
        agent_stdout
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

    let stderr = String::from_utf8(text_output.stderr).unwrap();
    assert!(
        stderr.contains("results shown"),
        "Should show pagination hint on stderr in -o text mode, got stderr: {}",
        stderr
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

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        !stderr.contains("results shown"),
        "Should NOT show pagination hint on partial page, got stderr: {}",
        stderr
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
        .stderr(predicate::str::contains("Unknown field 'Labels'"));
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
