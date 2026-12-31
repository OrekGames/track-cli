//! Narrow, backend-agnostic driven ports and static capability descriptors.
//!
//! Every tracker backend implements [`CorePort`] + [`Backend`] and opts into
//! optional capability ports (`DeletablePort`, `GraphPort`, `KnowledgePort`,
//! `HistoryPort`, `AttachmentPort`, `DocAttachmentPort`, `BatchPort`,
//! `LabelWritePort`, `SchemaAdminPort`) only when the backend genuinely
//! supports them—zero stubbed `unsupported()` methods.

pub mod cache;
mod issue;

pub use issue::{AssigneePolicy, IssueField, IssuePolicy};

pub use cache::{
    CACHE_VERSION, CacheRuntime, CacheSnapshot, CachedSchemaEntry, MAX_RECENT_ITEMS,
    MetadataCachePort, RecentItemEntry, SnapshotLoad, TimedResolution,
};

use crate::domain::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeSet;

/// Structured filter predicates natively supported by a backend adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterCaps {
    pub stages: bool,
    pub statuses: bool,
    pub priorities: bool,
    /// Priority ordering is distinct from matching one or more priorities.
    #[serde(default)]
    pub priority_sort: bool,
    pub kinds: bool,
    pub assignee: bool,
    pub labels: bool,
    pub milestone: bool,
    pub parent_key: bool,
    pub text: bool,
    pub updated_since: bool,
    /// True when backend natively evaluates dependency-DAG readiness.
    pub ready_dag: bool,
}

/// Static capability matrix advertised by every [`Backend`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub backend_kind: Cow<'static, str>,
    pub filter: FilterCaps,
    pub deletable_items: bool,
    pub relation_kinds: BTreeSet<RelationKind>,
    pub unlink: bool,
    pub knowledge_base: bool,
    pub knowledge_hierarchy: bool,
    pub knowledge_comments: bool,
    pub history: bool,
    pub item_attachments: bool,
    pub comment_attachments: bool,
    #[serde(default)]
    pub doc_attachments: bool,
    pub atomic_batch: bool,
    pub label_write: bool,
    pub schema_ddl: bool,
    pub optimistic_locking: bool,
}

/// Persistence for a single resumable plan. A missing record returns `None`.
/// Any other read error must abort execution before the first write. Saving must
/// replace the previous checkpoint atomically and durably.
pub trait ResumeJournalPort: Send + Sync {
    fn load(&self) -> DomainResult<Option<ResumeJournal>>;
    fn save(&self, journal: &ResumeJournal) -> DomainResult<()>;
}

/// Root handle returned by the adapter factory.
///
/// Backends expose optional capability ports via `as_*` accessors returning
/// `Some(&dyn ...)` only for capabilities they genuinely implement.
pub trait Backend: CorePort + Send + Sync {
    fn capabilities(&self) -> &Capabilities;

    fn issue_policy(&self) -> IssuePolicy {
        IssuePolicy::default()
    }

    /// Check a project-specific restriction before starting a multi-step write.
    fn check_assignee_count(&self, _project: &str, _count: usize) -> DomainResult<()> {
        Ok(())
    }

    /// Read-only checks that require the current item. Used before a preview
    /// or a transition that would otherwise run ahead of a rejected patch.
    fn validate_patch_target(&self, _key: &str, _patch: &WorkItemPatch) -> DomainResult<()> {
        Ok(())
    }

    /// Resolve native priority spellings before validating or verifying a write.
    fn canonical_priority<'a>(&self, value: &'a str) -> &'a str {
        value
    }

    /// Provider defaults to replace or extend the portable search templates.
    /// Supply the same data at offline registration, without fetching metadata.
    fn template_overrides(&self) -> Vec<WorkflowQueryDef> {
        Vec::new()
    }

    /// Diagnostics for a native query, emitted once before fetching any pages.
    fn native_query_warnings(&self, _query: &str) -> Vec<String> {
        Vec::new()
    }

    fn as_deletable(&self) -> Option<&dyn DeletablePort> {
        None
    }
    fn as_graph(&self) -> Option<&dyn GraphPort> {
        None
    }
    fn as_knowledge(&self) -> Option<&dyn KnowledgePort> {
        None
    }
    fn as_history(&self) -> Option<&dyn HistoryPort> {
        None
    }
    fn as_attachments(&self) -> Option<&dyn AttachmentPort> {
        None
    }
    fn as_doc_attachments(&self) -> Option<&dyn DocAttachmentPort> {
        None
    }
    fn as_batch(&self) -> Option<&dyn BatchPort> {
        None
    }
    fn as_label_write(&self) -> Option<&dyn LabelWritePort> {
        None
    }
    fn as_schema_admin(&self) -> Option<&dyn SchemaAdminPort> {
        None
    }
}

