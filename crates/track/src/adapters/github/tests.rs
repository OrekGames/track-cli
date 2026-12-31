//! Synchronous unit tests for `GitHubAdapter` using `MockHttp` (zero `tokio`/`wiremock`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::convert::{
    GitHubIssue, GitHubTimelineEvent, compile_query, github_issue_to_work_item,
    github_timeline_to_events,
};
use super::wiki::GitHubWiki;
use super::{GitHubAdapter, is_rate_limit_error};
use crate::adapters::test_http::{MockHttp, Response as MockResponse};
use crate::domain::{
    AssigneeFilter, AttributeValue, BodyPatch, CreateDoc, CreateWorkItem, DocPatch, DomainError,
    DomainResult, FilterSpec, LabelPatch, PageReq, Patch, PriorityLevel, QueryInput, RelationKind,
    SortOrder, StageCategory, TransitionRequest, TransitionTarget, UpsertLabel, WorkItem,
    WorkItemPatch,
};
use crate::ports::{Backend, CorePort, GraphPort, HistoryPort, KnowledgePort, LabelWritePort};

fn mock_github_issue(number: u64, title: &str) -> Value {
    json!({
        "id": 1000 + number,
        "number": number,
        "title": title,
        "body": "Test description",
        "state": "open",
        "html_url": format!("https://github.com/owner/repo/issues/{number}"),
        "labels": [
            {"id": 1, "name": "bug", "color": "fc2929", "description": "Something isn't working"},
            {"id": 2, "name": "enhancement", "color": "84b6eb", "description": null}
        ],
        "assignee": {"login": "testuser", "id": 1},
        "assignees": [
            {"login": "testuser", "id": 1},
            {"login": "seconduser", "id": 2}
        ],
        "milestone": {"id": 1, "number": 1, "title": "v1.0"},
        "created_at": "2024-01-15T10:30:00Z",
        "updated_at": "2024-01-15T12:00:00Z",
        "closed_at": null,
        "user": {"login": "reporter", "id": 3},
        "pull_request": null
    })
}

fn mock_github_pr(number: u64, title: &str) -> Value {
    json!({
        "id": 2000 + number,
        "number": number,
        "title": title,
        "body": "PR description",
        "state": "open",
        "labels": [],
        "assignee": null,
        "assignees": [],
        "milestone": null,
        "created_at": "2024-01-15T10:30:00Z",
        "updated_at": "2024-01-15T12:00:00Z",
        "closed_at": null,
        "user": {"login": "developer", "id": 3},
        "pull_request": {
            "url": "https://api.github.com/repos/owner/repo/pulls/99"
        }
    })
}

fn mock_github_repo(name: &str, full_name: &str) -> Value {
    json!({
        "id": 12345,
        "name": name,
        "full_name": full_name,
        "description": "Test repository",
        "owner": {"login": "owner", "id": 1}
    })
}

fn mock_github_comment(id: u64) -> Value {
    json!({
        "id": id,
        "body": format!("Comment {id}"),
        "user": {"login": "commenter", "id": 1},
        "created_at": "2024-01-15T10:00:00Z",
        "updated_at": "2024-01-15T10:00:00Z"
    })
}

fn api_error(err: DomainError) -> (u16, String) {
    match err {
        DomainError::Api { status, message } => (status, message),
        other => panic!("Expected Api error, got: {other:?}"),
    }
}

fn adapter_for(server: &MockHttp) -> GitHubAdapter {
    GitHubAdapter::with_base_url(&server.url(), "owner", "repo", "test-token", false)
}

fn get_item_with(response: MockResponse) -> DomainResult<WorkItem> {
    let server = MockHttp::once(response);
    let adapter = adapter_for(&server);
    let res = adapter.get_item("1");
    let _ = server.join();
    res
}

fn closed_localhost_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

fn oversized_body() -> String {
    "x".repeat(10 * 1024 * 1024 + 1)
}

// ============================================================================
// Capabilities & Port Surface
// ============================================================================

#[test]
fn capabilities_and_optional_ports_have_zero_stubs() {
    let adapter = GitHubAdapter::new("owner", "repo", "tok", false);
    let caps = adapter.capabilities();

    assert_eq!(caps.backend_kind, "github");
    assert!(!caps.deletable_items);
    assert!(caps.relation_kinds.contains(&RelationKind::ParentOf));
    assert!(caps.relation_kinds.contains(&RelationKind::ChildOf));
    assert_eq!(caps.relation_kinds.len(), 2);
    assert!(caps.unlink);
    assert!(caps.knowledge_base);
    assert!(caps.knowledge_hierarchy);
    assert!(!caps.knowledge_comments);
    assert!(caps.history);
    assert!(!caps.item_attachments);
    assert!(!caps.comment_attachments);
    assert!(caps.doc_attachments);
    assert!(!caps.atomic_batch);
    assert!(caps.label_write);
    assert!(!caps.schema_ddl);
    assert!(caps.optimistic_locking);

    assert!(adapter.as_deletable().is_none());
    assert!(adapter.as_graph().is_some());
    assert!(adapter.as_knowledge().is_some());
    assert!(adapter.as_history().is_some());
    assert!(adapter.as_attachments().is_none());
    assert!(adapter.as_doc_attachments().is_some());
    assert!(adapter.as_batch().is_none());
    assert!(adapter.as_label_write().is_some());
    assert!(adapter.as_schema_admin().is_none());
}

#[test]
fn project_schema_is_static_and_project_independent() {
    let adapter = GitHubAdapter::new("owner", "repo", "tok", false);
    let schema = adapter.project_schema("owner/repo").unwrap();

    assert_eq!(schema.project_key, "owner/repo");
    assert!(schema.is_project_independent);
    assert!(schema.exhaustive_fields);
    assert_eq!(schema.status_field_name, "Status");
    assert_eq!(schema.states.len(), 3);
    assert_eq!(schema.states[0].name, "open");
    assert_eq!(schema.states[0].stage, StageCategory::Todo);
    assert_eq!(
        schema.states[0].aliases,
        vec![
            "reopen",
            "reopened",
            "in progress",
            "develop",
            "todo",
            "triage"
        ]
    );
    assert_eq!(schema.states[1].name, "closed");
    assert_eq!(schema.states[1].stage, StageCategory::Done);
    assert_eq!(
        schema.states[1].aliases,
        vec!["close", "done", "completed", "resolved"]
    );
    assert_eq!(schema.states[2].name, "not_planned");
    assert_eq!(schema.states[2].stage, StageCategory::Canceled);
    assert_eq!(
        schema.states[2].aliases,
        vec!["canceled", "cancelled", "wontfix", "not planned"]
    );
}

// ============================================================================
// CorePort: Issues, Projection, Search, Count, Create, Patch, Transition
// ============================================================================

