//! Frozen behavioral expectations. Each case runs against fresh instances of
//! every registered test backend. Compare both paths to an independent expected
//! value so two equally wrong requests cannot pass just by matching each other.

use clap::Parser;
use serde_json::{Value, json};

use super::driver::Driver;
use super::{Contract, assert_ports, fixtures};
use crate::cli::Cli;
use crate::domain::{
    AttributeValue, CreateWorkItem, RelationKind, ResolvedPlanOp as Op, WorkItemPatch,
};

#[test]
fn injected_backends_are_test_only_and_advertise_the_contract() {
    for spec in fixtures() {
        let err = Cli::try_parse_from(["track", "--backend", spec.name, "issue", "get", spec.key])
            .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
        let driver = Driver::new(spec);
        assert_ports(driver.backend.as_ref());
        let caps = driver.backend.capabilities();
        assert!(caps.filter.text && !caps.filter.milestone);
        assert!(caps.optimistic_locking && !caps.knowledge_base);
        assert_eq!(
            caps.relation_kinds,
            spec.relations.iter().cloned().collect()
        );
        assert!(spec.relations.contains(&RelationKind::Blocks));
        assert!(spec.relations.contains(&RelationKind::BlockedBy));
    }
}

fn assert_item(item: &Value, spec: Contract, native: &str, stage: &str) {
    assert_eq!(item["key"], spec.key, "{}: {item}", spec.name);
    assert_eq!(item["project"]["key"], spec.project);
    assert_eq!(item["title"], spec.title);
    assert_eq!(item["status"], json!({"name":native,"stage":stage}));
    assert_eq!(
        item["attributes"][spec.field],
        json!({"kind":"number","value":spec.value})
    );
}

#[test]
fn get_search_and_inspect_present_the_same_canonical_item() {
    for spec in fixtures() {
        let driver = Driver::new(spec);
        let get = driver.run(&["issue", "get", spec.key]).one();
        let found = driver
            .run(&[
                "issue",
                "search",
                "--project",
                spec.project,
                "--text",
                spec.title,
            ])
            .one();
        let inspected = driver.run(&["issue", "inspect", spec.key]).one();
        assert_eq!(inspected["success"], true);
        for item in [&get, &found, &inspected] {
            assert_item(item, spec, spec.todo, "todo");
        }
        let projection = driver
            .run(&["issue", "get", spec.key, "--select", "key,status.stage"])
            .one();
        assert_eq!(
            projection,
            json!({"key":spec.key,"status":{"stage":"todo"}})
        );
        assert!(driver.backend.writes().is_empty());
    }
}

#[test]
fn shortcuts_and_plan_transitions_round_trip_native_statuses() {
    for spec in fixtures() {
        let direct = Driver::new(spec);
        let plan = Driver::new(spec);
        for (action, stage, native) in [
            ("start", "in_progress", spec.active),
            ("complete", "done", spec.done),
        ] {
            let receipt = direct.run(&["issue", action, spec.key]).one();
            assert_eq!(receipt["status"], json!({"name":native,"stage":stage}));
            assert_eq!(receipt["key"], spec.key);
            let result = plan
                .apply(
                    json!([{"op":"transition_item","item":spec.key,"target":{"stage":stage}}]),
                    &[],
                )
                .one();
            assert_eq!(result["results"][0]["status"], "transitioned");
            for driver in [&direct, &plan] {
                assert_item(
                    &driver.run(&["issue", "get", spec.key]).one(),
                    spec,
                    native,
                    stage,
                );
            }
            assert_eq!(direct.backend.writes(), plan.backend.writes());
        }
        assert_eq!(direct.backend.writes().len(), 2);
    }
}

fn create(spec: Contract) -> Value {
    json!({"op":"create_item","project":spec.project,"title":"Fresh","attributes":{(spec.alias):7},"ref":"new"})
}

fn expected_create(spec: Contract) -> Op {
    Op::CreateItem {
        ref_name: None,
        command: CreateWorkItem {
            project_key: spec.project.into(),
            title: "Fresh".into(),
            attributes: [(spec.field.into(), AttributeValue::int(7))].into(),
            ..Default::default()
        },
    }
}

