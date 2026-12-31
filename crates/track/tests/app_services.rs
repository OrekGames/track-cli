//! Host-side checks of the public service API with the fixture-backed adapter.
#![cfg(feature = "mock")]

use tempfile::TempDir;
use track::app::*;
use track::domain::*;
use track::mock::MockBackend;
use track_core::test_support::InMemoryMetadataCache;

mod items {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn update_and_transition_runs_transition_before_patch() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        let item_json = serde_json::json!({
            "id": "1",
            "key": "PROJ-1",
            "project": { "id": "p1", "key": "PROJ", "name": "Core" },
            "kind": "Task",
            "milestone": null,
            "title": "Updated",
            "body": null,
            "body_lossy": false,
            "status": { "name": "Done", "stage": "done" },
            "priority": null,
            "assignees": [],
            "labels": [],
            "parent_key": null,
            "attributes": {},
            "url": null,
            "version": "v2",
            "created_at": "2026-05-01T10:00:00Z",
            "updated_at": "2026-05-01T10:00:00Z",
            "resolved_at": null
        });
        std::fs::write(
            dir.path().join("responses/item.json"),
            item_json.to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[[responses]]
method = "transition_item"
file = "item.json"

[[responses]]
method = "patch_item"
file = "item.json"
"#,
        )
        .unwrap();

        let backend = MockBackend::new(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");
        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test")
            .with_validation_mode(ValidationMode::Off);

        let patch = WorkItemPatchDraft {
            title: Some("Updated".into()),
            ..Default::default()
        };
        let transition = TransitionDraft {
            target: TransitionTarget::Stage {
                stage: StageCategory::Done,
            },
            transition_attributes: BTreeMap::new(),
            comment: None,
            expected_version: None,
        };

        let summary = ctx
            .items()
            .update_and_transition(
                &["PROJ-1".into()],
                Some(&patch),
                Some(&transition),
                ExecMode::Execute,
            )
            .unwrap();
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.failed, 0);

        let calls = backend.read_call_log().unwrap();
        let methods: Vec<&str> = calls.iter().map(|c| c.method.as_str()).collect();
        assert_eq!(methods, vec!["transition_item", "patch_item"]);
    }
}

mod plan {
    use super::*;

    #[test]
    fn preflight_blocks_delete_without_allow_delete_and_unsupported_capabilities() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[capabilities]
deletable_items = false
"#,
        )
        .unwrap();

        let backend = MockBackend::new_without_logging(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");
        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test");
        let svc = ctx.plan();

        let raw = br#"{
            "version": 3,
            "operations": [{ "op": "delete_item", "item": "PROJ-1" }]
        }"#;

        let out = svc
            .execute(
                raw,
                &PlanExecOpts {
                    allow_delete: false,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!out.success);
        assert!(
            out.results[0]
                .error
                .as_deref()
                .unwrap()
                .contains("--allow-delete")
        );

        let out2 = svc
            .execute(
                raw,
                &PlanExecOpts {
                    allow_delete: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!out2.success);
        assert!(
            out2.results[0]
                .error
                .as_deref()
                .unwrap()
                .contains("does not support deleting")
        );
    }

    #[test]
    fn ref_order_validation_rejects_forward_reference() {
        let raw = br#"{
            "version": 3,
            "operations": [
                { "op": "comment", "item": "$epic", "body": "early" },
                { "ref": "epic", "op": "create_item", "project": "PROJ", "title": "Epic" }
            ]
        }"#;
        let plan = PlanApplyService::parse_plan(raw).unwrap();
        let err = PlanApplyService::validate_ref_order(&plan).unwrap_err();
        assert_eq!(err.0, 0);
        assert!(err.2.contains("$epic"));
    }
}

mod search {
    use super::*;

    fn mock_dir_with_empty_search() -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        std::fs::write(dir.path().join("responses/items.json"), "[]").unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[[responses]]
method = "search_items"
file = "items.json"
"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn workflow_pack_overrides_builtin_template_and_caps_reject_ready_dag() {
        let dir = mock_dir_with_empty_search();
        let backend = MockBackend::new_without_logging(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");

        let custom = vec![WorkflowQueryDef {
            name: "unresolved".into(),
            description: "Custom team unresolved".into(),
            query: QueryInput::Native {
                query: "custom:unresolved".into(),
                project: None,
            },
        }];

        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test")
            .with_default_project(Some("PROJ".into()))
            .with_workflow_pack(Some(custom));

        let svc = ctx.search();
        let resolved = svc
            .resolve_query(None, Some("unresolved"), None, None)
            .unwrap();
        assert_eq!(
            resolved,
            QueryInput::Native {
                query: "custom:unresolved".into(),
                project: Some("PROJ".into()),
            }
        );

        let unsupported = QueryInput::Filter(Box::new(FilterSpec {
            is_ready: Some(true),
            ..Default::default()
        }));
        assert!(matches!(
            svc.search(&unsupported, PagingMode::Single(PageReq::new(10))),
            Err(DomainError::UnsupportedFilter(_))
        ));
    }
}

mod doctor {
    use super::*;

    #[test]
    fn doctor_skips_unsupported_capabilities_without_firing_calls() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("responses")).unwrap();
        std::fs::write(
            dir.path().join("responses/projects.json"),
            r#"[{"id":"1","key":"PROJ","name":"Core","description":null}]"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("responses/empty.json"), "[]").unwrap();
        std::fs::write(
            dir.path().join("responses/schema.json"),
            r#"{"project_key":"PROJ","status_field_name":"Status","states":[{"name":"Open","stage":"todo","ordinal":0}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("manifest.toml"),
            r#"
[capabilities]
knowledge_base = false
schema_ddl = false

[[responses]]
method = "list_projects"
file = "projects.json"

[[responses]]
method = "search_items"
file = "empty.json"

[[responses]]
method = "project_schema"
file = "schema.json"
"#,
        )
        .unwrap();

        let backend = MockBackend::new(dir.path()).unwrap();
        let cache = InMemoryMetadataCache::new("mock", "mock:test");
        let ctx = AppContext::new(&backend, &cache, "mock", "https://mock.local", "mock:test")
            .with_default_project(Some("PROJ".into()));

        let diag = ctx.doctor().probe(&DiagnosticOpts {
            project: None,
            write_check: true,
        });
        assert_eq!(diag.status, CheckStatus::Ok);
        assert_eq!(
            diag.checks
                .iter()
                .find(|c| c.name == "knowledge_base")
                .unwrap()
                .status,
            CheckStatus::Skipped
        );
        assert_eq!(
            diag.checks
                .iter()
                .find(|c| c.name == "schema_admin")
                .unwrap()
                .status,
            CheckStatus::Skipped
        );

        let calls = backend.read_call_log().unwrap();
        assert!(!calls.iter().any(|c| c.method == "list_docs"));
        assert!(!calls.iter().any(|c| c.method == "list_field_definitions"));
    }
}