#[test]
fn get_item_projects_all_v3_fields_and_etag() {
    let server = MockHttp::once(
        MockResponse::ok(mock_github_issue(42, "Found a bug").to_string())
            .with_header("ETag", r#"W/"etag-42""#),
    );
    let adapter = adapter_for(&server);
    let item = adapter.get_item("owner/repo#42").unwrap();

    assert_eq!(item.id, "1042");
    assert_eq!(item.key, "owner/repo#42");
    assert_eq!(item.project.key, "owner/repo");
    assert_eq!(item.project.name.as_deref(), Some("repo"));
    assert_eq!(item.title, "Found a bug");
    assert_eq!(item.body.as_deref(), Some("Test description"));
    assert!(!item.body_lossy);
    assert_eq!(item.status.name, "open");
    assert_eq!(item.status.stage, StageCategory::Todo);
    assert_eq!(item.priority, None);
    // Must NOT fabricate kind from labels.first()
    assert_eq!(item.kind, None);
    assert_eq!(item.milestone.as_deref(), Some("v1.0"));
    assert_eq!(
        item.url.as_deref(),
        Some("https://github.com/owner/repo/issues/42")
    );
    assert_eq!(item.version.as_deref(), Some(r#"W/"etag-42""#));

    // ALL assignees mapped into Vec<ActorRef>, NOT shoved into attributes!
    assert_eq!(item.assignees.len(), 2);
    assert_eq!(item.assignees[0].handle, "testuser");
    assert_eq!(item.assignees[1].handle, "seconduser");
    assert!(!item.attributes.contains_key("assignees"));
    assert!(!item.attributes.contains_key("assignee"));

    assert_eq!(item.labels.len(), 2);
    assert_eq!(item.labels[0].name, "bug");
    assert_eq!(item.labels[0].color.as_deref(), Some("#fc2929"));
    assert_eq!(item.labels[1].name, "enhancement");
    assert_eq!(item.labels[1].color.as_deref(), Some("#84b6eb"));

    let reqs = server.join();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path(), "/repos/owner/repo/issues/42");
    assert_eq!(reqs[0].header("authorization"), Some("Bearer test-token"));
    assert_eq!(
        reqs[0].header("accept"),
        Some("application/vnd.github+json")
    );
    assert_eq!(reqs[0].header("x-github-api-version"), Some("2022-11-28"));
}

#[test]
fn status_stage_mapping_distinguishes_open_done_and_not_planned_canceled() {
    let make = |state: &str, reason: Option<&str>| -> WorkItem {
        let mut raw = mock_github_issue(7, "State test");
        raw["state"] = json!(state);
        raw["state_reason"] = match reason {
            Some(r) => json!(r),
            None => Value::Null,
        };
        let gh: GitHubIssue = serde_json::from_value(raw).unwrap();
        github_issue_to_work_item(gh, "owner", "repo", None)
    };

    let open = make("open", None);
    assert_eq!(open.status.name, "open");
    assert_eq!(open.status.stage, StageCategory::Todo);
    // Version falls back to updated_at when no ETag header is present.
    assert_eq!(open.version.as_deref(), Some("2024-01-15T12:00:00Z"));

    let done = make("closed", Some("completed"));
    assert_eq!(done.status.name, "closed");
    assert_eq!(done.status.stage, StageCategory::Done);
    assert_eq!(
        done.attributes.get("state_reason"),
        Some(&AttributeValue::Text("completed".to_string()))
    );

    let done_default = make("closed", None);
    assert_eq!(done_default.status.name, "closed");
    assert_eq!(done_default.status.stage, StageCategory::Done);

    let canceled = make("closed", Some("not_planned"));
    assert_eq!(canceled.status.name, "closed");
    assert_eq!(canceled.status.stage, StageCategory::Canceled);
    assert_eq!(
        canceled.attributes.get("state_reason"),
        Some(&AttributeValue::Text("not_planned".to_string()))
    );
}

#[test]
fn projection_preserves_meaningful_metadata_and_drops_noise_urls() {
    let raw = json!({
        "id": 1,
        "number": 42,
        "title": "Meta issue",
        "body": null,
        "state": "closed",
        "state_reason": "completed",
        "html_url": "https://github.com/owner/repo/issues/42",
        "url": "https://api.github.com/repos/owner/repo/issues/42",
        "repository_url": "https://api.github.com/repos/owner/repo",
        "labels_url": "https://api.github.com/repos/owner/repo/issues/42/labels{/name}",
        "parent_issue_url": "https://api.github.com/repos/owner/repo/issues/10",
        "node_id": "I_abc123",
        "locked": true,
        "draft": false,
        "reactions": { "total_count": 3, "+1": 2 },
        "closed_by": { "login": "alice", "id": 7 },
        "topics": ["alpha", "beta"],
        "weight": 3,
        "null_field": null,
        "assignee": { "login": "solo", "id": 9 },
        "created_at": "2024-01-01T10:00:00Z",
        "updated_at": "2024-01-02T10:00:00Z",
        "closed_at": "2024-01-03T10:00:00Z",
        "user": { "login": "reporter", "id": 11 }
    });
    let gh: GitHubIssue = serde_json::from_value(raw).unwrap();
    let item = github_issue_to_work_item(gh, "owner", "repo", None);

    assert_eq!(item.parent_key.as_deref(), Some("owner/repo#10"));
    assert_eq!(item.assignees.len(), 1);
    assert_eq!(item.assignees[0].handle, "solo");
    assert_eq!(item.kind, None);

    // Meaningful metadata preserved in attributes
    assert_eq!(
        item.attributes.get("locked"),
        Some(&AttributeValue::Bool(true))
    );
    assert_eq!(
        item.attributes.get("draft"),
        Some(&AttributeValue::Bool(false))
    );
    assert_eq!(
        item.attributes.get("reactions"),
        Some(&AttributeValue::Json(json!({ "total_count": 3, "+1": 2 })))
    );
    assert_eq!(item.attributes.get("weight"), Some(&AttributeValue::int(3)));
    assert_eq!(
        item.attributes.get("topics"),
        Some(&AttributeValue::MultiEnum(vec![
            "alpha".into(),
            "beta".into()
        ]))
    );
    assert!(matches!(
        item.attributes.get("closed_by"),
        Some(AttributeValue::User(u)) if u.handle == "alice"
    ));
    assert!(matches!(
        item.attributes.get("user"),
        Some(AttributeValue::User(u)) if u.handle == "reporter"
    ));

    // Noise URLs & internal plumbing excluded
    for dropped in [
        "url",
        "html_url",
        "repository_url",
        "labels_url",
        "parent_issue_url",
        "node_id",
        "null_field",
    ] {
        assert!(
            !item.attributes.contains_key(dropped),
            "noise key {dropped} leaked into attributes"
        );
    }
}

#[test]
fn get_item_rejects_pull_requests_as_item_not_found() {
    let err = get_item_with(MockResponse::ok(
        mock_github_pr(1, "A pull request").to_string(),
    ))
    .unwrap_err();
    assert!(matches!(err, DomainError::ItemNotFound(_)), "{err:?}");
}

#[test]
fn compile_query_handles_filter_spec_and_native_verbatim() {
    let unresolved = QueryInput::Filter(Box::new(FilterSpec {
        stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
        assignee: Some(AssigneeFilter::Me),
        labels_all: vec!["bug".into(), "high priority".into()],
        labels_any: vec!["ui".into(), "cli".into()],
        milestone: Some("v3.0".into()),
        text: Some("timeout".into()),
        updated_since: Some(Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap()),
        sort: Some(SortOrder::UpdatedDesc),
        ..Default::default()
    }));
    let compiled = compile_query(&unresolved, "owner", "repo").unwrap();
    assert_eq!(
        compiled.q.as_deref(),
        Some(
            r#"repo:owner/repo is:issue is:open assignee:@me label:bug label:"high priority" label:ui,cli milestone:v3.0 updated:>=2026-05-01T00:00:00Z timeout"#
        )
    );
    assert_eq!(compiled.sort, Some("updated"));
    assert_eq!(compiled.order, Some("desc"));

    let canceled = QueryInput::Filter(Box::new(FilterSpec {
        stages_in: vec![StageCategory::Canceled],
        assignee: Some(AssigneeFilter::Unassigned),
        ..Default::default()
    }));
    let compiled = compile_query(&canceled, "owner", "repo").unwrap();
    assert_eq!(
        compiled.q.as_deref(),
        Some(r#"repo:owner/repo is:issue is:closed reason:"not planned" no:assignee"#)
    );

    // Native query passes verbatim while adding repo scope & is:issue when omitted.
    let native = QueryInput::Native {
        query: "is:open label:bug author:octocat".into(),
        project: None,
    };
    let compiled = compile_query(&native, "owner", "repo").unwrap();
    assert_eq!(
        compiled.q.as_deref(),
        Some("repo:owner/repo is:open label:bug author:octocat is:issue")
    );

    // Unsupported filters fail fast.
    for bad in [
        FilterSpec {
            sort: Some(SortOrder::PriorityDesc),
            ..Default::default()
        },
        FilterSpec {
            is_ready: Some(true),
            ..Default::default()
        },
        FilterSpec {
            priorities_in: vec![PriorityLevel::High],
            ..Default::default()
        },
        FilterSpec {
            kinds_in: vec!["Bug".into()],
            ..Default::default()
        },
        FilterSpec {
            parent_key: Some("owner/repo#1".into()),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            compile_query(&QueryInput::Filter(Box::new(bad)), "owner", "repo"),
            Err(DomainError::UnsupportedFilter(_))
        ));
    }
}

#[test]
fn search_items_filters_prs_and_supports_cursor_and_offset_pagination() {
    let issue = |number| mock_github_issue(number, &format!("Search result {number}"));
    let page2: Vec<_> = (101..=200)
        .map(|n| match n {
            110 => mock_github_pr(n, "A pull request"),
            _ => issue(n),
        })
        .collect();
    let page3: Vec<_> = (201..=220).map(issue).collect();

    let server = MockHttp::start(2, move |req| {
        assert_eq!(req.path(), "/search/issues");
        assert_eq!(req.query_param("per_page"), Some("100"));
        match req.query_param("page") {
            Some("2") => MockResponse::ok(
                json!({
                    "total_count": 230,
                    "incomplete_results": false,
                    "items": page2,
                })
                .to_string(),
            ),
            Some("3") => MockResponse::ok(
                json!({
                    "total_count": 999,
                    "incomplete_results": false,
                    "items": page3,
                })
                .to_string(),
            ),
            other => panic!("unexpected page: {other:?}"),
        }
    });

    let adapter = adapter_for(&server);
    let query = QueryInput::Native {
        query: "is:open".into(),
        project: None,
    };
    let page = adapter
        .search_items(&query, PageReq::new(100).with_cursor(Some("125".into())))
        .unwrap();

    // PR #110 dropped before in-page skip of 25 -> starts at #127 through #220.
    assert_eq!(page.items.len(), 94);
    assert_eq!(page.items[0].key, "owner/repo#127");
    assert_eq!(page.items[93].key, "owner/repo#220");
    assert_eq!(page.total, Some(230));
    assert_eq!(page.next_cursor, None);
    let _ = server.join();
}

#[test]
fn search_items_returns_next_cursor_across_pages() {
    let server = MockHttp::responses([
        MockResponse::ok(
            json!({
                "total_count": 3,
                "incomplete_results": false,
                "items": [
                    mock_github_issue(1, "One"),
                    mock_github_issue(2, "Two")
                ]
            })
            .to_string(),
        ),
        MockResponse::ok(
            json!({
                "total_count": 3,
                "incomplete_results": false,
                "items": [
                    mock_github_issue(3, "Three")
                ]
            })
            .to_string(),
        ),
    ]);

    let adapter = adapter_for(&server);
    let query = QueryInput::Filter(Box::new(FilterSpec {
        stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
        ..Default::default()
    }));

    let p1 = adapter.search_items(&query, PageReq::new(2)).unwrap();
    assert_eq!(p1.items.len(), 2);
    assert_eq!(p1.total, Some(3));
    assert!(p1.next_cursor.is_some());

    let p2 = adapter
        .search_items(&query, PageReq::new(2).with_cursor(p1.next_cursor))
        .unwrap();
    assert_eq!(p2.items.len(), 1);
    assert_eq!(p2.items[0].key, "owner/repo#3");
    assert_eq!(p2.next_cursor, None);
    let _ = server.join();
}

#[test]
fn count_items_uses_per_page_one() {
    let server = MockHttp::once(MockResponse::ok(
        json!({
            "total_count": 750,
            "incomplete_results": false,
            "items": []
        })
        .to_string(),
    ));
    let adapter = adapter_for(&server);
    let query = QueryInput::Filter(Box::new(FilterSpec {
        stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
        ..Default::default()
    }));
    let count = adapter.count_items(&query).unwrap();
    assert_eq!(count, Some(750));

    let reqs = server.join();
    assert_eq!(reqs[0].path(), "/search/issues");
    assert_eq!(reqs[0].query_param("per_page"), Some("1"));
    assert_eq!(reqs[0].query_param("page"), Some("1"));
}

#[test]
fn create_item_with_parent_and_initial_closed_status() {
    let mut closed = mock_github_issue(50, "New child");
    closed["state"] = json!("closed");
    closed["state_reason"] = json!("completed");

    let server = MockHttp::responses([
        MockResponse::status(201, mock_github_issue(50, "New child").to_string()),
        MockResponse::ok(closed.to_string()),
        MockResponse::status(201, json!({"id": 1050, "number": 50}).to_string()),
    ]);
    let adapter = adapter_for(&server);
    let cmd = CreateWorkItem {
        project_key: "owner/repo".into(),
        kind: None,
        milestone: Some("3".into()),
        title: "New child".into(),
        body: Some("Details".into()),
        initial_status: Some(TransitionTarget::Stage {
            stage: StageCategory::Done,
        }),
        priority: None,
        assignees: vec!["alice".into()],
        labels: vec!["bug".into()],
        parent_key: Some("owner/repo#10".into()),
        attributes: BTreeMap::new(),
    };

    let created = adapter.create_item(&cmd).unwrap();
    assert_eq!(created.key, "owner/repo#50");
    assert_eq!(created.status.stage, StageCategory::Done);
    assert_eq!(created.parent_key.as_deref(), Some("owner/repo#10"));

    let reqs = server.join();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path(), "/repos/owner/repo/issues");
    assert_eq!(reqs[0].body_json()["milestone"], 3);
    assert_eq!(reqs[0].body_json()["assignees"], json!(["alice"]));
    assert_eq!(reqs[1].method, "PATCH");
    assert_eq!(reqs[1].path(), "/repos/owner/repo/issues/50");
    assert_eq!(reqs[1].body_json()["state"], "closed");
    assert_eq!(reqs[2].method, "POST");
    assert_eq!(reqs[2].path(), "/repos/owner/repo/issues/10/sub_issues");
    assert_eq!(reqs[2].body_json()["sub_issue_id"], 1050);
}

#[test]
fn patch_item_checks_existing_issue_before_patching() {
    let server = MockHttp::responses([
        MockResponse::ok(mock_github_issue(42, "Old title").to_string()),
        MockResponse::ok(mock_github_issue(42, "New title").to_string()),
    ]);
    let adapter = adapter_for(&server);
    let patch = WorkItemPatch {
        title: Some("New title".into()),
        ..Default::default()
    };
    let updated = adapter.patch_item("42", &patch).unwrap();
    assert_eq!(updated.title, "New title");

    let reqs = server.join();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[1].method, "PATCH");
    assert_eq!(reqs[1].path(), "/repos/owner/repo/issues/42");
    assert_eq!(reqs[1].body_json(), json!({"title": "New title"}));
}

