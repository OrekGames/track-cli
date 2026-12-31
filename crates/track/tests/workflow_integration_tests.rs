//! Failing CLI contract tests for the first workflow-pack slice (#294).
//!
//! Spec: `docs/design/294-workflow-query-packs.md` (design-only PR #352).
//! These tests encode pack selection, collision, validation, and offline
//! `workflow` commands. The first five go green with the overlay slice.
//! The Config blast-radius pins at the bottom fail until ordinary
//! `Config::load` / `Config::save` stop treating pack structure as
//! required or known-only. No production code lives here.

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Output;

mod common;
use common::{copy_scenario, mock_calls, parse_json_stdout, temp_dir, track_in, track_mock};

// =============================================================================
// Helpers
// =============================================================================

fn write_config(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn combined_output(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn search_queries(scenario: &Path) -> Vec<String> {
    mock_calls(scenario)
        .iter()
        .filter(|entry| entry["method"] == "search_items")
        .filter_map(|entry| entry["args"]["query"].as_str().map(str::to_string))
        .collect()
}

fn json_mentions_name(value: &Value, name: &str) -> bool {
    match value {
        Value::String(s) => s == name,
        Value::Object(map) => {
            if map.get("name").and_then(|v| v.as_str()) == Some(name) {
                return true;
            }
            map.values().any(|v| json_mentions_name(v, name))
        }
        Value::Array(items) => items.iter().any(|v| json_mentions_name(v, name)),
        _ => false,
    }
}

fn parse_jsonl_stdout(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let items: Vec<Value> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("line is not valid JSON ({e}): {line}"))
        })
        .collect();
    Value::Array(items)
}

/// Seed a v4 `.tracker-cache/youtrack/snapshot.json` with a YouTrack server template.
fn seed_youtrack_builtin_cache(dir: &Path) {
    let cache = dir.join(".tracker-cache/youtrack");
    fs::create_dir_all(&cache).unwrap();
    fs::write(
        cache.join("snapshot.json"),
        r#"{
  "version": 4,
  "updated_at": "2026-01-01T00:00:00Z",
  "backend": "youtrack",
  "base_url": "https://mock.test",
  "scope": "|",
  "default_project": "DEMO",
  "current_user": null,
  "projects": [{"id": "0-1", "key": "DEMO", "name": "Demo", "description": null}],
  "schemas": {
    "DEMO": {
      "fetched_at": "2026-01-01T00:00:00Z",
      "schema": {
        "project_key": "DEMO",
        "is_project_independent": false,
        "exhaustive_fields": true,
        "status_field_name": "State",
        "states": [],
        "priorities": [],
        "kinds": [],
        "fields": [],
        "assignable_users": [],
        "server_templates": [
          {
            "name": "yt_server_only",
            "description": "YouTrack server template",
            "query": { "mode": "native", "query": "project: DEMO #Unresolved" }
          }
        ]
      }
    }
  },
  "labels": [],
  "link_types": [],
  "docs": []
}
"#,
    )
    .unwrap();
}

fn ready_pack_toml() -> &'static str {
    r#"backend = "youtrack"

[workflow_pack]
name = "Orek backlog"
description = "Project-local views for backlog work."
default_project = "DEMO"

[[workflow_pack.queries]]
name = "ready"
description = "Issues ready for implementation."
query = "project: {PROJECT} #Unresolved State: {Ready}"

[[workflow_pack.queries]]
name = "blocked"
description = "Issues blocked by dependencies."
query = "project: {PROJECT} #Unresolved tag: blocked"
"#
}

fn collision_pack_toml() -> &'static str {
    r#"backend = "youtrack"

[workflow_pack]
name = "Collision pack"
description = "Shadows the built-in unresolved template."

[[workflow_pack.queries]]
name = "unresolved"
description = "Repo-local unresolved view."
query = "project: {PROJECT} #Unresolved State: {Ready}"
"#
}

// =============================================================================
// 1. Pack query selected by -T
// =============================================================================