#[test]
fn equivalent_requests_preserve_omission_clear_and_comments() {
    for spec in fixtures() {
        let direct = Driver::new(spec);
        let plan = Driver::new(spec);
        let item = direct
            .run(&[
                "issue",
                "create",
                "--project",
                spec.project,
                "--title",
                "Fresh",
                "--field",
                &format!("{}=7", spec.alias),
            ])
            .one();
        assert_eq!(item["key"], spec.created);
        assert_eq!(
            item["attributes"][spec.field],
            json!({"kind":"number","value":7})
        );
        let patched = direct
            .run(&[
                "issue",
                "update",
                spec.created,
                "--field",
                &format!("{}=8", spec.alias),
            ])
            .one();
        let set = json!({"kind":"number","value":8});
        assert_eq!(patched["attributes"][spec.field], set);
        let omitted = direct
            .run(&["issue", "update", spec.created, "--title", "Retitled"])
            .one();
        assert_eq!(omitted["attributes"][spec.field], set);
        let cleared = direct
            .run(&[
                "issue",
                "update",
                spec.created,
                "--field",
                &format!("{}=", spec.alias),
            ])
            .one();
        assert!(cleared["attributes"].get(spec.field).is_none());
        let comment = direct
            .run(&["issue", "comment", spec.created, "-m", "A comment"])
            .one();
        assert_eq!(comment["body"], "A comment");

        let result = plan
            .apply(
                json!([
                    create(spec),
                    {"op":"patch_item","item":"$new","attributes":{(spec.alias):8}},
                    {"op":"patch_item","item":"$new","title":"Retitled"},
                    {"op":"patch_item","item":"$new","attributes":{(spec.alias):null}},
                    {"op":"comment","item":"$new","body":"A comment"}
                ]),
                &[],
            )
            .one();
        assert_eq!(result["success"], true);
        assert_eq!(result["results"][0]["key"], spec.created);

        let expected = vec![
            expected_create(spec),
            Op::PatchItem {
                key: spec.created.into(),
                patch: WorkItemPatch {
                    attributes: [(spec.field.into(), Some(AttributeValue::int(8)))].into(),
                    ..Default::default()
                },
            },
            Op::PatchItem {
                key: spec.created.into(),
                patch: WorkItemPatch {
                    title: Some("Retitled".into()),
                    ..Default::default()
                },
            },
            Op::PatchItem {
                key: spec.created.into(),
                patch: WorkItemPatch {
                    attributes: [(spec.field.into(), None)].into(),
                    ..Default::default()
                },
            },
            Op::Comment {
                key: spec.created.into(),
                body: "A comment".into(),
            },
        ];
        for driver in [&direct, &plan] {
            assert_eq!(driver.backend.writes(), expected, "{}", spec.name);
            let item = driver
                .run(&["issue", "inspect", spec.created, "--include", "comments"])
                .one();
            assert_eq!(item["title"], "Retitled");
            assert!(item["attributes"].get(spec.field).is_none());
            assert_eq!(item["comments"][0]["body"], "A comment");
        }
    }
}

/// Check the typed command failure and the failed operation independently.
/// A later preflight failure must prevent even the first operation from running.
fn assert_rejected_plan(
    driver: &Driver,
    ops: Value,
    flags: &[&str],
    index: usize,
    code: &str,
    message: &str,
) {
    let failed = driver.apply(ops, flags).failed_plan(code, 5);
    assert_eq!(failed["success"], false);
    let result = &failed["results"][0];
    assert_eq!(result["index"], index);
    assert_eq!(result["error_code"], code);
    assert_eq!(result["status"], "failed");
    assert!(
        result["error"].as_str().unwrap().contains(message),
        "{result}"
    );
}