#[test]
fn patch_item_supports_body_append_label_modify_and_clear_fields() {
    let server = MockHttp::responses([
        MockResponse::ok(mock_github_issue(42, "Title").to_string()),
        MockResponse::ok(mock_github_issue(42, "Title").to_string()),
    ]);
    let adapter = adapter_for(&server);
    let patch = WorkItemPatch {
        body: Patch::Set(BodyPatch::Append("\nMore details".into())),
        labels: LabelPatch::Modify {
            add: vec!["priority".into()],
            remove: vec!["enhancement".into()],
        },
        assignees: Patch::Clear,
        milestone: Patch::Clear,
        ..Default::default()
    };

    let _ = adapter.patch_item("42", &patch).unwrap();
    let reqs = server.join();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[1].method, "PATCH");
    let body = reqs[1].body_json();
    assert_eq!(body["body"], "Test description\nMore details");
    assert_eq!(body["labels"], json!(["bug", "priority"]));
    assert_eq!(body["assignees"], json!([]));
    assert_eq!(body["milestone"], Value::Null);
}

#[test]
fn transition_item_handles_stage_status_name_and_optional_comment() {
    let mut canceled = mock_github_issue(42, "Canceled issue");
    canceled["state"] = json!("closed");
    canceled["state_reason"] = json!("not_planned");

    let server = MockHttp::responses([
        MockResponse::ok(mock_github_issue(42, "Canceled issue").to_string()),
        MockResponse::ok(canceled.to_string()),
        MockResponse::status(201, mock_github_comment(99).to_string()),
    ]);
    let adapter = adapter_for(&server);
    let req = TransitionRequest {
        target: TransitionTarget::Stage {
            stage: StageCategory::Canceled,
        },
        transition_attributes: BTreeMap::new(),
        comment: Some("Closing as duplicate".into()),
        expected_version: None,
    };

    let item = adapter.transition_item("42", &req).unwrap();
    assert_eq!(item.status.name, "closed");
    assert_eq!(item.status.stage, StageCategory::Canceled);

    let reqs = server.join();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[1].method, "PATCH");
    assert_eq!(reqs[1].path(), "/repos/owner/repo/issues/42");
    assert_eq!(
        reqs[1].body_json(),
        json!({"state": "closed", "state_reason": "not_planned"})
    );
    assert_eq!(reqs[2].method, "POST");
    assert_eq!(reqs[2].path(), "/repos/owner/repo/issues/42/comments");
    assert_eq!(reqs[2].body_json(), json!({"body": "Closing as duplicate"}));
}