#[test]
fn pack_query_selected_by_template_flag() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    let pack = dir.join("pack.toml");
    write_config(&pack, ready_pack_toml());

    let output = track_mock(&dir, &scenario)
        .args(["--config"])
        .arg(&pack)
        .args([
            "issue", "search", "-T", "ready", "-p", "DEMO", "-o", "jsonl",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "pack query `-T ready` must succeed, got: {}",
        combined_output(&output)
    );

    let queries = search_queries(&scenario);
    assert!(
        queries
            .iter()
            .any(|q| q.contains("State: {Ready}") && q.contains("project: DEMO")),
        "search must use the pack query (State: {{Ready}} after {{PROJECT}} expansion), got {queries:?}"
    );
    assert!(
        !queries.iter().any(|q| q == "project: DEMO #Unresolved"),
        "must not fall back to the built-in unresolved query, got {queries:?}"
    );
}

// =============================================================================
// 2. Pack wins on name collision + validate warns
// =============================================================================

#[test]
fn pack_wins_on_name_collision_and_validate_warns() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    write_config(&dir.join(".track.toml"), collision_pack_toml());
    seed_youtrack_builtin_cache(&dir);

    let search = track_mock(&dir, &scenario)
        .args([
            "issue",
            "search",
            "-T",
            "unresolved",
            "-p",
            "DEMO",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(
        search.status.success(),
        "`-T unresolved` must succeed using the pack query, got: {}",
        combined_output(&search)
    );

    let queries = search_queries(&scenario);
    assert!(
        queries
            .iter()
            .any(|q| q.contains("State: {Ready}") && q.contains("project: DEMO")),
        "pack must win the unresolved collision, got {queries:?}"
    );
    assert!(
        !queries.iter().any(|q| q == "project: DEMO #Unresolved"),
        "built-in unresolved query must not be used when a pack query shadows it, got {queries:?}"
    );

    let validate = track_in(&dir)
        .args(["-o", "jsonl", "workflow", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "collision is a warning, not an error; validate must exit 0, got: {}",
        combined_output(&validate)
    );

    let json = parse_json_stdout(&validate);
    assert_eq!(
        json["valid"], true,
        "validate can stay valid:true on a shadows_builtin warning: {json}"
    );
    let warnings = json["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("validate JSON must include warnings array: {json}"));
    assert!(
        warnings.iter().any(|w| {
            w["code"].as_str() == Some("shadows_builtin")
                && w["query"]
                    .as_str()
                    .is_some_and(|q| q.eq_ignore_ascii_case("unresolved"))
        }),
        "expected shadows_builtin warning for unresolved, got {json}"
    );

    let validate_text = track_in(&dir)
        .args(["workflow", "validate"])
        .output()
        .unwrap();
    assert!(validate_text.status.success());
    let text_stdout = String::from_utf8(validate_text.stdout).unwrap();
    assert!(text_stdout.contains("valid: true"), "{text_stdout}");
    assert!(
        text_stdout.contains("warning: shadows_builtin (unresolved)"),
        "{text_stdout}"
    );
    assert!(!text_stdout.contains('\u{1b}'), "{text_stdout:?}");
}

// =============================================================================
// 3. Duplicate names in one pack are an error
// =============================================================================

#[test]
fn duplicate_query_names_in_one_pack_are_an_error() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    write_config(
        &dir.join(".track.toml"),
        r#"backend = "youtrack"

[workflow_pack]
name = "Duplicate pack"
description = "Two queries that collide case-insensitively."

[[workflow_pack.queries]]
name = "ready"
description = "Lowercase ready."
query = "project: {PROJECT} #Unresolved State: {Ready}"

[[workflow_pack.queries]]
name = "Ready"
description = "Case-variant ready."
query = "project: {PROJECT} Type: {Task}"
"#,
    );

    let output = track_mock(&dir, &scenario)
        .args([
            "issue", "search", "-T", "ready", "-p", "DEMO", "-o", "jsonl",
        ])
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "duplicate pack query names must fail a pack-consuming command; no silent first-wins. got: {}",
        combined_output(&output)
    );

    let text = combined_output(&output).to_ascii_lowercase();
    assert!(
        text.contains("ready"),
        "error must name the duplicate query, got: {}",
        combined_output(&output)
    );
    assert!(
        text.contains("duplicate") || text.contains("duplicated") || text.contains("already"),
        "error must identify the names as a duplicate, got: {}",
        combined_output(&output)
    );
    assert!(
        search_queries(&scenario).is_empty(),
        "must not silently run a first-wins search, got {:?}",
        search_queries(&scenario)
    );
}

// =============================================================================
// 4. Invalid pack fails a pack-consuming command (no silent fallback)
// =============================================================================

#[test]
fn invalid_pack_fails_search_without_builtin_fallback() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    write_config(
        &dir.join(".track.toml"),
        r#"backend = "youtrack"

[workflow_pack]
name = "Broken pack"
description = "Unknown field must be rejected."
not_a_real_pack_field = "typo"

[[workflow_pack.queries]]
name = "unresolved"
description = "Would shadow built-in if the pack were accepted."
query = "project: {PROJECT} #Unresolved State: {Ready}"
"#,
    );
    seed_youtrack_builtin_cache(&dir);

    let output = track_mock(&dir, &scenario)
        .args([
            "issue",
            "search",
            "-T",
            "unresolved",
            "-p",
            "DEMO",
            "-o",
            "jsonl",
        ])
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "an invalid pack must fail pack-consuming search; must not silently run built-in unresolved. got: {}",
        combined_output(&output)
    );

    let text = combined_output(&output);
    let lower = text.to_ascii_lowercase();
    assert!(
        lower.contains("not_a_real_pack_field")
            || lower.contains("unknown")
            || lower.contains("workflow_pack"),
        "error must blame the invalid pack, got: {text}"
    );
    assert!(
        !search_queries(&scenario)
            .iter()
            .any(|q| q == "project: DEMO #Unresolved"),
        "must not fall back to the built-in unresolved query, got {:?}",
        search_queries(&scenario)
    );
}

