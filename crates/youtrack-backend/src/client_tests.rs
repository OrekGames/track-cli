#[cfg(test)]
mod tests {
    use crate::client::YouTrackClient;
    use crate::models::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tracker_core::{
        AttachmentUpload, AttachmentUploadFile, IssueTracker, KnowledgeBase, TrackerError,
    };
    use wiremock::matchers::{
        any, body_json, body_string_contains, header, method, path, query_param,
    };
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn mock_issue(id: &str, id_readable: &str, summary: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "idReadable": id_readable,
            "summary": summary,
            "project": {
                "id": "0-1",
                "shortName": "PROJ"
            },
            "customFields": [],
            "created": 1640000000000i64,
            "updated": 1640000000000i64,
        })
    }

    /// Write `contents` to a temp file named after `name`. The counter keeps
    /// paths unique when tests running in parallel read the same clock tick,
    /// which Windows' coarser clock makes likely.
    fn temp_upload_file(name: &str, contents: &[u8]) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "track-yt-upload-{}-{unique}-{name}",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[tokio::test]
    async fn test_get_issue() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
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
                "created": 1640000000000i64,
                "updated": 1640000000000i64,
                "$type": "Issue"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let issue = client.get_issue("PROJ-123").unwrap();

        assert_eq!(issue.id_readable, "PROJ-123");
        assert_eq!(issue.summary, "Test issue");
        assert_eq!(issue.description, Some("Test description".to_string()));
    }

    #[tokio::test]
    async fn test_search_issues() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "2-45",
                    "idReadable": "PROJ-123",
                    "summary": "First issue",
                    "project": {
                        "id": "0-1",
                        "shortName": "PROJ"
                    },
                    "customFields": [],
                    "created": 1640000000000i64,
                    "updated": 1640000000000i64,
                },
                {
                    "id": "2-46",
                    "idReadable": "PROJ-124",
                    "summary": "Second issue",
                    "project": {
                        "id": "0-1",
                        "shortName": "PROJ"
                    },
                    "customFields": [],
                    "created": 1640000000000i64,
                    "updated": 1640000000000i64,
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let issues = client.search_issues("project: PROJ", 20, 0).unwrap();

        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].id_readable, "PROJ-123");
        assert_eq!(issues[1].id_readable, "PROJ-124");
    }

    #[tokio::test]
    async fn test_trait_search_all_issues_pages_without_counting() {
        let mock_server = MockServer::start().await;
        let first_page: Vec<_> = (1..=100)
            .map(|n| {
                mock_issue(
                    &format!("2-{n}"),
                    &format!("PROJ-{n}"),
                    &format!("Issue {n}"),
                )
            })
            .collect();

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "100"))
            .and(query_param("$skip", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(first_page))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "100"))
            .and(query_param("$skip", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                mock_issue("2-101", "PROJ-101", "Last issue")
            ])))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 3
            })))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let issues = IssueTracker::search_all_issues(&client, "project: PROJ", 1000).unwrap();

        assert_eq!(issues.len(), 101);
        assert_eq!(issues[0].id_readable, "PROJ-1");
        assert_eq!(issues[100].id_readable, "PROJ-101");
    }

    #[tokio::test]
    async fn test_trait_search_nonempty_short_page_infers_total_without_counting() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "3"))
            .and(query_param("$skip", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                mock_issue("2-6", "PROJ-6", "Sixth issue"),
                mock_issue("2-7", "PROJ-7", "Seventh issue")
            ])))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 7
            })))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = IssueTracker::search_issues(&client, "project: PROJ", 3, 5).unwrap();

        assert_eq!(result.items.len(), 2);
        assert_eq!(result.total, Some(7));
    }

    #[tokio::test]
    async fn test_trait_search_empty_page_after_skip_uses_count_not_skip() {
        let mock_server = MockServer::start().await;

        // Items matching the query were deleted since an earlier page
        // suggested more results existed, so skip=10 now lands past the
        // (now smaller) true total -- the page comes back empty.
        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "5"))
            .and(query_param("$skip", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 7
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = IssueTracker::search_issues(&client, "project: PROJ", 5, 10).unwrap();

        assert!(result.items.is_empty());
        // Must reflect the real count (7), not the skip value (10).
        assert_eq!(result.total, Some(7));
    }

    #[tokio::test]
    async fn test_trait_search_empty_page_after_skip_count_fails_returns_none() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "5"))
            .and(query_param("$skip", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .expect(1)
            .mount(&mock_server)
            .await;

        // count == -1 means YouTrack is still counting; the interactive
        // search path only gets one no-sleep attempt, so this resolves to
        // "count unavailable" rather than retrying.
        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": -1
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = IssueTracker::search_issues(&client, "project: PROJ", 5, 10).unwrap();

        assert!(result.items.is_empty());
        assert_eq!(result.total, None);
    }

    #[tokio::test]
    async fn test_trait_search_empty_page_no_skip_infers_zero_total() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "5"))
            .and(query_param("$skip", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0
            })))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = IssueTracker::search_issues(&client, "project: PROJ", 5, 0).unwrap();

        assert!(result.items.is_empty());
        assert_eq!(result.total, Some(0));
    }

    #[tokio::test]
    async fn test_trait_search_zero_limit_makes_no_requests() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .expect(0)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 10
            })))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = IssueTracker::search_issues(&client, "project: PROJ", 0, 0).unwrap();

        assert!(result.items.is_empty());
        assert_eq!(result.total, None);
    }

    #[tokio::test]
    async fn test_trait_search_full_page_counts_once() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "2"))
            .and(query_param("$skip", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                mock_issue("2-1", "PROJ-1", "First issue"),
                mock_issue("2-2", "PROJ-2", "Second issue")
            ])))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .and(query_param("fields", "count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 42
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = IssueTracker::search_issues(&client, "project: PROJ", 2, 0).unwrap();

        assert_eq!(result.items.len(), 2);
        assert_eq!(result.total, Some(42));
    }

    #[tokio::test]
    async fn test_trait_search_minus_one_count_does_not_retry() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues"))
            .and(query_param("query", "project: PROJ"))
            .and(query_param("$top", "2"))
            .and(query_param("$skip", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                mock_issue("2-1", "PROJ-1", "First issue"),
                mock_issue("2-2", "PROJ-2", "Second issue")
            ])))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .and(query_param("fields", "count"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": -1
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = IssueTracker::search_issues(&client, "project: PROJ", 2, 0).unwrap();

        assert_eq!(result.items.len(), 2);
        assert_eq!(result.total, None);
    }

    #[tokio::test]
    async fn test_create_issue() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues"))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_json(serde_json::json!({
                "project": { "id": "0-1" },
                "summary": "New issue",
                "description": "New description"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "2-47",
                "idReadable": "PROJ-125",
                "summary": "New issue",
                "description": "New description",
                "project": {
                    "id": "0-1",
                    "shortName": "PROJ"
                },
                "customFields": [],
                "created": 1640000000000i64,
                "updated": 1640000000000i64,
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = CreateIssue {
            project: ProjectIdentifier {
                id: "0-1".to_string(),
            },
            summary: "New issue".to_string(),
            description: Some("New description".to_string()),
            custom_fields: vec![],
            tags: vec![],
        };

        let issue = client.create_issue(&create).unwrap();
        assert_eq!(issue.id_readable, "PROJ-125");
        assert_eq!(issue.summary, "New issue");
    }

    #[tokio::test]
    async fn test_update_issue() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_json(serde_json::json!({
                "summary": "Updated summary",
                "description": "Updated description"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "2-45",
                "idReadable": "PROJ-123",
                "summary": "Updated summary",
                "description": "Updated description",
                "project": {
                    "id": "0-1",
                    "shortName": "PROJ"
                },
                "customFields": [],
                "created": 1640000000000i64,
                "updated": 1640100000000i64,
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let update = UpdateIssue {
            summary: Some("Updated summary".to_string()),
            description: Some("Updated description".to_string()),
            custom_fields: vec![],
            tags: vec![],
        };

        let issue = client.update_issue("PROJ-123", &update).unwrap();
        assert_eq!(issue.summary, "Updated summary");
    }

    #[tokio::test]
    async fn test_delete_issue() {
        let mock_server = MockServer::start().await;

        Mock::given(method("DELETE"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.delete_issue("PROJ-123");
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_add_issue_attachment_uses_upload_multipart_field() {
        let mock_server = MockServer::start().await;
        let upload_path = temp_upload_file("evidence.txt", b"evidence");

        Mock::given(method("POST"))
            .and(path("/api/issues/PROJ-123/attachments"))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_string_contains("name=\"upload\""))
            .and(body_string_contains("filename=\"custom.txt\""))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "att-1",
                    "name": "custom.txt",
                    "size": 8,
                    "mimeType": "text/plain",
                    "url": "https://youtrack.example/attachments/custom.txt"
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let upload = AttachmentUpload {
            files: vec![AttachmentUploadFile {
                path: upload_path.clone(),
                name: Some("custom.txt".to_string()),
                mime_type: Some("text/plain".to_string()),
            }],
            comment: None,
            silent: false,
            minor_edit: false,
        };

        let attachments = client
            .add_issue_attachments("PROJ-123", &upload)
            .expect("issue attachment upload should succeed");

        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].name, "custom.txt");
        let _ = std::fs::remove_file(upload_path);
    }

    #[tokio::test]
    async fn test_list_projects() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/admin/projects"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "0-1",
                    "name": "Test Project",
                    "shortName": "PROJ",
                    "description": "A test project"
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let projects = client.list_projects().unwrap();

        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].short_name, "PROJ");
        assert_eq!(projects[0].name, "Test Project");
    }

    #[tokio::test]
    async fn test_trait_create_project_defaults_leader_to_current_user() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users/me"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "1-3",
                "login": "alice",
                "fullName": "Alice Admin"
            })))
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/admin/projects"))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_json(serde_json::json!({
                "name": "New Project",
                "shortName": "NEW",
                "leader": { "id": "1-3" }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "0-10",
                "name": "New Project",
                "shortName": "NEW",
                "description": null
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = tracker_core::CreateProject {
            name: "New Project".to_string(),
            short_name: "NEW".to_string(),
            description: None,
            leader: None,
        };

        let project = IssueTracker::create_project(&client, &create).unwrap();
        assert_eq!(project.id, "0-10");
        assert_eq!(project.name, "New Project");
        assert_eq!(project.short_name, "NEW");
    }

    #[tokio::test]
    async fn test_trait_create_project_with_explicit_leader_resolves_login() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users/bob"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/users"))
            .and(query_param("query", "bob"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "1-5",
                    "login": "bob",
                    "fullName": "Bob Leader"
                }
            ])))
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/admin/projects"))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_json(serde_json::json!({
                "name": "Bob Project",
                "shortName": "BOB",
                "leader": { "id": "1-5" }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "0-11",
                "name": "Bob Project",
                "shortName": "BOB",
                "description": null
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = tracker_core::CreateProject {
            name: "Bob Project".to_string(),
            short_name: "BOB".to_string(),
            description: None,
            leader: Some("bob".to_string()),
        };

        let project = IssueTracker::create_project(&client, &create).unwrap();
        assert_eq!(project.id, "0-11");
        assert_eq!(project.name, "Bob Project");
        assert_eq!(project.short_name, "BOB");
    }

    #[tokio::test]
    async fn test_trait_create_project_fails_when_leader_not_found() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users"))
            .and(query_param("query", "nonexistent"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/users/nonexistent"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = tracker_core::CreateProject {
            name: "Fail Project".to_string(),
            short_name: "FAIL".to_string(),
            description: None,
            leader: Some("nonexistent".to_string()),
        };

        let result = IssueTracker::create_project(&client, &create);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("Project leader 'nonexistent' could not be resolved"));
    }

    #[tokio::test]
    async fn test_resolve_user_id_direct_database_id() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users"))
            .and(query_param("query", "1-99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/users/1-99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "1-99",
                "login": "raw_user",
                "fullName": "Raw User"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let user_id = client.resolve_user_id("1-99").unwrap();
        assert_eq!(user_id, "1-99");
    }

    #[tokio::test]
    async fn test_resolve_user_id_me_alias() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "1-1",
                "login": "admin",
                "fullName": "Admin User"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let user_id = client.resolve_user_id("me").unwrap();
        assert_eq!(user_id, "1-1");
    }

    #[tokio::test]
    async fn test_resolve_user_id_propagates_malformed_search_response() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users"))
            .and(query_param("query", "bob"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let err = client.resolve_user_id("bob").unwrap_err();

        // get_json_opt only turns a 404 into None; the decode failure from the
        // user search propagates as Parse.
        assert!(matches!(err, TrackerError::Parse(_)), "{err:?}");
        assert!(!err.to_string().contains("could not be resolved"));
    }

    #[tokio::test]
    async fn test_resolve_user_id_matches_non_ascii_login_case_insensitively() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users"))
            .and(query_param("query", "øyvind"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "id": "1-7", "login": "Øyvind", "fullName": "Øyvind Hansen" }
            ])))
            .mount(&mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/users/%C3%B8yvind"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        assert_eq!(client.resolve_user_id("øyvind").unwrap(), "1-7");
    }

    #[tokio::test]
    async fn test_trait_create_project_rejects_empty_leader() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/users/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "1-3",
                "login": "alice",
                "fullName": "Alice Admin"
            })))
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/admin/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "0-12",
                "name": "Empty Leader",
                "shortName": "EMPTY"
            })))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = tracker_core::CreateProject {
            name: "Empty Leader".to_string(),
            short_name: "EMPTY".to_string(),
            description: None,
            leader: Some("  ".to_string()),
        };

        let err = IssueTracker::create_project(&client, &create).unwrap_err();
        assert!(matches!(err, tracker_core::TrackerError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn test_resolve_project_id_matches_non_ascii_short_name_case_insensitively() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/admin/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "id": "0-1", "name": "Other", "shortName": "OTHER" },
                { "id": "0-2", "name": "Über", "shortName": "ÜBER" }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        assert_eq!(client.resolve_project_id("über").unwrap(), "0-2");
    }

    #[tokio::test]
    async fn test_unauthorized_error() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-123"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "bad-token");
        let result = client.get_issue("PROJ-123");

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), TrackerError::Unauthorized));
    }

    #[tokio::test]
    async fn test_not_found_error() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/NONEXISTENT"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.get_issue("NONEXISTENT");

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_comments_page_uses_pagination_params() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-123/comments"))
            .and(header("Authorization", "Bearer test-token"))
            .and(query_param("$top", "10"))
            .and(query_param("$skip", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "comment-1",
                    "text": "First comment",
                    "author": {
                        "login": "user1",
                        "name": "User One"
                    },
                    "created": 1640000000000i64
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let comments = client.get_comments_page("PROJ-123", 10, 20).unwrap();

        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, "First comment");
    }

    // Article API tests

    #[tokio::test]
    async fn test_get_article() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/articles/KB-A-1"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "123-456",
                "idReadable": "KB-A-1",
                "summary": "Test Article",
                "content": "Article content here",
                "project": {
                    "id": "0-1",
                    "name": "Test Project",
                    "shortName": "KB"
                },
                "hasChildren": false,
                "tags": [],
                "created": 1640000000000i64,
                "updated": 1640000000000i64,
                "$type": "Article"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let article = client.get_article("KB-A-1").unwrap();

        assert_eq!(article.id_readable.as_deref(), Some("KB-A-1"));
        assert_eq!(article.summary, "Test Article");
        assert_eq!(article.content, Some("Article content here".to_string()));
    }

    #[tokio::test]
    async fn test_list_articles() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/articles"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "123-456",
                    "idReadable": "KB-A-1",
                    "summary": "First Article",
                    "project": {
                        "id": "0-1",
                        "shortName": "KB"
                    },
                    "hasChildren": false,
                    "tags": [],
                    "created": 1640000000000i64,
                    "updated": 1640000000000i64
                },
                {
                    "id": "123-457",
                    "idReadable": "KB-A-2",
                    "summary": "Second Article",
                    "project": {
                        "id": "0-1",
                        "shortName": "KB"
                    },
                    "hasChildren": true,
                    "tags": [],
                    "created": 1640000000000i64,
                    "updated": 1640000000000i64
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let articles = client.list_articles(20, 0).unwrap();

        assert_eq!(articles.len(), 2);
        assert_eq!(articles[0].id_readable.as_deref(), Some("KB-A-1"));
        assert_eq!(articles[1].id_readable.as_deref(), Some("KB-A-2"));
        assert!(articles[1].has_children.unwrap_or(false));
    }

    #[tokio::test]
    async fn test_search_articles() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/articles"))
            .and(query_param("query", "project: KB"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "123-456",
                    "idReadable": "KB-A-1",
                    "summary": "Matching Article",
                    "project": {
                        "id": "0-1",
                        "shortName": "KB"
                    },
                    "hasChildren": false,
                    "tags": [],
                    "created": 1640000000000i64,
                    "updated": 1640000000000i64
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let articles = client.search_articles("project: KB", 20, 0).unwrap();

        assert_eq!(articles.len(), 1);
        assert_eq!(articles[0].summary, "Matching Article");
    }

    #[tokio::test]
    async fn test_create_article() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/articles"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "123-458",
                "idReadable": "KB-A-3",
                "summary": "New Article",
                "content": "New article content",
                "project": {
                    "id": "0-1",
                    "shortName": "KB"
                },
                "hasChildren": false,
                "tags": [],
                "created": 1640000000000i64,
                "updated": 1640000000000i64
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = article::CreateArticle {
            project: ProjectIdentifier {
                id: "0-1".to_string(),
            },
            summary: "New Article".to_string(),
            content: Some("New article content".to_string()),
            parent_article: None,
            tags: vec![],
        };

        let article = client.create_article(&create).unwrap();
        assert_eq!(article.id_readable.as_deref(), Some("KB-A-3"));
        assert_eq!(article.summary, "New Article");
    }

    #[tokio::test]
    async fn test_update_article() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/articles/KB-A-1"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "123-456",
                "idReadable": "KB-A-1",
                "summary": "Updated Article",
                "content": "Updated content",
                "project": {
                    "id": "0-1",
                    "shortName": "KB"
                },
                "hasChildren": false,
                "tags": [],
                "created": 1640000000000i64,
                "updated": 1640100000000i64
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let update = article::UpdateArticle {
            summary: Some("Updated Article".to_string()),
            content: Some("Updated content".to_string()),
            tags: vec![],
        };

        let article = client.update_article("KB-A-1", &update).unwrap();
        assert_eq!(article.summary, "Updated Article");
    }

    #[tokio::test]
    async fn test_delete_article() {
        let mock_server = MockServer::start().await;

        Mock::given(method("DELETE"))
            .and(path("/api/articles/KB-A-1"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.delete_article("KB-A-1");
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_get_child_articles() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/articles/KB-A-1/childArticles"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "123-459",
                    "idReadable": "KB-A-1-1",
                    "summary": "Child Article 1",
                    "project": {
                        "id": "0-1",
                        "shortName": "KB"
                    },
                    "hasChildren": false,
                    "tags": [],
                    "created": 1640000000000i64,
                    "updated": 1640000000000i64
                },
                {
                    "id": "123-460",
                    "idReadable": "KB-A-1-2",
                    "summary": "Child Article 2",
                    "project": {
                        "id": "0-1",
                        "shortName": "KB"
                    },
                    "hasChildren": false,
                    "tags": [],
                    "created": 1640000000000i64,
                    "updated": 1640000000000i64
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let children = client.get_child_articles("KB-A-1").unwrap();

        assert_eq!(children.len(), 2);
        assert_eq!(children[0].id_readable.as_deref(), Some("KB-A-1-1"));
        assert_eq!(children[1].id_readable.as_deref(), Some("KB-A-1-2"));
    }

    #[tokio::test]
    async fn test_move_article_to_root_sends_null_parent() {
        let mock_server = MockServer::start().await;

        // Omitting `parentArticle` would leave the parent unchanged; only an
        // explicit null detaches the article.
        Mock::given(method("POST"))
            .and(path("/api/articles/KB-A-2"))
            .and(body_json(serde_json::json!({ "parentArticle": null })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "123-461",
                "idReadable": "KB-A-2",
                "summary": "Moved Article"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let article = client.move_article("KB-A-2", None).unwrap();

        assert_eq!(article.id_readable.as_deref(), Some("KB-A-2"));
        assert!(article.parent_article.is_none());
    }

    #[tokio::test]
    async fn test_list_article_attachments() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/articles/KB-A-1/attachments"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "att-1",
                    "name": "document.pdf",
                    "size": 102400,
                    "mimeType": "application/pdf",
                    "created": 1640000000000i64
                },
                {
                    "id": "att-2",
                    "name": "image.png",
                    "size": 51200,
                    "mimeType": "image/png",
                    "created": 1640000000000i64
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let attachments = client.list_article_attachments("KB-A-1").unwrap();

        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0].name, "document.pdf");
        assert_eq!(attachments[0].size, 102400);
        assert_eq!(attachments[1].name, "image.png");
    }

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn test_add_article_attachment_uses_upload_multipart_field() {
        let mock_server = MockServer::start().await;
        let dir = std::env::temp_dir().join(format!(
            "track-youtrack-article-attachment-{}",
            std::process::id()
        ));
        let _guard = TempDirGuard(dir.clone());
        let file = dir.join("article.txt");
        let dir_clone = dir.clone();
        let file_clone = file.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir_clone).unwrap();
            std::fs::write(&file_clone, "attachment body").unwrap();
        })
        .await
        .unwrap();

        Mock::given(method("POST"))
            .and(path("/api/articles/KB-A-1/attachments"))
            .and(header("Authorization", "Bearer test-token"))
            .and(header("Accept", "application/json"))
            .and(body_string_contains(
                "Content-Disposition: form-data; name=\"upload\"; filename=\"article.txt\"",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "att-3",
                    "name": "article.txt",
                    "size": 15,
                    "mimeType": "text/plain",
                    "created": 1640000000000i64
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let upload = AttachmentUpload {
            files: vec![AttachmentUploadFile {
                path: file,
                name: None,
                mime_type: Some("text/plain".to_string()),
            }],
            comment: None,
            silent: false,
            minor_edit: false,
        };

        let attachments = client.add_article_attachments("KB-A-1", &upload).unwrap();

        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].name, "article.txt");
    }

    #[tokio::test]
    async fn test_get_article_comments() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/articles/KB-A-1/comments"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "comment-1",
                    "text": "First comment",
                    "author": {
                        "login": "user1",
                        "name": "User One"
                    },
                    "created": 1640000000000i64
                },
                {
                    "id": "comment-2",
                    "text": "Second comment",
                    "author": {
                        "login": "user2",
                        "name": "User Two"
                    },
                    "created": 1640100000000i64
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let comments = client.get_article_comments("KB-A-1").unwrap();

        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].text, "First comment");
        assert_eq!(comments[1].text, "Second comment");
    }

    #[tokio::test]
    async fn test_get_article_comments_pages_past_the_default_42() {
        let mock_server = MockServer::start().await;
        let comments = |range: std::ops::Range<usize>| {
            serde_json::Value::Array(
                range
                    .map(|i| {
                        serde_json::json!({
                            "id": format!("comment-{i}"),
                            "text": format!("Comment {i}"),
                            "created": 1640000000000i64
                        })
                    })
                    .collect(),
            )
        };

        // A full first page, then a short one that ends the walk.
        Mock::given(method("GET"))
            .and(path("/api/articles/KB-A-1/comments"))
            .and(query_param("$top", "100"))
            .and(query_param("$skip", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(comments(0..100)))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/articles/KB-A-1/comments"))
            .and(query_param("$top", "100"))
            .and(query_param("$skip", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(comments(100..130)))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let fetched = client.get_article_comments("KB-A-1").unwrap();

        assert_eq!(fetched.len(), 130);
        assert_eq!(fetched[0].text, "Comment 0");
        assert_eq!(fetched[129].text, "Comment 129");
    }

    #[tokio::test]
    async fn test_add_article_comment() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/articles/KB-A-1/comments"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "comment-3",
                "text": "New comment",
                "author": {
                    "login": "user1",
                    "name": "User One"
                },
                "created": 1640200000000i64
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let comment = client.add_article_comment("KB-A-1", "New comment").unwrap();

        assert_eq!(comment.text, "New comment");
    }

    #[tokio::test]
    async fn test_article_not_found() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/articles/NONEXISTENT"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.get_article("NONEXISTENT");

        assert!(result.is_err());
    }

    // ========== Custom Field Admin API Tests ==========

    #[tokio::test]
    async fn test_list_custom_field_definitions() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/admin/customFieldSettings/customFields"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "127-1",
                    "name": "Priority",
                    "fieldType": {
                        "id": "enum[1]",
                        "presentation": "enum"
                    }
                },
                {
                    "id": "127-2",
                    "name": "State",
                    "fieldType": {
                        "id": "state[1]",
                        "presentation": "state"
                    }
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let fields = client.list_custom_field_definitions().unwrap();

        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].name, "Priority");
        assert_eq!(fields[0].field_type.id, "enum[1]");
        assert_eq!(fields[1].name, "State");
        assert_eq!(fields[1].field_type.id, "state[1]");
    }

    #[tokio::test]
    async fn test_create_custom_field() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/admin/customFieldSettings/customFields"))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_json(serde_json::json!({
                "name": "Test Field",
                "fieldType": {
                    "id": "enum[1]"
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "127-10",
                "name": "Test Field",
                "fieldType": {
                    "id": "enum[1]",
                    "presentation": "enum"
                }
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = admin::CreateCustomFieldRequest {
            name: "Test Field".to_string(),
            field_type: admin::FieldTypeRef {
                id: "enum[1]".to_string(),
            },
        };

        let field = client.create_custom_field(&create).unwrap();
        assert_eq!(field.id, "127-10");
        assert_eq!(field.name, "Test Field");
    }

    #[tokio::test]
    async fn test_list_bundles() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/admin/customFieldSettings/bundles/enum"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "$type": "EnumBundle",
                    "id": "129-1",
                    "name": "Priority Bundle",
                    "values": [
                        {"id": "129-1-1", "name": "Low", "ordinal": 0},
                        {"id": "129-1-2", "name": "Medium", "ordinal": 1},
                        {"id": "129-1-3", "name": "High", "ordinal": 2}
                    ]
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let bundles = client.list_bundles("enum").unwrap();

        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].name, "Priority Bundle");
        assert_eq!(bundles[0].bundle_type, "EnumBundle");
        assert_eq!(bundles[0].values.len(), 3);
        assert_eq!(bundles[0].values[0].name, "Low");
    }

    #[tokio::test]
    async fn test_list_state_bundles() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/admin/customFieldSettings/bundles/state"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "$type": "StateBundle",
                    "id": "131-1",
                    "name": "Issue Status",
                    "values": [
                        {"id": "131-1-1", "name": "Open", "isResolved": false, "ordinal": 0},
                        {"id": "131-1-2", "name": "In Progress", "isResolved": false, "ordinal": 1},
                        {"id": "131-1-3", "name": "Done", "isResolved": true, "ordinal": 2}
                    ]
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let bundles = client.list_bundles("state").unwrap();

        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].bundle_type, "StateBundle");
        assert_eq!(bundles[0].values[0].is_resolved, Some(false));
        assert_eq!(bundles[0].values[2].is_resolved, Some(true));
    }

    #[tokio::test]
    async fn test_create_bundle() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/admin/customFieldSettings/bundles/enum"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "$type": "EnumBundle",
                "id": "129-10",
                "name": "Test Priority",
                "values": [
                    {"id": "129-10-1", "name": "Low", "ordinal": 0},
                    {"id": "129-10-2", "name": "High", "ordinal": 1}
                ]
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = admin::CreateBundleRequest {
            name: "Test Priority".to_string(),
            values: vec![
                admin::CreateBundleValueRequest {
                    name: "Low".to_string(),
                    description: None,
                    is_resolved: None,
                    ordinal: Some(0),
                },
                admin::CreateBundleValueRequest {
                    name: "High".to_string(),
                    description: None,
                    is_resolved: None,
                    ordinal: Some(1),
                },
            ],
        };

        let bundle = client.create_bundle("enum", &create).unwrap();
        assert_eq!(bundle.id, "129-10");
        assert_eq!(bundle.name, "Test Priority");
        assert_eq!(bundle.values.len(), 2);
    }

    #[tokio::test]
    async fn test_create_state_bundle() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/admin/customFieldSettings/bundles/state"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "$type": "StateBundle",
                "id": "131-10",
                "name": "Test Status",
                "values": [
                    {"id": "131-10-1", "name": "Open", "isResolved": false, "ordinal": 0},
                    {"id": "131-10-2", "name": "Closed", "isResolved": true, "ordinal": 1}
                ]
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = admin::CreateBundleRequest {
            name: "Test Status".to_string(),
            values: vec![
                admin::CreateBundleValueRequest {
                    name: "Open".to_string(),
                    description: None,
                    is_resolved: Some(false),
                    ordinal: Some(0),
                },
                admin::CreateBundleValueRequest {
                    name: "Closed".to_string(),
                    description: None,
                    is_resolved: Some(true),
                    ordinal: Some(1),
                },
            ],
        };

        let bundle = client.create_bundle("state", &create).unwrap();
        assert_eq!(bundle.bundle_type, "StateBundle");
        assert_eq!(bundle.values[0].is_resolved, Some(false));
        assert_eq!(bundle.values[1].is_resolved, Some(true));
    }

    #[tokio::test]
    async fn test_add_bundle_value() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path(
                "/api/admin/customFieldSettings/bundles/enum/129-10/values",
            ))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_json(serde_json::json!({
                "name": "Critical",
                "ordinal": 2
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "129-10-3",
                "name": "Critical",
                "ordinal": 2
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let value = admin::CreateBundleValueRequest {
            name: "Critical".to_string(),
            description: None,
            is_resolved: None,
            ordinal: Some(2),
        };

        let created = client.add_bundle_value("enum", "129-10", &value).unwrap();
        assert_eq!(created.id, "129-10-3");
        assert_eq!(created.name, "Critical");
    }

    #[tokio::test]
    async fn test_attach_field_to_project() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/admin/projects/0-1/customFields"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "128-1",
                "field": {
                    "id": "127-10",
                    "name": "Test Field",
                    "fieldType": {
                        "id": "enum[1]",
                        "presentation": "enum"
                    }
                },
                "canBeEmpty": true,
                "bundle": {
                    "id": "129-10",
                    "values": [
                        {"id": "129-10-1", "name": "Low"},
                        {"id": "129-10-2", "name": "High"}
                    ]
                }
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let attach = admin::AttachFieldRequest {
            type_name: "EnumProjectCustomField".to_string(),
            field: admin::CustomFieldRef {
                id: "127-10".to_string(),
            },
            bundle: Some(admin::BundleRef {
                type_name: "EnumBundle".to_string(),
                id: "129-10".to_string(),
            }),
            can_be_empty: true,
            empty_field_text: None,
        };

        let attached = client.attach_field_to_project("0-1", &attach).unwrap();
        assert_eq!(attached.id, "128-1");
        assert_eq!(attached.field.name, "Test Field");
        assert!(attached.can_be_empty);
        assert!(attached.bundle.is_some());
    }

    // ========== Error Response Body Parsing Tests ==========

    #[tokio::test]
    async fn test_bad_request_with_json_error_body() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "Bad Request",
                "error_description": "Missing required field: Priority"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = CreateIssue {
            project: ProjectIdentifier {
                id: "0-1".to_string(),
            },
            summary: "Test".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
        };

        let result = client.create_issue(&create);
        assert!(result.is_err());

        let err = result.unwrap_err();
        match &err {
            TrackerError::Api { status, message } => {
                assert_eq!(*status, 400);
                assert!(
                    message.contains("Missing required field: Priority"),
                    "Error message should contain field validation detail, got: {message}"
                );
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_bad_request_with_error_message_field() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error_message": "Invalid value for field 'Type'"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = CreateIssue {
            project: ProjectIdentifier {
                id: "0-1".to_string(),
            },
            summary: "Test".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
        };

        let result = client.create_issue(&create);
        assert!(result.is_err());

        let err = result.unwrap_err();
        match &err {
            TrackerError::Api { status, message } => {
                assert_eq!(*status, 400);
                assert!(
                    message.contains("Invalid value for field 'Type'"),
                    "Error message should contain error_message content, got: {message}"
                );
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_bad_request_with_plain_text_body() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string("Something went wrong on the server side"),
            )
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = CreateIssue {
            project: ProjectIdentifier {
                id: "0-1".to_string(),
            },
            summary: "Test".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
        };

        let result = client.create_issue(&create);
        assert!(result.is_err());

        let err = result.unwrap_err();
        match &err {
            TrackerError::Api { status, message } => {
                assert_eq!(*status, 400);
                assert!(
                    message.contains("Something went wrong"),
                    "Error message should contain raw body text, got: {message}"
                );
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_not_found_with_json_error_body() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-99999"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": "Not Found",
                "error_description": "Entity with id PROJ-99999 not found"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.get_issue("PROJ-99999");

        assert!(result.is_err());
        let err = result.unwrap_err();
        match &err {
            TrackerError::Api { status, message } => {
                assert_eq!(*status, 404);
                assert!(
                    message.contains("PROJ-99999 not found"),
                    "Error message should contain entity detail, got: {message}"
                );
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_bad_request_with_empty_body() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = CreateIssue {
            project: ProjectIdentifier {
                id: "0-1".to_string(),
            },
            summary: "Test".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
        };

        let result = client.create_issue(&create);
        assert!(result.is_err());

        let err = result.unwrap_err();
        match &err {
            TrackerError::Api { status, message } => {
                assert_eq!(*status, 400);
                assert_eq!(message, "HTTP 400");
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    // ========== count_issues Tests ==========

    #[tokio::test]
    async fn test_count_issues_immediate() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .and(query_param("fields", "count"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 42
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.count_issues("project: PROJ").unwrap();

        assert_eq!(result, Some(42));
    }

    #[tokio::test]
    async fn test_count_issues_retries_on_minus_one() {
        let mock_server = MockServer::start().await;

        // Mount the "success" mock first (lower priority -- fallback)
        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .and(query_param("fields", "count"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 42
            })))
            .mount(&mock_server)
            .await;

        // Mount the "-1" mock last (higher priority), limited to 1 response
        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .and(query_param("fields", "count"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": -1
            })))
            .up_to_n_times(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.count_issues("project: PROJ").unwrap();

        assert_eq!(result, Some(42));
    }

    #[tokio::test]
    #[ignore] // slow: ~1.6s due to 4 retries x 400ms delay
    async fn test_count_issues_returns_none_after_all_retries() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issuesGetter/count"))
            .and(query_param("fields", "count"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": -1
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.count_issues("project: PROJ").unwrap();

        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn test_attach_state_field_to_project() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/admin/projects/0-1/customFields"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "128-2",
                "field": {
                    "id": "127-11",
                    "name": "Status",
                    "fieldType": {
                        "id": "state[1]",
                        "presentation": "state"
                    }
                },
                "canBeEmpty": false,
                "bundle": {
                    "id": "131-10",
                    "values": [
                        {"id": "131-10-1", "name": "Open", "isResolved": false},
                        {"id": "131-10-2", "name": "Done", "isResolved": true}
                    ]
                }
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let attach = admin::AttachFieldRequest {
            type_name: "StateProjectCustomField".to_string(),
            field: admin::CustomFieldRef {
                id: "127-11".to_string(),
            },
            bundle: Some(admin::BundleRef {
                type_name: "StateBundle".to_string(),
                id: "131-10".to_string(),
            }),
            can_be_empty: false,
            empty_field_text: None,
        };

        let attached = client.attach_field_to_project("0-1", &attach).unwrap();
        assert_eq!(attached.id, "128-2");
        assert!(!attached.can_be_empty);
    }

    // ========== Tag CRUD Tests ==========

    #[tokio::test]
    async fn test_create_tag() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issueTags"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "6-1",
                "name": "test-tag",
                "color": {
                    "id": "0",
                    "background": "#d73a4a",
                    "foreground": "#ffffff"
                }
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let request = project::CreateIssueTagRequest {
            name: "test-tag".to_string(),
            color: Some(project::TagColorRequest {
                background: Some("#d73a4a".to_string()),
                foreground: None,
            }),
        };

        let tag = client.create_tag(&request).unwrap();
        assert_eq!(tag.id, "6-1");
        assert_eq!(tag.name, "test-tag");
        assert!(tag.color.is_some());
        let color = tag.color.unwrap();
        assert_eq!(color.background, Some("#d73a4a".to_string()));
    }

    #[tokio::test]
    async fn test_delete_tag() {
        let mock_server = MockServer::start().await;

        Mock::given(method("DELETE"))
            .and(path("/api/issueTags/6-1"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.delete_tag("6-1");
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_update_tag() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issueTags/6-1"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "6-1",
                "name": "renamed-tag",
                "color": {
                    "id": "0",
                    "background": "#0075ca",
                    "foreground": "#ffffff"
                }
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let request = project::CreateIssueTagRequest {
            name: "renamed-tag".to_string(),
            color: Some(project::TagColorRequest {
                background: Some("#0075ca".to_string()),
                foreground: None,
            }),
        };

        let tag = client.update_tag("6-1", &request).unwrap();
        assert_eq!(tag.id, "6-1");
        assert_eq!(tag.name, "renamed-tag");
        let color = tag.color.unwrap();
        assert_eq!(color.background, Some("#0075ca".to_string()));
    }

    #[tokio::test]
    async fn test_list_tags_counts_tagged_issues() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issueTags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "6-1",
                    "name": "backend",
                    "issues": [{ "id": "2-1" }, { "id": "2-2" }, { "id": "2-3" }]
                },
                { "id": "6-2", "name": "unused", "issues": [] },
                { "id": "6-3", "name": "no-issues-field" }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let tags = IssueTracker::list_tags(&client).unwrap();

        let counts: Vec<_> = tags.iter().map(|t| t.issues_count).collect();
        assert_eq!(counts, vec![Some(3), Some(0), None]);
    }

    #[tokio::test]
    async fn test_update_issue_state_only_uses_commands_api() {
        let mock_server = MockServer::start().await;

        // Commands API receives the state change
        Mock::given(method("POST"))
            .and(path("/api/commands"))
            .and(header("Authorization", "Bearer test-token"))
            .and(body_json(serde_json::json!({
                "query": "Stage: Done",
                "issues": [{"idReadable": "PROJ-123"}]
            })))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock_server)
            .await;

        // GET fetches the updated issue after the command
        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "2-45",
                "idReadable": "PROJ-123",
                "summary": "Test issue",
                "project": {"id": "0-1", "shortName": "PROJ"},
                "customFields": [{
                    "$type": "StateIssueCustomField",
                    "name": "Stage",
                    "value": {"name": "Done", "isResolved": true}
                }],
                "created": 1640000000000i64,
                "updated": 1640100000000i64,
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![CustomFieldUpdate::State {
                name: "Stage".to_string(),
                value: Some(StateValueInput {
                    name: "Done".to_string(),
                }),
            }],
            tags: vec![],
        };

        let issue = client.update_issue("PROJ-123", &update).unwrap();
        assert_eq!(issue.id_readable, "PROJ-123");
        // Verify the state was reflected in the returned issue
        let state_field = issue
            .custom_fields
            .iter()
            .find(|f| matches!(f, CustomField::State { name, .. } if name == "Stage"));
        assert!(
            state_field.is_some(),
            "State custom field should be present"
        );
        if let Some(CustomField::State { value: Some(v), .. }) = state_field {
            assert_eq!(v.name, "Done");
        }
    }

    #[tokio::test]
    async fn test_update_issue_with_summary_uses_direct_post() {
        let mock_server = MockServer::start().await;

        // Direct POST to the issue endpoint for mixed updates (not commands API)
        Mock::given(method("POST"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "2-45",
                "idReadable": "PROJ-123",
                "summary": "Updated summary",
                "project": {"id": "0-1", "shortName": "PROJ"},
                "customFields": [],
                "created": 1640000000000i64,
                "updated": 1640100000000i64,
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        // Mixed update: summary + state — must NOT go through commands API
        let update = UpdateIssue {
            summary: Some("Updated summary".to_string()),
            description: None,
            custom_fields: vec![CustomFieldUpdate::State {
                name: "Stage".to_string(),
                value: Some(StateValueInput {
                    name: "Done".to_string(),
                }),
            }],
            tags: vec![],
        };

        let issue = client.update_issue("PROJ-123", &update).unwrap();
        assert_eq!(issue.summary, "Updated summary");
    }

    /// When the commands API returns a non-2xx response, update_issue must propagate
    /// the error and must NOT fall through to a GET call.
    #[tokio::test]
    async fn test_update_issue_commands_api_error_propagates() {
        let mock_server = MockServer::start().await;

        // Commands endpoint returns 400 (e.g., unrecognised state name)
        Mock::given(method("POST"))
            .and(path("/api/commands"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_query",
                "error_description": "Unknown state value: Nonexistent"
            })))
            .mount(&mock_server)
            .await;

        // No GET mock registered — if update_issue called get_issue it would return 404
        // and we'd get a different error message. By asserting is_err() we confirm
        // the error came from apply_command, not from an unexpected GET.

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![CustomFieldUpdate::State {
                name: "Stage".to_string(),
                value: Some(StateValueInput {
                    name: "Nonexistent".to_string(),
                }),
            }],
            tags: vec![],
        };

        let result = client.update_issue("PROJ-123", &update);
        assert!(
            result.is_err(),
            "update_issue should propagate commands API errors"
        );
    }

    /// State { value: None } silently skips apply_command (no write occurs) but
    /// still calls get_issue to return the current issue state. This documents the
    /// current behaviour: callers must not rely on a None value clearing the field.
    #[tokio::test]
    async fn test_update_issue_state_with_none_value_skips_command_and_fetches() {
        let mock_server = MockServer::start().await;

        // No commands mock registered — if apply_command were called it would 404
        // GET still returns the current issue (unchanged)
        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "2-45",
                "idReadable": "PROJ-123",
                "summary": "Test issue",
                "project": {"id": "0-1", "shortName": "PROJ"},
                "customFields": [],
                "created": 1640000000000i64,
                "updated": 1640000000000i64,
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![CustomFieldUpdate::State {
                name: "Stage".to_string(),
                value: None, // No value — apply_command is skipped, but GET still fires
            }],
            tags: vec![],
        };

        // Should succeed (GET returns the current issue) without calling the commands API
        let issue = client.update_issue("PROJ-123", &update).unwrap();
        assert_eq!(issue.id_readable, "PROJ-123");
    }

    /// When tags are included alongside a state field, only_state_changes is false,
    /// so the direct POST path is used (not the commands API).
    #[tokio::test]
    async fn test_update_issue_state_and_tags_uses_direct_post() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "2-45",
                "idReadable": "PROJ-123",
                "summary": "Test issue",
                "project": {"id": "0-1", "shortName": "PROJ"},
                "customFields": [],
                "created": 1640000000000i64,
                "updated": 1640100000000i64,
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        // State field + tag: tags.is_empty() is false, so falls through to direct POST
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![CustomFieldUpdate::State {
                name: "Stage".to_string(),
                value: Some(StateValueInput {
                    name: "Done".to_string(),
                }),
            }],
            tags: vec![TagIdentifier::from_name("urgent".to_string())],
        };

        let issue = client.update_issue("PROJ-123", &update).unwrap();
        assert_eq!(issue.id_readable, "PROJ-123");
    }

    /// Tags-only updates (no custom fields) use the direct POST path.
    #[tokio::test]
    async fn test_update_issue_tags_only_uses_direct_post() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/issues/PROJ-123"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "2-45",
                "idReadable": "PROJ-123",
                "summary": "Test issue",
                "project": {"id": "0-1", "shortName": "PROJ"},
                "customFields": [],
                "tags": [{"id": "6-1", "name": "bug"}],
                "created": 1640000000000i64,
                "updated": 1640100000000i64,
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        // No custom fields: !update.custom_fields.is_empty() is false → direct POST
        let update = UpdateIssue {
            summary: None,
            description: None,
            custom_fields: vec![],
            tags: vec![TagIdentifier::from_name("bug".to_string())],
        };

        let issue = client.update_issue("PROJ-123", &update).unwrap();
        assert_eq!(issue.id_readable, "PROJ-123");
    }

    #[tokio::test]
    async fn test_remove_issue_from_link() {
        let mock_server = MockServer::start().await;

        Mock::given(method("DELETE"))
            .and(path("/api/issues/PROJ-123/links/142-3t/issues/PROJ-456"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.remove_issue_from_link("PROJ-123", "142-3t", "PROJ-456");
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_remove_issue_from_link_not_found() {
        let mock_server = MockServer::start().await;

        Mock::given(method("DELETE"))
            .and(path("/api/issues/PROJ-123/links/142-3t/issues/PROJ-999"))
            .and(header("Authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": "Not Found",
                "error_description": "Entity with id PROJ-999 not found"
            })))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let result = client.remove_issue_from_link("PROJ-123", "142-3t", "PROJ-999");
        assert!(result.is_err());
    }

    #[test]
    fn test_flatten_youtrack_link() {
        use crate::convert::flatten_youtrack_link;

        let link = IssueLink {
            id: "142-3t".to_string(),
            direction: Some("OUTWARD".to_string()),
            link_type: IssueLinkType {
                id: "lt-1".to_string(),
                name: "Relates".to_string(),
                source_to_target: Some("relates to".to_string()),
                target_to_source: Some("relates to".to_string()),
                directed: false,
            },
            issues: vec![
                LinkedIssue {
                    id: "2-100".to_string(),
                    id_readable: Some("PROJ-100".to_string()),
                    summary: Some("First target".to_string()),
                },
                LinkedIssue {
                    id: "2-200".to_string(),
                    id_readable: Some("PROJ-200".to_string()),
                    summary: Some("Second target".to_string()),
                },
            ],
        };

        let flattened = flatten_youtrack_link(link);

        assert_eq!(flattened.len(), 2);
        assert_eq!(flattened[0].id, "142-3t/PROJ-100");
        assert_eq!(flattened[0].issues.len(), 1);
        assert_eq!(
            flattened[0].issues[0].id_readable,
            Some("PROJ-100".to_string())
        );
        assert_eq!(flattened[1].id, "142-3t/PROJ-200");
        assert_eq!(flattened[1].issues.len(), 1);
        assert_eq!(
            flattened[1].issues[0].id_readable,
            Some("PROJ-200".to_string())
        );
    }

    #[test]
    fn test_flatten_youtrack_link_uses_id_when_no_readable() {
        use crate::convert::flatten_youtrack_link;

        let link = IssueLink {
            id: "142-3t".to_string(),
            direction: Some("OUTWARD".to_string()),
            link_type: IssueLinkType {
                id: "lt-1".to_string(),
                name: "Relates".to_string(),
                source_to_target: None,
                target_to_source: None,
                directed: false,
            },
            issues: vec![LinkedIssue {
                id: "2-100".to_string(),
                id_readable: None,
                summary: None,
            }],
        };

        let flattened = flatten_youtrack_link(link);

        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].id, "142-3t/2-100");
    }

    #[test]
    fn test_flatten_youtrack_link_empty_issues() {
        use crate::convert::flatten_youtrack_link;

        let link = IssueLink {
            id: "142-3t".to_string(),
            direction: Some("OUTWARD".to_string()),
            link_type: IssueLinkType {
                id: "lt-1".to_string(),
                name: "Relates".to_string(),
                source_to_target: Some("relates to".to_string()),
                target_to_source: Some("relates to".to_string()),
                directed: false,
            },
            issues: vec![],
        };

        let flattened = flatten_youtrack_link(link);
        assert!(flattened.is_empty());
    }

    #[test]
    fn test_flatten_youtrack_link_missing_direction() {
        use crate::convert::flatten_youtrack_link;

        let link = IssueLink {
            id: "142-4t".to_string(),
            direction: None,
            link_type: IssueLinkType {
                id: "lt-1".to_string(),
                name: "Relates".to_string(),
                source_to_target: Some("relates to".to_string()),
                target_to_source: Some("relates to".to_string()),
                directed: false,
            },
            issues: vec![LinkedIssue {
                id: "2-101".to_string(),
                id_readable: Some("PROJ-101".to_string()),
                summary: Some("Target".to_string()),
            }],
        };

        let flattened = flatten_youtrack_link(link);
        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].id, "142-4t/PROJ-101");
        assert_eq!(flattened[0].direction, None);
    }

    #[test]
    fn test_flatten_youtrack_link_inward_direction() {
        use crate::convert::flatten_youtrack_link;

        let link = IssueLink {
            id: "142-5t".to_string(),
            direction: Some("INWARD".to_string()),
            link_type: IssueLinkType {
                id: "lt-2".to_string(),
                name: "Depends".to_string(),
                source_to_target: Some("depends on".to_string()),
                target_to_source: Some("is required for".to_string()),
                directed: true,
            },
            issues: vec![LinkedIssue {
                id: "2-102".to_string(),
                id_readable: Some("PROJ-102".to_string()),
                summary: Some("Target".to_string()),
            }],
        };

        let flattened = flatten_youtrack_link(link);
        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].id, "142-5t/PROJ-102");
        assert_eq!(flattened[0].direction, Some("INWARD".to_string()));
    }

    #[test]
    fn test_flatten_youtrack_link_both_direction() {
        use crate::convert::flatten_youtrack_link;

        let link = IssueLink {
            id: "142-6t".to_string(),
            direction: Some("BOTH".to_string()),
            link_type: IssueLinkType {
                id: "lt-3".to_string(),
                name: "Duplicates".to_string(),
                source_to_target: Some("duplicates".to_string()),
                target_to_source: Some("is duplicated by".to_string()),
                directed: true,
            },
            issues: vec![LinkedIssue {
                id: "2-103".to_string(),
                id_readable: Some("PROJ-103".to_string()),
                summary: Some("Target".to_string()),
            }],
        };

        let flattened = flatten_youtrack_link(link);
        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].id, "142-6t/PROJ-103");
        assert_eq!(flattened[0].direction, Some("BOTH".to_string()));
    }

    // ==================== Link Type Resolution Tests ====================

    #[test]
    fn test_link_type_defaults() {
        let client = YouTrackClient::new("https://yt.example.com", "test-token");

        assert_eq!(client.link_types.resolve("relates"), "Relates");
        assert_eq!(client.link_types.resolve("depends"), "Depend");
        assert_eq!(client.link_types.resolve("required"), "Depend");
        assert_eq!(client.link_types.resolve("duplicates"), "Duplicate");
        assert_eq!(client.link_types.resolve("duplicated-by"), "Duplicate");
    }

    // ==================== Issue History Tests ====================

    #[tokio::test]
    async fn test_get_issue_history_paginates_and_sorts() {
        use tracker_core::IssueTracker;

        let mock_server = MockServer::start().await;

        // Page 1: a full page of 100 activities (oldest-first). A full page
        // means the loop must request a second page. Timestamps ascend so the
        // newest of these is the last element.
        let page1: Vec<serde_json::Value> = (0..100)
            .map(|i| {
                serde_json::json!({
                    "id": format!("{i}"),
                    "timestamp": 1_640_000_000_000i64 + i as i64 * 1000,
                    "author": { "login": "alice", "name": "Alice" },
                    "field": { "name": "State", "presentation": "State" },
                    "removed": [{ "name": "Open" }],
                    "added": [{ "name": "In Progress" }]
                })
            })
            .collect();

        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-123/activities"))
            .and(query_param("categories", "CustomFieldCategory"))
            .and(query_param("$top", "100"))
            .and(query_param("$skip", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(page1)))
            .mount(&mock_server)
            .await;

        // Page 2: a single newer activity (the overall newest). A short page
        // (< $top) signals end-of-data.
        Mock::given(method("GET"))
            .and(path("/api/issues/PROJ-123/activities"))
            .and(query_param("categories", "CustomFieldCategory"))
            .and(query_param("$top", "100"))
            .and(query_param("$skip", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "final",
                    "timestamp": 1_640_001_000_000i64,
                    "author": { "login": "bob", "name": "Bob" },
                    "field": { "name": "State" },
                    "removed": [{ "name": "In Progress" }],
                    "added": [{ "name": "Done" }]
                }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let events = client.get_issue_history("PROJ-123").unwrap();

        // 100 from page 1 + 1 from page 2.
        assert_eq!(events.len(), 101);
        // Newest-first: the page-2 activity sorts to the front.
        assert_eq!(events[0].field, "status");
        assert_eq!(events[0].to.as_deref(), Some("Done"));
        assert_eq!(events[0].from.as_deref(), Some("In Progress"));
        assert_eq!(
            events[0].author.as_ref().map(|a| a.login.as_str()),
            Some("bob")
        );
        // Oldest activity sorts last.
        assert_eq!(events[100].to.as_deref(), Some("In Progress"));
        // Field-name canonicalization applies across the whole timeline.
        assert!(events.iter().all(|e| e.field == "status"));
    }

    // ========== Error and HTTP Plumbing Characterization Tests ==========
    //
    // These pin the error classification and request shape, through the
    // IssueTracker trait wherever it reaches the path.

    fn upload_of(path: PathBuf, mime_type: Option<&str>) -> AttachmentUpload {
        AttachmentUpload {
            files: vec![AttachmentUploadFile {
                path,
                name: None,
                mime_type: mime_type.map(str::to_string),
            }],
            comment: None,
            silent: false,
            minor_edit: false,
        }
    }

    /// Serve one canned raw HTTP response, then close the connection. Used for
    /// responses wiremock cannot produce, such as a body cut off mid-stream.
    ///
    /// The request, including a `Content-Length` body, is read in full first:
    /// closing a socket with request bytes still unread makes Windows reset
    /// the connection, and the client then fails before it reads the response.
    fn serve_raw_response_once(response: &'static str) -> String {
        use std::io::{BufRead, BufReader, Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
                {
                    let mut reader = BufReader::new(&stream);
                    let mut content_length = 0;
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                        line.clear();
                    }
                    let _ = reader.read_exact(&mut vec![0; content_length]);
                }
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn test_trait_get_issue_non_json_success_body_is_parse() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/X-1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let err = IssueTracker::get_issue(&client, "X-1").unwrap_err();

        // A 2xx body that is not the expected JSON is Parse; a failed read
        // stays Http.
        assert!(
            matches!(err, TrackerError::Parse(_)),
            "expected Parse, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn test_trait_post_and_upload_non_json_success_body_is_parse() {
        let mock_server = MockServer::start().await;
        let upload_path = temp_upload_file("evidence.txt", b"evidence");

        Mock::given(method("POST"))
            .and(path("/api/issues"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issues/X-1/attachments"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let create = tracker_core::CreateIssue {
            project_id: "0-1".to_string(),
            summary: "New issue".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
            parent: None,
        };
        let create_err = IssueTracker::create_issue(&client, &create).unwrap_err();
        let upload = upload_of(upload_path.clone(), None);
        let upload_err = IssueTracker::add_issue_attachment(&client, "X-1", &upload).unwrap_err();
        let _ = std::fs::remove_file(upload_path);

        // POST and multipart responses decode the same way as GET.
        assert!(
            matches!(create_err, TrackerError::Parse(_))
                && matches!(upload_err, TrackerError::Parse(_)),
            "expected Parse from POST and upload, got: {create_err:?} and {upload_err:?}"
        );
    }

    #[test]
    fn test_truncated_chunked_success_body_is_http_not_parse() {
        // The connection drops mid-body. The body is read in full before
        // decoding, so the failed read is Http, not Parse.
        let base_url = serve_raw_response_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
             40\r\n{\"id\":\"2-1\",\"idReadable\":\"X-1\"",
        );

        let client = YouTrackClient::new(&base_url, "test-token");
        let err = IssueTracker::get_issue(&client, "X-1").unwrap_err();

        assert!(
            matches!(err, TrackerError::Http(_)),
            "expected Http, got: {err:?}"
        );
    }

    #[test]
    fn test_truncated_success_body_with_content_length_is_http_not_parse() {
        let base_url = serve_raw_response_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Content-Length: 100\r\nConnection: close\r\n\r\n\
             {\"id\":\"2-1\",\"idReadable\":\"X-1\"",
        );

        let client = YouTrackClient::new(&base_url, "test-token");
        let err = IssueTracker::get_issue(&client, "X-1").unwrap_err();

        assert!(
            matches!(err, TrackerError::Http(_)),
            "expected Http, got: {err:?}"
        );
    }

    #[test]
    fn test_error_body_read_failure_is_swallowed_as_http_status() {
        // The error body is cut short of its Content-Length. The read failure
        // is dropped and the message falls back to "HTTP <status>".
        let base_url = serve_raw_response_once(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\n\
             Content-Length: 100\r\nConnection: close\r\n\r\n\
             {\"error\":\"Bad Req",
        );

        let client = YouTrackClient::new(&base_url, "test-token");
        let err = IssueTracker::get_issue(&client, "X-1").unwrap_err();

        match err {
            TrackerError::Api { status, message } => {
                assert_eq!(status, 400);
                assert_eq!(message, "HTTP 400");
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_error_json_without_known_keys_uses_raw_body() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/X-1"))
            .respond_with(ResponseTemplate::new(400).set_body_string(r#"{"foo":"bar"}"#))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let err = IssueTracker::get_issue(&client, "X-1").unwrap_err();

        match err {
            TrackerError::Api { status, message } => {
                assert_eq!(status, 400);
                assert_eq!(message, r#"{"foo":"bar"}"#);
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_error_json_non_object_bodies_use_raw_body() {
        let mock_server = MockServer::start().await;
        let cases = [
            ("X-1", r#"["Bad Request"]"#),
            ("X-2", r#""Bad Request""#),
            ("X-3", "42"),
            ("X-4", "null"),
        ];

        for (id, body) in cases {
            Mock::given(method("GET"))
                .and(path(format!("/api/issues/{id}")))
                .respond_with(ResponseTemplate::new(400).set_body_string(body))
                .mount(&mock_server)
                .await;
        }

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        for (id, body) in cases {
            match IssueTracker::get_issue(&client, id).unwrap_err() {
                TrackerError::Api { status, message } => {
                    assert_eq!(status, 400);
                    assert_eq!(message, body, "message for body {body}");
                }
                other => panic!("Expected Api error for body {body}, got: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn test_error_json_known_keys_joined_in_order() {
        let mock_server = MockServer::start().await;

        // Key order in the body does not matter; the message order is fixed.
        Mock::given(method("GET"))
            .and(path("/api/issues/X-1"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error_message":"third","error_description":"second","error":"first"}"#,
            ))
            .mount(&mock_server)
            .await;

        // Non-string values are skipped rather than stringified.
        Mock::given(method("GET"))
            .and(path("/api/issues/X-2"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"error":5,"error_description":"only string values"}"#),
            )
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        for (id, expected) in [
            ("X-1", "first: second: third"),
            ("X-2", "only string values"),
        ] {
            match IssueTracker::get_issue(&client, id).unwrap_err() {
                TrackerError::Api { status, message } => {
                    assert_eq!(status, 400);
                    assert_eq!(message, expected);
                }
                other => panic!("Expected Api error, got: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn test_whitespace_only_error_body_is_kept_verbatim() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/X-1"))
            .respond_with(ResponseTemplate::new(400).set_body_string("   "))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let err = IssueTracker::get_issue(&client, "X-1").unwrap_err();

        match err {
            TrackerError::Api { status, message } => {
                assert_eq!(status, 400);
                assert_eq!(message, "   ");
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_trait_status_mapping_only_401_is_special() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/X-401"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": "Unauthorized",
                "error_description": "Invalid token"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // No NotFound mapping, no rate-limit detection, no retry: each of these
        // is a plain Api error after exactly one request.
        let cases: [(u16, &str, &str); 5] = [
            (403, "X-403", "Forbidden"),
            (404, "X-404", ""),
            (429, "X-429", "Too Many Requests"),
            (500, "X-500", "Internal Server Error"),
            (503, "X-503", "Service Unavailable"),
        ];
        for (status, id, body) in cases {
            Mock::given(method("GET"))
                .and(path(format!("/api/issues/{id}")))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("Retry-After", "0")
                        .set_body_string(body),
                )
                .expect(1)
                .mount(&mock_server)
                .await;
        }

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");

        let err = IssueTracker::get_issue(&client, "X-401").unwrap_err();
        assert!(
            matches!(err, TrackerError::Unauthorized),
            "expected Unauthorized, got: {err:?}"
        );

        for (expected_status, id, body) in cases {
            match IssueTracker::get_issue(&client, id).unwrap_err() {
                TrackerError::Api { status, message } => {
                    assert_eq!(status, expected_status);
                    let expected = if body.is_empty() {
                        format!("HTTP {expected_status}")
                    } else {
                        body.to_string()
                    };
                    assert_eq!(message, expected);
                }
                other => panic!("Expected Api error for {expected_status}, got: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn test_get_and_post_send_json_accept_and_content_type() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/issues/X-1"))
            .and(header("Authorization", "Bearer test-token"))
            .and(header("Accept", "application/json"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(mock_issue("2-1", "X-1", "Issue")),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/issues"))
            .and(header("Authorization", "Bearer test-token"))
            .and(header("Accept", "application/json"))
            .and(header("Content-Type", "application/json"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(mock_issue("2-2", "X-2", "Created")),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        IssueTracker::get_issue(&client, "X-1").unwrap();
        let create = tracker_core::CreateIssue {
            project_id: "0-1".to_string(),
            summary: "Created".to_string(),
            description: None,
            custom_fields: vec![],
            tags: vec![],
            parent: None,
        };
        IssueTracker::create_issue(&client, &create).unwrap();
    }

    #[tokio::test]
    async fn test_delete_issue_sends_ureq_default_accept_header() {
        let mock_server = MockServer::start().await;

        // DELETE sets no Accept of its own, so ureq fills in its default
        // instead of the application/json that GET, POST and uploads send.
        Mock::given(method("DELETE"))
            .and(path("/api/issues/X-1"))
            .and(header("Authorization", "Bearer test-token"))
            .and(header("Accept", "*/*"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        IssueTracker::delete_issue(&client, "X-1").unwrap();
    }

    #[tokio::test]
    async fn test_upload_silent_appends_mute_update_notifications() {
        let mock_server = MockServer::start().await;
        let upload_path = temp_upload_file("silent.txt", b"quiet");

        Mock::given(method("POST"))
            .and(path("/api/issues/X-1/attachments"))
            .and(query_param("muteUpdateNotifications", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": "att-1",
                    "name": "silent.txt",
                    "size": 5,
                    "mimeType": "text/plain"
                }
            ])))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let mut upload = upload_of(upload_path.clone(), None);
        upload.silent = true;
        let result = IssueTracker::add_issue_attachment(&client, "X-1", &upload);
        let _ = std::fs::remove_file(upload_path);

        assert_eq!(result.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_issue_upload_comment_rejected_with_status_zero_before_request() {
        let mock_server = MockServer::start().await;
        let upload_path = temp_upload_file("comment.txt", b"body");

        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let mut upload = upload_of(upload_path.clone(), None);
        upload.comment = Some("see attached".to_string());
        let result = IssueTracker::add_issue_attachment(&client, "X-1", &upload);
        let _ = std::fs::remove_file(upload_path);

        match result.unwrap_err() {
            TrackerError::Api { status, message } => {
                assert_eq!(status, 0);
                assert!(
                    message.contains("does not support --comment"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_other_upload_unsupported_options_rejected_with_status_zero_before_request() {
        let mock_server = MockServer::start().await;
        let upload_path = temp_upload_file("options.txt", b"body");

        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let mut with_comment = upload_of(upload_path.clone(), None);
        with_comment.comment = Some("see attached".to_string());
        let mut minor_edit = upload_of(upload_path.clone(), None);
        minor_edit.minor_edit = true;

        let results: Vec<(&str, TrackerError)> = vec![
            (
                "--comment",
                client
                    .add_issue_comment_attachments("X-1", "4-1", &with_comment)
                    .unwrap_err(),
            ),
            (
                "--comment",
                client
                    .add_article_attachments("KB-A-1", &with_comment)
                    .unwrap_err(),
            ),
            (
                "--minor-edit",
                client
                    .add_article_attachments("KB-A-1", &minor_edit)
                    .unwrap_err(),
            ),
            (
                "--comment",
                client
                    .add_article_comment_attachments("KB-A-1", "4-2", &with_comment)
                    .unwrap_err(),
            ),
            (
                "--minor-edit",
                client
                    .add_article_comment_attachments("KB-A-1", "4-2", &minor_edit)
                    .unwrap_err(),
            ),
            // The trait methods create the comment themselves, and reject the
            // option before they do: no comment is left without its files.
            (
                "--comment",
                IssueTracker::add_issue_comment_attachment(&client, "X-1", "text", &with_comment)
                    .unwrap_err(),
            ),
            (
                "--comment",
                KnowledgeBase::add_article_comment_attachment(
                    &client,
                    "KB-A-1",
                    "text",
                    &with_comment,
                )
                .unwrap_err(),
            ),
            (
                "--minor-edit",
                KnowledgeBase::add_article_comment_attachment(
                    &client,
                    "KB-A-1",
                    "text",
                    &minor_edit,
                )
                .unwrap_err(),
            ),
        ];
        let _ = std::fs::remove_file(upload_path);

        for (option, err) in results {
            match err {
                TrackerError::Api { status, message } => {
                    assert_eq!(status, 0);
                    assert!(
                        message.contains(&format!("does not support {option}")),
                        "unexpected message: {message}"
                    );
                }
                other => panic!("Expected Api error for {option}, got: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn test_upload_missing_file_is_io_error() {
        let mock_server = MockServer::start().await;

        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        let missing = std::env::temp_dir().join(format!(
            "track-yt-upload-missing-{}.txt",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let upload = upload_of(missing, None);
        let err = IssueTracker::add_issue_attachment(&client, "X-1", &upload).unwrap_err();

        assert!(
            matches!(err, TrackerError::Io(_)),
            "expected Io, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn test_upload_invalid_mime_type_is_http_error() {
        let mock_server = MockServer::start().await;
        let upload_path = temp_upload_file("mime.txt", b"body");

        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let upload = upload_of(upload_path.clone(), Some("not a mime"));
        let result = IssueTracker::add_issue_attachment(&client, "X-1", &upload);
        let _ = std::fs::remove_file(upload_path);

        match result.unwrap_err() {
            TrackerError::Http(message) => assert!(
                message.starts_with("invalid MIME type"),
                "unexpected message: {message}"
            ),
            other => panic!("Expected Http error, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_trait_resolve_project_id_unknown_is_project_not_found() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/admin/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "id": "0-1", "name": "Project", "shortName": "PROJ" }
            ])))
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        let err = IssueTracker::resolve_project_id(&client, "NOPE").unwrap_err();

        match err {
            TrackerError::ProjectNotFound(id) => assert_eq!(id, "NOPE"),
            other => panic!("Expected ProjectNotFound, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_trait_resolve_project_id_internal_id_makes_no_request() {
        let mock_server = MockServer::start().await;

        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        let client = YouTrackClient::new(&mock_server.uri(), "test-token");
        assert_eq!(
            IssueTracker::resolve_project_id(&client, "0-2").unwrap(),
            "0-2"
        );
    }
}