#[test]
fn transition_item_rejects_unknown_status_name() {
    let adapter = GitHubAdapter::new("owner", "repo", "tok", false);
    let req = TransitionRequest {
        target: TransitionTarget::StatusName("blocked".into()),
        transition_attributes: BTreeMap::new(),
        comment: None,
        expected_version: None,
    };
    let err = adapter.transition_item("42", &req).unwrap_err();
    assert!(matches!(err, DomainError::Validation(_)), "{err:?}");
}

// ============================================================================
// Repos, Identity, Web URL, Comments
// ============================================================================

#[test]
fn identity_list_projects_get_project_and_resolve_project_key() {
    let server = MockHttp::responses([
        MockResponse::ok(
            json!({"login": "octocat", "id": 583231, "name": "The Octocat"}).to_string(),
        ),
        MockResponse::ok(
            json!([
                mock_github_repo("repo-one", "owner/repo-one"),
                mock_github_repo("repo-two", "owner/repo-two")
            ])
            .to_string(),
        ),
        MockResponse::ok(mock_github_repo("my-repo", "owner/my-repo").to_string()),
        MockResponse::status(404, json!({"message": "Not Found"}).to_string()),
    ]);
    let adapter = adapter_for(&server);

    let me = adapter.identity().unwrap().unwrap();
    assert_eq!(me.id.as_deref(), Some("583231"));
    assert_eq!(me.handle, "octocat");
    assert_eq!(me.name.as_deref(), Some("The Octocat"));

    let projects = adapter.list_projects().unwrap();
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0].key, "owner/repo-one");

    let key = adapter.resolve_project_key("my-repo").unwrap();
    assert_eq!(key, "owner/my-repo");

    let missing = adapter.get_project("owner/missing").unwrap_err();
    assert!(
        matches!(missing, DomainError::ProjectNotFound(ref id) if id == "owner/missing"),
        "{missing:?}"
    );
    let _ = server.join();
}

#[test]
fn web_url_handles_github_com_ghes_ghe_and_item_key_forms() {
    let cases = [
        ("https://api.github.com", "https://github.com/o/r/issues"),
        (
            "https://github.example.com/api/v3",
            "https://github.example.com/o/r/issues",
        ),
        (
            "https://api.octocorp.ghe.com",
            "https://octocorp.ghe.com/o/r/issues",
        ),
    ];
    for (api_url, issues_url) in cases {
        let adapter = GitHubAdapter::with_base_url(api_url, "o", "r", "token", false);
        assert_eq!(adapter.web_url(None).unwrap(), issues_url);
        assert_eq!(
            adapter.web_url(Some("42")).unwrap(),
            format!("{issues_url}/42")
        );
    }

    let adapter = GitHubAdapter::with_base_url("https://api.github.com", "o", "r", "token", false);
    assert_eq!(
        adapter.web_url(Some("#7")).unwrap(),
        "https://github.com/o/r/issues/7"
    );
    assert_eq!(
        adapter.web_url(Some("other/lib#7")).unwrap(),
        "https://github.com/other/lib/issues/7"
    );
    assert!(matches!(
        adapter.web_url(Some("PROJ-7")),
        Err(DomainError::InvalidInput(_))
    ));
}

#[test]
fn comments_add_and_paginated_list() {
    let server = MockHttp::start(3, |req| {
        match (req.method.as_str(), req.query_param("page")) {
            ("POST", _) => MockResponse::status(201, mock_github_comment(100).to_string()),
            ("GET", Some("2")) => {
                let batch: Vec<_> = (101..=200).map(mock_github_comment).collect();
                MockResponse::ok(json!(batch).to_string())
            }
            ("GET", Some("3")) => {
                let batch: Vec<_> = (201..=230).map(mock_github_comment).collect();
                MockResponse::ok(json!(batch).to_string())
            }
            other => panic!("unexpected comment request: {other:?}"),
        }
    });
    let adapter = adapter_for(&server);

    let added = adapter.add_comment("42", "Comment 100").unwrap();
    assert_eq!(added.id, "100");
    assert_eq!(added.body, "Comment 100");

    let page = adapter
        .list_comments("42", PageReq::new(100).with_cursor(Some("150".into())))
        .unwrap();
    let ids: Vec<String> = page.items.into_iter().map(|c| c.id).collect();
    let expected: Vec<String> = (151..=230u64).map(|id| id.to_string()).collect();
    assert_eq!(ids, expected);
    assert_eq!(page.next_cursor, None);
    let _ = server.join();
}

