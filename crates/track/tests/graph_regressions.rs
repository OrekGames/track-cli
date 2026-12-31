//! Check native writes for v2 aliases and v3 canonical relations through both entry points.
mod common;
use common::http::{MockHttp, Request, Response};
use common::{parse_json_bytes, temp_dir, track_in};
use serde_json::json;

fn fixture(req: &Request) -> Response {
    if req.path() == "/api/graphql" {
        let body = req.body_json();
        let child = body["query"].as_str().unwrap().split('"').nth(1).unwrap();
        return Response::ok(
            json!({"data":{"workItemUpdate":{"workItem":{"id": child},"errors":[]}}}).to_string(),
        );
    }
    if req.method != "GET" {
        return Response::ok("{}".to_owned());
    }
    if req.path().ends_with("/links") {
        let mut links = Vec::new();
        for name in [
            "Depend",
            "Subtask",
            "Relates",
            "Duplicate",
            "Needs",
            "Partner",
            "Copy",
            "Custom",
        ] {
            for dir in ["INWARD", "OUTWARD", "BOTH"] {
                links.push(json!({"id":format!("{name}-{dir}"),"direction":dir,
                    "linkType":{"id":name,"name":name},"issues":[]}));
            }
        }
        return Response::ok(json!(links).to_string());
    }
    let number: u64 = req.path().rsplit('/').next().unwrap().parse().unwrap();
    Response::ok(
        json!({
            "id":1000+number, "number":number, "iid":number, "project_id":1,
            "title":"QA","state":"open","labels":[],"assignees":[],
            "created_at":"2025-01-01T00:00:00Z","updated_at":"2025-01-02T00:00:00Z"
        })
        .to_string(),
    )
}

fn check(backend: &str, name: &str, canonical: &str, mappings: &str, expected: impl Fn(&Request)) {
    let (a, b) = match backend {
        "gitlab" | "github" => ("42", "43"),
        _ => ("LAB-1", "LAB-2"),
    };
    for mode in ["direct", "apply", "dry-run"] {
        let dir = temp_dir();
        let server = MockHttp::start(5, fixture);
        let mut cmd = track_in(&dir);
        cmd.args(["-b", backend, "--no-cache", "-o", "jsonl"]);
        match backend {
            "youtrack" => cmd
                .env("YOUTRACK_URL", server.url())
                .env("YOUTRACK_TOKEN", "fixture"),
            "jira" => cmd
                .env("JIRA_URL", server.url())
                .env("JIRA_EMAIL", "fixture@example.invalid")
                .env("JIRA_TOKEN", "fixture"),
            "gitlab" => cmd
                .env("GITLAB_URL", format!("{}/api/v4", server.url()))
                .env("GITLAB_PROJECT_ID", "1")
                .env("GITLAB_TOKEN", "fixture"),
            "github" => cmd
                .env("GITHUB_API_URL", server.url())
                .env("GITHUB_OWNER", "o")
                .env("GITHUB_REPO", "r")
                .env("GITHUB_TOKEN", "fixture"),
            _ => unreachable!(),
        };
        if !mappings.is_empty() {
            let config = dir.join("links.toml");
            std::fs::write(&config, format!("[{backend}.link_mappings]\n{mappings}")).unwrap();
            cmd.arg("--config").arg(config);
        }
        if mode == "direct" {
            cmd.args(["issue", "link", a, b, "-t", name]);
        } else {
            cmd.args(["apply", "-"]).write_stdin(
                json!({"version":3,"operations":[
                    {"op":"link","from":a,"to":b,"kind":name}
                ]})
                .to_string(),
            );
            if mode == "dry-run" {
                cmd.arg("--dry-run");
            }
        }
        let output = cmd.assert().success();
        let result = parse_json_bytes(&output.get_output().stdout);
        let writes: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|req| req.method != "GET")
            .collect();
        if mode == "dry-run" {
            assert!(writes.is_empty(), "{backend} {name} {mode}");
            assert_eq!(result["results"][0]["status"], "planned");
            continue;
        }
        assert_eq!(writes.len(), 1, "{backend} {name} {mode}");
        expected(&writes[0]);
        if mode == "direct" {
            assert_eq!(result["kind"], canonical, "{backend} {name}");
        } else {
            assert_eq!(result["results"][0]["status"], "linked");
        }
    }
}

#[test]
fn youtrack_legacy_direction_selects_the_correct_bucket() {
    for (name, canonical, bucket) in [
        ("depends", "blocked_by", "Depend-OUTWARD"),
        (" DeP ", "blocked_by", "Depend-OUTWARD"),
        ("required", "blocks", "Depend-INWARD"),
        (" Required-For ", "blocks", "Depend-INWARD"),
        ("blocks", "blocks", "Depend-INWARD"),
        ("blocked_by", "blocked_by", "Depend-OUTWARD"),
        ("duplicate", "duplicates", "Duplicate-OUTWARD"),
        ("duplicated-by", "duplicated_by", "Duplicate-INWARD"),
        ("relates", "relates_to", "Relates-BOTH"),
        ("Custom", "Custom", "Custom-BOTH"),
    ] {
        check("youtrack", name, canonical, "", |req| {
            assert_eq!(
                req.path(),
                format!("/api/issues/LAB-1/links/{bucket}/issues"),
                "{name}"
            );
            assert_eq!(req.body_json(), json!({"idReadable":"LAB-2"}));
        });
    }
}