// =============================================================================
// 5. workflow list|show|validate work offline from the pack
// =============================================================================

#[test]
fn workflow_list_show_validate_work_offline_from_pack() {
    let dir = temp_dir();
    let pack = dir.join("pack.toml");
    write_config(&pack, ready_pack_toml());

    let list = track_in(&dir)
        .args(["-o", "jsonl", "--config"])
        .arg(&pack)
        .args(["workflow", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "`workflow list` must work offline from --config, got: {}",
        combined_output(&list)
    );
    let list_json = parse_jsonl_stdout(&list);
    assert!(
        json_mentions_name(&list_json, "ready") && json_mentions_name(&list_json, "blocked"),
        "workflow list must include pack query names, got {list_json}"
    );

    let show = track_in(&dir)
        .args(["-o", "jsonl", "--config"])
        .arg(&pack)
        .args(["workflow", "show"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "`workflow show` must work offline from --config, got: {}",
        combined_output(&show)
    );
    let show_json = parse_json_stdout(&show);
    let show_text = show_json.to_string();
    assert!(
        show_text.contains("Orek backlog"),
        "workflow show must include the pack name, got {show_json}"
    );
    assert!(
        json_mentions_name(&show_json, "ready"),
        "workflow show must include pack queries, got {show_json}"
    );
    assert!(
        show_text.contains("explicit") || show_text.contains("repo") || show_text.contains("user"),
        "workflow show must include pack source, got {show_json}"
    );

    let validate_ok = track_in(&dir)
        .args(["-o", "jsonl", "--config"])
        .arg(&pack)
        .args(["workflow", "validate"])
        .output()
        .unwrap();
    assert!(
        validate_ok.status.success(),
        "`workflow validate` must run without tracker credentials, got: {}",
        combined_output(&validate_ok)
    );
    let validate_json = parse_json_stdout(&validate_ok);
    assert_eq!(
        validate_json["valid"], true,
        "valid pack must report valid:true: {validate_json}"
    );

    let broken = dir.join("broken.toml");
    write_config(
        &broken,
        r#"backend = "youtrack"

[workflow_pack]
name = ""
description = "Empty pack name is a semantic error."

[[workflow_pack.queries]]
name = "ready"
description = "Issues ready for implementation."
query = "project: {PROJECT} #Unresolved State: {Ready}"
"#,
    );
    let validate_err = track_in(&dir)
        .args(["-o", "jsonl", "--config"])
        .arg(&broken)
        .args(["workflow", "validate"])
        .output()
        .unwrap();
    assert!(
        !validate_err.status.success(),
        "semantic pack errors must exit nonzero, got: {}",
        combined_output(&validate_err)
    );
    let err_text = combined_output(&validate_err).to_ascii_lowercase();
    assert!(
        err_text.contains("name")
            && (err_text.contains("empty")
                || err_text.contains("non-empty")
                || err_text.contains("required")
                || err_text.contains("invalid")),
        "validate must name the empty pack name, got: {}",
        combined_output(&validate_err)
    );
}

// =============================================================================
// 6. Structural pack errors must not brick ordinary Config::load
// =============================================================================

fn structural_pack_error_toml() -> &'static str {
    r#"backend = "youtrack"

[youtrack]
url = "https://mock.test"
token = "mock-token"

[workflow_pack]
name = "Structural error pack"
description = "queries has the wrong type."
queries = "not-an-array"
"#
}

fn extra_field_pack_toml() -> &'static str {
    r#"backend = "youtrack"

[workflow_pack]
name = "Extra fields pack"
description = "Unknown keys must survive config set."
extra = 1

[[workflow_pack.queries]]
name = "ready"
description = "Issues ready for implementation."
query = "project: {PROJECT} #Unresolved State: {Ready}"
unexpected = true
retries = "not-a-number"
"#
}