/// Required baseline port implemented by every tracker backend.
pub trait CorePort: Send + Sync {
    fn identity(&self) -> DomainResult<Option<ActorRef>>;

    /// Browser URL for a specific item (`Some(key)`) or project/tracker dashboard (`None`).
    fn web_url(&self, item_key: Option<&str>) -> DomainResult<String>;

    fn list_projects(&self) -> DomainResult<Vec<Project>>;
    fn get_project(&self, key_or_id: &str) -> DomainResult<Project>;
    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String>;
    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema>;
    fn list_labels(&self, project_key: Option<&str>) -> DomainResult<Vec<LabelRef>>;

    fn get_item(&self, key: &str) -> DomainResult<WorkItem>;
    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>>;
    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>>;
    /// Check backend-specific user and label references for strict validation,
    /// including dry runs. Most adapters validate against the schema alone.
    fn validate_assignments(
        &self,
        _project: &str,
        _assignees: &[String],
        _labels: &[String],
    ) -> DomainResult<()> {
        Ok(())
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem>;

    /// Multi-step adapters checkpoint the new key before follow-up writes.
    /// Never start a fresh create when resuming a pending operation.
    fn create_item_with_checkpoint(
        &self,
        cmd: &CreateWorkItem,
        existing: Option<&str>,
        _checkpoint: &mut dyn FnMut(&str) -> DomainResult<()>,
    ) -> DomainResult<WorkItem> {
        if let Some(key) = existing {
            return Err(DomainError::Conflict(format!(
                "Cannot resume creation of {key} on this backend"
            )));
        }
        self.create_item(cmd)
    }
    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem>;
    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem>;

    /// Apply both changes in one mutation if supported. None means no
    /// mutation was attempted and the ordered two-step path should run.
    fn patch_with_transition(
        &self,
        _key: &str,
        _patch: &WorkItemPatch,
        _transition: &TransitionRequest,
    ) -> Option<DomainResult<WorkItem>> {
        None
    }

    /// Resolve a workflow action name that is absent from the project status list.
    fn transition_destination(&self, _key: &str, _name: &str) -> DomainResult<Option<String>> {
        Ok(None)
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>>;
    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment>;
}

/// Work item deletion (YouTrack, Jira, GitLab, Linear; omitted by GitHub).
pub trait DeletablePort: Send + Sync {
    fn delete_item(&self, key: &str) -> DomainResult<()>;
}

/// Work item dependency/hierarchy relationships.
pub trait GraphPort: Send + Sync {
    /// Legacy spellings whose meaning differs from the portable defaults.
    /// These are input aliases, independent of canonical-to-native type mappings.
    fn relation_aliases(&self) -> &[(&str, RelationKind)] {
        &[]
    }

    /// Open graphs can pass administrator-defined names to the server.
    fn supports_custom_relations(&self) -> bool {
        true
    }

    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>>;
    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>>;
    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()>;
    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()>;
}

/// Knowledge base / wiki document operations (YouTrack, Jira/Confluence, GitHub Wiki, GitLab Wiki; omitted by Linear).
pub trait KnowledgePort: Send + Sync {
    fn get_doc(&self, key: &str) -> DomainResult<Document>;
    fn list_docs(&self, project_key: Option<&str>, page: PageReq) -> DomainResult<Page<Document>>;
    fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>>;
    fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document>;
    fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document>;
    fn delete_doc(&self, key: &str) -> DomainResult<()>;
    fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>>;
    fn move_doc(&self, key: &str, new_parent_key: Option<&str>) -> DomainResult<Document>;
    fn list_doc_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>>;
    fn add_doc_comment(&self, key: &str, body: &str) -> DomainResult<Comment>;
}

/// Work item activity/changelog history.
pub trait HistoryPort: Send + Sync {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>>;
}

/// File attachments on work items and comments.
pub trait AttachmentPort: Send + Sync {
    fn list_item_attachments(&self, key: &str) -> DomainResult<Vec<Attachment>>;
    fn upload_item_attachments(
        &self,
        key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>>;
    fn add_comment_with_attachments(
        &self,
        key: &str,
        body: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Comment>;
}

/// File attachments on knowledge base / wiki documents.
pub trait DocAttachmentPort: Send + Sync {
    fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>>;
    fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>>;
}

/// Optional atomic plan execution for backends supporting multi-op transactions.
pub trait BatchPort: Send + Sync {
    fn apply_atomic(&self, ops: &[ResolvedPlanOp]) -> DomainResult<Vec<PlanOpOutcome>>;
}

/// Label/tag write operations (GitHub, GitLab, Linear, YouTrack; omitted by Jira).
pub trait LabelWritePort: Send + Sync {
    fn create_label(&self, cmd: &UpsertLabel) -> DomainResult<LabelRef>;
    fn update_label(&self, current_name: &str, cmd: &UpsertLabel) -> DomainResult<LabelRef>;
    fn delete_label(&self, name: &str) -> DomainResult<()>;
}

/// Project, custom field, and value bundle DDL (YouTrack only).
pub trait SchemaAdminPort: Send + Sync {
    fn create_project(&self, cmd: &CreateProject) -> DomainResult<Project>;
    fn list_field_definitions(&self) -> DomainResult<Vec<CustomFieldDefinition>>;
    fn create_field_definition(
        &self,
        cmd: &CreateCustomField,
    ) -> DomainResult<CustomFieldDefinition>;
    fn list_bundles(&self, kind: BundleType) -> DomainResult<Vec<BundleDefinition>>;
    fn create_bundle(&self, cmd: &CreateBundle) -> DomainResult<BundleDefinition>;
    fn add_bundle_values(
        &self,
        bundle_id: &str,
        kind: BundleType,
        values: &[CreateBundleValue],
    ) -> DomainResult<Vec<BundleValueDefinition>>;
    fn attach_field_to_project(
        &self,
        project_key: &str,
        cmd: &AttachFieldToProject,
    ) -> DomainResult<FieldSchemaDef>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_round_trip_with_relation_kinds() {
        let caps = Capabilities {
            backend_kind: Cow::Borrowed("github"),
            filter: FilterCaps {
                stages: true,
                labels: true,
                assignee: true,
                text: true,
                ..Default::default()
            },
            relation_kinds: BTreeSet::from([RelationKind::ParentOf]),
            knowledge_base: true,
            history: true,
            label_write: true,
            ..Default::default()
        };

        let json = serde_json::to_string(&caps).unwrap();
        let back: Capabilities = serde_json::from_str(&json).unwrap();
        assert_eq!(back, caps);
        assert_eq!(back.backend_kind, "github");
    }

    #[test]
    fn older_filter_caps_do_not_imply_priority_sort_support() {
        let mut old = serde_json::to_value(FilterCaps::default()).unwrap();
        old.as_object_mut().unwrap().remove("priority_sort");
        old["priorities"] = true.into();
        let caps: FilterCaps = serde_json::from_value(old).unwrap();
        assert!(caps.priorities);
        assert!(!caps.priority_sort);
    }

    #[test]
    fn all_port_traits_are_dyn_compatible() {
        type AllPorts<'a> = (
            &'a dyn Backend,
            &'a dyn CorePort,
            &'a dyn DeletablePort,
            &'a dyn GraphPort,
            &'a dyn KnowledgePort,
            &'a dyn HistoryPort,
            &'a dyn AttachmentPort,
            &'a dyn DocAttachmentPort,
            &'a dyn BatchPort,
            &'a dyn LabelWritePort,
            &'a dyn SchemaAdminPort,
            &'a dyn MetadataCachePort,
            &'a dyn ResumeJournalPort,
        );
        assert!(std::mem::size_of::<Option<AllPorts<'_>>>() > 0);
    }
}
