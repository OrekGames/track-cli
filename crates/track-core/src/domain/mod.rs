//! Pure, transport-free canonical domain models for `track-cli` v3.0.
//!
//! This module contains zero imports from HTTP, CLI, terminal styling,
//! configuration, or adapter crates.

pub mod activity;
pub mod admin;
pub mod doc;
pub mod error;
pub mod graph;
pub mod item;
pub mod mutation;
pub mod plan;
pub mod query;
pub mod schema;
pub mod strings;

pub use activity::{Comment, FIELD_STATUS, HistoryEvent, canonical_field_name};
pub use admin::{
    AttachFieldToProject, BundleDefinition, BundleType, BundleValueDefinition, CreateBundle,
    CreateBundleValue, CreateCustomField, CreateProject, CustomFieldDefinition, CustomFieldType,
};
pub use doc::{
    ATTACHMENT_BLOCK_END, ATTACHMENT_BLOCK_START, Attachment, AttachmentUpload,
    AttachmentUploadFile, CreateDoc, DocPatch, DocRef, Document, ManagedAttachmentEntry,
    ManagedAttachments, base64_encode,
};
pub use error::{
    DomainError, DomainResult, ErrorCode, FieldProblem, STATE_FIELD_ALIASES, ValidationReport,
    ValueCheck, check_field_membership, is_state_field_name,
};
pub use graph::{LinkTypeDef, LinkTypeMap, Relation, RelationKind};
pub use item::{
    ActorRef, AttributeValue, LabelRef, Priority, PriorityLevel, ProjectRef, StageCategory,
    UpsertLabel, WorkItem, WorkflowStatus,
};
pub use mutation::{
    AttributeInput, BodyPatch, CreateWorkItem, LabelPatch, Patch, TransitionRequest,
    TransitionTarget, WorkItemPatch, check_expected_version,
};
pub use plan::{
    DeclarativePlan, DedupeAction, DedupeQuery, DedupeSpec, PLAN_VERSION, PlanDefaults, PlanOp,
    PlanOpOutcome, PlanOpStatus, PlanOutput, PlanSummary, ResolvedPlanOp, ResumeJournal,
    expand_refs_in_text, extract_text_refs,
};
pub use query::{
    AssigneeFilter, Capped, DEFAULT_MAX_RESULTS, FilterSpec, MAX_PAGES, NumberedPage, Page,
    PageReq, QueryInput, RawPage, SortOrder, WindowPage, WorkflowQueryDef, fetch_cursor_pages,
    fetch_pages_to_end, fetch_window, paginate_numbered_pages, parse_offset_cursor,
};
pub use schema::{
    FieldSchemaDef, FieldValueType, KindSchemaDef, Project, ProjectSchema, StatusSchemaDef,
};
pub use strings::{case_key, contains_ignore_case, nearest, unicode_eq_ignore_case};