#[test]
fn structural_pack_error_does_not_fail_ordinary_config_load() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    let pack = dir.join("pack.toml");
    write_config(&pack, structural_pack_error_toml());
    // `config set` edits ./.track.toml (it does not rewrite --config).
    write_config(&dir.join(".track.toml"), structural_pack_error_toml());

    // Mock fixture is DEMO-1 (PROJ-1 is not in basic-workflow).
    let get = track_mock(&dir, &scenario)
        .args(["--config"])
        .arg(&pack)
        .args(["issue", "get", "DEMO-1", "-o", "jsonl"])
        .output()
        .unwrap();
    assert!(
        get.status.success(),
        "`issue get` must not fail because of pack validation, got: {}",
        combined_output(&get)
    );
    assert_eq!(
        parse_json_stdout(&get)["key"],
        "DEMO-1",
        "issue get must proceed past Config::load, got: {}",
        combined_output(&get)
    );

    let set = track_in(&dir)
        .args(["--config"])
        .arg(&pack)
        .args(["config", "set", "default_project", "DEMO"])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "`config set` must get past Config::load / local TOML parse, got: {}",
        combined_output(&set)
    );

    let validate = track_in(&dir)
        .args(["-o", "jsonl", "--config"])
        .arg(&pack)
        .args(["workflow", "validate"])
        .output()
        .unwrap();
    assert!(
        !validate.status.success(),
        "workflow validate must still fail via the strict pack parser, got: {}",
        combined_output(&validate)
    );
    let validate_text = combined_output(&validate);
    let validate_lower = validate_text.to_ascii_lowercase();
    assert!(
        !validate_lower.contains("failed to load config"),
        "validate must not die as a generic serde Config::load brick, got: {validate_text}"
    );
    assert!(
        !validate_lower.contains("missing field in config"),
        "validate error must be the pack/validate report, not missing field in Config, got: {validate_text}"
    );

    let json = parse_json_stdout(&validate);
    assert_eq!(
        json["valid"], false,
        "strict parser must report valid:false: {json}"
    );
    let errors = json["errors"]
        .as_array()
        .unwrap_or_else(|| panic!("validate JSON must include errors array: {json}"));
    assert!(
        errors.iter().any(|error| {
            let text = error.as_str().unwrap_or("").to_ascii_lowercase();
            text.contains("workflow_pack") || text.contains("queries") || text.contains("invalid")
        }),
        "validate must blame the pack structure, got {json}"
    );
}

// =============================================================================
// 7. config set / Config::save must keep unknown or invalid pack content
// =============================================================================