// ============================================================================
// GraphPort (Sub-Issues)
// ============================================================================

#[test]
fn graph_port_lists_adds_and_removes_sub_issues() {
    let server = MockHttp::responses([
        MockResponse::ok(
            json!([
                {
                    "id": 1042,
                    "number": 42,
                    "title": "Child issue",
                    "repository_url": "https://api.github.com/repos/owner/repo"
                }
            ])
            .to_string(),
        ),
        MockResponse::ok(mock_github_issue(42, "Child issue").to_string()),
        MockResponse::status(201, "not-json"),
        MockResponse::status(200, "not-json"),
    ]);
    let adapter = adapter_for(&server);

    let link_types = adapter.list_link_types().unwrap();
    assert_eq!(link_types.len(), 1);
    assert_eq!(link_types[0].id, "sub_issue");

    let relations = adapter.list_relations("10").unwrap();
    assert_eq!(relations.len(), 1);
    assert_eq!(relations[0].id, "1042");
    assert_eq!(relations[0].kind, RelationKind::ParentOf);
    assert_eq!(relations[0].target_key, "owner/repo#42");

    adapter
        .add_relation("10", &RelationKind::ParentOf, "42")
        .unwrap();
    adapter.remove_relation("10", "1042").unwrap();

    // Unsupported relation kinds fail cleanly.
    assert!(matches!(
        adapter.add_relation("10", &RelationKind::Blocks, "42"),
        Err(DomainError::Unsupported(_))
    ));

    let reqs = server.join();
    assert_eq!(reqs[0].path(), "/repos/owner/repo/issues/10/sub_issues");
    assert_eq!(reqs[1].path(), "/repos/owner/repo/issues/42");
    assert_eq!(reqs[2].method, "POST");
    assert_eq!(reqs[2].path(), "/repos/owner/repo/issues/10/sub_issues");
    assert_eq!(
        reqs[2].body_json(),
        json!({"sub_issue_id": 1042, "replace_parent": true})
    );
    assert_eq!(reqs[3].method, "DELETE");
    assert_eq!(reqs[3].path(), "/repos/owner/repo/issues/10/sub_issue");
    assert_eq!(reqs[3].body_json(), json!({"sub_issue_id": 1042}));
}

// ============================================================================
// LabelWritePort & Label Listing Pagination
// ============================================================================

#[test]
fn labels_list_paginates_past_100_and_crud_works() {
    let label = |i: u64| json!({"id": i, "name": format!("label-{i}"), "color": "ededed"});
    let first_page: Vec<_> = (1..=100).map(label).collect();

    let server = MockHttp::responses([
        MockResponse::ok(json!(first_page).to_string()),
        MockResponse::ok(json!([label(101)]).to_string()),
        MockResponse::status(
            201,
            json!({
                "id": 200,
                "name": "type: bug",
                "color": "d73a4a",
                "description": "Something broken"
            })
            .to_string(),
        ),
        MockResponse::ok(
            json!({
                "id": 200,
                "name": "new-name",
                "color": "0075ca",
                "description": "Updated"
            })
            .to_string(),
        ),
        MockResponse::status(204, ""),
    ]);
    let adapter = adapter_for(&server);

    let all = adapter.list_labels(None).unwrap();
    assert_eq!(all.len(), 101);
    assert_eq!(all[100].name, "label-101");

    let created = adapter
        .create_label(&UpsertLabel {
            name: "type: bug".into(),
            color: Some("#d73a4a".into()),
            description: Some("Something broken".into()),
        })
        .unwrap();
    assert_eq!(created.name, "type: bug");
    assert_eq!(created.color.as_deref(), Some("#d73a4a"));

    let updated = adapter
        .update_label(
            "type: bug",
            &UpsertLabel {
                name: "new-name".into(),
                color: Some("#0075ca".into()),
                description: Some("Updated".into()),
            },
        )
        .unwrap();
    assert_eq!(updated.name, "new-name");

    adapter.delete_label("type: bug").unwrap();

    let reqs = server.join();
    assert_eq!(reqs[2].body_json()["color"], "d73a4a");
    assert_eq!(reqs[3].path(), "/repos/owner/repo/labels/type%3A%20bug");
    assert_eq!(reqs[4].method, "DELETE");
    assert_eq!(reqs[4].path(), "/repos/owner/repo/labels/type%3A%20bug");
}

// ============================================================================
// HistoryPort (Timeline Events)
// ============================================================================

#[test]
fn history_port_paginates_timeline_and_derives_running_status() {
    let page1: Vec<Value> = (0..100)
        .map(|i| {
            let created_at = format!("2024-01-01T{:02}:{:02}:00Z", i / 60, i % 60);
            json!({
                "event": "labeled",
                "created_at": created_at,
                "actor": { "login": "alice", "id": 1 },
                "label": { "name": format!("label-{i}"), "color": "ffffff" }
            })
        })
        .collect();
    let page2 = json!([
        {
            "event": "closed",
            "created_at": "2024-02-01T10:00:00Z",
            "actor": { "login": "bob", "id": 2 }
        },
        {
            "event": "reopened",
            "created_at": "2024-02-02T10:00:00Z",
            "actor": { "login": "carol", "id": 3 }
        },
        {
            "event": "commented",
            "created_at": "2024-02-03T10:00:00Z",
            "actor": { "login": "dave", "id": 4 }
        },
        {
            "event": "closed",
            "created_at": "2024-02-04T10:00:00Z",
            "actor": { "login": "erin", "id": 5 }
        }
    ]);

    let server = MockHttp::sequence([json!(page1).to_string(), page2.to_string()]);
    let adapter = adapter_for(&server);
    let events = adapter.list_history("42").unwrap();

    assert_eq!(events.len(), 103);
    assert_eq!(events[0].field, "status");
    assert_eq!(events[0].from.as_deref(), Some("open"));
    assert_eq!(events[0].to.as_deref(), Some("closed"));
    assert_eq!(events[0].author.as_ref().unwrap().handle, "erin");

    assert_eq!(events[1].field, "status");
    assert_eq!(events[1].from.as_deref(), Some("closed"));
    assert_eq!(events[1].to.as_deref(), Some("open"));
    assert_eq!(events[1].author.as_ref().unwrap().handle, "carol");

    assert_eq!(events[2].field, "status");
    assert_eq!(events[2].from.as_deref(), Some("open"));
    assert_eq!(events[2].to.as_deref(), Some("closed"));
    assert_eq!(events[2].author.as_ref().unwrap().handle, "bob");

    assert!(events[3..].iter().all(|e| e.field == "labels"));
    let _ = server.join();
}

