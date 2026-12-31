//! Ignored live integration tests for the Linear backend.
//!
//! Run with:
//!   cargo test --package track --test linear_integration_tests -- --ignored
//!
//! Prerequisites:
//!   - .track.toml in the project root contains a [linear] section with:
//!     [linear]
//!     token = "lin_api_..."
//!     url = "https://linear.app/<workspace>"
//!   - The token can access team ORE.
//!   - For mutating tests, the workspace has a Linear project named "Track CLI".

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

mod common;
use common::{live_config_path, parse_jsonl_bytes, track};

const LINEAR_TEAM: &str = "ORE";
const LINEAR_PROJECT: &str = "Track CLI";

fn unique_summary(prefix: &str) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    format!(
        "track-cli linear live test {prefix}-{}-{ts}",
        std::process::id()
    )
}

fn unique_slug(prefix: &str) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    format!("track-cli-linear-live-{prefix}-{}-{ts}", std::process::id())
}

fn add_linear_env(cmd: &mut assert_cmd::Command) {
    cmd.env("LINEAR_DEFAULT_TEAM", LINEAR_TEAM)
        .env("LINEAR_DEFAULT_PROJECT", LINEAR_PROJECT);
}

fn track_linear_json() -> assert_cmd::Command {
    let mut cmd = track();
    cmd.args(["-b", "linear", "-o", "jsonl", "--config"])
        .arg(live_config_path());
    add_linear_env(&mut cmd);
    cmd
}

fn track_linear() -> assert_cmd::Command {
    let mut cmd = track();
    cmd.args(["-b", "linear", "--config"])
        .arg(live_config_path());
    add_linear_env(&mut cmd);
    cmd
}

fn run_success(mut cmd: assert_cmd::Command) -> Result<Vec<u8>> {
    let debug = format!("{cmd:?}");
    let output = cmd
        .output()
        .with_context(|| format!("failed to execute {debug}"))?;

    if !output.status.success() {
        bail!(
            "command failed: {debug}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    Ok(output.stdout)
}

fn run_json(cmd: assert_cmd::Command) -> Result<Value> {
    let stdout = run_success(cmd)?;
    serde_json::from_slice(&stdout)
        .with_context(|| format!("invalid JSON output: {}", String::from_utf8_lossy(&stdout)))
}

fn run_jsonl(cmd: assert_cmd::Command) -> Result<Vec<Value>> {
    let stdout = run_success(cmd)?;
    Ok(parse_jsonl_bytes(&stdout))
}

fn delete_issue_best_effort(id: &str) {
    let mut cmd = track_linear();
    cmd.args(["issue", "delete", id]);
    match cmd.output() {
        Ok(output) if output.status.success() => eprintln!("Deleted temporary issue {id}"),
        _ => eprintln!("Cleanup failed for temporary issue {id}"),
    }
}

fn delete_tag_best_effort(name: &str) {
    let mut cmd = track_linear();
    cmd.args(["tags", "delete", name]);
    let _ = cmd.output();
}

fn issue_id(value: &Value) -> Result<String> {
    value["key"]
        .as_str()
        .map(str::to_string)
        .context("issue JSON did not contain key")
}

fn create_live_issue(prefix: &str) -> Result<String> {
    let summary = unique_summary(prefix);
    let mut cmd = track_linear_json();
    cmd.args([
        "issue",
        "create",
        "-p",
        LINEAR_TEAM,
        "--title",
        &summary,
        "--body",
        "Temporary issue created by track Linear live tests",
    ]);
    let created = run_json(cmd)?;
    issue_id(&created)
}

fn custom_field_value<'a>(issue: &'a Value, name: &str) -> Option<&'a Value> {
    if name.eq_ignore_ascii_case("Status") {
        return issue.get("status");
    }
    if name.eq_ignore_ascii_case("Priority") {
        return issue.get("priority");
    }
    issue["attributes"].get(name)
}

fn issue_has_tag(issue: &Value, tag_name: &str) -> bool {
    issue["labels"].as_array().is_some_and(|labels| {
        labels
            .iter()
            .any(|label| label["name"].as_str() == Some(tag_name))
    })
}

fn link_id_matching(full_issue: &Value, link_type: &str, other_issue: &str) -> Option<String> {
    full_issue["relations"].as_array()?.iter().find_map(|rel| {
        let kind = rel["kind"].as_str()?;
        let native = rel["native_type"].as_str().unwrap_or_default();
        if kind != link_type && native != link_type {
            return None;
        }

        let has_other = rel["target_key"].as_str() == Some(other_issue)
            || rel["target_id"].as_str() == Some(other_issue);

        has_other.then(|| rel["id"].as_str().unwrap_or_default().to_string())
    })
}

#[test]
#[ignore]
fn test_linear_config_test_command() -> Result<()> {
    require_live_config!(Ok(()));

    let mut cmd = track_linear();
    cmd.args(["config", "test"]);
    let stdout = String::from_utf8(run_success(cmd)?)?;
    ensure!(
        stdout.contains("connected "),
        "expected compact connected receipt, got: {stdout}"
    );
    Ok(())
}

