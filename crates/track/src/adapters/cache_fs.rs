//! 2-file flat JSON metadata cache (`snapshot.json` + `runtime.json`) and
//! an in-memory test implementation of [`MetadataCachePort`].
//!
//! Layout under `<cache_root>/<backend_name>/`:
//! - `snapshot.json`: projects, schemas, labels, link types, docs, current user
//! - `runtime.json`: resolved project keys and 50-item MRU recent items

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::RwLock;

use chrono::Utc;

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::item::WorkItem;
use crate::ports::cache::{
    CACHE_VERSION, CacheRuntime, CacheSnapshot, MAX_RECENT_ITEMS, MetadataCachePort,
    RecentItemEntry, SnapshotLoad,
};

pub const SNAPSHOT_FILE: &str = "snapshot.json";
pub const RUNTIME_FILE: &str = "runtime.json";
const CACHE_DIR_NAME: &str = ".tracker-cache";
const CACHE_DIR_ENV: &str = "TRACK_CACHE_DIR";
/// Legacy v2/v3 shard entries removed on a best-effort basis by [`FsMetadataCache::save_snapshot`].
const LEGACY_ENTRIES: [&str; 5] = ["index.json", "projects", "backend", "kb", "runtime"];

/// Resolve the base cache root directory:
/// 1. `$TRACK_CACHE_DIR` if set and non-empty
/// 2. If `explicit_config` is supplied: global cache dir if it points at the
///    global config, else `<config_parent>/.tracker-cache`
/// 3. `./.tracker-cache` if `.track.toml` exists in the current directory
/// 4. `~/.tracker-cli/cache`
pub fn resolve_cache_root(explicit_config: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(CACHE_DIR_ENV).filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(cfg) = explicit_config {
        let is_global = crate::config::global_config_path().is_some_and(|global| {
            cfg == global
                || match (fs::canonicalize(cfg), fs::canonicalize(&global)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => false,
                }
        });
        if is_global {
            return crate::config::global_cache_dir();
        }
        return Some(
            cfg.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from(CACHE_DIR_NAME), |p| p.join(CACHE_DIR_NAME)),
        );
    }
    if Path::new(".track.toml").exists() {
        return Some(PathBuf::from(CACHE_DIR_NAME));
    }
    crate::config::global_cache_dir()
}

/// Filesystem-backed 2-file metadata cache scoped to one backend instance.
#[derive(Debug, Clone)]
pub struct FsMetadataCache {
    dir: PathBuf,
    backend: String,
    scope: String,
}

impl FsMetadataCache {
    /// Create a cache rooted at `<cache_root>/<backend>/`.
    pub fn new(
        cache_root: impl Into<PathBuf>,
        backend: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        let backend = backend.into();
        let dir = cache_root.into().join(&backend);
        Self {
            dir,
            backend,
            scope: scope.into(),
        }
    }

    /// Create a cache directly at `dir` (already including the backend subdir).
    #[cfg(test)]
    pub fn from_dir(
        dir: impl Into<PathBuf>,
        backend: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        Self {
            dir: dir.into(),
            backend: backend.into(),
            scope: scope.into(),
        }
    }

    fn snapshot_path(&self) -> PathBuf {
        self.dir.join(SNAPSHOT_FILE)
    }

    fn runtime_path(&self) -> PathBuf {
        self.dir.join(RUNTIME_FILE)
    }

