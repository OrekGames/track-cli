//! Knowledge base document and attachment domain models.

use super::item::{ActorRef, LabelRef, ProjectRef};
use super::mutation::{BodyPatch, LabelPatch, Patch};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Minimal reference to a knowledge base document (used in hierarchies and cache snapshots).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocRef {
    pub id: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Canonical knowledge base document / wiki article.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub key: String,
    pub project: ProjectRef,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub body_lossy: bool,
    #[serde(default)]
    pub parent: Option<DocRef>,
    #[serde(default)]
    pub has_children: bool,
    #[serde(default)]
    pub labels: Vec<LabelRef>,
    #[serde(default)]
    pub author: Option<ActorRef>,
    #[serde(default)]
    pub url: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Command payload for creating a knowledge base document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateDoc {
    pub project_key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

/// Patch payload for updating a knowledge base document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub body: Patch<BodyPatch>,
    #[serde(default, skip_serializing_if = "LabelPatch::is_unchanged")]
    pub labels: LabelPatch,
}

/// Unified attachment metadata on a work item, comment, or document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub size: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<ActorRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
}

/// Upload request shared across item, comment, and document attachment ports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentUpload {
    pub files: Vec<AttachmentUploadFile>,
    pub comment: Option<String>,
    pub silent: bool,
    pub minor_edit: bool,
}

/// One local file selected for attachment upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentUploadFile {
    pub path: PathBuf,
    pub name: Option<String>,
    pub mime_type: Option<String>,
}