#[test]
#[ignore]
fn test_linear_project_list_get_and_fields() -> Result<()> {
    require_live_config!(Ok(()));

    let mut cmd = track_linear_json();
    cmd.args(["project", "list"]);
    let teams = run_jsonl(cmd)?;
    ensure!(
        teams
            .iter()
            .any(|team| { team["key"].as_str().is_some_and(|key| key == LINEAR_TEAM) }),
        "team {LINEAR_TEAM} was not present in project list"
    );

    let mut cmd = track_linear_json();
    cmd.args(["project", "get", LINEAR_TEAM]);
    let team = run_json(cmd)?;
    ensure!(
        team["key"].as_str() == Some(LINEAR_TEAM),
        "project get did not resolve team key {LINEAR_TEAM}"
    );

    let mut cmd = track_linear_json();
    cmd.args(["project", "fields", LINEAR_TEAM]);
    let schema = run_json(cmd)?;
    ensure!(
        schema["status_field_name"].as_str() == Some("Status"),
        "expected status_field_name == Status"
    );
    ensure!(
        schema["states"].as_array().is_some_and(|s| !s.is_empty()),
        "states missing from ProjectSchema"
    );
    ensure!(
        schema["priorities"]
            .as_array()
            .is_some_and(|p| !p.is_empty()),
        "priorities missing from ProjectSchema"
    );
    let names = schema["fields"]
        .as_array()
        .context("schema.fields was not an array")?
        .iter()
        .filter_map(|field| field["name"].as_str())
        .collect::<Vec<_>>();
    ensure!(names.contains(&"Labels"), "Linear Labels field missing");
    ensure!(names.contains(&"Project"), "Linear Project field missing");
    ensure!(names.contains(&"Estimate"), "Estimate field missing");
    ensure!(names.contains(&"Due Date"), "Due Date field missing");
    Ok(())
}

#[test]
#[ignore]
fn test_linear_issue_search_read_only() -> Result<()> {
    require_live_config!(Ok(()));

    let mut cmd = track_linear_json();
    cmd.args([
        "issue",
        "search",
        &format!("project: {LINEAR_TEAM} #Unresolved"),
        "--limit",
        "5",
    ]);
    let issues = run_jsonl(cmd)?;
    ensure!(issues.len() <= 5, "issue search exceeded requested limit");

    // Both spellings are documented. A length bound alone accepts an empty
    // result when a broken parser sends the team clause to full-text search.
    let mut cmd = track_linear_json();
    cmd.args([
        "issue",
        "search",
        &format!("team:{LINEAR_TEAM} #Unresolved"),
        "--limit",
        "5",
    ]);
    let compact = run_jsonl(cmd)?;
    ensure!(
        issues
            .iter()
            .map(|i| &i["key"])
            .eq(compact.iter().map(|i| &i["key"])),
        "spaced team search and compact team search differed"
    );

    let mut cmd = track_linear_json();
    cmd.args([
        "issue",
        "search",
        &format!("project: {LINEAR_TEAM} #Unresolved"),
        "--limit",
        "1",
        "--skip",
        "1",
    ]);
    let skipped = run_jsonl(cmd)?;
    ensure!(
        skipped.len() == usize::from(issues.len() > 1)
            && skipped.first().map(|i| &i["key"]) == issues.get(1).map(|i| &i["key"]),
        "skip 1 did not return the second issue"
    );
    Ok(())
}

#[test]
#[ignore]
fn test_linear_tag_lifecycle() -> Result<()> {
    require_live_config!(Ok(()));

    let label = unique_slug("label");
    let renamed = format!("{label}-renamed");
    let labels_to_cleanup = vec![label.clone(), renamed.clone()];

    let result = (|| -> Result<()> {
        let mut cmd = track_linear_json();
        cmd.args([
            "tags",
            "create",
            &label,
            "--tag-color",
            "#f2c94c",
            "--description",
            "Temporary label created by track Linear live tests",
        ]);
        let created = run_json(cmd)?;
        ensure!(created["name"].as_str() == Some(label.as_str()));

        let mut cmd = track_linear_json();
        cmd.args([
            "tags",
            "update",
            &label,
            "--new-name",
            &renamed,
            "--tag-color",
            "#2f80ed",
        ]);
        let updated = run_json(cmd)?;
        ensure!(updated["name"].as_str() == Some(renamed.as_str()));

        let mut cmd = track_linear_json();
        cmd.args(["tags", "list"]);
        let tags = run_jsonl(cmd)?;
        ensure!(
            tags.iter()
                .any(|tag| tag["name"].as_str() == Some(renamed.as_str())),
            "renamed label was not present in tag list"
        );

        let mut cmd = track_linear();
        cmd.args(["tags", "delete", &renamed]);
        run_success(cmd)?;
        Ok(())
    })();

    for label in labels_to_cleanup {
        delete_tag_best_effort(&label);
    }

    result
}

