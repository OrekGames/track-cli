//! In-memory port implementations for service and adapter contract tests.

use crate::domain::{DomainResult, WorkItem};
use crate::ports::cache::{
    CACHE_VERSION, CacheRuntime, CacheSnapshot, MetadataCachePort, SnapshotLoad,
};
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// In-memory [`MetadataCachePort`] for fast unit tests.
#[derive(Debug)]
pub struct InMemoryMetadataCache {
    dir: PathBuf,
    backend: String,
    scope: String,
    snapshot: RwLock<Option<CacheSnapshot>>,
    runtime: RwLock<Option<CacheRuntime>>,
}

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
        runtime.record_recent(item, Utc::now());
        Ok(())
    }
}
