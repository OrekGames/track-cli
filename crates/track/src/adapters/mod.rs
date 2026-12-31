//! Outbound adapters for `track-cli` v3.0.
//!
//! Shared infrastructure lives in [`tls`], [`http`], and [`cache_fs`].

use crate::domain::RelationKind;

// Legacy adapters where "depends" means the source needs the target.
const SOURCE_DEPENDENCY_ALIASES: &[(&str, RelationKind)] = &[
    ("depends", RelationKind::BlockedBy),
    ("depend", RelationKind::BlockedBy),
    ("dep", RelationKind::BlockedBy),
    ("required", RelationKind::Blocks),
    ("required-for", RelationKind::Blocks),
];

pub(crate) mod cache_fs;
pub(crate) mod http;
pub(crate) mod journal_fs;
pub mod tls;

pub(crate) mod github;
pub(crate) mod gitlab;
pub(crate) mod jira;
pub(crate) mod linear;
pub(crate) mod youtrack;

#[cfg(feature = "mock")]
pub mod mock;

#[cfg(any(test, feature = "mock"))]
pub mod test_http;

pub(crate) use cache_fs::{FsMetadataCache, resolve_cache_root};
pub(crate) use github::GitHubAdapter;
pub(crate) use gitlab::GitLabAdapter;
pub(crate) use jira::JiraAdapter;
pub(crate) use linear::{DEFAULT_LINEAR_API_URL, LinearAdapter};
pub(crate) use youtrack::YouTrackAdapter;

#[cfg(feature = "mock")]
pub use mock::MockBackend;