#[test]
#[ignore]
fn test_linear_issue_lifecycle_fields_comments_states_and_delete() -> Result<()> {
    require_live_config!(Ok(()));

    let summary = unique_summary("issue");
    let updated_summary = format!("{summary} updated");
    let label = unique_slug("issue-label");
    let mut issues_to_cleanup = Vec::new();
    let mut labels_to_cleanup = vec![label.clone()];

    let result = (|| -> Result<()> {
        let mut cmd = track_linear_json();
        cmd.args(["tags", "create", &label, "--tag-color", "#27ae60"]);
        run_json(cmd)?;

        let mut cmd = track_linear_json();
        cmd.args([
            "issue",
            "create",
            "-p",
            LINEAR_TEAM,
            "--summary",
            &summary,
            "--description",
            "Temporary issue created by track live tests",
            "--priority",
            "Medium",
            "--tag",
            &label,
            "--validate",
        ]);
        let created = run_json(cmd)?;
        let id = issue_id(&created)?;
        issues_to_cleanup.push(id.clone());
        ensure!(created["title"].as_str() == Some(summary.as_str()));
        ensure!(
            issue_has_tag(&created, &label),
            "created issue did not include label"
        );
        ensure!(
            custom_field_value(&created, "Priority").and_then(|field| field["name"].as_str())
                == Some("Medium"),
            "created issue did not include Medium priority"
        );
        ensure!(
            custom_field_value(&created, "Project").and_then(|field| field["value"].as_str())
                == Some(LINEAR_PROJECT),
            "created issue did not include default Linear project association"
        );

        let comment = "Linear live test comment";
        let mut cmd = track_linear_json();
        cmd.args(["issue", "comment", &id, "--message", comment]);
        let created_comment = run_json(cmd)?;
        ensure!(created_comment["body"].as_str() == Some(comment));

        let mut cmd = track_linear_json();
        cmd.args(["issue", "comments", &id, "--limit", "5"]);
        let comments = run_jsonl(cmd)?;
        ensure!(
            comments
                .iter()
                .any(|entry| entry["body"].as_str() == Some(comment)),
            "created comment was not returned by issue comments"
        );

        let mut cmd = track_linear_json();
        cmd.args([
            "issue",
            "update",
            &id,
            "--summary",
            &updated_summary,
            "--priority",
            "High",
            "--tag",
            &label,
        ]);
        let updated = run_json(cmd)?;
        ensure!(updated["title"].as_str() == Some(updated_summary.as_str()));
        ensure!(
            custom_field_value(&updated, "Priority").and_then(|field| field["name"].as_str())
                == Some("High"),
            "updated issue did not include High priority"
        );

        let mut cmd = track_linear_json();
        cmd.args(["issue", "start", &id]);
        run_json(cmd)?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "done", &id]);
        run_json(cmd)?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "get", &id]);
        let done = run_json(cmd)?;
        ensure!(
            custom_field_value(&done, "Status").and_then(|field| field["stage"].as_str())
                == Some("done"),
            "issue done did not move issue to a resolved Linear state"
        );

        Ok(())
    })();

    for issue in issues_to_cleanup.iter().rev() {
        delete_issue_best_effort(issue);
    }
    for label in labels_to_cleanup.drain(..).rev() {
        delete_tag_best_effort(&label);
    }

    result
}

#[test]
#[ignore]
fn test_linear_parent_relation_link_unlink_and_delete() -> Result<()> {
    require_live_config!(Ok(()));

    let mut issues_to_cleanup = Vec::new();

    let result = (|| -> Result<()> {
        let parent = create_live_issue("parent")?;
        issues_to_cleanup.push(parent.clone());
        let child = create_live_issue("child")?;
        issues_to_cleanup.push(child.clone());
        let related = create_live_issue("relation")?;
        issues_to_cleanup.push(related.clone());

        let mut cmd = track_linear_json();
        cmd.args(["issue", "link", &child, &parent, "--type", "subtask"]);
        run_json(cmd)?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "get", &child, "--full"]);
        let child_full = run_json(cmd)?;
        let parent_link = link_id_matching(&child_full, "parent", &parent)
            .context("child issue did not report parent link")?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "unlink", &child, &parent_link]);
        run_json(cmd)?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "get", &child, "--full"]);
        let child_unlinked = run_json(cmd)?;
        ensure!(
            link_id_matching(&child_unlinked, "parent", &parent).is_none(),
            "parent link was still present after unlink"
        );

        let mut cmd = track_linear_json();
        cmd.args(["issue", "link", &parent, &related, "--type", "relates"]);
        run_json(cmd)?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "get", &parent, "--full"]);
        let parent_full = run_json(cmd)?;
        let relation_link = link_id_matching(&parent_full, "related", &related)
            .context("source issue did not report related link")?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "unlink", &parent, &relation_link]);
        run_json(cmd)?;

        let mut cmd = track_linear_json();
        cmd.args(["issue", "get", &parent, "--full"]);
        let parent_unlinked = run_json(cmd)?;
        ensure!(
            link_id_matching(&parent_unlinked, "related", &related).is_none(),
            "relation link was still present after unlink"
        );

        Ok(())
    })();

    for issue in issues_to_cleanup.iter().rev() {
        delete_issue_best_effort(issue);
    }

    result
}