#[test]
fn field_alias_conflicts_reject_both_create_and_patch_before_writing() {
    for spec in fixtures() {
        let driver = Driver::new(spec);
        let name = format!("{}=1", spec.field);
        let alias = format!("{}=2", spec.alias);
        driver
            .run(&[
                "issue",
                "create",
                "--project",
                spec.project,
                "--title",
                "Duplicate",
                "--field",
                &name,
                "--field",
                &alias,
            ])
            .rejected("invalid_input");
        driver
            .run(&[
                "issue", "update", spec.key, "--field", &alias, "--field", &name,
            ])
            .rejected("invalid_input");
        let attrs = json!({(spec.field):1,(spec.alias):2});
        for op in [
            json!({"op":"create_item","project":spec.project,"title":"Duplicate","attributes":attrs}),
            json!({"op":"patch_item","item":spec.key,"attributes":attrs}),
        ] {
            assert_rejected_plan(&driver, json!([op]), &[], 0, "invalid_input", "Duplicate");
        }
        assert!(driver.backend.writes().is_empty());
    }
}

#[test]
fn supported_links_keep_source_kind_and_destination_in_both_paths() {
    for spec in fixtures() {
        for kind in spec.relations {
            let direct = Driver::new(spec);
            let plan = Driver::new(spec);
            let receipt = direct
                .run(&[
                    "issue",
                    "link",
                    spec.key,
                    spec.target,
                    "--type",
                    kind.as_str(),
                ])
                .one();
            assert_eq!(
                receipt,
                json!({"success":true,"from":spec.key,"to":spec.target,"kind":kind})
            );
            let result = plan
                .apply(
                    json!([{"op":"link","from":spec.key,"to":spec.target,"kind":kind}]),
                    &[],
                )
                .one();
            assert_eq!(result["results"][0]["status"], "linked");
            assert_eq!(result["results"][0]["key"], spec.key);
            let expected = [Op::Link {
                from: spec.key.into(),
                kind: kind.clone(),
                to: spec.target.into(),
            }];
            assert_eq!(direct.backend.writes(), expected);
            assert_eq!(plan.backend.writes(), expected);
        }
    }
}

#[test]
fn dry_runs_validate_real_inputs_and_refs_but_never_mutate() {
    for spec in fixtures() {
        let driver = Driver::new(spec);
        let value = format!("{}=7", spec.alias);
        for preview in [
            driver.run(&[
                "issue",
                "create",
                "--project",
                spec.project,
                "--title",
                "Fresh",
                "--field",
                &value,
                "--dry-run",
            ]),
            driver.run(&["issue", "update", spec.key, "--field", &value, "--dry-run"]),
        ] {
            let receipt = preview.one();
            assert_eq!(receipt["dry_run"], true);
            assert_eq!(receipt["valid"], true);
        }
        let result = driver
            .apply(
                json!([
                    create(spec),
                    {"op":"patch_item","item":"$new","attributes":{(spec.alias):null}},
                    {"op":"comment","item":"$new","body":"No writes"},
                    {"op":"link","from":"$new","kind":spec.relations[0],"to":spec.target}
                ]),
                &["--dry-run"],
            )
            .one();
        assert_eq!(result["dry_run"], true);
        assert_eq!(result["summary"]["by_status"]["planned"], 4);
        assert!(driver.backend.writes().is_empty());
        assert_item(
            &driver.run(&["issue", "get", spec.key]).one(),
            spec,
            spec.todo,
            "todo",
        );
    }
}

