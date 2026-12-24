//! Outbound adapters for `track-cli` v3.0.
//!
//! Shared infrastructure lives in [`tls`], [`http`], and [`cache_fs`].

pub mod cache_fs;
pub mod http;
pub mod tls;

pub mod github;
pub mod gitlab;
pub mod jira;
pub mod linear;
pub mod youtrack;

#[cfg(feature = "mock")]
pub mod mock;

#[cfg(test)]
pub(crate) mod test_http;

pub use cache_fs::{FsMetadataCache, InMemoryMetadataCache, resolve_cache_root};
pub use github::GitHubAdapter;
pub use gitlab::GitLabAdapter;
pub use jira::JiraAdapter;
pub use linear::{DEFAULT_LINEAR_API_URL, LinearAdapter};
pub use youtrack::YouTrackAdapter;

#[cfg(feature = "mock")]
pub use mock::MockBackend;
