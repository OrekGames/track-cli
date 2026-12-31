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

/// Opening marker for a managed Markdown attachments block.
pub const ATTACHMENT_BLOCK_START: &str = "<!-- track:attachments:start -->";
/// Closing marker for a managed Markdown attachments block.
pub const ATTACHMENT_BLOCK_END: &str = "<!-- track:attachments:end -->";

/// Standard RFC 4648 base64 encoder with `=` padding (zero external deps).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// One entry inside a managed `<!-- track:attachments:start/end -->` Markdown block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedAttachmentEntry {
    pub name: String,
    pub url: String,
    pub markdown: String,
}

impl ManagedAttachmentEntry {
    /// Construct a standard Markdown link entry (`[name](url)`).
    pub fn link(name: impl Into<String>, url: impl Into<String>) -> Self {
        let name = name.into();
        let url = url.into();
        let markdown = format!("[{name}]({url})");
        Self {
            name,
            url,
            markdown,
        }
    }
}

/// Parser and updater for managed `<!-- track:attachments:start/end -->` Markdown sections.
pub struct ManagedAttachments;

impl ManagedAttachments {
    /// Parse attachment entries from the first managed block in `content`.
    pub fn parse(content: &str) -> Vec<ManagedAttachmentEntry> {
        let mut out = Vec::new();
        let mut in_block = false;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed == ATTACHMENT_BLOCK_START {
                in_block = true;
                continue;
            }
            if trimmed == ATTACHMENT_BLOCK_END {
                break;
            }
            if !in_block {
                continue;
            }
            let md = trimmed.strip_prefix("- ").unwrap_or(trimmed);
            let rest = md.strip_prefix("![").or_else(|| md.strip_prefix('['));
            if let Some((name, after)) = rest.and_then(|r| r.split_once("]("))
                && let Some(url) = after.strip_suffix(')')
            {
                out.push(ManagedAttachmentEntry {
                    name: name.to_string(),
                    url: url.to_string(),
                    markdown: md.to_string(),
                });
            }
        }
        out
    }

    /// Replace any existing managed block in `content` (or append one) with `entries`.
    pub fn replace(content: &str, entries: &[ManagedAttachmentEntry]) -> String {
        let mut out = Vec::new();
        let mut in_block = false;
        let mut replaced = false;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed == ATTACHMENT_BLOCK_START {
                if !replaced {
                    Self::push_block(&mut out, entries);
                    replaced = true;
                }
                in_block = true;
                continue;
            }
            if trimmed == ATTACHMENT_BLOCK_END {
                in_block = false;
                continue;
            }
            if !in_block {
                out.push(line.to_string());
            }
        }
        if !replaced {
            if !out.is_empty() && out.last().is_some_and(|l| !l.is_empty()) {
                out.push(String::new());
            }
            Self::push_block(&mut out, entries);
        }
        out.join("\n")
    }

    fn push_block(out: &mut Vec<String>, entries: &[ManagedAttachmentEntry]) {
        out.push(ATTACHMENT_BLOCK_START.to_string());
        out.push("## Attachments".to_string());
        for entry in entries {
            out.push(format!("- {}", entry.markdown));
        }
        out.push(ATTACHMENT_BLOCK_END.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encode_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn managed_attachments_round_trip_and_replace() {
        let entries = vec![
            ManagedAttachmentEntry::link("spec.pdf", ".track-attachments/doc/spec.pdf"),
            ManagedAttachmentEntry {
                name: "diagram.png".into(),
                url: "/uploads/abc/diagram.png".into(),
                markdown: "![diagram.png](/uploads/abc/diagram.png)".into(),
            },
        ];
        let body = ManagedAttachments::replace("# Title\n\nHello", &entries);
        assert!(body.contains(ATTACHMENT_BLOCK_START));
        assert_eq!(ManagedAttachments::parse(&body), entries);

        let updated = vec![ManagedAttachmentEntry::link("v2.pdf", "/v2.pdf")];
        let replaced = ManagedAttachments::replace(&body, &updated);
        assert!(replaced.starts_with("# Title\n\nHello\n\n"));
        assert_eq!(ManagedAttachments::parse(&replaced), updated);
    }
}