    fn cleanup_legacy_entries(&self) {
        for entry in LEGACY_ENTRIES {
            let path = self.dir.join(entry);
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() || ft.is_file() {
                let _ = fs::remove_file(&path);
            } else if ft.is_dir() {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }

    fn load_runtime_or_default(&self) -> CacheRuntime {
        self.load_runtime()
            .ok()
            .flatten()
            .unwrap_or_else(|| CacheRuntime {
                version: CACHE_VERSION,
                scope: self.scope.clone(),
                ..Default::default()
            })
    }
}

impl MetadataCachePort for FsMetadataCache {
    fn cache_dir(&self) -> &Path {
        &self.dir
    }

    fn load_snapshot(&self) -> DomainResult<SnapshotLoad> {
        let bytes = match fs::read(self.snapshot_path()) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SnapshotLoad::Missing);
            }
            Err(err) => {
                return Err(DomainError::Io(format!(
                    "read cache snapshot {}: {err}",
                    self.snapshot_path().display()
                )));
            }
        };
        let Ok(snapshot) = serde_json::from_slice::<CacheSnapshot>(&bytes) else {
            return Ok(SnapshotLoad::IncompatibleVersion);
        };
        if snapshot.version != CACHE_VERSION {
            return Ok(SnapshotLoad::IncompatibleVersion);
        }
        if !snapshot.backend.eq_ignore_ascii_case(&self.backend) || snapshot.scope != self.scope {
            return Ok(SnapshotLoad::ScopeMismatch {
                found_backend: snapshot.backend,
            });
        }
        Ok(SnapshotLoad::Usable(snapshot))
    }

    fn save_snapshot(&self, snapshot: &CacheSnapshot, sync_fs: bool) -> DomainResult<()> {
        let mut to_write = snapshot.clone();
        to_write.version = CACHE_VERSION;
        to_write.backend = self.backend.clone();
        to_write.scope = self.scope.clone();
        let json = serde_json::to_vec_pretty(&to_write)
            .map_err(|err| DomainError::Parse(err.to_string()))?;
        atomic_write(&self.snapshot_path(), &json, sync_fs)?;
        self.cleanup_legacy_entries();
        Ok(())
    }

    fn load_runtime(&self) -> DomainResult<Option<CacheRuntime>> {
        let bytes = match fs::read(self.runtime_path()) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(DomainError::Io(format!(
                    "read cache runtime {}: {err}",
                    self.runtime_path().display()
                )));
            }
        };
        let Ok(runtime) = serde_json::from_slice::<CacheRuntime>(&bytes) else {
            return Ok(None);
        };
        if runtime.version != CACHE_VERSION || runtime.scope != self.scope {
            return Ok(None);
        }
        Ok(Some(runtime))
    }

    fn save_runtime(&self, runtime: &CacheRuntime) -> DomainResult<()> {
        let mut to_write = runtime.clone();
        to_write.version = CACHE_VERSION;
        to_write.scope = self.scope.clone();
        let json =
            serde_json::to_vec(&to_write).map_err(|err| DomainError::Parse(err.to_string()))?;
        atomic_write(&self.runtime_path(), &json, false)
    }

    fn record_recent_item(&self, item: &WorkItem) -> DomainResult<()> {
        let mut runtime = self.load_runtime_or_default();
        push_recent_item(&mut runtime, item);
        self.save_runtime(&runtime)
    }
}

/// In-memory [`MetadataCachePort`] for fast unit tests.
#[cfg(test)]
#[derive(Debug)]
pub struct InMemoryMetadataCache {
    dir: PathBuf,
    backend: String,
    scope: String,
    snapshot: RwLock<Option<CacheSnapshot>>,
    runtime: RwLock<Option<CacheRuntime>>,
}

#[cfg(test)]
impl InMemoryMetadataCache {
    pub fn new(backend: impl Into<String>, scope: impl Into<String>) -> Self {
        let backend = backend.into();
        Self {
            dir: PathBuf::from(format!("<memory>/{backend}")),
            backend,
            scope: scope.into(),
            snapshot: RwLock::new(None),
            runtime: RwLock::new(None),
        }
    }
}

#[cfg(test)]
impl MetadataCachePort for InMemoryMetadataCache {
    fn cache_dir(&self) -> &Path {
        &self.dir
    }

    fn load_snapshot(&self) -> DomainResult<SnapshotLoad> {
        let guard = self.snapshot.read().unwrap();
        let Some(snapshot) = guard.as_ref() else {
            return Ok(SnapshotLoad::Missing);
        };
        if snapshot.version != CACHE_VERSION {
            return Ok(SnapshotLoad::IncompatibleVersion);
        }
        if !snapshot.backend.eq_ignore_ascii_case(&self.backend) || snapshot.scope != self.scope {
            return Ok(SnapshotLoad::ScopeMismatch {
                found_backend: snapshot.backend.clone(),
            });
        }
        Ok(SnapshotLoad::Usable(snapshot.clone()))
    }

    fn save_snapshot(&self, snapshot: &CacheSnapshot, _sync_fs: bool) -> DomainResult<()> {
        let mut to_store = snapshot.clone();
        to_store.version = CACHE_VERSION;
        to_store.backend = self.backend.clone();
        to_store.scope = self.scope.clone();
        *self.snapshot.write().unwrap() = Some(to_store);
        Ok(())
    }

    fn load_runtime(&self) -> DomainResult<Option<CacheRuntime>> {
        let guard = self.runtime.read().unwrap();
        let Some(runtime) = guard.as_ref() else {
            return Ok(None);
        };
        if runtime.version != CACHE_VERSION || runtime.scope != self.scope {
            return Ok(None);
        }
        Ok(Some(runtime.clone()))
    }