#[test]
fn config_set_preserves_unknown_or_invalid_pack_content() {
    let dir = temp_dir();
    let pack = dir.join(".track.toml");
    write_config(&pack, extra_field_pack_toml());

    let output = track_in(&dir)
        .args(["--config"])
        .arg(&pack)
        .args(["config", "set", "default_project", "DEMO"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "`config set` must succeed with an extra-field pack, got: {}",
        combined_output(&output)
    );

    let saved = fs::read_to_string(&pack).unwrap();
    assert!(
        saved.contains("default_project") && saved.contains("DEMO"),
        "config set must write default_project, got:\n{saved}"
    );
    assert!(
        saved.contains("extra") && saved.contains('1'),
        "unknown top-level pack key `extra` must survive Config::save, got:\n{saved}"
    );
    assert!(
        saved.contains("unexpected"),
        "nested unknown query field `unexpected` must survive Config::save, got:\n{saved}"
    );
    assert!(
        saved.contains("retries") && saved.contains("not-a-number"),
        "nested query field with a non-schema type must survive Config::save, got:\n{saved}"
    );
}

// =============================================================================
// Offline behavior: workflow commands must not require credentials or config
// =============================================================================

#[test]
fn workflow_commands_run_offline_without_credentials() {
    let dir = temp_dir();

    for subcommand in ["list", "show", "validate"] {
        let output = track_in(&dir)
            .arg("workflow")
            .arg(subcommand)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "`workflow {subcommand}` must succeed offline with no config; got:\n{}",
            combined_output(&output)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            !stdout.contains('\u{1b}') && !stdout.contains('✓') && !stdout.contains('⚠'),
            "workflow {subcommand} text output must be plain uncolored text: {stdout:?}"
        );
    }
}

// =============================================================================
// Cache isolation: server templates must be scoped to the selected backend
// =============================================================================

#[test]
fn workflow_list_ignores_cache_from_other_backend() {
    let dir = temp_dir();
    let pack = dir.join(".track.toml");
    write_config(&pack, ready_pack_toml());
    seed_youtrack_builtin_cache(&dir);

    let same = track_in(&dir)
        .args(["-o", "jsonl"])
        .args(["-b", "youtrack", "workflow", "list"])
        .output()
        .unwrap();
    assert!(
        same.status.success(),
        "workflow list with matching cache backend must succeed, got: {}",
        combined_output(&same)
    );
    let same_json = parse_jsonl_stdout(&same);
    assert!(
        json_mentions_name(&same_json, "yt_server_only"),
        "matching backend must list its cached server template, got {same_json}"
    );

    let other = track_in(&dir)
        .args(["-o", "jsonl"])
        .args(["-b", "jira", "workflow", "list"])
        .output()
        .unwrap();
    assert!(
        other.status.success(),
        "workflow list with a foreign cache must still succeed offline, got: {}",
        combined_output(&other)
    );
    let other_json = parse_jsonl_stdout(&other);
    assert!(
        !json_mentions_name(&other_json, "yt_server_only"),
        "youtrack cached server templates must not leak into -b jira workflow list, got {other_json}"
    );
    assert!(
        json_mentions_name(&other_json, "ready") && json_mentions_name(&other_json, "blocked"),
        "pack queries must still list under the selected backend, got {other_json}"
    );
}

