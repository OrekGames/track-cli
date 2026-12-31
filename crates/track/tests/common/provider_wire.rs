//! Stateful loopback responses for backend_contracts. A step takes effect
//! only when its method, destination and full input match the wire contract.
use super::{
    STEPS, Step,
    common::{
        http::{MockHttp, Request, Response},
        track_in,
    },
};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub enum Provider {
    YouTrack,
    Jira,
    GitHub,
    GitLab,
    Linear,
}
use Provider::*;

const TIME: &str = "2026-01-01T00:00:00Z";

fn adf(text: &str) -> Value {
    json!({"type":"doc","version":1,"content":[
        {"type":"paragraph","content":[{"type":"text","text":text}]}
    ]})
}

fn operation(query: &str) -> &str {
    query
        .split_whitespace()
        .nth(1)
        .unwrap()
        .split('(')
        .next()
        .unwrap()
}

fn mutation(req: &Request) -> Option<Value> {
    if req.method == "GET" {
        return None;
    }
    if req.path() == "/" && req.method == "POST" {
        let payload = req.body_json();
        let query = payload["query"].as_str().unwrap().trim();
        if query.starts_with("query ") {
            return None;
        }
        assert!(query.starts_with("mutation "));
        return Some(json!(["mutation", operation(query), payload["variables"]]));
    }
    Some(json!([req.method, req.path(), req.body_json()]))
}

pub fn writes(server: &MockHttp) -> Vec<Value> {
    server.requests().iter().filter_map(mutation).collect()
}

impl Provider {
    // Project, canonical item address, target address, supported relation.
    pub fn scope(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            GitHub => ("o/r", "o/r#42", "o/r#43", "parent_of"),
            GitLab => ("1", "#42", "#43", "blocks"),
            _ => ("LAB", "LAB-1", "LAB-2", "blocks"),
        }
    }

    pub fn command(self, dir: &Path, server: &MockHttp) -> assert_cmd::Command {
        let mut cmd = track_in(dir);
        let url = server.url();
        let backend = match self {
            YouTrack => {
                cmd.env("YOUTRACK_URL", url)
                    .env("YOUTRACK_TOKEN", "fixture");
                "youtrack"
            }
            Jira => {
                cmd.env("JIRA_URL", url)
                    .env("JIRA_EMAIL", "fixture@example.invalid")
                    .env("JIRA_TOKEN", "fixture");
                "jira"
            }
            GitHub => {
                cmd.env("GITHUB_API_URL", url)
                    .env("GITHUB_OWNER", "o")
                    .env("GITHUB_REPO", "r")
                    .env("GITHUB_TOKEN", "fixture");
                "github"
            }
            GitLab => {
                cmd.env("GITLAB_URL", format!("{url}/api/v4"))
                    .env("GITLAB_PROJECT_ID", "1")
                    .env("GITLAB_TOKEN", "fixture");
                "gitlab"
            }
            Linear => {
                cmd.env("LINEAR_API_URL", url)
                    .env("LINEAR_TOKEN", "fixture");
                "linear"
            }
        };
        cmd.args(["-b", backend, "--no-cache", "-o", "jsonl"]);
        cmd
    }

    pub fn writes(self) -> [Value; STEPS.len()] {
        match self {
            YouTrack => [
                json!(["POST","/api/issues",{"project":{"id":"0-5"},"summary":"First","description":"Details"}]),
                json!(["POST","/api/issues/LAB-1",{"summary":"Second"}]),
                json!(["POST","/api/issues/LAB-1",{"description":null}]),
                json!(["POST","/api/commands",{"issues":[{"idReadable":"LAB-1"}],"query":"Workflow: Done"}]),
                json!(["POST","/api/issues/LAB-1/comments",{"text":"Ready"}]),
                json!(["POST","/api/issues/LAB-1/links/in/issues",{"idReadable":"LAB-2"}]),
            ],
            Jira => [
                json!(["POST","/rest/api/3/issue",{"fields":{"project":{"key":"LAB"},"issuetype":{"name":"Task"},"summary":"First","description":adf("Details")}}]),
                json!(["PUT","/rest/api/3/issue/LAB-1",{"fields":{"summary":"Second"}}]),
                json!(["PUT","/rest/api/3/issue/LAB-1",{"fields":{"description":null}}]),
                json!(["POST","/rest/api/3/issue/LAB-1/transitions",{"transition":{"id":"12"}}]),
                json!(["POST","/rest/api/3/issue/LAB-1/comment",{"body":adf("Ready")}]),
                json!(["POST","/rest/api/3/issueLink",{"type":{"name":"Blocks"},"inwardIssue":{"key":"LAB-1"},"outwardIssue":{"key":"LAB-2"}}]),
            ],
            GitHub => [
                json!(["POST","/repos/o/r/issues",{"title":"First","body":"Details"}]),
                json!(["PATCH","/repos/o/r/issues/42",{"title":"Second"}]),
                json!(["PATCH","/repos/o/r/issues/42",{"body":""}]),
                json!(["PATCH","/repos/o/r/issues/42",{"state":"closed","state_reason":"completed"}]),
                json!(["POST","/repos/o/r/issues/42/comments",{"body":"Ready"}]),
                json!(["POST","/repos/o/r/issues/42/sub_issues",{"sub_issue_id":1043,"replace_parent":true}]),
            ],
            GitLab => [
                json!(["POST","/api/v4/projects/1/issues",{"title":"First","description":"Details"}]),
                json!(["PUT","/api/v4/projects/1/issues/42",{"title":"Second"}]),
                json!(["PUT","/api/v4/projects/1/issues/42",{"description":""}]),
                json!(["PUT","/api/v4/projects/1/issues/42",{"state_event":"close"}]),
                json!(["POST","/api/v4/projects/1/issues/42/notes",{"body":"Ready"}]),
                json!(["POST","/api/v4/projects/1/issues/42/links",{"target_project_id":"1","target_issue_iid":43,"link_type":"blocks"}]),
            ],
            Linear => [
                json!(["mutation","IssueCreate",{"input":{"teamId":"team","title":"First","description":"Details"}}]),
                json!(["mutation","IssueUpdate",{"id":"a","input":{"title":"Second"}}]),
                json!(["mutation","IssueUpdate",{"id":"a","input":{"description":null}}]),
                json!(["mutation","IssueUpdate",{"id":"a","input":{"stateId":"shipped"}}]),
                json!(["mutation","CommentCreate",{"input":{"issueId":"a","body":"Ready"}}]),
                json!(["mutation","IssueRelationCreate",{"input":{"issueId":"a","relatedIssueId":"b","type":"blocks"}}]),
            ],
        }
    }

    pub fn server(self) -> MockHttp {
        let mut steps = STEPS.into_iter().zip(self.writes());
        let mut item = Issue::default();
        MockHttp::start(160, move |req| {
            if let Some(actual) = mutation(req) {
                let Some((step, expected)) = steps.next() else {
                    return Response::status(400, "unexpected mutation");
                };
                if actual != expected {
                    return Response::status(400, "unexpected input");
                }
                match step {
                    Step::Create => {
                        item.title = "First";
                        item.body = Some("Details");
                    }
                    Step::Rename => item.title = "Second",
                    Step::Clear => item.body = None,
                    Step::Complete => item.done = true,
                    Step::Comment | Step::Link => {}
                }
            }
            let body = match self {
                YouTrack => item.youtrack(req),
                Jira => item.jira(req),
                GitHub => item.github(req),
                GitLab => item.gitlab(req),
                Linear => item.linear(req),
            };
            Response::ok(body.to_string())
        })
    }
}