#[test]
fn timeline_handles_narrow_label_milestone_rename_null_actor_and_bad_dates() {
    let raw_events = vec![
        json!({
            "event": "assigned",
            "created_at": "2024-01-01T10:00:00Z",
            "actor": { "login": "alice", "id": 1 },
            "assignee": { "login": "dave", "id": 4 }
        }),
        json!({
            "event": "labeled",
            "created_at": "2024-01-02T10:00:00Z",
            "actor": { "login": "alice", "id": 1 },
            "label": { "name": "bug", "color": "fc2929" }
        }),
        json!({
            "event": "milestoned",
            "created_at": "2024-01-03T10:00:00Z",
            "actor": null,
            "milestone": { "title": "v1.0" }
        }),
        json!({
            "event": "renamed",
            "created_at": "2024-01-04T10:00:00Z",
            "actor": { "login": "alice", "id": 1 },
            "rename": { "from": "Old", "to": "New" }
        }),
        json!({
            "event": "closed",
            "created_at": "not-a-date",
            "actor": { "login": "bob", "id": 2 }
        }),
        json!({
            "event": "closed",
            "created_at": "2024-01-05T10:00:00Z",
            "actor": null
        }),
    ];
    let parsed: Vec<_> = raw_events
        .into_iter()
        .map(|v| GitHubTimelineEvent::from_value(v).unwrap())
        .collect();
    let out = github_timeline_to_events(parsed);

    assert_eq!(out.len(), 5);
    assert_eq!(out[0].field, "status");
    assert_eq!(out[0].from.as_deref(), Some("open"));
    assert_eq!(out[0].to.as_deref(), Some("closed"));
    assert!(out[0].author.is_none());

    assert_eq!(out[1].field, "title");
    assert_eq!(out[1].from.as_deref(), Some("Old"));
    assert_eq!(out[1].to.as_deref(), Some("New"));

    assert_eq!(out[2].field, "milestone");
    assert_eq!(out[2].to.as_deref(), Some("v1.0"));
}

#[test]
fn timeline_event_with_wrong_type_is_parse_error() {
    let server = MockHttp::once(MockResponse::ok(
        json!([
            {
                "event": "closed",
                "created_at": "2024-02-01T10:00:00Z",
                "actor": "bob"
            }
        ])
        .to_string(),
    ));
    let adapter = adapter_for(&server);
    let err = adapter.list_history("42").unwrap_err();
    assert!(matches!(err, DomainError::Parse(_)), "{err:?}");
    let _ = server.join();
}

// ============================================================================
// HTTP Error Mapping, Rate Limits & Transport Failures
// ============================================================================

#[test]
fn error_mapping_covers_rate_limit_auth_forbidden_parse_and_transport() {
    // 403 + x-ratelimit-remaining: 0 -> rate limit error (429)
    let err = get_item_with(
        MockResponse::status(
            403,
            json!({"message": "API rate limit exceeded"}).to_string(),
        )
        .with_header("x-ratelimit-remaining", "0"),
    )
    .unwrap_err();
    assert!(is_rate_limit_error(&err), "{err:?}");
    assert_eq!(
        api_error(err),
        (429, "GitHub API rate limit exceeded".into())
    );

    // Real 429 is NOT classified as the synthetic 403 rate-limit error
    let err = get_item_with(
        MockResponse::status(429, json!({"message": "secondary rate limit"}).to_string())
            .with_header("x-ratelimit-remaining", "0"),
    )
    .unwrap_err();
    assert!(!is_rate_limit_error(&err));
    assert_eq!(api_error(err), (429, "secondary rate limit".into()));

    // 200 with x-ratelimit-remaining: 0 still succeeds
    let ok = get_item_with(
        MockResponse::ok(mock_github_issue(1, "Last in window").to_string())
            .with_header("x-ratelimit-remaining", "0"),
    )
    .unwrap();
    assert_eq!(ok.title, "Last in window");

    // 401 -> Unauthorized
    let err = get_item_with(MockResponse::status(
        401,
        json!({"message": "Bad credentials"}).to_string(),
    ))
    .unwrap_err();
    assert!(matches!(err, DomainError::Unauthorized));

    // 403 with remaining > 0 -> Api(403)
    let err = get_item_with(
        MockResponse::status(
            403,
            json!({"message": "Resource not accessible"}).to_string(),
        )
        .with_header("x-ratelimit-remaining", "59"),
    )
    .unwrap_err();
    assert_eq!(api_error(err), (403, "Resource not accessible".into()));

    // Non-JSON / empty / unreadable error bodies
    let err = get_item_with(MockResponse::status(503, "  upstream error\n")).unwrap_err();
    assert_eq!(api_error(err), (503, "  upstream error\n".into()));

    let err = get_item_with(MockResponse::status(502, "")).unwrap_err();
    assert_eq!(api_error(err), (502, "HTTP 502".into()));

    let err = get_item_with(MockResponse::status(500, oversized_body())).unwrap_err();
    assert_eq!(api_error(err), (500, "HTTP 500".into()));

    // Invalid JSON on 200 -> Parse; oversized 200 -> Http
    let err = get_item_with(MockResponse::ok("not-json")).unwrap_err();
    assert!(matches!(err, DomainError::Parse(_)));

    let err = get_item_with(MockResponse::ok(oversized_body())).unwrap_err();
    assert!(matches!(err, DomainError::Http(_)));

    // Closed port -> Http
    let adapter =
        GitHubAdapter::with_base_url(&closed_localhost_url(), "owner", "repo", "tok", false);
    assert!(matches!(adapter.get_item("1"), Err(DomainError::Http(_))));
}

// ============================================================================
// KnowledgePort Delegation via GitHubAdapter
// ============================================================================