#[test]
fn workflow_list_keeps_universal_builtins_and_pack_queries() {
    let dir = temp_dir();
    let pack = dir.join(".track.toml");
    write_config(&pack, ready_pack_toml());
    seed_youtrack_builtin_cache(&dir);

    let output = track_in(&dir)
        .args(["-o", "jsonl"])
        .args(["-b", "youtrack", "workflow", "list"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "workflow list must succeed, got: {}",
        combined_output(&output)
    );
    let json = parse_jsonl_stdout(&output);
    assert!(
        json_mentions_name(&json, "unresolved"),
        "universal built-ins must list, got {json}"
    );
    assert!(
        json_mentions_name(&json, "ready"),
        "pack queries must list, got {json}"
    );
}

#[test]
fn gitlab_workflow_and_prime_share_defaults_without_credentials() {
    check_forge_templates("gitlab", "high_priority", "priority::high");
}

#[test]
fn github_workflow_and_prime_share_defaults_without_credentials() {
    check_forge_templates("github", "enhancements", "enhancement");
}

fn check_forge_templates(backend: &str, label_template: &str, label: &str) {
    let dir = temp_dir();
    let run = |args: &[&str]| {
        track_in(&dir)
            .args(["-b", backend, "-o", "jsonl"])
            .args(args)
            .assert()
            .success()
    };
    let listed = parse_jsonl_stdout(run(&["workflow", "list"]).get_output());
    let prime = parse_json_stdout(run(&["prime"]).get_output());
    for (name, field, expected) in [
        ("recent", "sort", serde_json::json!("updated_desc")),
        (label_template, "labels_all", serde_json::json!([label])),
        ("no_assignee", "assignee", serde_json::json!("unassigned")),
    ] {
        let entry = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        assert_eq!(entry["source"], "builtin");
        assert_eq!(entry["query"][field], expected);
        assert!(entry["query"].get("updated_since").is_none());
        let primed = prime["templates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        assert_eq!(primed["query"], entry["query"]);
    }

    write_config(
        &dir.join(".track.toml"),
        r#"[workflow_pack]
name = "Team"
[[workflow_pack.queries]]
name = "no_assignee"
description = "Override the adapter's additional template"
query = "state=closed"
"#,
    );
    let listed = parse_jsonl_stdout(run(&["workflow", "list"]).get_output());
    assert_eq!(listed[0]["name"], "no_assignee");
    assert_eq!(listed[0]["source"], "repo");
    assert_eq!(listed[0]["shadows_builtin"], true);
    let report = parse_json_stdout(run(&["workflow", "validate"]).get_output());
    assert_eq!(report["warnings"][0]["query"], "no_assignee");
    // Automatic hooks remain silent without a configured account.
    run(&["prime", "--hook"]).stdout("{}\n");
}

#[test]
fn github_search_preserves_v2_template_filters_and_recent_scope() {
    use common::http::{MockHttp, Response};
    let cases = [
        (
            "enhancements",
            "repo:o/r is:issue is:open label:enhancement",
        ),
        ("no_assignee", "repo:o/r is:issue is:open no:assignee"),
        ("recent", "repo:o/r is:issue"),
    ];
    let dir = temp_dir();
    let server = MockHttp::start(cases.len(), |_| {
        Response::ok(r#"{"total_count":0,"incomplete_results":false,"items":[]}"#)
    });
    for (name, expected) in cases {
        track_in(&dir)
            .env("GITHUB_API_URL", server.url())
            .env("GITHUB_OWNER", "o")
            .env("GITHUB_REPO", "r")
            .env("GITHUB_TOKEN", "fixture")
            .args(["-b", "github", "issue", "search", "-T", name])
            .assert()
            .success();
        let request = server.requests().pop().unwrap();
        assert_eq!(request.path(), "/search/issues");
        assert_eq!(
            urlencoding::decode(request.query_param("q").unwrap()).unwrap(),
            expected
        );
        assert_eq!(
            request.query_param("sort"),
            (name == "recent").then_some("updated")
        );
        assert_eq!(
            request.query_param("order"),
            (name == "recent").then_some("desc")
        );
    }
    assert_eq!(server.join().len(), cases.len());
}

#[test]
fn unconfigured_prime_reads_pack_and_defaults_without_opening_account_cache() {
    let dir = temp_dir();
    write_config(&dir.join(".track.toml"), collision_pack_toml());
    seed_youtrack_builtin_cache(&dir);
    let output = track_in(&dir)
        .args(["-o", "jsonl", "prime"])
        .assert()
        .success();
    let prime = parse_json_stdout(output.get_output());
    assert_eq!(prime["cache_status"]["status"], "missing");
    assert!(prime["projects"].as_array().unwrap().is_empty());
    assert!(!json_mentions_name(&prime, "yt_server_only"));
    assert_eq!(
        prime["templates"][0]["description"],
        "Repo-local unresolved view."
    );
    assert!(json_mentions_name(&prime, "high_priority"));
}

#[test]
fn discovery_and_search_share_case_insensitive_pack_server_default_precedence() {
    let dir = temp_dir();
    let scenario = copy_scenario(&dir, "basic-workflow");
    write_config(&dir.join(".track.toml"), collision_pack_toml());
    seed_youtrack_builtin_cache(&dir);
    let path = dir.join(".tracker-cache/youtrack/snapshot.json");
    let mut snapshot: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    snapshot["scope"] = format!("mock:{}", scenario.canonicalize().unwrap().display()).into();
    snapshot["schemas"]["DEMO"]["schema"]["server_templates"] = serde_json::json!(
        ["UNRESOLVED", "RECENT", "recent", "Équipe", "éQUIPE"].map(|name| serde_json::json!({
            "name": name, "description": name,
            "query": { "mode": "native", "query": format!("server:{name}:{{PROJECT}}") }
        }))
    );
    fs::write(&path, snapshot.to_string()).unwrap();
    let run = |args: &[&str]| {
        track_mock(&dir, &scenario)
            .args(["-o", "jsonl"])
            .args(args)
            .assert()
            .success()
    };
    let list = parse_jsonl_stdout(run(&["workflow", "list"]).get_output());
    let prime = parse_json_stdout(run(&["prime"]).get_output());
    let context = parse_json_stdout(run(&["context"]).get_output());
    for rows in [&list, &prime["templates"], &context["query_templates"]] {
        let names: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "unresolved",
                "RECENT",
                "Équipe",
                "in_progress",
                "my_issues",
                "high_priority",
                "bugs"
            ]
        );
    }
    assert_eq!(list[0]["source"], "repo");
    assert_eq!(list[0]["shadows_builtin"], true);
    assert_eq!(list[1]["source"], "server");
    assert_eq!(list[3]["source"], "builtin");

    run(&["issue", "search", "-T", "équipe"]);
    run(&["issue", "search", "-T", "recent", "-p", "0-1"]);
    assert_eq!(
        search_queries(&scenario),
        ["server:Équipe:DEMO", "server:RECENT:0-1"]
    );
}

#[test]
fn apply_preflight_and_execution_respect_priority_sort_capability() {
    let plan = serde_json::json!({
        "version": 3,
        "defaults": {"project": "DEMO"},
        "operations": [{
            "op": "create_item",
            "title": "Example",
            "dedupe": {
                "query": {"text":"example","sort":"priority_desc"},
                "on_match":"reuse"
            }
        }]
    });
    for supported in [false, true] {
        let dir = temp_dir();
        let scenario = copy_scenario(&dir, "basic-workflow");
        if !supported {
            let path = scenario.join("manifest.toml");
            let manifest = fs::read_to_string(&path).unwrap();
            fs::write(
                &path,
                format!("{manifest}\n[capabilities.filter]\npriority_sort = false\n"),
            )
            .unwrap();
        }
        // One matching item exercises the real dedupe path without creating a record.
        let responses = scenario.join("responses");
        let item = fs::read_to_string(responses.join("get_issue_DEMO-1.json")).unwrap();
        fs::write(
            responses.join("search_issues_DEMO.json"),
            format!("[{item}]"),
        )
        .unwrap();
        for dry_run in [true, false] {
            let mut cmd = track_mock(&dir, &scenario);
            cmd.args(["-o", "jsonl", "apply", "-"]);
            if dry_run {
                cmd.arg("--dry-run");
            }
            let output = cmd.write_stdin(plan.to_string()).output().unwrap();
            let report = parse_json_stdout(&output);
            assert_eq!(report["dry_run"], dry_run);
            assert_eq!(report["success"], supported, "{report}");
            assert_eq!(output.status.success(), supported, "{report}");
            if !supported {
                assert!(
                    report["results"][0]["error"]
                        .as_str()
                        .unwrap()
                        .contains("priority sorting"),
                    "{report}"
                );
            }
            let queries = search_queries(&scenario);
            if supported && !dry_run {
                assert_eq!(queries.len(), 1);
                let filter: Value = serde_json::from_str(&queries[0]).unwrap();
                assert_eq!(filter["sort"], "priority_desc");
                assert_eq!(filter["text"], "example");
            } else {
                assert!(queries.is_empty());
            }
        }
    }
}