#[derive(Default)]
struct Issue {
    title: &'static str,
    body: Option<&'static str>,
    done: bool,
}

impl Issue {
    fn youtrack(&self, req: &Request) -> Value {
        let project = json!({"id":"0-5","shortName":"LAB","name":"Lab"});
        match req.path() {
            "/api/admin/projects" => json!([project]),
            "/api/admin/projects/0-5/customFields" => json!([{
                "id":"1-1","canBeEmpty":false,"field":{"name":"Workflow","fieldType":{"id":"state[1]"}},
                "bundle":{"values":[{"name":"Open"},{"name":"Done","isResolved":true}]}
            }]),
            "/api/admin/projects/0-5/team" => json!({"users":[]}),
            "/api/issues" | "/api/issues/LAB-1" => json!({
                "id":"2-1","idReadable":"LAB-1","summary":self.title,"description":self.body,"project":project,
                "created":1000,"updated":1000,"customFields":[{"$type":"StateIssueCustomField",
                    "name":"Workflow","value":{"name":if self.done {"Done"} else {"Open"},"isResolved":self.done}}]
            }),
            "/api/issues/LAB-1/comments" => json!({"id":"1","text":"Ready"}),
            "/api/issues/LAB-1/links" => json!([{"id":"in","direction":"INWARD",
                "linkType":{"id":"4-0","name":"Depend"},"issues":[]}]),
            "/api/commands" | "/api/issues/LAB-1/links/in/issues" => json!({}),
            path => panic!("unexpected YouTrack path {path}"),
        }
    }