fn init_test_wiki(temp: &TempDir) -> PathBuf {
    let bare = temp.path().join("bare.git");
    let work = temp.path().join("work");
    let cache = temp.path().join("cache");

    let run = |dir: Option<&Path>, args: &[&str]| {
        let mut cmd = Command::new("git");
        if let Some(d) = dir {
            cmd.arg("-C").arg(d);
        }
        let out = cmd.args(args).output().expect("git");
        assert!(out.status.success(), "{args:?} failed");
    };

    run(
        None,
        &[
            "init",
            "--bare",
            "--initial-branch=master",
            bare.to_str().unwrap(),
        ],
    );
    run(
        None,
        &["init", "--initial-branch=master", work.to_str().unwrap()],
    );
    fs::write(work.join("Home.md"), "# Home\nWelcome").unwrap();
    run(Some(&work), &["add", "-A"]);
    run(
        Some(&work),
        &[
            "-c",
            "user.name=tester",
            "-c",
            "user.email=tester@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "init",
        ],
    );
    run(
        Some(&work),
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    run(Some(&work), &["push", "origin", "master"]);
    run(
        None,
        &[
            "clone",
            "--branch",
            "master",
            bare.to_str().unwrap(),
            cache.to_str().unwrap(),
        ],
    );
    cache
}

#[test]
fn knowledge_port_delegates_crud_search_move_and_pagination_to_github_wiki() {
    let temp = TempDir::new().unwrap();
    let cache = init_test_wiki(&temp);
    let wiki = GitHubWiki::new_with_cache_dir("owner", "repo", "tok", cache);
    let adapter = GitHubAdapter::new("owner", "repo", "tok", false).with_wiki(wiki);

    let created = adapter
        .create_doc(&CreateDoc {
            project_key: "owner/repo".into(),
            title: "Getting Started".into(),
            body: Some("Initial body".into()),
            parent_key: Some("Guides".into()),
            labels: vec!["docs".into()],
        })
        .unwrap();
    assert_eq!(created.id, "Guides/getting-started");
    assert_eq!(created.key, "owner/repo#Guides/getting-started");
    assert_eq!(
        created.url.as_deref(),
        Some("https://github.com/owner/repo/wiki/Guides/getting-started")
    );

    let patched = adapter
        .patch_doc(
            "owner/repo#Guides/getting-started",
            &DocPatch {
                title: Some("Quick Start".into()),
                body: Patch::Set(BodyPatch::Append("\nStep 2".into())),
                labels: LabelPatch::Modify {
                    add: vec!["intro".into()],
                    remove: vec!["docs".into()],
                },
            },
        )
        .unwrap();
    assert_eq!(patched.title, "Quick Start");
    assert_eq!(patched.body.as_deref(), Some("Initial body\nStep 2"));
    assert_eq!(patched.labels.len(), 1);
    assert_eq!(patched.labels[0].name, "intro");

    let children = adapter.list_child_docs("Guides").unwrap();
    assert_eq!(children.len(), 1);

    let page1 = adapter
        .list_docs(Some("owner/repo"), PageReq::new(1))
        .unwrap();
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.total, Some(2));
    assert!(page1.next_cursor.is_some());

    let page2 = adapter
        .list_docs(
            Some("owner/repo"),
            PageReq::new(1).with_cursor(page1.next_cursor),
        )
        .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.next_cursor, None);

    // Other repo project filter returns empty without touching disk.
    assert!(
        adapter
            .list_docs(Some("other/repo"), PageReq::new(10))
            .unwrap()
            .items
            .is_empty()
    );

    let found = adapter.search_docs("Step 2", PageReq::new(10)).unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].id, "Guides/getting-started");

    let moved = adapter.move_doc("Guides/getting-started", None).unwrap();
    assert_eq!(moved.id, "getting-started");

    adapter.delete_doc("getting-started").unwrap();
    assert!(adapter.get_doc("getting-started").is_err());

    // Wiki comments are empty / unsupported per capabilities.
    assert!(
        adapter
            .list_doc_comments("Home", PageReq::new(10))
            .unwrap()
            .items
            .is_empty()
    );
    assert!(matches!(
        adapter.add_doc_comment("Home", "hi"),
        Err(DomainError::Unsupported(_))
    ));
}

