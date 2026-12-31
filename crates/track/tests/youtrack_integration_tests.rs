use predicates::prelude::*;
use serde_json::Value;
use std::fs;
use std::time::Duration;

mod common;
use common::http::MockHttp;
use common::{attachment_file, parse_jsonl_bytes, temp_dir, track, track_in, track_live};

#[test]
fn test_issue_get_with_json_output() {
    let dir = temp_dir();
    let mock_response = serde_json::json!({
        "id": "2-45",
        "idReadable": "PROJ-123",
        "summary": "Test issue",
        "description": "Test description",
        "project": {
            "id": "0-1",
            "name": "Test Project",
            "shortName": "PROJ"
        },
        "customFields": [],
        "tags": [],
        "created": 1640000000000i64,
        "updated": 1640000000000i64
    });

    let server = MockHttp::json(mock_response.to_string());
    let port = server.port();

    let output = track_in(&dir)
        .args(["--format", "jsonl", "issue", "get", "PROJ-123"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();
    // Output uses v3.0 domain JSON fields
    assert_eq!(json["key"], "PROJ-123");
    assert_eq!(json["title"], "Test issue");
}

#[test]
fn test_issue_get_with_text_output() {
    let dir = temp_dir();
    let mock_response = serde_json::json!({
        "id": "2-45",
        "idReadable": "PROJ-456",
        "summary": "Another test issue",
        "project": {
            "id": "0-1",
            "shortName": "PROJ"
        },
        "customFields": [],
        "tags": [],
        "created": 1640000000000i64,
        "updated": 1640000000000i64
    });

    let server = MockHttp::json(mock_response.to_string());
    let port = server.port();

    track_in(&dir)
        .args(["issue", "get", "PROJ-456"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout(predicate::str::contains("PROJ-456"))
        .stdout(predicate::str::contains("Another test issue"));
}

#[test]
fn test_issue_search_with_results() {
    let dir = temp_dir();
    // Search returns fewer items than the requested limit, so the optimized
    // YouTrack path should not issue a count request.
    let search_response = serde_json::json!([
        {
            "id": "2-1",
            "idReadable": "PROJ-1",
            "summary": "First issue",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [],
            "tags": [],
            "created": 1640000000000i64,
            "updated": 1640000000000i64
        },
        {
            "id": "2-2",
            "idReadable": "PROJ-2",
            "summary": "Second issue",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [],
            "tags": [],
            "created": 1640000000000i64,
            "updated": 1640000000000i64
        }
    ])
    .to_string();

    let server = MockHttp::sequence(vec![search_response]);
    let port = server.port();

    let output = track_in(&dir)
        .args([
            "--format",
            "jsonl",
            "issue",
            "search",
            "project: PROJ",
            "--limit",
            "10",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let items = parse_jsonl_bytes(&output);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["key"], "PROJ-1");
    assert_eq!(items[1]["key"], "PROJ-2");
}

#[test]
fn test_project_list_json() {
    let dir = temp_dir();
    let mock_response = serde_json::json!([
        {
            "id": "0-1",
            "name": "Test Project",
            "shortName": "PROJ",
            "description": "A test project"
        }
    ]);

    let server = MockHttp::json(mock_response.to_string());
    let port = server.port();

    let output = track_in(&dir)
        .args(["-o", "jsonl", "project", "list"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let projects = parse_jsonl_bytes(&output);
    assert_eq!(projects.len(), 1);
    // Output uses v3.0 domain JSON fields
    assert_eq!(projects[0]["key"], "PROJ");
}

#[test]
fn test_missing_url_configuration() {
    let dir = temp_dir();

    track_in(&dir)
        .args(["issue", "get", "PROJ-1"])
        .env("TRACKER_TOKEN", "test-token")
        .assert()
        .failure()
        .stderr(predicate::str::contains("URL not configured"));
}

#[test]
fn test_missing_token_configuration() {
    let dir = temp_dir();

    track_in(&dir)
        .args(["issue", "get", "PROJ-1"])
        .env("TRACKER_URL", "https://test.youtrack.cloud")
        .assert()
        .failure()
        .stderr(predicate::str::contains("token not configured"));
}

#[test]
fn test_issue_create_command_format() {
    track()
        .args(["issue", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--project"))
        .stdout(predicate::str::contains("--summary"))
        .stdout(predicate::str::contains("--description"));
}

#[test]
fn test_issue_update_command_format() {
    track()
        .args(["issue", "update", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--summary"))
        .stdout(predicate::str::contains("--description"));
}

#[test]
fn test_issue_search_with_limit_and_skip() {
    track()
        .args(["issue", "search", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--limit"))
        .stdout(predicate::str::contains("--skip"));
}

#[test]
fn test_output_format_option() {
    track()
        .args(["--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--format"))
        .stdout(predicate::str::contains("text"))
        .stdout(predicate::str::contains("jsonl"));
}

#[test]
fn test_global_options_available() {
    track()
        .args(["--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--url"))
        .stdout(predicate::str::contains("--token"))
        .stdout(predicate::str::contains("TRACKER_URL"))
        .stdout(predicate::str::contains("TRACKER_TOKEN"));
}

#[test]
fn test_issue_delete_command_exists() {
    track()
        .args(["issue", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("delete"))
        .stdout(predicate::str::contains("Delete work item(s) by key"));
}

#[test]
fn test_project_get_command_exists() {
    track()
        .args(["project", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("get"))
        .stdout(predicate::str::contains("Get project by key or ID"));
}

#[test]
fn test_invalid_subcommand() {
    track()
        .args(["invalid-command"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

#[test]
fn test_issue_get_requires_id() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["issue", "get"])
        .env("TRACKER_TOKEN", "test")
        .env("TRACKER_URL", "https://test.example.com")
        .assert()
        .failure()
        .stderr(predicate::str::contains("required"));
}

#[test]
fn test_issue_create_requires_project() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["issue", "create", "--summary", "Test"])
        .env("TRACKER_TOKEN", "test")
        .env("TRACKER_URL", "https://test.example.com")
        .assert()
        .failure()
        .stderr(predicate::str::contains("--project"));
}

#[test]
fn test_issue_create_requires_summary() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["issue", "create", "--project", "PROJ"])
        .env("TRACKER_TOKEN", "test")
        .env("TRACKER_URL", "https://test.example.com")
        .assert()
        .failure()
        .stderr(predicate::str::contains("--title"));
}

// Article command integration tests

#[test]
fn test_article_commands_exist() {
    track()
        .args(["article", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("get"))
        .stdout(predicate::str::contains("list"))
        .stdout(predicate::str::contains("search"))
        .stdout(predicate::str::contains("create"))
        .stdout(predicate::str::contains("update"))
        .stdout(predicate::str::contains("delete"));
}

#[test]
fn test_article_get_requires_id() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["article", "get"])
        .env("TRACKER_TOKEN", "test")
        .env("TRACKER_URL", "https://test.example.com")
        .assert()
        .failure()
        .stderr(predicate::str::contains("required"));
}

#[test]
fn test_article_create_requires_project() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["article", "create", "--summary", "Test Article"])
        .env("TRACKER_TOKEN", "test")
        .env("TRACKER_URL", "https://test.example.com")
        .assert()
        .failure()
        .stderr(predicate::str::contains("--project"));
}

#[test]
fn test_article_create_requires_summary() {
    let dir = temp_dir();
    track_in(&dir)
        .args(["article", "create", "--project", "KB"])
        .env("TRACKER_TOKEN", "test")
        .env("TRACKER_URL", "https://test.example.com")
        .assert()
        .failure()
        .stderr(predicate::str::contains("--title"));
}

#[test]
fn test_article_tree_command_exists() {
    track()
        .args(["article", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tree"));
}

#[test]
fn test_article_move_command_exists() {
    track()
        .args(["article", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("move"));
}

#[test]
fn test_article_attachments_command_exists() {
    track()
        .args(["article", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("attachments"));
}

#[test]
fn test_article_comment_command_exists() {
    track()
        .args(["article", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("comment"))
        .stdout(predicate::str::contains("comments"));
}

#[test]
fn test_article_get_with_json_output() {
    let dir = temp_dir();
    let mock_response = serde_json::json!({
        "id": "123-456",
        "idReadable": "KB-A-1",
        "summary": "Test Article",
        "content": "Article content here",
        "project": {
            "id": "0-1",
            "name": "Knowledge Base",
            "shortName": "KB"
        },
        "hasChildren": false,
        "tags": [],
        "created": 1640000000000i64,
        "updated": 1640000000000i64
    });

    let server = MockHttp::json(mock_response.to_string());
    let port = server.port();

    let output = track_in(&dir)
        .args(["--format", "jsonl", "article", "get", "KB-A-1"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();
    assert_eq!(json["key"], "KB-A-1");
    assert_eq!(json["title"], "Test Article");
}

#[test]
fn test_article_get_with_text_output() {
    let dir = temp_dir();
    let mock_response = serde_json::json!({
        "id": "123-456",
        "idReadable": "KB-A-2",
        "summary": "Another Test Article",
        "project": {
            "id": "0-1",
            "shortName": "KB"
        },
        "hasChildren": false,
        "tags": [],
        "created": 1640000000000i64,
        "updated": 1640000000000i64
    });

    let server = MockHttp::json(mock_response.to_string());
    let port = server.port();

    track_in(&dir)
        .args(["article", "get", "KB-A-2"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout(predicate::str::contains("KB-A-2"))
        .stdout(predicate::str::contains("Another Test Article"));
}

#[test]
fn test_article_list_with_results() {
    let dir = temp_dir();
    let mock_response = serde_json::json!([
        {
            "id": "123-1",
            "idReadable": "KB-A-1",
            "summary": "First Article",
            "project": {"id": "0-1", "shortName": "KB"},
            "hasChildren": false,
            "tags": [],
            "created": 1640000000000i64,
            "updated": 1640000000000i64
        },
        {
            "id": "123-2",
            "idReadable": "KB-A-2",
            "summary": "Second Article",
            "project": {"id": "0-1", "shortName": "KB"},
            "hasChildren": true,
            "tags": [],
            "created": 1640000000000i64,
            "updated": 1640000000000i64
        }
    ]);

    let server = MockHttp::json(mock_response.to_string());
    let port = server.port();

    let output = track_in(&dir)
        .args(["--format", "jsonl", "article", "list", "--limit", "10"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let docs = parse_jsonl_bytes(&output);
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0]["key"], "KB-A-1");
    assert_eq!(docs[1]["key"], "KB-A-2");
}

#[test]
fn test_article_search_with_query() {
    track()
        .args(["article", "search", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("QUERY"))
        .stdout(predicate::str::contains("--limit"))
        .stdout(predicate::str::contains("--skip"));
}

#[test]
fn test_article_create_command_format() {
    track()
        .args(["article", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--project"))
        .stdout(predicate::str::contains("--summary"))
        .stdout(predicate::str::contains("--content"))
        .stdout(predicate::str::contains("--body-file"))
        .stdout(predicate::str::contains("--parent"))
        .stdout(predicate::str::contains("--tag"));
}

#[test]
fn test_article_update_command_format() {
    track()
        .args(["article", "update", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--summary"))
        .stdout(predicate::str::contains("--content"))
        .stdout(predicate::str::contains("--body-file"));
}

// ============================================================================
// Shell Completions Tests
// ============================================================================

#[test]
fn test_completions_command_exists() {
    track()
        .args(["completions", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Generate shell completions"))
        .stdout(predicate::str::contains("bash"))
        .stdout(predicate::str::contains("zsh"))
        .stdout(predicate::str::contains("fish"));
}

#[test]
fn test_completions_bash_output() {
    track()
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("_track"))
        .stdout(predicate::str::contains("COMPREPLY"));
}

#[test]
fn test_completions_zsh_output() {
    track()
        .args(["completions", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("#compdef track"))
        .stdout(predicate::str::contains("_track"));
}

#[test]
fn test_completions_fish_output() {
    track()
        .args(["completions", "fish"])
        .assert()
        .success()
        .stdout(predicate::str::contains("complete -c track"));
}

#[test]
fn test_completions_no_config_required() {
    // Completions should work without any configuration
    track().args(["completions", "bash"]).assert().success();
}

// ============================================================================
// Pagination Hint Tests
// ============================================================================

#[test]
fn test_pagination_hint_on_full_page() {
    let dir = temp_dir();
    // YouTrack search: first request = search results, second request = count
    // because the full page needs a best-effort total for the hint.
    let count_response = serde_json::json!({ "count": 10 }).to_string();
    let search_response = serde_json::json!([
        {
            "id": "2-1", "idReadable": "PROJ-1", "summary": "Issue 1",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        },
        {
            "id": "2-2", "idReadable": "PROJ-2", "summary": "Issue 2",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        }
    ])
    .to_string();

    let server = MockHttp::sequence(vec![
        search_response.clone(),
        count_response.clone(),
        search_response,
        count_response,
    ]);
    let port = server.port();

    let default_output = track_in(&dir)
        .args(["issue", "search", "project: PROJ", "--limit", "2"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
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
        default_stdout.contains("# 2 shown of 10; more may exist:")
            && default_stdout.contains("--all"),
        "Default compact text output should include pagination footer on stdout, got:\n{default_stdout}"
    );

    let output = track_in(&dir)
        .args([
            "-o",
            "text",
            "issue",
            "search",
            "project: PROJ",
            "--limit",
            "2",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let text_stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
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
fn test_no_pagination_hint_on_partial_page() {
    let dir = temp_dir();
    // Return fewer items than limit -- no count request needed, complete footer on stdout.
    let search_response = serde_json::json!([
        {
            "id": "2-1", "idReadable": "PROJ-1", "summary": "Issue 1",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        },
        {
            "id": "2-2", "idReadable": "PROJ-2", "summary": "Issue 2",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        }
    ])
    .to_string();

    let server = MockHttp::sequence(vec![search_response]);
    let port = server.port();

    let output = track_in(&dir)
        .args(["issue", "search", "project: PROJ", "--limit", "10"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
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

#[test]
fn test_json_mode_says_when_a_page_is_full() {
    let dir = temp_dir();
    let count_response = serde_json::json!({ "count": 10 }).to_string();
    let search_response = serde_json::json!([
        {
            "id": "2-1", "idReadable": "PROJ-1", "summary": "Issue 1",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        },
        {
            "id": "2-2", "idReadable": "PROJ-2", "summary": "Issue 2",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        }
    ])
    .to_string();

    let server = MockHttp::sequence(vec![
        search_response.clone(),
        count_response,
        search_response,
    ]);
    let port = server.port();

    // Single-page JSONL keeps stdout pure JSONL (1 object per line) and stderr quiet.
    let page_output = track_in(&dir)
        .args([
            "--format",
            "jsonl",
            "issue",
            "search",
            "project: PROJ",
            "--limit",
            "2",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    assert!(
        page_output.stderr.is_empty(),
        "Single-page JSONL mode should keep stderr quiet, got: {}",
        String::from_utf8_lossy(&page_output.stderr)
    );
    let page_items = parse_jsonl_bytes(&page_output.stdout);
    assert_eq!(page_items.len(), 2);

    // When --all hits TRACK_MAX_RESULTS in JSONL mode, a plain warning is emitted on stderr.
    let capped_output = track_in(&dir)
        .args([
            "--format",
            "jsonl",
            "issue",
            "search",
            "project: PROJ",
            "--all",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .env("TRACK_MAX_RESULTS", "1")
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let stderr = String::from_utf8(capped_output.stderr).unwrap();
    assert!(
        stderr.contains("warning: 1 results shown (cut at TRACK_MAX_RESULTS=1); more exist:"),
        "Capped --all in JSONL mode must warn on stderr, got: {stderr}"
    );
    let capped_items = parse_jsonl_bytes(&capped_output.stdout);
    assert_eq!(capped_items.len(), 1);
}

#[test]
fn test_pagination_hint_shows_total() {
    let dir = temp_dir();
    let count_response = serde_json::json!({ "count": 10 }).to_string();
    let search_response = serde_json::json!([
        {
            "id": "2-1", "idReadable": "PROJ-1", "summary": "Issue 1",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        },
        {
            "id": "2-2", "idReadable": "PROJ-2", "summary": "Issue 2",
            "project": {"id": "0-1", "shortName": "PROJ"},
            "customFields": [], "tags": [],
            "created": 1640000000000i64, "updated": 1640000000000i64
        }
    ])
    .to_string();

    let server = MockHttp::sequence(vec![
        search_response.clone(),
        count_response.clone(),
        search_response,
        count_response,
    ]);
    let port = server.port();

    let default_output = track_in(&dir)
        .args(["issue", "search", "project: PROJ", "--limit", "2"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let default_stdout = String::from_utf8(default_output.stdout).unwrap();
    assert!(
        default_stdout.contains("# 2 shown of 10;"),
        "Default compact text output should include total count in footer, got:\n{default_stdout}"
    );

    let output = track_in(&dir)
        .args([
            "-o",
            "text",
            "issue",
            "search",
            "project: PROJ",
            "--limit",
            "2",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();

    let text_stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        text_stdout.contains("# 2 shown of 10;"),
        "Explicit -o text output should include total count in stdout footer, got:\n{text_stdout}"
    );
    assert!(
        stderr.is_empty(),
        "Explicit -o text should keep stderr empty, got: {stderr}"
    );
}

// ============================================================================
// Live Integration Tests (YouTrack)
//
// These tests run against a real YouTrack instance and are ignored by default.
// To run them:
//   cargo test --package track --test youtrack_integration_tests -- --ignored
//
// Prerequisites:
//   - Ensure .track.toml in the project root contains a [youtrack] section with:
//     [youtrack]
//     url = "https://your-instance.youtrack.cloud"
//     token = "perm-your-token"
//
//   - Have at least one project (e.g., "track-cli")
// ============================================================================

/// The default project shortName for YouTrack tests
const YOUTRACK_PROJECT: &str = "OGIT";

/// Helper to build a track command with YouTrack config (default backend)
fn track_yt() -> assert_cmd::Command {
    track_live(None, false)
}

/// Helper to build a track command with YouTrack config + JSONL output
fn track_yt_json() -> assert_cmd::Command {
    track_live(None, true)
}

// ============================================================================
// Connection & Configuration
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_config_test_command() {
    require_live_config!();

    track_yt()
        .args(["config", "test"])
        .assert()
        .success()
        .stdout(predicate::str::contains("connected "));
}

// ============================================================================
// Project Operations
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_project_list() {
    require_live_config!();

    let output = track_yt_json()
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
fn test_youtrack_project_list_text_output() {
    require_live_config!();

    track_yt()
        .args(["project", "list"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

#[test]
#[ignore]
fn test_youtrack_project_get() {
    require_live_config!();

    let output = track_yt_json()
        .args(["project", "get", YOUTRACK_PROJECT])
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
fn test_youtrack_project_custom_fields() {
    require_live_config!();

    let output = track_yt_json()
        .args(["project", "fields", YOUTRACK_PROJECT])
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
// Issue CRUD Operations
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_issue_create_and_delete() {
    require_live_config!();

    // Create an issue
    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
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
    assert!(!issue_id.is_empty(), "Created issue should have key");

    // Get the issue we just created
    let get_output = track_yt_json()
        .args(["issue", "get", issue_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let get_str = String::from_utf8(get_output).unwrap();
    let fetched: Value = serde_json::from_str(&get_str).unwrap();
    assert_eq!(fetched["title"], "Integration Test Issue - DELETE ME");

    // Delete the issue
    track_yt()
        .args(["issue", "delete", issue_id])
        .assert()
        .success();

    // Verify deletion - should fail to get
    track_yt()
        .args(["issue", "get", issue_id])
        .assert()
        .failure();
}

#[test]
#[ignore]
fn test_youtrack_issue_attachment_upload_and_list() {
    require_live_config!();

    let file = attachment_file("youtrack", "issue");

    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Attachment Integration Test Issue - DELETE ME",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let issue_id = created["key"].as_str().unwrap();

    let upload_output = track_yt_json()
        .args(["issue", "attach", issue_id])
        .arg(&file)
        .args(["--name", "track-live-youtrack-attachment.txt"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let uploaded = parse_jsonl_bytes(&upload_output);
    assert_eq!(uploaded[0]["name"], "track-live-youtrack-attachment.txt");

    let list_output = track_yt_json()
        .args(["issue", "attachments", issue_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listed = parse_jsonl_bytes(&list_output);
    assert!(
        listed
            .iter()
            .any(|att| att["name"] == "track-live-youtrack-attachment.txt")
    );

    let _ = fs::remove_file(&file);
    let _ = track_yt().args(["issue", "delete", issue_id]).assert();
}

#[test]
#[ignore]
fn test_youtrack_issue_update() {
    require_live_config!();

    // Create an issue
    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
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
    let issue_id = created["key"].as_str().unwrap().to_string();

    // Update the issue
    track_yt()
        .args([
            "issue",
            "update",
            &issue_id,
            "--summary",
            "Updated Test Issue Summary",
            "--description",
            "Updated description via integration test",
        ])
        .assert()
        .success();

    // Verify update
    let get_output = track_yt_json()
        .args(["issue", "get", &issue_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let get_str = String::from_utf8(get_output).unwrap();
    let fetched: Value = serde_json::from_str(&get_str).unwrap();
    assert_eq!(fetched["title"], "Updated Test Issue Summary");

    // Clean up
    track_yt()
        .args(["issue", "delete", &issue_id])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_youtrack_issue_search() {
    require_live_config!();

    let output = track_yt_json()
        .args([
            "issue",
            "search",
            &format!("project: {YOUTRACK_PROJECT} #Unresolved"),
            "--limit",
            "5",
        ])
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
fn test_youtrack_issue_search_pagination() {
    require_live_config!();

    let output = track_yt_json()
        .args([
            "issue",
            "search",
            &format!("project: {YOUTRACK_PROJECT}"),
            "--limit",
            "1",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let results = parse_jsonl_bytes(&output);
    assert!(
        results.len() <= 1,
        "Should return at most 1 result with --limit 1, got {}",
        results.len()
    );
}

#[test]
#[ignore]
fn test_youtrack_issue_get_shortcut() {
    require_live_config!();

    // Create an issue
    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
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
    let issue_id = created["key"].as_str().unwrap().to_string();

    // Use the shortcut: `track <ID>` instead of `track issue get <ID>`
    track_yt()
        .arg(&issue_id)
        .assert()
        .success()
        .stdout(predicate::str::contains("Test Shortcut Access"));

    // Clean up
    track_yt()
        .args(["issue", "delete", &issue_id])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_youtrack_issue_get_with_full_flag() {
    require_live_config!();

    // Create an issue
    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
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
    let issue_id = created["key"].as_str().unwrap().to_string();

    // Get with --full flag
    let full_output = track_yt_json()
        .args(["issue", "get", &issue_id, "--full"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let full_str = String::from_utf8(full_output).unwrap();
    let full: Value = serde_json::from_str(&full_str).unwrap();

    // --full returns a WorkItemView with item + optional relations / comments
    assert!(
        full.get("item").is_some(),
        "Full output should include item"
    );
    assert!(
        full.get("relations").is_some() || full.get("comments").is_some(),
        "Full output should include relations or comments"
    );

    // Clean up
    track_yt()
        .args(["issue", "delete", &issue_id])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_youtrack_issue_get_not_found() {
    require_live_config!();

    track_yt()
        .args(["issue", "get", "NONEXIST-99999"])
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
fn test_youtrack_invalid_project() {
    require_live_config!();

    track_yt()
        .args([
            "issue",
            "create",
            "-p",
            "NONEXISTENT-PROJECT-XYZ",
            "-s",
            "Should fail",
        ])
        .assert()
        .failure();
}

// ============================================================================
// Issue Linking
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_issue_link() {
    require_live_config!();

    // Create two issues
    let create1_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Link Test Issue 1",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create2_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Link Test Issue 2",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let issue1: Value = serde_json::from_str(&String::from_utf8(create1_output).unwrap()).unwrap();
    let issue2: Value = serde_json::from_str(&String::from_utf8(create2_output).unwrap()).unwrap();
    let id1 = issue1["key"].as_str().unwrap().to_string();
    let id2 = issue2["key"].as_str().unwrap().to_string();

    // Link the issues
    track_yt()
        .args(["issue", "link", &id1, &id2, "-t", "relates"])
        .assert()
        .success();

    // Verify link exists via --full get
    let get_output = track_yt_json()
        .args(["issue", "get", &id1, "--full"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let get_str = String::from_utf8(get_output).unwrap();
    let fetched: Value = serde_json::from_str(&get_str).unwrap();
    if let Some(relations) = fetched["relations"].as_array() {
        assert!(
            !relations.is_empty(),
            "Issue should have at least one relation"
        );
    }

    // Clean up
    for id in [&id1, &id2] {
        track_yt().args(["issue", "delete", id]).assert().success();
    }
}

#[test]
#[ignore]
fn test_youtrack_issue_link_subtask() {
    require_live_config!();

    // Create parent and child
    let parent_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Subtask Parent Issue",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let child_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Subtask Child Issue",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parent: Value = serde_json::from_str(&String::from_utf8(parent_output).unwrap()).unwrap();
    let child: Value = serde_json::from_str(&String::from_utf8(child_output).unwrap()).unwrap();
    let parent_id = parent["key"].as_str().unwrap().to_string();
    let child_id = child["key"].as_str().unwrap().to_string();

    // Link as subtask (child is subtask of parent)
    track_yt()
        .args(["issue", "link", &child_id, &parent_id, "-t", "subtask"])
        .assert()
        .success();

    // Clean up
    for id in [&child_id, &parent_id] {
        track_yt().args(["issue", "delete", id]).assert().success();
    }
}

#[test]
#[ignore]
fn test_youtrack_issue_link_parent() {
    require_live_config!();

    // Create parent and child
    let parent_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Parent Link Parent Issue",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let child_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Parent Link Child Issue",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parent: Value = serde_json::from_str(&String::from_utf8(parent_output).unwrap()).unwrap();
    let child: Value = serde_json::from_str(&String::from_utf8(child_output).unwrap()).unwrap();
    let parent_id = parent["key"].as_str().unwrap().to_string();
    let child_id = child["key"].as_str().unwrap().to_string();

    // Link as parent (parent_id is parent of child_id)
    track_yt()
        .args(["issue", "link", &parent_id, &child_id, "-t", "parent"])
        .assert()
        .success();

    // Clean up
    for id in [&child_id, &parent_id] {
        track_yt().args(["issue", "delete", id]).assert().success();
    }
}

// ============================================================================
// Comment Operations
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_issue_comments() {
    require_live_config!();

    // Create an issue
    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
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
    let issue_id = created["key"].as_str().unwrap().to_string();

    // Add a comment
    track_yt()
        .args([
            "issue",
            "comment",
            &issue_id,
            "-m",
            "This is a test comment from integration tests",
        ])
        .assert()
        .success();

    // Get comments
    let comments_output = track_yt_json()
        .args(["issue", "comments", &issue_id])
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

    // Clean up
    track_yt()
        .args(["issue", "delete", &issue_id])
        .assert()
        .success();
}

// ============================================================================
// Tag Operations
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_tags_list() {
    require_live_config!();

    let output = track_yt_json()
        .args(["tags", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let _tags = parse_jsonl_bytes(&output);
}

#[test]
#[ignore]
fn test_youtrack_tags_list_text_output() {
    require_live_config!();

    track_yt().args(["tags", "list"]).assert().success();
}

#[test]
#[ignore]
fn test_youtrack_tags_create_and_delete() {
    require_live_config!();

    let tag_name = format!(
        "test-tag-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            % 100000
    );

    // Create a tag
    let output = track_yt_json()
        .args(["tags", "create", &tag_name])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let created: Value = serde_json::from_str(&String::from_utf8(output).unwrap()).unwrap();
    assert_eq!(created["name"].as_str().unwrap(), tag_name);

    // Verify it shows in list
    let list_output = track_yt_json()
        .args(["tags", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tags = parse_jsonl_bytes(&list_output);
    assert!(
        tags.iter().any(|t| t["name"].as_str() == Some(&*tag_name)),
        "Created tag should appear in list"
    );

    // Delete the tag
    track_yt()
        .args(["tags", "delete", &tag_name])
        .assert()
        .success();

    // Verify it's gone
    let list_output2 = track_yt_json()
        .args(["tags", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tags2 = parse_jsonl_bytes(&list_output2);
    assert!(
        !tags2.iter().any(|t| t["name"].as_str() == Some(&*tag_name)),
        "Deleted tag should not appear in list"
    );
}

#[test]
#[ignore]
fn test_youtrack_tags_update() {
    require_live_config!();

    let tag_name = format!(
        "test-upd-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            % 100000
    );

    let new_name = format!("{tag_name}-renamed");

    // Create a tag
    track_yt_json()
        .args(["tags", "create", &tag_name])
        .assert()
        .success();

    // Update its name
    track_yt_json()
        .args(["tags", "update", &tag_name, "--new-name", &new_name])
        .assert()
        .success();

    // Verify the renamed tag exists
    let list_output = track_yt_json()
        .args(["tags", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tags = parse_jsonl_bytes(&list_output);
    assert!(
        tags.iter().any(|t| t["name"].as_str() == Some(&*new_name)),
        "Renamed tag should appear in list"
    );

    // Clean up
    track_yt()
        .args(["tags", "delete", &new_name])
        .assert()
        .success();
}

// ============================================================================
// Articles / Knowledge Base (YouTrack-specific)
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_article_create_and_delete() {
    require_live_config!();

    // Create an article
    let create_output = track_yt_json()
        .args([
            "article",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Integration Test Article - DELETE ME",
            "--content",
            "This is test article content.",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let article_id = created["key"].as_str().unwrap().to_string();
    assert!(!article_id.is_empty(), "Article should have key");

    // Get the article
    let get_output = track_yt_json()
        .args(["article", "get", &article_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let get_str = String::from_utf8(get_output).unwrap();
    let fetched: Value = serde_json::from_str(&get_str).unwrap();
    assert_eq!(fetched["title"], "Integration Test Article - DELETE ME");

    // Delete the article
    track_yt()
        .args(["article", "delete", &article_id])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_youtrack_article_search() {
    require_live_config!();

    let output = track_yt_json()
        .args([
            "article",
            "search",
            &format!("project: {YOUTRACK_PROJECT}"),
            "--limit",
            "5",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let results = parse_jsonl_bytes(&output);
    assert!(
        results.len() <= 5,
        "Article search should respect --limit 5"
    );
}

#[test]
#[ignore]
fn test_youtrack_article_comments() {
    require_live_config!();

    // Create an article
    let create_output = track_yt_json()
        .args([
            "article",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Article Comment Test",
            "--content",
            "Content for comment test.",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let created: Value = serde_json::from_str(&create_str).unwrap();
    let article_id = created["key"].as_str().unwrap().to_string();

    // Add a comment
    track_yt()
        .args([
            "article",
            "comment",
            &article_id,
            "-m",
            "Test article comment from integration tests",
        ])
        .assert()
        .success();

    // Get comments
    let comments_output = track_yt_json()
        .args(["article", "comments", &article_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let comments_arr = parse_jsonl_bytes(&comments_output);
    assert!(
        !comments_arr.is_empty(),
        "Should have at least one article comment"
    );

    // Clean up
    track_yt()
        .args(["article", "delete", &article_id])
        .assert()
        .success();
}

// ============================================================================
// CLI Aliases
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_cli_aliases() {
    require_live_config!();

    // `p ls` should work as alias for `project list`
    track_yt()
        .args(["p", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());

    // `i s` should work as alias for `issue search`
    track_yt()
        .args([
            "i",
            "s",
            &format!("project: {YOUTRACK_PROJECT}"),
            "--limit",
            "1",
        ])
        .assert()
        .success();
}

// ============================================================================
// Output Format
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_json_output_parseable() {
    require_live_config!();

    let output = track_yt_json()
        .args(["project", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let projects = parse_jsonl_bytes(&output);
    assert!(!projects.is_empty());
}

#[test]
#[ignore]
fn test_youtrack_text_output_readable() {
    require_live_config!();

    // Compact text output for project list uses TSV header + completeness footer
    track_yt()
        .args(["project", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("# key\tname\tdescription"))
        .stdout(predicate::str::contains("shown, complete"));
}

// ============================================================================
// Feature Parity / Structure
// ============================================================================

#[test]
#[ignore]
fn test_youtrack_issue_structure() {
    require_live_config!();

    // Create an issue
    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Structure Test Issue",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let create_str = String::from_utf8(create_output).unwrap();
    let json: Value = serde_json::from_str(&create_str).unwrap();

    // Verify core v3 WorkItem structure
    assert!(json.get("id").is_some(), "Issue should have 'id'");
    assert!(json.get("key").is_some(), "Issue should have 'key'");
    assert!(json.get("title").is_some(), "Issue should have 'title'");
    assert!(json.get("project").is_some(), "Issue should have 'project'");
    assert!(
        json.get("created_at").is_some(),
        "Issue should have 'created_at'"
    );
    assert!(
        json.get("updated_at").is_some(),
        "Issue should have 'updated_at'"
    );

    // Clean up
    let issue_id = json["key"].as_str().unwrap();
    track_yt()
        .args(["issue", "delete", issue_id])
        .assert()
        .success();
}

#[test]
#[ignore]
fn test_youtrack_project_structure() {
    require_live_config!();

    let output = track_yt_json()
        .args(["project", "get", YOUTRACK_PROJECT])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();

    assert!(json.get("id").is_some(), "Project should have 'id'");
    assert!(json.get("name").is_some(), "Project should have 'name'");
    assert!(json.get("key").is_some(), "Project should have 'key'");
}

#[test]
#[ignore]
fn test_youtrack_comment_structure() {
    require_live_config!();

    // Create an issue and add a comment
    let create_output = track_yt_json()
        .args([
            "issue",
            "create",
            "-p",
            YOUTRACK_PROJECT,
            "-s",
            "Comment Structure Test",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let created: Value = serde_json::from_str(&String::from_utf8(create_output).unwrap()).unwrap();
    let issue_id = created["key"].as_str().unwrap().to_string();

    // Add a comment
    track_yt()
        .args([
            "issue",
            "comment",
            &issue_id,
            "-m",
            "Structure test comment",
        ])
        .assert()
        .success();

    // Get comments and verify structure
    let comments_output = track_yt_json()
        .args(["issue", "comments", &issue_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let comments_arr = parse_jsonl_bytes(&comments_output);
    assert!(!comments_arr.is_empty());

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
    track_yt()
        .args(["issue", "delete", &issue_id])
        .assert()
        .success();
}

// ============================================================================
// Unlink Tests
// ============================================================================

fn unlink_server() -> MockHttp {
    use common::http::Response;
    MockHttp::start(2, |req| match (req.method.as_str(), req.path()) {
        ("GET", "/api/issues/PROJ-123/links") => Response::ok(
            serde_json::json!([{
                "id":"142-3t", "linkType":{"id":"142-3","name":"Relates"},
                "issues":[{"id":"2-456","idReadable":"PROJ-456"}]
            }])
            .to_string(),
        ),
        ("DELETE", "/api/issues/PROJ-123/links/142-3t/issues/2-456") => Response::ok(""),
        _ => Response::not_found(),
    })
}

#[test]
fn test_unlink_text_output() {
    let dir = temp_dir();
    let server = unlink_server();
    let port = server.port();

    track_in(&dir)
        .args(["issue", "unlink", "PROJ-123", "142-3t/PROJ-456"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout(predicate::str::contains("PROJ-123"))
        .stdout(predicate::str::contains("unlinked"))
        .stdout(predicate::str::contains("142-3t/PROJ-456"));
}

#[test]
fn test_unlink_json_output() {
    let dir = temp_dir();
    let server = unlink_server();
    let port = server.port();

    let output = track_in(&dir)
        .args([
            "--format",
            "jsonl",
            "issue",
            "unlink",
            "PROJ-123",
            "142-3t/PROJ-456",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let output_str = String::from_utf8(output).unwrap();
    let json: Value = serde_json::from_str(&output_str).unwrap();
    assert_eq!(json["success"], true);
    assert_eq!(json["from"], "PROJ-123");
    assert_eq!(json["relation_id"], "142-3t/PROJ-456");
}

#[test]
fn test_unlink_invalid_link_id_format() {
    let dir = temp_dir();
    // A link ID without "/" is invalid for YouTrack — the trait_impl rejects it
    // before making any HTTP call, so no mock server is needed.
    track_in(&dir)
        .args(["issue", "unlink", "PROJ-123", "bad-id-no-slash"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", "http://127.0.0.1:1")
        .timeout(Duration::from_secs(5))
        .assert()
        .failure()
        .stderr(predicate::str::contains("expected format"));
}

#[test]
fn test_unlink_alias_ul() {
    let dir = temp_dir();
    let server = unlink_server();
    let port = server.port();

    track_in(&dir)
        .args(["issue", "ul", "PROJ-123", "142-3t/PROJ-456"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout(predicate::str::contains("unlinked"));
}

// ============================================================================
// Link Type Mapping Tests (mock-based)
// ============================================================================

/// Mock response for GET /api/issues/{id}/links — returns link buckets
/// that the client uses to find the correct bucket ID for a link type.
fn mock_link_buckets_response() -> String {
    serde_json::json!([
        {
            "id": "100-0b",
            "direction": "BOTH",
            "linkType": {
                "id": "100-0",
                "name": "Relates",
                "sourceToTarget": "relates to",
                "targetToSource": "is related to",
                "directed": false
            },
            "issues": []
        },
        {
            "id": "101-0o",
            "direction": "OUTWARD",
            "linkType": {
                "id": "101-0",
                "name": "Depend",
                "sourceToTarget": "depends on",
                "targetToSource": "is required for",
                "directed": true
            },
            "issues": []
        },
        {
            "id": "101-0i",
            "direction": "INWARD",
            "linkType": {
                "id": "101-0",
                "name": "Depend",
                "sourceToTarget": "depends on",
                "targetToSource": "is required for",
                "directed": true
            },
            "issues": []
        },
        {
            "id": "102-0o",
            "direction": "OUTWARD",
            "linkType": {
                "id": "102-0",
                "name": "Duplicate",
                "sourceToTarget": "duplicates",
                "targetToSource": "is duplicated by",
                "directed": true
            },
            "issues": []
        },
        {
            "id": "103-0b",
            "direction": "BOTH",
            "linkType": {
                "id": "103-0",
                "name": "clones",
                "sourceToTarget": "clones",
                "targetToSource": "is cloned by",
                "directed": false
            },
            "issues": []
        }
    ])
    .to_string()
}

#[test]
fn test_youtrack_link_relates_text_output() {
    let dir = temp_dir();
    // YouTrack link requires 2 calls: GET links (find bucket ID), POST add issue to link
    let responses = vec![
        mock_link_buckets_response(), // GET /api/issues/PROJ-1/links
        String::new(),                // POST /api/issues/PROJ-1/links/100-0b/issues
    ];
    let server = MockHttp::sequence(responses);
    let port = server.port();

    track_in(&dir)
        .args(["issue", "link", "PROJ-1", "PROJ-2", "-t", "relates"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout(predicate::str::contains("PROJ-1"))
        .stdout(predicate::str::contains("relates_to"))
        .stdout(predicate::str::contains("PROJ-2"));
}

#[test]
fn test_youtrack_link_depends_json_output() {
    let dir = temp_dir();
    let responses = vec![
        mock_link_buckets_response(), // GET /api/issues/PROJ-1/links
        String::new(),                // POST /api/issues/PROJ-1/links/101-0o/issues
    ];
    let server = MockHttp::sequence(responses);
    let port = server.port();

    let output = track_in(&dir)
        .args([
            "-o", "jsonl", "issue", "link", "PROJ-1", "PROJ-2", "-t", "depends",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json: Value = serde_json::from_str(&String::from_utf8(output).unwrap()).unwrap();
    assert_eq!(json["success"], true);
    assert_eq!(json["from"], "PROJ-1");
    assert_eq!(json["to"], "PROJ-2");
    assert_eq!(json["kind"], "blocked_by");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path(), "/api/issues/PROJ-1/links/101-0o/issues");
    assert_eq!(
        requests[1].body_json(),
        serde_json::json!({"idReadable":"PROJ-2"})
    );
}

#[test]
fn test_youtrack_link_required_uses_inward_direction() {
    let dir = temp_dir();
    let responses = vec![
        mock_link_buckets_response(), // GET /api/issues/PROJ-1/links
        String::new(),                // POST /api/issues/PROJ-1/links/101-0i/issues
    ];
    let server = MockHttp::sequence(responses);
    let port = server.port();

    let output = track_in(&dir)
        .args([
            "-o", "jsonl", "issue", "link", "PROJ-1", "PROJ-2", "-t", "required",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json: Value = serde_json::from_str(&String::from_utf8(output).unwrap()).unwrap();
    assert_eq!(json["success"], true);
    assert_eq!(json["kind"], "blocks");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path(), "/api/issues/PROJ-1/links/101-0i/issues");
    assert_eq!(
        requests[1].body_json(),
        serde_json::json!({"idReadable":"PROJ-2"})
    );
}

#[test]
fn test_youtrack_link_custom_type_passthrough() {
    let dir = temp_dir();
    // Custom type "clones" gets passed through with BOTH direction.
    // The mock returns a matching "clones" bucket for BOTH direction.
    let responses = vec![
        mock_link_buckets_response(), // GET links — "clones" has BOTH direction
        String::new(),                // POST add issue
    ];
    let server = MockHttp::sequence(responses);
    let port = server.port();

    let output = track_in(&dir)
        .args([
            "-o", "jsonl", "issue", "link", "PROJ-1", "PROJ-2", "-t", "clones",
        ])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{}", port))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json: Value = serde_json::from_str(&String::from_utf8(output).unwrap()).unwrap();
    assert_eq!(json["success"], true);
    assert_eq!(json["kind"], "clones");
}

#[test]
fn test_get_full_reads_comments_past_the_first_page() {
    let dir = temp_dir();
    // 130 comments: a full first page of 100, then 30. The newest are on the
    // second page, which `issue get --full` used to never request.
    let comments = |range: std::ops::RangeInclusive<usize>| {
        Value::Array(
            range
                .map(|n| {
                    serde_json::json!({
                        "id": format!("c{n}"),
                        "text": format!("comment {n}"),
                        "author": {"login": "john.doe", "name": "John Doe"},
                        "created": 1640000000000i64
                    })
                })
                .collect(),
        )
        .to_string()
    };
    let issue = serde_json::json!({
        "id": "2-1", "idReadable": "PROJ-1", "summary": "Busy issue",
        "project": {"id": "0-1", "shortName": "PROJ"},
        "customFields": [], "tags": [],
        "created": 1640000000000i64, "updated": 1640000000000i64
    })
    .to_string();

    // Only comment requests carry `$skip`.
    let server = MockHttp::routes(
        8,
        vec![
            ("$skip=100", comments(101..=130)),
            ("$skip=0", comments(1..=100)),
            ("/links?", "[]".to_string()),
            ("/api/issues/PROJ-1?", issue),
        ],
    );
    let port = server.port();

    let output = track_in(&dir)
        .args(["issue", "get", "PROJ-1", "--full"])
        .env("TRACKER_TOKEN", "test-token")
        .env("TRACKER_URL", format!("http://127.0.0.1:{port}"))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();

    assert!(stdout.contains("\ncomments (130):"), "{stdout}");
    assert!(stdout.contains("john.doe:\n    comment 130"), "{stdout}");
    assert!(stdout.contains("john.doe:\n    comment 1\n"), "{stdout}");
    let comment_requests = server
        .targets()
        .iter()
        .filter(|target| target.contains("/comments?"))
        .count();
    assert_eq!(comment_requests, 2);
}