    fn jira(&self, req: &Request) -> Value {
        let project = json!({"id":"101","key":"LAB","name":"Lab"});
        let todo = json!({"id":"1","name":"To Do","statusCategory":{"key":"new","name":"To Do"}});
        let done = json!({"id":"2","name":"Done","statusCategory":{"key":"done","name":"Done"}});
        match req.path().strip_prefix("/rest/api/3").unwrap() {
            "/project" => json!([project]),
            "/project/LAB" => project,
            "/project/LAB/statuses" | "/project/101/statuses" => {
                json!([{"id":"10","name":"Task","statuses":[todo,done]}])
            }
            "/field"
            | "/priority"
            | "/user/assignable/search"
            | "/project/LAB/components"
            | "/project/101/components" => json!([]),
            "/issue" => json!({"id":"200","key":"LAB-1"}),
            "/issue/LAB-1" => json!({"id":"200","key":"LAB-1","fields":{
                "project":project,"summary":self.title,"description":self.body.map(adf),
                "issuetype":{"id":"10","name":"Task"},"status":if self.done {done} else {todo},
                "created":TIME,"updated":TIME
            }}),
            "/issue/LAB-1/transitions" => {
                json!({"transitions":[{"id":"12","name":"Close","to":done}]})
            }
            "/issue/LAB-1/comment" => json!({"id":"1","body":adf("Ready")}),
            "/issueLink" => json!({}),
            path => panic!("unexpected Jira path {path}"),
        }
    }

    fn github(&self, req: &Request) -> Value {
        match req.path() {
            "/repos/o/r" => json!({"id":1,"name":"r","full_name":"o/r"}),
            "/repos/o/r/issues" | "/repos/o/r/issues/42" | "/repos/o/r/issues/43" => {
                let n = if req.path().ends_with("/43") { 43 } else { 42 };
                json!({"id":1000+n,"number":n,"title":self.title,"body":self.body,
                    "state":if self.done {"closed"} else {"open"},"created_at":TIME,"updated_at":TIME})
            }
            "/repos/o/r/issues/42/comments" => json!({"id":1,"body":"Ready","created_at":TIME}),
            "/repos/o/r/issues/42/sub_issues" => json!({}),
            path => panic!("unexpected GitHub path {path}"),
        }
    }

    fn gitlab(&self, req: &Request) -> Value {
        match req.path().strip_prefix("/api/v4/projects/1").unwrap() {
            "/users" => json!([]),
            "/issues" | "/issues/42" => json!({
                "id":1042,"iid":42,"project_id":1,"title":self.title,"description":self.body,
                "state":if self.done {"closed"} else {"opened"},"created_at":TIME,"updated_at":TIME
            }),
            "/issues/42/notes" => json!({"id":1,"body":"Ready"}),
            "/issues/42/links" => json!({}),
            path => panic!("unexpected GitLab path {path}"),
        }
    }

    fn linear(&self, req: &Request) -> Value {
        let body = req.body_json();
        let query = body["query"].as_str().unwrap();
        let team = json!({"id":"team","key":"LAB","name":"Lab"});
        let states = json!([
            {"id":"open","name":"Backlog","type":"unstarted","position":0},
            {"id":"shipped","name":"Shipped","type":"completed","position":1},
        ]);
        let connection =
            |nodes: Value| json!({"nodes":nodes,"pageInfo":{"hasNextPage":false,"endCursor":null}});
        let issue = |other| {
            json!({
                "id":if other {"b"} else {"a"},"identifier":if other {"LAB-2"} else {"LAB-1"},
                "title":self.title,"description":self.body,"team":team,"labels":connection(json!([])),
                "state":states[usize::from(self.done)],"createdAt":TIME,"updatedAt":TIME
            })
        };
        let data = match operation(query) {
            "Team" => json!({"team":team}),
            "Teams" => json!({"teams":connection(json!([team]))}),
            "TeamDetails" => json!({"team":{"key":"LAB","states":connection(states),
                "members":connection(json!([])),"labels":connection(json!([])),"projects":connection(json!([]))}}),
            "TeamConn" => {
                json!({"team":{"connection":connection(if query.contains("connection: states(") {states} else {json!([])})}})
            }
            "IssueLabels" => json!({"issueLabels":connection(json!([]))}),
            "Issue" => json!({"issue":issue(body["variables"]["id"]=="LAB-2")}),
            "IssueCreate" => json!({"issueCreate":{"success":true,"issue":issue(false)}}),
            "IssueUpdate" => json!({"issueUpdate":{"success":true,"issue":issue(false)}}),
            "CommentCreate" => {
                json!({"commentCreate":{"success":true,"comment":{"id":"1","body":"Ready","createdAt":TIME}}})
            }
            "IssueRelationCreate" => json!({"issueRelationCreate":{"success":true,"issueRelation":{
                "id":"1","type":"blocks","issue":issue(false),"relatedIssue":issue(true)
            }}}),
            op => panic!("unexpected Linear operation {op}"),
        };
        json!({"data":data})
    }
}