#[test]
fn base_url_trailing_slash_milestone_lookup_and_error_body_edge_cases() {
    let server = MockHttp::responses([
        MockResponse::ok(mock_github_issue(42, "Trimmed").to_string()),
        MockResponse::ok(
            json!([
                {"id": 1, "number": 7, "title": "Sprint 7"}
            ])
            .to_string(),
        ),
        MockResponse::status(201, mock_github_issue(51, "Milestoned").to_string()),
        MockResponse::status(500, r#"{"errors":[]}"#),
        MockResponse::status(500, r#"["boom"]"#),
        MockResponse::status(500, r#"{"message":42}"#),
        MockResponse::status(
            422,
            json!({
                "message": "Validation Failed",
                "errors": [{"field": "title", "code": "missing"}]
            })
            .to_string(),
        ),
        MockResponse::status(404, json!({"message": "Not Found"}).to_string()),
    ]);

    let trailing = format!("{}/", server.url());
    let adapter = GitHubAdapter::with_base_url(&trailing, "owner", "repo", "test-token", false);

    assert_eq!(adapter.get_item("42").unwrap().key, "owner/repo#42");

    // Non-numeric milestone resolves via GET /milestones?state=all
    let created = adapter
        .create_item(&CreateWorkItem {
            project_key: "owner/repo".into(),
            kind: None,
            milestone: Some("sprint 7".into()),
            title: "Milestoned".into(),
            body: None,
            initial_status: None,
            priority: None,
            assignees: vec![],
            labels: vec![],
            parent_key: None,
            attributes: BTreeMap::new(),
        })
        .unwrap();
    assert_eq!(created.key, "owner/repo#51");

    // Non-string / missing message in JSON error bodies fall back to raw body
    assert_eq!(
        api_error(adapter.get_item("1").unwrap_err()),
        (500, r#"{"errors":[]}"#.into())
    );
    assert_eq!(
        api_error(adapter.get_item("1").unwrap_err()),
        (500, r#"["boom"]"#.into())
    );
    assert_eq!(
        api_error(adapter.get_item("1").unwrap_err()),
        (500, r#"{"message":42}"#.into())
    );

    // 422 extracts message only
    assert_eq!(
        api_error(adapter.get_item("1").unwrap_err()),
        (422, "Validation Failed".into())
    );

    // 404 on get_item maps uniformly to ItemNotFound
    assert!(matches!(
        adapter.get_item("99999"),
        Err(DomainError::ItemNotFound(ref key)) if key == "99999"
    ));

    // Unknown attributes on patch_item fail validation before any HTTP call
    let mut bad_attrs = BTreeMap::new();
    bad_attrs.insert("Priority".into(), Some(AttributeValue::Text("High".into())));
    let err = adapter
        .patch_item(
            "42",
            &WorkItemPatch {
                attributes: bad_attrs,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, DomainError::Validation(_)), "{err:?}");

    let reqs = server.join();
    assert_eq!(reqs[0].path(), "/repos/owner/repo/issues/42");
    assert_eq!(reqs[1].path(), "/repos/owner/repo/milestones");
    assert_eq!(reqs[2].body_json()["milestone"], 7);
}

#[test]
fn cross_repo_key_rejection_project_key_create_and_search_repository_url() {
    let adapter =
        GitHubAdapter::with_base_url("https://api.github.com", "owner", "repo", "tok", false);
    for bad_key in ["other/repo#42", "garbage#42", "a/b/c#42"] {
        assert!(
            matches!(adapter.get_item(bad_key), Err(DomainError::InvalidInput(_))),
            "expected InvalidInput for {bad_key}"
        );
        assert!(
            matches!(
                adapter.patch_item(bad_key, &WorkItemPatch::default()),
                Err(DomainError::InvalidInput(_))
            ),
            "expected InvalidInput for patch {bad_key}"
        );
    }

    // create_item honors cmd.project_key, search_items derives repo from repository_url.
    let mut other_issue = mock_github_issue(7, "Other repo issue");
    other_issue["repository_url"] = json!("https://api.github.com/repos/other/lib");
    let server = MockHttp::responses([
        MockResponse::status(201, other_issue.to_string()),
        MockResponse::ok(
            json!({
                "total_count": 1,
                "incomplete_results": false,
                "items": [other_issue]
            })
            .to_string(),
        ),
    ]);
    let adapter = adapter_for(&server);
    let created = adapter
        .create_item(&CreateWorkItem {
            project_key: "other/lib".into(),
            kind: None,
            milestone: None,
            title: "Other repo issue".into(),
            body: None,
            initial_status: None,
            priority: None,
            assignees: vec![],
            labels: vec![],
            parent_key: None,
            attributes: BTreeMap::new(),
        })
        .unwrap();
    assert_eq!(created.key, "other/lib#7");

    let page = adapter
        .search_items(
            &QueryInput::Filter(Box::new(FilterSpec {
                project: Some("other/lib".into()),
                ..Default::default()
            })),
            PageReq::new(10),
        )
        .unwrap();
    assert_eq!(page.items[0].key, "other/lib#7");
    let reqs = server.join();
    assert_eq!(reqs[0].path(), "/repos/other/lib/issues");
}

#[test]
fn not_planned_to_done_clears_reason_and_enforces_expected_version_and_pr_guard() {
    let mut not_planned = mock_github_issue(42, "Old canceled");
    not_planned["state"] = json!("closed");
    not_planned["state_reason"] = json!("not_planned");
    let mut done = mock_github_issue(42, "Now done");
    done["state"] = json!("closed");
    done["state_reason"] = json!("completed");

    let server = MockHttp::responses([
        MockResponse::ok(not_planned.to_string()).with_header("ETag", r#"W/"v1""#),
        MockResponse::ok(done.to_string()).with_header("ETag", r#"W/"v2""#),
        MockResponse::ok(done.to_string()).with_header("ETag", r#"W/"v2""#),
        MockResponse::ok(mock_github_pr(99, "PR").to_string()),
        MockResponse::ok(mock_github_pr(99, "PR").to_string()),
    ]);
    let adapter = adapter_for(&server);
    let transitioned = adapter
        .transition_item(
            "42",
            &TransitionRequest {
                target: TransitionTarget::StatusName("done".into()),
                transition_attributes: BTreeMap::new(),
                comment: None,
                expected_version: Some(r#"W/"v1""#.into()),
            },
        )
        .unwrap();
    assert_eq!(transitioned.status.stage, StageCategory::Done);

    // Stale expected_version fails with Conflict before PATCH.
    let err = adapter
        .patch_item(
            "42",
            &WorkItemPatch {
                title: Some("Nope".into()),
                expected_version: Some(r#"W/"v1""#.into()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, DomainError::Conflict(_)), "{err:?}");

    // PRs rejected on both patch_item and transition_item before PATCH.
    assert!(matches!(
        adapter.patch_item(
            "99",
            &WorkItemPatch {
                title: Some("x".into()),
                ..Default::default()
            }
        ),
        Err(DomainError::ItemNotFound(_))
    ));
    assert!(matches!(
        adapter.transition_item(
            "99",
            &TransitionRequest {
                target: TransitionTarget::Stage {
                    stage: StageCategory::Done
                },
                transition_attributes: BTreeMap::new(),
                comment: None,
                expected_version: None,
            }
        ),
        Err(DomainError::ItemNotFound(_))
    ));

    // Non-empty transition_attributes rejected cleanly.
    let mut attrs = BTreeMap::new();
    attrs.insert("Resolution".into(), AttributeValue::Text("Done".into()));
    assert!(matches!(
        adapter.transition_item(
            "42",
            &TransitionRequest {
                target: TransitionTarget::StatusName("done".into()),
                transition_attributes: attrs,
                comment: None,
                expected_version: None,
            }
        ),
        Err(DomainError::Unsupported(_))
    ));

    let reqs = server.join();
    assert_eq!(
        reqs[1].body_json(),
        json!({"state": "closed", "state_reason": "completed"})
    );
}

#[test]
fn quote_github_term_text_neutralization_done_stage_and_user_scope() {
    use super::convert::quote_github_term;
    assert_eq!(quote_github_term(r#"a\b"c"#), r#""a\\b\"c""#);
    assert_eq!(quote_github_term("bug,urgent"), r#""bug,urgent""#);
    assert_eq!(quote_github_term("-wip"), r#""-wip""#);

    let done = compile_query(
        &QueryInput::Filter(Box::new(FilterSpec {
            stages_in: vec![StageCategory::Done],
            text: Some("repo:other/r is:pr".into()),
            ..Default::default()
        })),
        "owner",
        "repo",
    )
    .unwrap();
    assert_eq!(
        done.q.as_deref(),
        Some(r#"repo:owner/repo is:issue is:closed -reason:"not planned" "repo:other/r is:pr""#)
    );

    let user_scoped = compile_query(
        &QueryInput::Native {
            query: "USER:octocat is:open".into(),
            project: None,
        },
        "owner",
        "repo",
    )
    .unwrap();
    assert_eq!(
        user_scoped.q.as_deref(),
        Some("USER:octocat is:open is:issue")
    );
}

#[test]
fn remove_relation_resolves_bare_issue_number_fallback_and_doc_attachments_work() {
    let server = MockHttp::responses([
        MockResponse::status(404, json!({"message": "Not Found"}).to_string()),
        MockResponse::ok(mock_github_issue(42, "Child").to_string()),
        MockResponse::status(200, "{}"),
    ]);
    let adapter = adapter_for(&server);
    adapter.remove_relation("10", "42").unwrap();
    let reqs = server.join();
    assert_eq!(reqs[0].body_json(), json!({"sub_issue_id": 42}));
    assert_eq!(reqs[1].path(), "/repos/owner/repo/issues/42");
    assert_eq!(reqs[2].body_json(), json!({"sub_issue_id": 1042}));

    // DocAttachmentPort delegates to GitHubWiki.
    let temp = TempDir::new().unwrap();
    let cache = init_test_wiki(&temp);
    let src = temp.path().join("spec.txt");
    fs::write(&src, b"spec bytes").unwrap();
    let wiki = GitHubWiki::new_with_cache_dir("owner", "repo", "tok", cache);
    let adapter = GitHubAdapter::new("owner", "repo", "tok", false).with_wiki(wiki);
    let port = adapter.as_doc_attachments().expect("doc_attachments port");
    let uploaded = port
        .upload_doc_attachments(
            "owner/repo#Home",
            &crate::domain::AttachmentUpload {
                files: vec![crate::domain::AttachmentUploadFile {
                    path: src,
                    name: Some("spec.txt".into()),
                    mime_type: Some("text/plain".into()),
                }],
                comment: None,
                silent: false,
                minor_edit: false,
            },
        )
        .unwrap();
    assert_eq!(uploaded.len(), 1);
    assert_eq!(uploaded[0].name, "spec.txt");
    let listed = port.list_doc_attachments("Home").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "spec.txt");
}

#[test]
fn github_query_translates_legacy_state_and_label_shortcuts() {
    for (query, expected) in [
        (
            "project: owner/repo #Unresolved #bug",
            "repo:owner/repo is:open label:bug is:issue",
        ),
        (
            "project:owner/repo #Open",
            "repo:owner/repo is:open is:issue",
        ),
        (
            "#closed #Resolved",
            "repo:owner/repo is:closed is:closed is:issue",
        ),
        ("#Resolved", "repo:owner/repo is:closed is:issue"),
    ] {
        let native = QueryInput::Native {
            query: query.into(),
            project: None,
        };
        assert_eq!(
            compile_query(&native, "owner", "repo")
                .unwrap()
                .q
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn github_query_preserves_native_projects_quoted_phrases_and_issue_numbers() {
    for (query, expected) in [
        (
            r#"project:org/12 "find #closed repo:other/repo" #42"#,
            r#"repo:owner/repo project:org/12 "find #closed repo:other/repo" #42 is:issue"#,
        ),
        (
            r#"repo:other/repo is:issue #open #"help wanted""#,
            r#"repo:other/repo is:issue is:open label:"help wanted""#,
        ),
    ] {
        let native = QueryInput::Native {
            query: query.into(),
            project: None,
        };
        assert_eq!(
            compile_query(&native, "owner", "repo")
                .unwrap()
                .q
                .as_deref(),
            Some(expected)
        );
    }
}
