//! How `track` picks its backend: `-b/--backend`, then `TRACKER_BACKEND`,
//! then `backend` in the config file. Every place a backend is named accepts
//! the same spellings as the flag, full names and aliases alike.
//!
//! No URL or token is configured, so each command stops at config
//! validation, whose error names the backend it settled on (GitHub has a
//! default API URL, so it stops at the token instead).

use predicates::prelude::*;
use std::fs;

mod common;
use common::{temp_dir, track_in};

/// Each alias, its backend's full name, and the start of the error that
/// backend gives when it has no URL/token.
const ALIASES: [(&str, &str, &str); 5] = [
    ("yt", "youtrack", "YouTrack URL not configured"),
    ("j", "jira", "Jira URL not configured"),
    ("gh", "github", "GitHub token is not configured"),
    ("gl", "gitlab", "GitLab URL not configured"),
    ("lin", "linear", "Linear token not configured"),
];

#[test]
fn tracker_backend_env_accepts_every_alias() {
    let dir = temp_dir();
    for (alias, _, expected) in ALIASES {
        track_in(&dir)
            .env("TRACKER_BACKEND", alias)
            .args(["i", "g", "ABC-1"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(expected))
            .stderr(predicate::str::contains("Failed to load config").not());
    }
}

#[test]
fn tracker_backend_env_alias_matches_the_flag() {
    let dir = temp_dir();
    for (alias, _, _) in ALIASES {
        let via_env = track_in(&dir)
            .env("TRACKER_BACKEND", alias)
            .args(["i", "g", "ABC-1"])
            .output()
            .unwrap();
        let via_flag = track_in(&dir)
            .args(["-b", alias, "i", "g", "ABC-1"])
            .output()
            .unwrap();
        assert_eq!(via_env.status.code(), via_flag.status.code(), "{alias}");
        assert_eq!(via_env.stderr, via_flag.stderr, "{alias}");
    }
}

#[test]
fn config_file_backend_accepts_every_alias() {
    let dir = temp_dir();
    for (alias, full, expected) in ALIASES {
        fs::write(dir.join(".track.toml"), format!("backend = \"{alias}\"\n")).unwrap();
        track_in(&dir)
            .args(["i", "g", "ABC-1"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(expected))
            .stderr(predicate::str::contains("Failed to load config").not());
        // The explicit --config file goes through the same loader.
        track_in(&dir)
            .args(["--config", ".track.toml", "config", "get", "backend"])
            .assert()
            .success()
            .stdout(predicate::str::contains(full));
    }
}

#[test]
fn backend_flag_overrides_env_and_config_aliases() {
    let dir = temp_dir();
    fs::write(dir.join(".track.toml"), "backend = \"gl\"\n").unwrap();

    // Env over config.
    track_in(&dir)
        .env("TRACKER_BACKEND", "gh")
        .args(["i", "g", "ABC-1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("GitHub token is not configured"));

    // Flag over env and config, by alias and by full name.
    for flag in ["lin", "linear"] {
        track_in(&dir)
            .env("TRACKER_BACKEND", "gh")
            .args(["-b", flag, "i", "g", "ABC-1"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("Linear token not configured"));
    }
    track_in(&dir)
        .env("TRACKER_BACKEND", "github")
        .args(["-b", "j", "i", "g", "ABC-1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Jira URL not configured"));
}

#[test]
fn config_file_backend_rejects_unknown_names_with_every_spelling() {
    let dir = temp_dir();
    fs::write(dir.join(".track.toml"), "backend = \"nope\"\n").unwrap();
    track_in(&dir)
        .args(["i", "g", "ABC-1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "unknown backend 'nope': expected one of youtrack (yt), jira (j), github (gh), gitlab (gl), linear (lin)",
        ));
}
