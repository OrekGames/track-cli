//! Offline host contracts. This module is compiled under entrypoint only for
//! unit tests, so it can exercise private dispatch without a production switch.

mod driver;
mod kiln;
mod recording;
mod suite;

use crate::cli::Backend as Selection;
use crate::commands::build_backend;
use crate::config::Config;
use crate::domain::{RelationKind, ResolvedPlanOp};
use crate::ports::Backend;
use clap::ValueEnum;

fn assert_ports(backend: &dyn Backend) {
    let caps = backend.capabilities();
    let name = &caps.backend_kind;
    assert_eq!(
        caps.deletable_items,
        backend.as_deletable().is_some(),
        "{name} deletion"
    );
    assert_eq!(
        !caps.relation_kinds.is_empty(),
        backend.as_graph().is_some(),
        "{name} graph"
    );
    assert!(
        !caps.unlink || backend.as_graph().is_some(),
        "{name} unlink"
    );
    assert_eq!(
        caps.knowledge_base,
        backend.as_knowledge().is_some(),
        "{name} knowledge"
    );
    assert!(
        !(caps.knowledge_hierarchy || caps.knowledge_comments) || caps.knowledge_base,
        "{name} knowledge features"
    );
    assert_eq!(
        caps.history,
        backend.as_history().is_some(),
        "{name} history"
    );
    assert_eq!(
        caps.item_attachments || caps.comment_attachments,
        backend.as_attachments().is_some(),
        "{name} attachments"
    );
    assert_eq!(
        caps.doc_attachments,
        backend.as_doc_attachments().is_some(),
        "{name} document attachments"
    );
    assert_eq!(
        caps.atomic_batch,
        backend.as_batch().is_some(),
        "{name} batch"
    );
    assert_eq!(
        caps.label_write,
        backend.as_label_write().is_some(),
        "{name} labels"
    );
    assert_eq!(
        caps.schema_ddl,
        backend.as_schema_admin().is_some(),
        "{name} schema"
    );
}

#[test]
fn registered_adapters_expose_their_advertised_ports() {
    let mut config = Config {
        url: Some("http://127.0.0.1:1".into()),
        email: Some("fixture@example.invalid".into()),
        token: Some("fixture".into()),
        ..Default::default()
    };
    config.github.owner = Some("fixture".into());
    config.github.repo = Some("repo".into());
    config.gitlab.project_id = Some("17".into());
    config.linear.api_url = config.url.clone();
    for &selection in Selection::value_variants() {
        let backend = build_backend(selection, &config).unwrap();
        assert_eq!(backend.capabilities().backend_kind, selection.to_string());
        assert_ports(backend.as_ref());
    }

    config.jira.confluence = Some(crate::config::JiraConfluenceConfig {
        disabled: Some(true),
        ..Default::default()
    });
    let jira = build_backend(Selection::Jira, &config).unwrap();
    assert_ports(jira.as_ref());
    assert!(!jira.capabilities().knowledge_base);
}

/// Contract data is independent of the answers returned by the adapter.
/// Each invocation of `open` seeds one issue plus a valid link destination.
/// Declare a numeric field with a schema alias and at least the two blocking
/// directions. The adapter supports text filters and optimistic locking but
/// omits at least one graph kind, milestone filters and the knowledge port.
/// The default project is independent of the seeded issue's own project.
#[derive(Clone, Copy)]
struct Contract {
    open: fn() -> Box<dyn Probe>,
    name: &'static str,
    project: &'static str,
    default_project: Option<&'static str>,
    key: &'static str,
    target: &'static str,
    created: &'static str,
    title: &'static str,
    todo: &'static str,
    active: &'static str,
    done: &'static str,
    field: &'static str,
    alias: &'static str,
    value: i64,
    relations: &'static [RelationKind],
}

trait Probe: Backend {
    /// Committed port requests in order. Create requests carry no plan ref.
    fn writes(&self) -> Vec<ResolvedPlanOp>;
    /// Fail the next create with PartialCreate immediately after checkpointing.
    fn fail_after_checkpoint(&self);
}

// Register future test adapters here. Neither the driver nor suite needs to
// know how a fixture represents its native data.
fn fixtures() -> impl Iterator<Item = Contract> {
    [recording::CONTRACT, kiln::CONTRACT].into_iter()
}