#[test]
fn youtrack_configured_legacy_mapping_respects_canonical_precedence() {
    let config = r#"depends="Needs"
required="Needs"
blocks="Depend"
relates="Partner"
duplicated-by="Copy""#;
    for (name, canonical, bucket) in [
        ("depends", "blocked_by", "Needs-OUTWARD"),
        ("blocked_by", "blocked_by", "Needs-OUTWARD"),
        ("required-for", "blocks", "Depend-INWARD"),
        ("relates", "relates_to", "Partner-BOTH"),
        ("duplicated-by", "duplicated_by", "Copy-INWARD"),
    ] {
        check("youtrack", name, canonical, config, |req| {
            assert_eq!(
                req.path(),
                format!("/api/issues/LAB-1/links/{bucket}/issues"),
                "{name}"
            );
            assert_eq!(req.body_json(), json!({"idReadable":"LAB-2"}));
        });
    }
}

#[test]
fn jira_honors_v2_type_mappings_and_endpoint_order() {
    let config = r#"relates="Partner"
duplicated-by="Copy"
required="Needed"
depends="Requires"
blocks="Blocks""#;
    for (name, canonical, native, outward, inward) in [
        ("relates", "relates_to", "Partner", "LAB-1", "LAB-2"),
        ("duplicated-by", "duplicated_by", "Copy", "LAB-1", "LAB-2"),
        ("required-for", "blocked_by", "Needed", "LAB-1", "LAB-2"),
        ("depends", "blocks", "Blocks", "LAB-2", "LAB-1"),
        ("blocked_by", "blocked_by", "Needed", "LAB-1", "LAB-2"),
        ("duplicate", "duplicates", "Duplicate", "LAB-2", "LAB-1"),
        ("custom", "custom", "custom", "LAB-1", "LAB-2"),
    ] {
        check("jira", name, canonical, config, |req| {
            assert_eq!(req.path(), "/rest/api/3/issueLink");
            assert_eq!(
                req.body_json(),
                json!({"type":{"name":native},
                "outwardIssue":{"key":outward},"inwardIssue":{"key":inward}}),
                "{name}"
            );
        });
    }
}

#[test]
fn gitlab_required_for_uses_the_blocked_by_endpoint_and_mapping() {
    for (config, kind) in [("", "is_blocked_by"), (r#"required="blocks""#, "blocks")] {
        check("gitlab", "required-for", "blocked_by", config, |req| {
            assert_eq!(req.path(), "/api/v4/projects/1/issues/42/links");
            assert_eq!(
                req.body_json(),
                json!({"target_project_id":"1","target_issue_iid":43,"link_type":kind})
            );
        });
    }
}

#[test]
fn hierarchy_aliases_write_the_child_and_parent_in_the_right_order() {
    for (name, kind, parent, child) in [
        ("subtask-of", "child_of", 2, 1),
        ("parent-of", "parent_of", 1, 2),
    ] {
        check("youtrack", name, kind, "", |req| {
            assert_eq!(
                req.path(),
                format!("/api/issues/LAB-{child}/links/Subtask-INWARD/issues")
            );
            assert_eq!(
                req.body_json(),
                json!({"idReadable":format!("LAB-{parent}")})
            );
        });
        check("jira", name, kind, "", |req| {
            assert_eq!(req.method, "PUT");
            assert_eq!(req.path(), format!("/rest/api/3/issue/LAB-{child}"));
            assert_eq!(
                req.body_json(),
                json!({"fields":{"parent":{"key":format!("LAB-{parent}")}}})
            );
        });
        check("github", name, kind, "", |req| {
            assert_eq!(
                req.path(),
                format!("/repos/o/r/issues/{}/sub_issues", 41 + parent)
            );
            assert_eq!(
                req.body_json(),
                json!({"sub_issue_id":1041+child,"replace_parent":true})
            );
        });
        check("gitlab", name, kind, "", |req| {
            assert_eq!(req.path(), "/api/graphql");
            let body = req.body_json();
            let query = body["query"].as_str().unwrap();
            assert!(
                query.contains(&format!(r#"id: "gid://gitlab/Issue/{}""#, 1041 + child)),
                "{query}"
            );
            assert!(
                query.contains(&format!(
                    r#"parentId: "gid://gitlab/Issue/{}""#,
                    1041 + parent
                )),
                "{query}"
            );
        });
    }
}
