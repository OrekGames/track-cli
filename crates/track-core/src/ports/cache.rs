//! Metadata cache port and v4 two-file flat JSON snapshot/runtime types.

use crate::domain::item::{ActorRef, LabelRef, StageCategory, WorkItem};
use crate::domain::strings::unicode_eq_ignore_case;
use crate::domain::{DocRef, DomainResult, LinkTypeDef, Project, ProjectSchema};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// On-disk schema version for `snapshot.json` and `runtime.json`.
pub const CACHE_VERSION: u32 = 4;

/// Maximum number of recently accessed work items retained in `runtime.json`.
pub const MAX_RECENT_ITEMS: usize = 50;

/// `<cache_root>/<backend>/snapshot.json` — read-mostly metadata snapshot used
/// by offline `track prime`, schema validation, and `track context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheSnapshot {
    pub version: u32,
    pub updated_at: DateTime<Utc>,
    pub backend: String,
    pub base_url: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_user: Option<ActorRef>,
    #[serde(default)]
    pub projects: Vec<Project>,
    /// Keyed by canonical [`Project::key`].
    #[serde(default)]
    pub schemas: BTreeMap<String, CachedSchemaEntry>,
    #[serde(default)]
    pub labels: Vec<LabelRef>,
    #[serde(default)]
    pub link_types: Vec<LinkTypeDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<DocRef>,
}

impl CacheSnapshot {
    /// Look up a cached project schema by key (exact match first, then Unicode case-insensitive).
    pub fn find_schema(&self, project_key: &str) -> Option<&CachedSchemaEntry> {
        self.schemas.get(project_key).or_else(|| {
            self.schemas
                .iter()
                .find(|(k, _)| unicode_eq_ignore_case(k, project_key))
                .map(|(_, entry)| entry)
        })
    }

    /// Look up a cached project by key or ID (Unicode case-insensitive).
    pub fn find_project(&self, key_or_id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| {
            unicode_eq_ignore_case(&p.key, key_or_id) || unicode_eq_ignore_case(&p.id, key_or_id)
        })
    }
}

/// Cached per-project schema paired with fetch timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedSchemaEntry {
    pub fetched_at: DateTime<Utc>,
    pub schema: ProjectSchema,
}

/// Cached mapping from a user-supplied project identifier to a resolved backend project key/ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedResolution {
    pub resolved_key: String,
    pub fetched_at: DateTime<Utc>,
}

/// Compact recently-accessed work item entry stored in `runtime.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentItemEntry {
    pub id: String,
    pub key: String,
    pub project_key: String,
    pub title: String,
    pub status: String,
    pub stage: StageCategory,
    pub accessed_at: DateTime<Utc>,
}

impl RecentItemEntry {
    pub fn from_item(item: &WorkItem, accessed_at: DateTime<Utc>) -> Self {
        Self {
            id: item.id.clone(),
            key: item.key.clone(),
            project_key: item.project.key.clone(),
            title: item.title.clone(),
            status: item.status.name.clone(),
            stage: item.status.stage,
            accessed_at,
        }
    }
}

/// `<cache_root>/<backend>/runtime.json` — small, high-churn runtime state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheRuntime {
    pub version: u32,
    pub scope: String,
    /// Keyed by `case_key(identifier)` -> resolved project key + timestamp.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resolved_projects: BTreeMap<String, TimedResolution>,
    /// MRU-ordered (newest at index 0, truncated to [`MAX_RECENT_ITEMS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_items: Vec<RecentItemEntry>,
}

impl CacheRuntime {
    /// Update the bounded most-recently-used list, replacing any prior entry.
    pub fn record_recent(&mut self, item: &WorkItem, accessed_at: DateTime<Utc>) {
        let entry = RecentItemEntry::from_item(item, accessed_at);
        self.recent_items
            .retain(|prior| !unicode_eq_ignore_case(&prior.key, &entry.key));
        self.recent_items.insert(0, entry);
        self.recent_items.truncate(MAX_RECENT_ITEMS);
    }
}

/// Outcome of loading `snapshot.json`, preserving diagnostic distinctions for `track prime`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum SnapshotLoad {
    Usable(CacheSnapshot),
    ScopeMismatch { found_backend: String },
    IncompatibleVersion,
    Missing,
}

/// Driven port for reading and writing cached tracker metadata and runtime state.
pub trait MetadataCachePort: Send + Sync {
    /// Directory where this backend's cache files live (printed by `track cache path`).
    fn cache_dir(&self) -> &Path;

    /// Load `snapshot.json`, distinguishing missing, old-version, and scope-mismatched caches.
    fn load_snapshot(&self) -> DomainResult<SnapshotLoad>;

    /// Atomically persist `snapshot.json`. Set `sync_fs = true` for explicit refreshes and
    /// `false` for opportunistic read-through write-backs.
    fn save_snapshot(&self, snapshot: &CacheSnapshot, sync_fs: bool) -> DomainResult<()>;

    /// Load `runtime.json`, returning `Ok(None)` when absent, corrupt, wrong version, or wrong scope.
    fn load_runtime(&self) -> DomainResult<Option<CacheRuntime>>;

    /// Atomically persist `runtime.json`.
    fn save_runtime(&self, runtime: &CacheRuntime) -> DomainResult<()>;

    /// Record a recently accessed work item into `runtime.json` only (MRU, capped at 50).
    fn record_recent_item(&self, item: &WorkItem) -> DomainResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn cache_snapshot_and_runtime_round_trip() {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        let snap = CacheSnapshot {
            version: CACHE_VERSION,
            updated_at: ts,
            backend: "youtrack".into(),
            base_url: "https://yt.example.com".into(),
            scope: "https://yt.example.com|".into(),
            default_project: Some("PROJ".into()),
            current_user: Some(ActorRef {
                id: Some("u-1".into()),
                handle: "jdoe".into(),
                name: Some("Jane Doe".into()),
            }),
            projects: vec![Project {
                id: "0-1".into(),
                key: "PROJ".into(),
                name: "Core".into(),
                description: None,
            }],
            schemas: BTreeMap::new(),
            labels: vec![],
            link_types: vec![],
            docs: vec![],
        };

        let json = serde_json::to_string(&snap).unwrap();
        let back: CacheSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(back, snap);
        assert_eq!(back.find_project("proj").unwrap().id, "0-1");

        let runtime = CacheRuntime {
            version: CACHE_VERSION,
            scope: snap.scope.clone(),
            resolved_projects: BTreeMap::from([(
                "proj".into(),
                TimedResolution {
                    resolved_key: "PROJ".into(),
                    fetched_at: ts,
                },
            )]),
            recent_items: vec![RecentItemEntry {
                id: "100".into(),
                key: "PROJ-1".into(),
                project_key: "PROJ".into(),
                title: "Test".into(),
                status: "Open".into(),
                stage: StageCategory::Todo,
                accessed_at: ts,
            }],
        };

        let rt_json = serde_json::to_string(&runtime).unwrap();
        let rt_back: CacheRuntime = serde_json::from_str(&rt_json).unwrap();
        assert_eq!(rt_back, runtime);
    }
}