#[test]
fn unsupported_requests_fail_before_writing_even_in_later_plan_steps() {
    for spec in fixtures() {
        let driver = Driver::new(spec);
        driver.run(&["wiki", "list"]).rejected("unsupported");
        driver
            .run(&[
                "wiki",
                "create",
                "--project",
                spec.project,
                "--title",
                "Unsupported",
            ])
            .rejected("unsupported");
        driver
            .run(&[
                "issue",
                "search",
                "--project",
                spec.project,
                "--milestone",
                "Future",
            ])
            .rejected("unsupported_filter");
        let missing = [
            RelationKind::ParentOf,
            RelationKind::ChildOf,
            RelationKind::RelatesTo,
            RelationKind::Duplicates,
            RelationKind::DuplicatedBy,
        ]
        .into_iter()
        .find(|k| !spec.relations.contains(k))
        .unwrap();
        driver
            .run(&[
                "issue",
                "link",
                spec.key,
                spec.target,
                "--type",
                missing.as_str(),
            ])
            .rejected("unsupported");
        let mut dedupe = create(spec);
        dedupe["dedupe"] = json!({"query":{"milestone":"Future"},"on_match":"reuse"});
        for flags in [&[][..], &["--dry-run"][..]] {
            let prior = json!({"op":"comment","item":spec.key,"body":"Never sent"});
            assert_rejected_plan(
                &driver,
                json!([prior,{"op":"link","from":spec.key,"kind":missing,"to":spec.target}]),
                flags,
                1,
                "unsupported",
                missing.as_str(),
            );
            assert_rejected_plan(
                &driver,
                json!([prior, dedupe]),
                flags,
                1,
                "unsupported_filter",
                "milestone",
            );
        }
        assert!(driver.backend.writes().is_empty());
    }
}

#[test]
fn optimistic_conflict_is_a_stable_cli_error_with_no_write() {
    for spec in fixtures() {
        let driver = Driver::new(spec);
        driver
            .run(&[
                "issue",
                "update",
                spec.key,
                "--title",
                "Wrong",
                "--expected-version",
                "stale",
            ])
            .rejected("conflict");
        let stale =
            json!({"op":"patch_item","item":spec.key,"title":"Wrong","expected_version":"stale"});
        assert_rejected_plan(&driver, json!([stale]), &[], 0, "conflict", "Conflict");
        assert!(driver.backend.writes().is_empty());
        assert_item(
            &driver.run(&["issue", "get", spec.key]).one(),
            spec,
            spec.todo,
            "todo",
        );
    }
}

#[test]
fn later_conflicts_keep_their_cause_and_report_partial_completion() {
    for spec in fixtures() {
        let driver = Driver::new(spec);
        let ops = json!([
            {"op":"comment","item":spec.key,"body":"Before conflict"},
            {"op":"patch_item","item":spec.key,"title":"Wrong","expected_version":"stale"},
            {"op":"comment","item":spec.key,"body":"Never sent"}
        ]);
        let partial = driver.apply(ops, &[]).failed_plan("partial_failure", 6);
        assert_eq!(partial["results"][0]["status"], "commented");
        assert_eq!(partial["results"][1]["status"], "failed");
        assert_eq!(partial["results"][1]["error_code"], "conflict");
        assert_eq!(
            driver.backend.writes(),
            [Op::Comment {
                key: spec.key.into(),
                body: "Before conflict".into(),
            }]
        );
    }
}

#[test]
fn retry_reuses_checkpointed_key_and_resolves_dependent_refs_exactly_once() {
    for spec in fixtures() {
        let driver = Driver::new(spec);
        let ops = json!([create(spec),{"op":"comment","item":"$new","body":"Write once"}]);
        driver.backend.fail_after_checkpoint();
        let partial = driver.resume(ops.clone()).failed_plan("partial_failure", 6);
        assert_eq!(partial["results"][0]["key"], spec.created);
        assert_eq!(partial["results"][0]["status"], "failed");
        assert_eq!(partial["results"][0]["error_code"], "partial_failure");
        assert_eq!(driver.backend.writes(), [expected_create(spec)]);

        assert_eq!(
            driver.journal().pending_create,
            Some((0, spec.created.to_owned()))
        );
        let resumed = driver.resume(ops.clone()).one();
        assert!(driver.journal().pending_create.is_none());
        assert_eq!(resumed["resumed"], true);
        assert_eq!(resumed["refs"]["new"], spec.created);
        assert_eq!(resumed["results"][1]["status"], "commented");
        let repeated = driver.resume(ops).one();
        assert_eq!(repeated["summary"]["by_status"]["skipped"], 2);
        assert_eq!(
            driver.backend.writes(),
            [
                expected_create(spec),
                Op::Comment {
                    key: spec.created.into(),
                    body: "Write once".into()
                }
            ]
        );
    }
}