    fn save_runtime(&self, runtime: &CacheRuntime) -> DomainResult<()> {
        let mut to_store = runtime.clone();
        to_store.version = CACHE_VERSION;
        to_store.scope = self.scope.clone();
        *self.runtime.write().unwrap() = Some(to_store);
        Ok(())
    }

    fn record_recent_item(&self, item: &WorkItem) -> DomainResult<()> {
        let mut guard = self.runtime.write().unwrap();
        let runtime = guard.get_or_insert_with(|| CacheRuntime {
            version: CACHE_VERSION,
            scope: self.scope.clone(),
            ..Default::default()
        });
        push_recent_item(runtime, item);
        Ok(())
    }
}

fn push_recent_item(runtime: &mut CacheRuntime, item: &WorkItem) {
    let entry = RecentItemEntry::from_item(item, Utc::now());
    runtime.recent_items.retain(|existing| {
        !crate::domain::strings::unicode_eq_ignore_case(&existing.key, &entry.key)
    });
    runtime.recent_items.insert(0, entry);
    runtime.recent_items.truncate(MAX_RECENT_ITEMS);
}

fn atomic_write(path: &Path, content: &[u8], durable: bool) -> DomainResult<()> {
    crate::fsutil::atomic_write(path, content, durable)
        .map_err(|err| DomainError::Io(format!("{err:#}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::item::{ProjectRef, StageCategory, WorkflowStatus};
    use std::collections::BTreeMap;

    fn sample_snapshot(backend: &str, scope: &str) -> CacheSnapshot {
        CacheSnapshot {
            version: CACHE_VERSION,
            updated_at: Utc::now(),
            backend: backend.to_string(),
            base_url: "https://tracker.example.com".to_string(),
            scope: scope.to_string(),
            default_project: Some("PROJ".to_string()),
            current_user: None,
            projects: Vec::new(),
            schemas: BTreeMap::new(),
            labels: Vec::new(),
            link_types: Vec::new(),
            docs: Vec::new(),
        }
    }

    fn sample_item(key: &str, title: &str) -> WorkItem {
        let now = Utc::now();
        WorkItem {
            id: format!("id-{key}"),
            key: key.to_string(),
            project: ProjectRef {
                id: "p-1".to_string(),
                key: "PROJ".to_string(),
                name: Some("Project".to_string()),
            },
            kind: Some("Task".to_string()),
            milestone: None,
            title: title.to_string(),
            body: None,
            body_lossy: false,
            status: WorkflowStatus {
                name: "In Progress".to_string(),
                stage: StageCategory::InProgress,
            },
            priority: None,
            assignees: Vec::new(),
            labels: Vec::new(),
            parent_key: None,
            attributes: BTreeMap::new(),
            url: None,
            version: None,
            created_at: now,
            updated_at: now,
            resolved_at: None,
        }
    }

    #[test]
    fn round_trip_snapshot_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FsMetadataCache::new(dir.path(), "jira", "https://jira.example.com|");
        assert!(matches!(
            cache.load_snapshot().unwrap(),
            SnapshotLoad::Missing
        ));

        let snap = sample_snapshot("jira", "https://jira.example.com|");
        cache.save_snapshot(&snap, true).unwrap();

        match cache.load_snapshot().unwrap() {
            SnapshotLoad::Usable(loaded) => {
                assert_eq!(loaded.version, CACHE_VERSION);
                assert_eq!(loaded.backend, "jira");
                assert_eq!(loaded.default_project.as_deref(), Some("PROJ"));
            }
            other => panic!("expected Usable, got {other:?}"),
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(cache.snapshot_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(cache.cache_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
    }

    #[test]
    fn detects_scope_mismatch_and_incompatible_version() {
        let dir = tempfile::tempdir().unwrap();
        let writer = FsMetadataCache::new(dir.path(), "jira", "https://a.example.com|");
        // Unconditional stamping overwrites mismatched backend/scope in the snapshot.
        writer
            .save_snapshot(
                &sample_snapshot("youtrack", "https://other.example.com|"),
                true,
            )
            .unwrap();
        match writer.load_snapshot().unwrap() {
            SnapshotLoad::Usable(loaded) => {
                assert_eq!(loaded.backend, "jira");
                assert_eq!(loaded.scope, "https://a.example.com|");
            }
            other => panic!("expected stamped snapshot to be Usable, got {other:?}"),
        }

        let foreign =
            FsMetadataCache::from_dir(writer.cache_dir(), "youtrack", "https://a.example.com|");
        foreign
            .save_snapshot(&sample_snapshot("youtrack", "https://a.example.com|"), true)
            .unwrap();

        let same_scope_wrong_backend =
            FsMetadataCache::from_dir(writer.cache_dir(), "jira", "https://a.example.com|");
        match same_scope_wrong_backend.load_snapshot().unwrap() {
            SnapshotLoad::ScopeMismatch { found_backend } => {
                assert_eq!(found_backend, "youtrack");
            }
            other => panic!("expected ScopeMismatch on backend mismatch, got {other:?}"),
        }

        let other_scope = FsMetadataCache::new(dir.path(), "jira", "https://b.example.com|");
        match other_scope.load_snapshot().unwrap() {
            SnapshotLoad::ScopeMismatch { found_backend } => {
                assert_eq!(found_backend, "youtrack");
            }
            other => panic!("expected ScopeMismatch, got {other:?}"),
        }

        let mut old = sample_snapshot("jira", "https://b.example.com|");
        old.version = 3;
        fs::write(
            other_scope.snapshot_path(),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            other_scope.load_snapshot().unwrap(),
            SnapshotLoad::IncompatibleVersion
        ));

        fs::write(other_scope.snapshot_path(), b"{not json").unwrap();
        assert!(matches!(
            other_scope.load_snapshot().unwrap(),
            SnapshotLoad::IncompatibleVersion
        ));
    }

    #[test]
    fn save_snapshot_cleans_up_legacy_shards() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FsMetadataCache::new(dir.path(), "youtrack", "https://yt.example.com|");
        fs::create_dir_all(cache.cache_dir()).unwrap();
        fs::write(cache.cache_dir().join("index.json"), b"{}").unwrap();
        for subdir in ["projects", "backend", "kb", "runtime"] {
            let p = cache.cache_dir().join(subdir);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("old.json"), b"{}").unwrap();
        }

        cache
            .save_snapshot(
                &sample_snapshot("youtrack", "https://yt.example.com|"),
                false,
            )
            .unwrap();

        assert!(cache.snapshot_path().exists());
        for entry in LEGACY_ENTRIES {
            assert!(
                !cache.cache_dir().join(entry).exists(),
                "legacy entry {entry} should be removed"
            );
        }
    }

    #[test]
    fn record_recent_item_is_mru_deduped_and_capped_at_50() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FsMetadataCache::new(dir.path(), "github", "https://api.github.com|o/r");

        for i in 0..60 {
            cache
                .record_recent_item(&sample_item(&format!("PROJ-{i}"), &format!("Title {i}")))
                .unwrap();
        }
        // Re-access an older item; it should move to index 0 without duplicating.
        cache
            .record_recent_item(&sample_item("PROJ-55", "Title 55 updated"))
            .unwrap();

        let runtime = cache.load_runtime().unwrap().unwrap();
        assert_eq!(runtime.recent_items.len(), MAX_RECENT_ITEMS);
        assert_eq!(runtime.recent_items[0].key, "PROJ-55");
        assert_eq!(runtime.recent_items[0].title, "Title 55 updated");
        assert_eq!(runtime.recent_items[1].key, "PROJ-59");
        assert_eq!(
            runtime
                .recent_items
                .iter()
                .filter(|item| item.key == "PROJ-55")
                .count(),
            1
        );
        // Only runtime.json should have been written.
        assert!(!cache.snapshot_path().exists());
        assert!(cache.runtime_path().exists());
    }

    #[test]
    fn in_memory_cache_matches_fs_contract() {
        let cache = InMemoryMetadataCache::new("linear", "https://api.linear.app|");
        assert!(matches!(
            cache.load_snapshot().unwrap(),
            SnapshotLoad::Missing
        ));
        cache
            .save_snapshot(&sample_snapshot("linear", "https://api.linear.app|"), true)
            .unwrap();
        assert!(matches!(
            cache.load_snapshot().unwrap(),
            SnapshotLoad::Usable(_)
        ));

        cache
            .record_recent_item(&sample_item("ENG-1", "First"))
            .unwrap();
        let runtime = cache.load_runtime().unwrap().unwrap();
        assert_eq!(runtime.recent_items.len(), 1);
        assert_eq!(runtime.recent_items[0].key, "ENG-1");
    }
}
