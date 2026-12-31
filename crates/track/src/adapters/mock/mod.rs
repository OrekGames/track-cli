//! Fixture-backed mock adapter for `track-cli` v3.0 testing and evaluation.
//!
//! Reads canonical `v3.0` domain JSON responses from `<mock_dir>/responses/`
//! according to `<mock_dir>/manifest.toml`, supports optional `[capabilities]`
//! toggles to gate optional ports, and records every invocation in
//! `<mock_dir>/call_log.jsonl`.

mod client;
mod manifest;

pub use client::{
    CALL_LOG_FILE, CallLogEntry, MockBackend, call_log_path, clear_call_log, log_cli_command,
    read_call_log,
};
pub use manifest::{
    ArgMatcher, ConditionMatcher, Manifest, ManifestError, MockCapabilitiesConfig,
    MockFilterCapsConfig, MockRule,
};

/// Environment variable selecting a mock scenario directory.
pub const MOCK_DIR_ENV: &str = "TRACK_MOCK_DIR";

/// Return the configured mock scenario directory from [`MOCK_DIR_ENV`], if set.
pub fn get_mock_dir() -> Option<std::path::PathBuf> {
    std::env::var(MOCK_DIR_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
}
