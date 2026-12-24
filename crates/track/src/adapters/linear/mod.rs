//! Linear GraphQL v3.0 adapter mapping directly into canonical domain types.

mod models;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use chrono::NaiveDate;
use serde::de::DeserializeOwned;
use serde_json::{Number, Value, json};
use ureq::Agent;

use crate::adapters::http::{self, Response};
use crate::domain::activity::{Comment, HistoryEvent, canonical_field_name};
use crate::domain::error::{DomainError, DomainResult};
use crate::domain::graph::{LinkTypeDef, LinkTypeMap, Relation, RelationKind};
use crate::domain::item::{
    ActorRef, AttributeValue, LabelRef, Priority, PriorityLevel, ProjectRef, StageCategory,
    UpsertLabel, WorkItem, WorkflowStatus,
};
use crate::domain::mutation::{
    BodyPatch, CreateWorkItem, LabelPatch, Patch, TransitionRequest, TransitionTarget,
    WorkItemPatch,
};
use crate::domain::query::{AssigneeFilter, FilterSpec, Page, PageReq, QueryInput, SortOrder};
use crate::domain::schema::{
    FieldSchemaDef, FieldValueType, Project, ProjectSchema, StatusSchemaDef,
};
use crate::domain::strings::unicode_eq_ignore_case;
use crate::ports::{
    Backend, Capabilities, CorePort, DeletablePort, FilterCaps, GraphPort, HistoryPort,
    LabelWritePort,
};

use models::*;

pub const DEFAULT_LINEAR_API_URL: &str = "https://api.linear.app/graphql";

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 10_000;

const ISSUE_FIELDS: &str = r#"
    id
    identifier
    title
    description
    priority
    priorityLabel
    estimate
    dueDate
    url
    createdAt
    updatedAt
    completedAt
    canceledAt
    team { id key name description }
    state { id name type position }
    assignee { id name displayName email }
    creator { id name displayName email }
    cycle { id number name }
    project { id name slugId description }
    parent { id identifier title }
    labels(first: 100) {
      nodes { id name color description }
      pageInfo { hasNextPage endCursor }
    }
"#;

const ISSUE_REF_FIELDS: &str = "id identifier title";
const TEAM_FIELDS: &str = "id key name description";
const WORKFLOW_STATE_FIELDS: &str = "id name type position";
const USER_FIELDS: &str = "id name displayName email";
const LABEL_FIELDS: &str = "id name color description";
const PROJECT_FIELDS: &str = "id name slugId description";

const LINK_TYPE_DEFAULTS: &[(&str, &str)] = &[
    ("relates", "related"),
    ("relates_to", "related"),
    ("depends", "blocks"),
    ("required", "blocks"),
    ("blocks", "blocks"),
    ("blocked_by", "blocks"),
    ("duplicates", "duplicate"),
    ("duplicated-by", "duplicate"),
    ("duplicated_by", "duplicate"),
];

fn linear_capabilities() -> &'static Capabilities {
    static CAPS: OnceLock<Capabilities> = OnceLock::new();
    CAPS.get_or_init(|| Capabilities {
        backend_kind: Cow::Borrowed("linear"),
        filter: FilterCaps {
            stages: true,
            statuses: true,
            priorities: true,
            kinds: false,
            assignee: true,
            labels: true,
            milestone: true,
            parent_key: true,
            text: true,
            updated_since: true,
            ready_dag: false,
        },
        deletable_items: true,
        relation_kinds: BTreeSet::from([
            RelationKind::Blocks,
            RelationKind::ParentOf,
            RelationKind::RelatesTo,
            RelationKind::Duplicates,
        ]),
        unlink: true,
        knowledge_base: false,
        knowledge_hierarchy: false,
        knowledge_comments: false,
        history: true,
        item_attachments: false,
        comment_attachments: false,
        atomic_batch: false,
        label_write: true,
        schema_ddl: false,
        optimistic_locking: false,
    })
}

/// Linear GraphQL v3.0 adapter.
pub struct LinearAdapter {
    agent: Agent,
    api_url: String,
    token: String,
    default_team: Option<String>,
    default_linear_project: Option<String>,
    link_types: LinkTypeMap,
}

impl LinearAdapter {
    pub fn new(token: &str, use_system_certs: bool) -> Self {
        Self::with_base_url(DEFAULT_LINEAR_API_URL, token, use_system_certs)
    }

    pub fn with_base_url(api_url: &str, token: &str, use_system_certs: bool) -> Self {
        Self {
            agent: http::agent(use_system_certs),
            api_url: api_url.to_string(),
            token: token.to_string(),
            default_team: None,
            default_linear_project: None,
            link_types: LinkTypeMap::new(LINK_TYPE_DEFAULTS, HashMap::new()),
        }
    }

    pub fn with_defaults(
        mut self,
        default_team: Option<String>,
        default_linear_project: Option<String>,
    ) -> Self {
        self.default_team = default_team;
        self.default_linear_project = default_linear_project;
        self
    }

    pub fn with_link_mappings(mut self, mappings: HashMap<String, String>) -> Self {
        self.link_types = LinkTypeMap::new(LINK_TYPE_DEFAULTS, mappings);
        self
    }

    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    fn graphql<T, V>(&self, query: &str, variables: V) -> DomainResult<T>
    where
        T: DeserializeOwned,
        V: serde::Serialize,
    {
        let request = GraphQlRequest { query, variables };
        let response = self
            .agent
            .post(&self.api_url)
            .header("Authorization", &self.token)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send_json(&request)
            .map_err(|err| http::map_ureq_err_redacted(err, &self.token))?;
        self.parse_graphql_response(response)
    }

    fn parse_graphql_response<T: DeserializeOwned>(&self, response: Response) -> DomainResult<T> {
        if response.status().as_u16() == 429 {
            return Err(rate_limited());
        }
        let envelope: GraphQlResponse<T> =
            http::read_json(http::check_response(response, error_message)?)?;
        if let Some(errors) = envelope.errors
            && !errors.is_empty()
        {
            if errors.iter().any(|error| {
                error
                    .extensions
                    .as_ref()
                    .and_then(|e| e.code.as_deref())
                    .is_some_and(|code| code.eq_ignore_ascii_case("RATELIMITED"))
            }) {
                return Err(rate_limited());
            }
            let message = errors
                .into_iter()
                .map(|error| http::without_secret(&error.message, &self.token))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(DomainError::Api {
                status: 200,
                message,
            });
        }
        envelope.data.ok_or_else(|| DomainError::Api {
            status: 200,
            message: "Linear GraphQL response did not contain data".to_string(),
        })
    }

    fn get_issue_raw(&self, id: &str) -> DomainResult<LinearIssue> {
        #[derive(serde::Deserialize)]
        struct Data {
            issue: Option<LinearIssue>,
        }
        let query = format!("query Issue($id: String!) {{ issue(id: $id) {{ {ISSUE_FIELDS} }} }}");
        let data: Data = self.graphql(&query, json!({ "id": id }))?;
        data.issue
            .ok_or_else(|| DomainError::ItemNotFound(id.to_string()))
    }

    fn list_teams_raw(&self) -> DomainResult<Vec<LinearTeam>> {
        #[derive(serde::Deserialize)]
        struct Data {
            teams: LinearConnection<LinearTeam>,
        }
        let query = format!(
            "query Teams($first: Int!, $after: String) {{ teams(first: $first, after: $after) {{ nodes {{ {TEAM_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }} }}"
        );
        collect_pages("teams", None, |after| {
            let data: Data = self.graphql(&query, json!({ "first": PAGE_SIZE, "after": after }))?;
            Ok(data.teams)
        })
    }

    fn get_team_raw(&self, id: &str) -> DomainResult<LinearTeam> {
        #[derive(serde::Deserialize)]
        struct Data {
            team: Option<LinearTeam>,
        }
        let query = format!("query Team($id: String!) {{ team(id: $id) {{ {TEAM_FIELDS} }} }}");
        match self.graphql::<Data, _>(&query, json!({ "id": id })) {
            Ok(data) => {
                if let Some(team) = data.team {
                    return Ok(team);
                }
            }
            Err(DomainError::Api { status, .. }) if status != 429 => {}
            Err(DomainError::ProjectNotFound(_)) => {}
            Err(other) => return Err(other),
        }
        self.list_teams_raw()?
            .into_iter()
            .find(|team| team_matches(team, id))
            .ok_or_else(|| DomainError::ProjectNotFound(id.to_string()))
    }

    fn resolve_team_id(&self, identifier: &str) -> DomainResult<String> {
        Ok(self.get_team_raw(identifier)?.id)
    }

    fn get_team_details(&self, id: &str) -> DomainResult<LinearTeamDetails> {
        #[derive(Debug, serde::Deserialize)]
        struct Data {
            team: Option<LinearTeamDetails>,
        }
        let query = format!(
            r#"
            query TeamDetails($id: String!) {{
              team(id: $id) {{
                {TEAM_FIELDS}
                states(first: {PAGE_SIZE}) {{ nodes {{ {WORKFLOW_STATE_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }}
                members(first: {PAGE_SIZE}) {{ nodes {{ {USER_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }}
                labels(first: {PAGE_SIZE}) {{ nodes {{ {LABEL_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }}
                projects(first: {PAGE_SIZE}) {{ nodes {{ {PROJECT_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }}
              }}
            }}
            "#
        );
        let data: Data = self.graphql(&query, json!({ "id": id }))?;
        let mut team = data
            .team
            .ok_or_else(|| DomainError::ProjectNotFound(id.to_string()))?;
        self.fetch_remaining_team_nodes(id, "states", WORKFLOW_STATE_FIELDS, &mut team.states)?;
        self.fetch_remaining_team_nodes(id, "members", USER_FIELDS, &mut team.members)?;
        self.fetch_remaining_team_nodes(id, "labels", LABEL_FIELDS, &mut team.labels)?;
        self.fetch_remaining_team_nodes(id, "projects", PROJECT_FIELDS, &mut team.projects)?;
        Ok(team)
    }

    fn list_team_connection<T: DeserializeOwned>(
        &self,
        team_id: &str,
        connection: &str,
        node_fields: &str,
        after: Option<String>,
    ) -> DomainResult<Vec<T>> {
        #[derive(serde::Deserialize)]
        #[serde(bound(deserialize = "T: DeserializeOwned"))]
        struct TeamConn<T> {
            connection: LinearConnection<T>,
        }
        #[derive(serde::Deserialize)]
        #[serde(bound(deserialize = "T: DeserializeOwned"))]
        struct Data<T> {
            team: Option<TeamConn<T>>,
        }
        let query = format!(
            "query TeamConn($id: String!, $first: Int!, $after: String) {{ team(id: $id) {{ connection: {connection}(first: $first, after: $after) {{ nodes {{ {node_fields} }} pageInfo {{ hasNextPage endCursor }} }} }} }}"
        );
        collect_pages(&format!("team {connection}"), after, |after| {
            let data: Data<T> = self.graphql(
                &query,
                json!({ "id": team_id, "first": PAGE_SIZE, "after": after }),
            )?;
            data.team
                .map(|t| t.connection)
                .ok_or_else(|| DomainError::ProjectNotFound(team_id.to_string()))
        })
    }

    fn fetch_remaining_team_nodes<T: DeserializeOwned>(
        &self,
        team_id: &str,
        connection: &str,
        node_fields: &str,
        first_page: &mut LinearConnection<T>,
    ) -> DomainResult<()> {
        if first_page.page_info.has_next_page {
            let after = first_page.page_info.end_cursor.clone();
            let rest = self.list_team_connection(team_id, connection, node_fields, after)?;
            first_page.nodes.extend(rest);
        }
        Ok(())
    }

    fn list_team_states(&self, team_id: &str) -> DomainResult<Vec<LinearWorkflowState>> {
        self.list_team_connection(team_id, "states", WORKFLOW_STATE_FIELDS, None)
    }

    fn list_team_members(&self, team_id: &str) -> DomainResult<Vec<LinearUser>> {
        self.list_team_connection(team_id, "members", USER_FIELDS, None)
    }

    fn list_team_labels(&self, team_id: &str) -> DomainResult<Vec<LinearIssueLabel>> {
        self.list_team_connection(team_id, "labels", LABEL_FIELDS, None)
    }

    fn list_team_projects(&self, team_id: &str) -> DomainResult<Vec<LinearProject>> {
        self.list_team_connection(team_id, "projects", PROJECT_FIELDS, None)
    }

    fn list_issue_labels_raw(&self, team_id: Option<&str>) -> DomainResult<Vec<LinearIssueLabel>> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueLabels")]
            issue_labels: LinearConnection<LinearIssueLabel>,
        }
        let query = r#"
            query IssueLabels($first: Int!, $after: String, $filter: IssueLabelFilter) {
              issueLabels(first: $first, after: $after, filter: $filter) {
                nodes { id name color description }
                pageInfo { hasNextPage endCursor }
              }
            }
        "#;
        let filter = filter_with_team(team_id);
        collect_pages("issue labels", None, |after| {
            let data: Data = self.graphql(
                query,
                json!({ "first": PAGE_SIZE, "after": after, "filter": filter }),
            )?;
            Ok(data.issue_labels)
        })
    }

    fn find_label(&self, team_id: &str, name_or_id: &str) -> DomainResult<LinearIssueLabel> {
        self.list_team_labels(team_id)?
            .into_iter()
            .find(|l| l.id == name_or_id || unicode_eq_ignore_case(&l.name, name_or_id))
            .ok_or_else(|| {
                DomainError::InvalidInput(format!("Linear label '{name_or_id}' not found in team"))
            })
    }

    fn find_project(&self, team_id: &str, name_or_id_or_slug: &str) -> DomainResult<LinearProject> {
        self.list_team_projects(team_id)?
            .into_iter()
            .find(|p| {
                p.id == name_or_id_or_slug
                    || p.slug_id
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(name_or_id_or_slug))
                    || unicode_eq_ignore_case(&p.name, name_or_id_or_slug)
            })
            .ok_or_else(|| DomainError::ProjectNotFound(name_or_id_or_slug.to_string()))
    }

    fn find_user(&self, team_id: &str, login_or_name: &str) -> DomainResult<LinearUser> {
        if login_or_name.eq_ignore_ascii_case("me") {
            return self.viewer();
        }
        self.list_team_members(team_id)?
            .into_iter()
            .find(|u| user_matches(u, login_or_name))
            .ok_or_else(|| {
                DomainError::InvalidInput(format!(
                    "Linear user '{login_or_name}' not found in team"
                ))
            })
    }

    fn viewer(&self) -> DomainResult<LinearUser> {
        #[derive(serde::Deserialize)]
        struct Data {
            viewer: LinearUser,
        }
        let data: Data = self.graphql(
            "query Viewer { viewer { id name displayName email } }",
            json!({}),
        )?;
        Ok(data.viewer)
    }

    fn search_issues_page(
        &self,
        filter: Option<Value>,
        term: Option<&str>,
        order_by: Option<&str>,
        first: usize,
        after: Option<String>,
    ) -> DomainResult<(Vec<LinearIssue>, Option<u64>, LinearPageInfo)> {
        #[derive(serde::Deserialize)]
        struct SearchData {
            #[serde(rename = "searchIssues")]
            search_issues: LinearConnection<LinearIssue>,
        }
        #[derive(serde::Deserialize)]
        struct IssuesData {
            issues: LinearConnection<LinearIssue>,
        }

        let first = first.clamp(1, 100);
        if let Some(term) = term
            && !term.trim().is_empty()
        {
            let query = format!(
                r#"
                query SearchIssues($term: String!, $first: Int!, $after: String, $filter: IssueFilter) {{
                  searchIssues(term: $term, first: $first, after: $after, filter: $filter) {{
                    totalCount
                    nodes {{ {ISSUE_FIELDS} }}
                    pageInfo {{ hasNextPage endCursor }}
                  }}
                }}
                "#
            );
            let data: SearchData = self.graphql(
                &query,
                json!({ "term": term, "first": first, "after": after, "filter": filter }),
            )?;
            return Ok((
                data.search_issues.nodes,
                data.search_issues.total_count,
                data.search_issues.page_info,
            ));
        }

        let order = order_by.unwrap_or("updatedAt");
        let query = format!(
            r#"
            query Issues($first: Int!, $after: String, $filter: IssueFilter) {{
              issues(first: $first, after: $after, filter: $filter, orderBy: {order}) {{
                nodes {{ {ISSUE_FIELDS} }}
                pageInfo {{ hasNextPage endCursor }}
              }}
            }}
            "#
        );
        let data: IssuesData = self.graphql(
            &query,
            json!({ "first": first, "after": after, "filter": filter }),
        )?;
        Ok((data.issues.nodes, None, data.issues.page_info))
    }

    fn create_issue_raw(&self, input: &LinearIssueCreateInput) -> DomainResult<LinearIssue> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueCreate")]
            issue_create: LinearIssuePayload,
        }
        let query = format!(
            "mutation IssueCreate($input: IssueCreateInput!) {{ issueCreate(input: $input) {{ success issue {{ {ISSUE_FIELDS} }} }} }}"
        );
        let data: Data = self.graphql(&query, json!({ "input": input }))?;
        issue_from_payload(data.issue_create, "issueCreate")
    }

    fn update_issue_raw(
        &self,
        id: &str,
        input: &LinearIssueUpdateInput,
    ) -> DomainResult<LinearIssue> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueUpdate")]
            issue_update: LinearIssuePayload,
        }
        let query = format!(
            "mutation IssueUpdate($id: String!, $input: IssueUpdateInput!) {{ issueUpdate(id: $id, input: $input) {{ success issue {{ {ISSUE_FIELDS} }} }} }}"
        );
        let data: Data = self.graphql(&query, json!({ "id": id, "input": input }))?;
        issue_from_payload(data.issue_update, "issueUpdate")
    }

    fn add_comment_raw(&self, issue_id: &str, body: &str) -> DomainResult<LinearComment> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "commentCreate")]
            comment_create: LinearCommentPayload,
        }
        let query = r#"
            mutation CommentCreate($input: CommentCreateInput!) {
              commentCreate(input: $input) {
                success
                comment { id body createdAt user { id name displayName email } }
              }
            }
        "#;
        let data: Data = self.graphql(
            query,
            json!({ "input": LinearCommentCreateInput { issue_id: issue_id.to_string(), body: body.to_string() } }),
        )?;
        if data.comment_create.success {
            data.comment_create.comment.ok_or_else(|| DomainError::Api {
                status: 400,
                message: "Linear commentCreate returned no comment".to_string(),
            })
        } else {
            Err(DomainError::Api {
                status: 400,
                message: "Linear commentCreate returned success=false".to_string(),
            })
        }
    }

    fn get_comments_page_raw(
        &self,
        issue_id: &str,
        first: usize,
        after: Option<&str>,
    ) -> DomainResult<(Vec<LinearComment>, LinearPageInfo)> {
        #[derive(serde::Deserialize)]
        struct IssueComments {
            comments: LinearConnection<LinearComment>,
        }
        #[derive(serde::Deserialize)]
        struct Data {
            issue: Option<IssueComments>,
        }
        let query = r#"
            query IssueComments($id: String!, $first: Int!, $after: String) {
              issue(id: $id) {
                comments(first: $first, after: $after) {
                  nodes { id body createdAt user { id name displayName email } }
                  pageInfo { hasNextPage endCursor }
                }
              }
            }
        "#;
        let data: Data = self.graphql(
            query,
            json!({ "id": issue_id, "first": first.clamp(1, 100), "after": after }),
        )?;
        let issue = data
            .issue
            .ok_or_else(|| DomainError::ItemNotFound(issue_id.to_string()))?;
        Ok((issue.comments.nodes, issue.comments.page_info))
    }

    fn get_issue_history_page_raw(
        &self,
        issue_id: &str,
        first: usize,
        after: Option<&str>,
    ) -> DomainResult<(Vec<LinearIssueHistory>, LinearPageInfo)> {
        #[derive(serde::Deserialize)]
        struct IssueHistory {
            history: LinearConnection<LinearIssueHistory>,
        }
        #[derive(serde::Deserialize)]
        struct Data {
            issue: Option<IssueHistory>,
        }
        let query = r#"
            query IssueHistory($id: String!, $first: Int!, $after: String) {
              issue(id: $id) {
                history(first: $first, after: $after) {
                  nodes {
                    createdAt
                    actor { id name displayName email }
                    fromState { name }
                    toState { name }
                    fromAssignee { id displayName name email }
                    toAssignee { id displayName name email }
                    fromPriority
                    toPriority
                    fromTitle
                    toTitle
                  }
                  pageInfo { hasNextPage endCursor }
                }
              }
            }
        "#;
        let data: Data = self.graphql(
            query,
            json!({ "id": issue_id, "first": first.clamp(1, 100), "after": after }),
        )?;
        let issue = data
            .issue
            .ok_or_else(|| DomainError::ItemNotFound(issue_id.to_string()))?;
        Ok((issue.history.nodes, issue.history.page_info))
    }

    fn get_issue_relations_raw(&self, issue_id: &str) -> DomainResult<LinearIssueRelations> {
        #[derive(Debug, serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct IssueRelationsData {
            parent: Option<LinearIssueRef>,
            children: LinearConnection<LinearIssueRef>,
            relations: LinearConnection<LinearIssueRelation>,
            inverse_relations: LinearConnection<LinearIssueRelation>,
        }
        #[derive(Debug, serde::Deserialize)]
        struct Data {
            issue: Option<IssueRelationsData>,
        }
        let query = format!(
            r#"
            query IssueRelations($id: String!) {{
              issue(id: $id) {{
                parent {{ {ISSUE_REF_FIELDS} }}
                children(first: 100) {{ nodes {{ {ISSUE_REF_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }}
                relations(first: 100) {{ nodes {{ id type issue {{ {ISSUE_REF_FIELDS} }} relatedIssue {{ {ISSUE_REF_FIELDS} }} }} pageInfo {{ hasNextPage endCursor }} }}
                inverseRelations(first: 100) {{ nodes {{ id type issue {{ {ISSUE_REF_FIELDS} }} relatedIssue {{ {ISSUE_REF_FIELDS} }} }} pageInfo {{ hasNextPage endCursor }} }}
              }}
            }}
            "#
        );
        let data: Data = self.graphql(&query, json!({ "id": issue_id }))?;
        let issue = data
            .issue
            .ok_or_else(|| DomainError::ItemNotFound(issue_id.to_string()))?;
        let mut relations = issue.relations.nodes;
        relations.extend(issue.inverse_relations.nodes);
        Ok(LinearIssueRelations {
            parent: issue.parent,
            children: issue.children.nodes,
            relations,
        })
    }

    fn resolve_state_id(&self, team_id: &str, target: &TransitionTarget) -> DomainResult<String> {
        let mut states = self.list_team_states(team_id)?;
        states.sort_by(|l, r| {
            l.position
                .partial_cmp(&r.position)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        match target {
            TransitionTarget::StatusName(name) => {
                if let Some(state) = states
                    .iter()
                    .find(|s| unicode_eq_ignore_case(&s.name, name))
                {
                    return Ok(state.id.clone());
                }
                if let Some(target_type) = state_type_alias(name)
                    && let Some(state) = states.iter().find(|s| s.state_type == target_type)
                {
                    return Ok(state.id.clone());
                }
                let names = states
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(DomainError::InvalidInput(format!(
                    "Invalid Linear state '{name}'. Valid states: {names}"
                )))
            }
            TransitionTarget::Stage { stage } => {
                let candidates = stage_to_linear_types(*stage);
                for candidate in candidates {
                    if let Some(state) = states.iter().find(|s| s.state_type == *candidate) {
                        return Ok(state.id.clone());
                    }
                }
                Err(DomainError::InvalidInput(format!(
                    "No Linear workflow state matches stage '{stage}'"
                )))
            }
        }
    }

    fn resolve_label_ids(&self, team_id: &str, labels: &[String]) -> DomainResult<Vec<String>> {
        labels
            .iter()
            .map(|name| Ok(self.find_label(team_id, name)?.id))
            .collect()
    }

    fn default_team_id_for_label_mutation(&self) -> DomainResult<String> {
        let team = self.default_team.as_deref().ok_or_else(|| {
            DomainError::InvalidInput(
                "Linear label create/update/delete requires a configured default team.".to_string(),
            )
        })?;
        self.resolve_team_id(team)
    }

    fn compile_filter_spec(
        &self,
        spec: &FilterSpec,
    ) -> DomainResult<(Option<Value>, Option<String>, Option<&'static str>)> {
        if spec.is_ready.is_some() {
            return Err(DomainError::UnsupportedFilter(
                "Linear does not support ready_dag filtering".to_string(),
            ));
        }
        if !spec.kinds_in.is_empty() {
            return Err(DomainError::UnsupportedFilter(
                "Linear does not support kinds_in filtering".to_string(),
            ));
        }

        let mut conditions: Vec<Value> = Vec::new();
        if let Some(project) = spec.project.as_deref() {
            let team_id = self.resolve_team_id(project)?;
            conditions.push(json!({ "team": { "id": { "eq": team_id } } }));
        }
        if !spec.stages_in.is_empty() {
            let types: Vec<&str> = spec
                .stages_in
                .iter()
                .flat_map(|s| stage_to_linear_types(*s).iter().copied())
                .collect();
            conditions.push(json!({ "state": { "type": { "in": types } } }));
        }
        if !spec.stages_not_in.is_empty() {
            let types: Vec<&str> = spec
                .stages_not_in
                .iter()
                .flat_map(|s| stage_to_linear_types(*s).iter().copied())
                .collect();
            conditions.push(json!({ "state": { "type": { "nin": types } } }));
        }
        if !spec.statuses_in.is_empty() {
            let ors: Vec<Value> = spec
                .statuses_in
                .iter()
                .map(|name| json!({ "state": { "name": { "eqIgnoreCase": name } } }))
                .collect();
            conditions.push(if ors.len() == 1 {
                ors.into_iter().next().unwrap()
            } else {
                json!({ "or": ors })
            });
        }
        if !spec.priorities_in.is_empty() {
            let nums: Vec<i64> = spec
                .priorities_in
                .iter()
                .map(|p| priority_level_to_linear(*p))
                .collect();
            conditions.push(json!({ "priority": { "in": nums } }));
        }
        if let Some(assignee) = &spec.assignee {
            match assignee {
                AssigneeFilter::Me => {
                    let viewer = self.viewer()?;
                    conditions.push(json!({ "assignee": { "id": { "eq": viewer.id } } }));
                }
                AssigneeFilter::Unassigned => {
                    conditions.push(json!({ "assignee": { "null": true } }));
                }
                AssigneeFilter::User(u) => {
                    conditions.push(json!({
                        "or": [
                            { "assignee": { "name": { "eqIgnoreCase": u } } },
                            { "assignee": { "displayName": { "eqIgnoreCase": u } } },
                            { "assignee": { "email": { "eqIgnoreCase": u } } }
                        ]
                    }));
                }
            }
        }
        for label in &spec.labels_all {
            conditions.push(json!({ "labels": { "name": { "eqIgnoreCase": label } } }));
        }
        if !spec.labels_any.is_empty() {
            let ors: Vec<Value> = spec
                .labels_any
                .iter()
                .map(|l| json!({ "labels": { "name": { "eqIgnoreCase": l } } }))
                .collect();
            conditions.push(if ors.len() == 1 {
                ors.into_iter().next().unwrap()
            } else {
                json!({ "or": ors })
            });
        }
        if let Some(milestone) = spec.milestone.as_deref() {
            conditions.push(json!({
                "or": [
                    { "project": { "name": { "eqIgnoreCase": milestone } } },
                    { "cycle": { "name": { "eqIgnoreCase": milestone } } }
                ]
            }));
        }
        if let Some(parent_key) = spec.parent_key.as_deref() {
            let parent = self.get_issue_raw(parent_key)?;
            conditions.push(json!({ "parent": { "id": { "eq": parent.id } } }));
        }
        if let Some(updated_since) = spec.updated_since {
            conditions.push(json!({ "updatedAt": { "gte": updated_since.to_rfc3339() } }));
        }

        let order_by = match spec.sort {
            Some(SortOrder::CreatedDesc) => Some("createdAt"),
            Some(SortOrder::UpdatedDesc) | None => Some("updatedAt"),
            Some(SortOrder::PriorityDesc) => None,
        };
        let filter = match conditions.len() {
            0 => None,
            1 => conditions.pop(),
            _ => Some(json!({ "and": conditions })),
        };
        Ok((filter, spec.text.clone(), order_by))
    }
}

impl Backend for LinearAdapter {
    fn capabilities(&self) -> &Capabilities {
        linear_capabilities()
    }

    fn as_deletable(&self) -> Option<&dyn DeletablePort> {
        Some(self)
    }

    fn as_graph(&self) -> Option<&dyn GraphPort> {
        Some(self)
    }

    fn as_history(&self) -> Option<&dyn HistoryPort> {
        Some(self)
    }

    fn as_label_write(&self) -> Option<&dyn LabelWritePort> {
        Some(self)
    }
}

impl CorePort for LinearAdapter {
    fn identity(&self) -> DomainResult<Option<ActorRef>> {
        Ok(Some(linear_user_to_actor(&self.viewer()?)))
    }

    fn web_url(&self, item_key: Option<&str>) -> DomainResult<String> {
        if let Some(key) = item_key {
            if let Some(url) = self.get_issue_raw(key)?.url {
                return Ok(url);
            }
            return Ok(format!("https://linear.app/issue/{key}"));
        }
        if let Some(team) = self.default_team.as_deref() {
            return Ok(format!("https://linear.app/team/{team}/active"));
        }
        Ok("https://linear.app".to_string())
    }

    fn list_projects(&self) -> DomainResult<Vec<Project>> {
        Ok(self
            .list_teams_raw()?
            .into_iter()
            .map(linear_team_to_project)
            .collect())
    }

    fn get_project(&self, key_or_id: &str) -> DomainResult<Project> {
        Ok(linear_team_to_project(self.get_team_raw(key_or_id)?))
    }

    fn resolve_project_key(&self, identifier: &str) -> DomainResult<String> {
        Ok(self.get_team_raw(identifier)?.key)
    }

    fn project_schema(&self, project_key: &str) -> DomainResult<ProjectSchema> {
        let team_id = self.resolve_team_id(project_key)?;
        let details = self.get_team_details(&team_id)?;
        Ok(team_details_to_schema(&details))
    }

    fn list_labels(&self, project_key: Option<&str>) -> DomainResult<Vec<LabelRef>> {
        let labels = if let Some(key) = project_key {
            let team_id = self.resolve_team_id(key)?;
            self.list_team_labels(&team_id)?
        } else if let Some(team) = self.default_team.as_deref() {
            let team_id = self.resolve_team_id(team)?;
            self.list_team_labels(&team_id)?
        } else {
            self.list_issue_labels_raw(None)?
        };
        Ok(labels.into_iter().map(linear_label_to_ref).collect())
    }

    fn get_item(&self, key: &str) -> DomainResult<WorkItem> {
        Ok(linear_issue_to_item(self.get_issue_raw(key)?))
    }

    fn search_items(&self, query: &QueryInput, page: PageReq) -> DomainResult<Page<WorkItem>> {
        if page.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let (filter, term, order_by) = match query {
            QueryInput::Filter(spec) => self.compile_filter_spec(spec)?,
            QueryInput::Native { query, project } => {
                let mut parsed = parse_linear_native_query(query);
                if parsed.team.is_none() {
                    parsed.team = project.clone();
                }
                let team_id = parsed
                    .team
                    .as_deref()
                    .map(|t| self.resolve_team_id(t))
                    .transpose()?;
                let assignee_id = if parsed
                    .assignee
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case("me"))
                {
                    Some(self.viewer()?.id)
                } else {
                    None
                };
                let term = (!parsed.text.is_empty()).then(|| parsed.text.join(" "));
                (
                    build_filter_from_parsed(&parsed, team_id.as_deref(), assignee_id.as_deref()),
                    term,
                    Some("updatedAt"),
                )
            }
        };

        let (nodes, total, page_info) =
            self.search_issues_page(filter, term.as_deref(), order_by, page.limit, page.cursor)?;
        let items = nodes.into_iter().map(linear_issue_to_item).collect();
        let next_cursor = if page_info.has_next_page {
            page_info.end_cursor
        } else {
            None
        };
        Ok(Page {
            items,
            next_cursor,
            total,
        })
    }

    fn count_items(&self, query: &QueryInput) -> DomainResult<Option<u64>> {
        let (filter, term) = match query {
            QueryInput::Filter(spec) => {
                let (f, t, _) = self.compile_filter_spec(spec)?;
                (f, t)
            }
            QueryInput::Native { query, project } => {
                let mut parsed = parse_linear_native_query(query);
                if parsed.team.is_none() {
                    parsed.team = project.clone();
                }
                let team_id = parsed
                    .team
                    .as_deref()
                    .map(|t| self.resolve_team_id(t))
                    .transpose()?;
                let t = (!parsed.text.is_empty()).then(|| parsed.text.join(" "));
                (
                    build_filter_from_parsed(&parsed, team_id.as_deref(), None),
                    t,
                )
            }
        };
        let Some(term) = term.filter(|t| !t.trim().is_empty()) else {
            return Ok(None);
        };
        let (_, total, _) = self.search_issues_page(filter, Some(&term), None, 1, None)?;
        Ok(total)
    }

    fn create_item(&self, cmd: &CreateWorkItem) -> DomainResult<WorkItem> {
        let team_id = self.resolve_team_id(&cmd.project_key)?;
        let state_id = cmd
            .initial_status
            .as_ref()
            .map(|target| self.resolve_state_id(&team_id, target))
            .transpose()?;
        let priority = cmd
            .priority
            .as_deref()
            .map(|p| {
                parse_priority(p).ok_or_else(|| {
                    DomainError::InvalidInput(format!(
                        "Invalid Linear priority '{p}'. Valid values: No priority, Urgent, High, Medium, Low"
                    ))
                })
            })
            .transpose()?;
        let assignee_id = match cmd.assignees.as_slice() {
            [] => None,
            [one] => Some(self.find_user(&team_id, one)?.id),
            many => {
                return Err(DomainError::InvalidInput(format!(
                    "Linear supports at most one assignee, got {}",
                    many.len()
                )));
            }
        };
        let label_ids = if cmd.labels.is_empty() {
            None
        } else {
            Some(self.resolve_label_ids(&team_id, &cmd.labels)?)
        };
        let project_id = match cmd.milestone.as_deref().or_else(|| {
            cmd.attributes
                .get("Project")
                .and_then(|v| v.display_text())
                .as_deref()
                .map(|_| "")
        }) {
            Some(_) => {
                if let Some(m) = cmd.milestone.as_deref() {
                    Some(self.find_project(&team_id, m)?.id)
                } else if let Some(p) = cmd.attributes.get("Project").and_then(|v| v.display_text())
                {
                    Some(self.find_project(&team_id, &p)?.id)
                } else {
                    None
                }
            }
            None => self
                .default_linear_project
                .as_deref()
                .map(|p| self.find_project(&team_id, p).map(|proj| proj.id))
                .transpose()?,
        };
        let parent_id = cmd
            .parent_key
            .as_deref()
            .map(|parent| self.get_issue_raw(parent).map(|i| i.id))
            .transpose()?;

        let input = LinearIssueCreateInput {
            title: cmd.title.clone(),
            team_id,
            description: cmd.body.clone(),
            state_id,
            assignee_id,
            priority,
            label_ids,
            project_id,
            parent_id,
        };
        Ok(linear_issue_to_item(self.create_issue_raw(&input)?))
    }

    fn patch_item(&self, key: &str, patch: &WorkItemPatch) -> DomainResult<WorkItem> {
        let existing = self.get_issue_raw(key)?;
        let team_id = &existing.team.id;
        let mut input = LinearIssueUpdateInput {
            title: patch.title.clone(),
            ..Default::default()
        };

        match &patch.body {
            Patch::Unchanged => {}
            Patch::Clear => input.description = Some(None),
            Patch::Set(BodyPatch::Replace(md)) => input.description = Some(Some(md.clone())),
            Patch::Set(BodyPatch::Append(md)) => {
                let next = match existing.description.as_deref() {
                    Some(prev) if !prev.is_empty() => format!("{prev}{md}"),
                    _ => md.clone(),
                };
                input.description = Some(Some(next));
            }
        }

        match &patch.priority {
            Patch::Unchanged => {}
            Patch::Clear => input.priority = Some(0),
            Patch::Set(p) => {
                input.priority = Some(parse_priority(p).ok_or_else(|| {
                    DomainError::InvalidInput(format!(
                        "Invalid Linear priority '{p}'. Valid values: No priority, Urgent, High, Medium, Low"
                    ))
                })?);
            }
        }

        match &patch.assignees {
            Patch::Unchanged => {}
            Patch::Clear => input.assignee_id = Some(None),
            Patch::Set(list) => match list.as_slice() {
                [] => input.assignee_id = Some(None),
                [one] => input.assignee_id = Some(Some(self.find_user(team_id, one)?.id)),
                many => {
                    return Err(DomainError::InvalidInput(format!(
                        "Linear supports at most one assignee, got {}",
                        many.len()
                    )));
                }
            },
        }

        match &patch.labels {
            LabelPatch::Unchanged => {}
            LabelPatch::Replace(labels) => {
                input.label_ids = Some(self.resolve_label_ids(team_id, labels)?);
            }
            LabelPatch::Modify { add, remove } => {
                let mut ids: Vec<String> = existing
                    .labels
                    .nodes
                    .iter()
                    .filter(|l| {
                        !remove
                            .iter()
                            .any(|r| r == &l.id || unicode_eq_ignore_case(&l.name, r))
                    })
                    .map(|l| l.id.clone())
                    .collect();
                for name in add {
                    let id = self.find_label(team_id, name)?.id;
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                input.label_ids = Some(ids);
            }
        }

        match &patch.milestone {
            Patch::Unchanged => {}
            Patch::Clear => input.project_id = Some(None),
            Patch::Set(m) => input.project_id = Some(Some(self.find_project(team_id, m)?.id)),
        }

        match &patch.parent_key {
            Patch::Unchanged => {}
            Patch::Clear => input.parent_id = Some(None),
            Patch::Set(p) => input.parent_id = Some(Some(self.get_issue_raw(p)?.id)),
        }

        for (name, val) in &patch.attributes {
            if unicode_eq_ignore_case(name, "Project") {
                input.project_id = match val {
                    None => Some(None),
                    Some(v) => {
                        let text = v.display_text().ok_or_else(|| {
                            DomainError::InvalidInput("Invalid Linear Project value".to_string())
                        })?;
                        Some(Some(self.find_project(team_id, &text)?.id))
                    }
                };
            } else if unicode_eq_ignore_case(name, "Estimate") {
                input.estimate = match val {
                    None => Some(None),
                    Some(AttributeValue::Number(n)) => Some(n.as_f64()),
                    Some(v) => {
                        let text = v.display_text().unwrap_or_default();
                        let parsed = text.parse::<f64>().map_err(|_| {
                            DomainError::InvalidInput(format!(
                                "Invalid Linear Estimate '{text}': expected a number"
                            ))
                        })?;
                        Some(Some(parsed))
                    }
                };
            } else if unicode_eq_ignore_case(name, "Due Date") {
                input.due_date = match val {
                    None => Some(None),
                    Some(v) => Some(v.display_text()),
                };
            } else {
                return Err(DomainError::InvalidInput(format!(
                    "Linear does not support updating attribute '{name}'"
                )));
            }
        }

        Ok(linear_issue_to_item(
            self.update_issue_raw(&existing.id, &input)?,
        ))
    }

    fn transition_item(&self, key: &str, req: &TransitionRequest) -> DomainResult<WorkItem> {
        let existing = self.get_issue_raw(key)?;
        let state_id = self.resolve_state_id(&existing.team.id, &req.target)?;
        let updated = self.update_issue_raw(
            &existing.id,
            &LinearIssueUpdateInput {
                state_id: Some(state_id),
                ..Default::default()
            },
        )?;
        if let Some(comment) = req.comment.as_deref() {
            self.add_comment_raw(&existing.id, comment)?;
        }
        Ok(linear_issue_to_item(updated))
    }

    fn list_comments(&self, key: &str, page: PageReq) -> DomainResult<Page<Comment>> {
        if page.limit == 0 {
            return Ok(Page::from_items(Vec::new()));
        }
        let issue = self.get_issue_raw(key)?;
        let (nodes, page_info) =
            self.get_comments_page_raw(&issue.id, page.limit, page.cursor.as_deref())?;
        Ok(Page {
            items: nodes.into_iter().map(linear_comment_to_domain).collect(),
            next_cursor: page_info
                .has_next_page
                .then_some(page_info.end_cursor)
                .flatten(),
            total: None,
        })
    }

    fn add_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let issue = self.get_issue_raw(key)?;
        Ok(linear_comment_to_domain(
            self.add_comment_raw(&issue.id, body)?,
        ))
    }
}

impl DeletablePort for LinearAdapter {
    fn delete_item(&self, key: &str) -> DomainResult<()> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueDelete")]
            issue_delete: LinearDeletePayload,
        }
        let query = "mutation IssueDelete($id: String!, $permanentlyDelete: Boolean!) { issueDelete(id: $id, permanentlyDelete: $permanentlyDelete) { success } }";
        let data: Data = self.graphql(query, json!({ "id": key, "permanentlyDelete": false }))?;
        if data.issue_delete.success {
            Ok(())
        } else {
            Err(DomainError::Api {
                status: 400,
                message: "Linear issueDelete returned success=false".to_string(),
            })
        }
    }
}

impl GraphPort for LinearAdapter {
    fn list_link_types(&self) -> DomainResult<Vec<LinkTypeDef>> {
        Ok(linear_link_types())
    }

    fn list_relations(&self, key: &str) -> DomainResult<Vec<Relation>> {
        let issue = self.get_issue_raw(key)?;
        let relations = self.get_issue_relations_raw(&issue.id)?;
        Ok(linear_relations_to_domain(&issue.id, relations))
    }

    fn add_relation(&self, from: &str, kind: &RelationKind, to: &str) -> DomainResult<()> {
        match kind {
            RelationKind::ParentOf => {
                let parent = self.get_issue_raw(from)?;
                self.update_issue_raw(
                    to,
                    &LinearIssueUpdateInput {
                        parent_id: Some(Some(parent.id)),
                        ..Default::default()
                    },
                )?;
                return Ok(());
            }
            RelationKind::ChildOf => {
                let parent = self.get_issue_raw(to)?;
                self.update_issue_raw(
                    from,
                    &LinearIssueUpdateInput {
                        parent_id: Some(Some(parent.id)),
                        ..Default::default()
                    },
                )?;
                return Ok(());
            }
            _ => {}
        }

        let from_issue = self.get_issue_raw(from)?;
        let to_issue = self.get_issue_raw(to)?;
        let (issue_id, related_issue_id, relation_type) = match kind {
            RelationKind::Blocks => (&from_issue.id, &to_issue.id, "blocks".to_string()),
            RelationKind::BlockedBy => (&to_issue.id, &from_issue.id, "blocks".to_string()),
            RelationKind::Duplicates => (&from_issue.id, &to_issue.id, "duplicate".to_string()),
            RelationKind::DuplicatedBy => (&to_issue.id, &from_issue.id, "duplicate".to_string()),
            RelationKind::RelatesTo => (&from_issue.id, &to_issue.id, "related".to_string()),
            RelationKind::Custom(other) => {
                (&from_issue.id, &to_issue.id, self.link_types.resolve(other))
            }
            RelationKind::ParentOf | RelationKind::ChildOf => unreachable!(),
        };

        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueRelationCreate")]
            issue_relation_create: LinearIssueRelationPayload,
        }
        let query = format!(
            "mutation IssueRelationCreate($input: IssueRelationCreateInput!) {{ issueRelationCreate(input: $input) {{ success issueRelation {{ id type issue {{ {ISSUE_REF_FIELDS} }} relatedIssue {{ {ISSUE_REF_FIELDS} }} }} }} }}"
        );
        let input = LinearIssueRelationCreateInput {
            issue_id: issue_id.clone(),
            related_issue_id: related_issue_id.clone(),
            relation_type,
        };
        let data: Data = self.graphql(&query, json!({ "input": input }))?;
        if data.issue_relation_create.success && data.issue_relation_create.issue_relation.is_some()
        {
            Ok(())
        } else {
            Err(DomainError::Api {
                status: 400,
                message: "Linear issueRelationCreate failed".to_string(),
            })
        }
    }

    fn remove_relation(&self, from: &str, relation_id: &str) -> DomainResult<()> {
        if relation_id.starts_with("linear-parent:") {
            self.update_issue_raw(
                from,
                &LinearIssueUpdateInput {
                    parent_id: Some(None),
                    ..Default::default()
                },
            )?;
            return Ok(());
        }
        if let Some(child_id) = relation_id.strip_prefix("linear-child:") {
            self.update_issue_raw(
                child_id,
                &LinearIssueUpdateInput {
                    parent_id: Some(None),
                    ..Default::default()
                },
            )?;
            return Ok(());
        }
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueRelationDelete")]
            issue_relation_delete: LinearDeletePayload,
        }
        let query = "mutation IssueRelationDelete($id: String!) { issueRelationDelete(id: $id) { success } }";
        let data: Data = self.graphql(query, json!({ "id": relation_id }))?;
        if data.issue_relation_delete.success {
            Ok(())
        } else {
            Err(DomainError::Api {
                status: 400,
                message: "Linear issueRelationDelete returned success=false".to_string(),
            })
        }
    }
}

impl HistoryPort for LinearAdapter {
    fn list_history(&self, key: &str) -> DomainResult<Vec<HistoryEvent>> {
        let issue = self.get_issue_raw(key)?;
        let mut nodes = Vec::new();
        let mut after: Option<String> = None;
        let mut empty_pages = 0usize;

        for _ in 0..MAX_PAGES {
            let (page, page_info) =
                self.get_issue_history_page_raw(&issue.id, PAGE_SIZE, after.as_deref())?;
            let page_len = page.len();
            nodes.extend(page);
            if !page_info.has_next_page {
                return Ok(linear_history_to_events(nodes));
            }
            if page_len == 0 {
                empty_pages += 1;
                if empty_pages >= 5 {
                    return Err(DomainError::PaginationStalled(format!(
                        "issue '{key}' history returned 5 consecutive empty pages with hasNextPage=true"
                    )));
                }
            } else {
                empty_pages = 0;
            }
            let next_after = page_info.end_cursor;
            if next_after == after {
                return Err(DomainError::PaginationStalled(format!(
                    "issue '{key}' history cursor did not advance"
                )));
            }
            after = next_after;
        }
        Err(DomainError::PaginationStalled(format!(
            "issue '{key}' history did not terminate after {MAX_PAGES} pages"
        )))
    }
}

impl LabelWritePort for LinearAdapter {
    fn create_label(&self, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueLabelCreate")]
            issue_label_create: LinearIssueLabelPayload,
        }
        let team_id = self.default_team_id_for_label_mutation()?;
        let input = LinearIssueLabelCreateInput {
            team_id,
            name: cmd.name.clone(),
            color: cmd.color.clone(),
            description: cmd.description.clone(),
        };
        let query = "mutation IssueLabelCreate($input: IssueLabelCreateInput!) { issueLabelCreate(input: $input) { success issueLabel { id name color description } } }";
        let data: Data = self.graphql(query, json!({ "input": input }))?;
        Ok(linear_label_to_ref(label_from_payload(
            data.issue_label_create,
            "issueLabelCreate",
        )?))
    }

    fn update_label(&self, current_name: &str, cmd: &UpsertLabel) -> DomainResult<LabelRef> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueLabelUpdate")]
            issue_label_update: LinearIssueLabelPayload,
        }
        let team_id = self.default_team_id_for_label_mutation()?;
        let label = self.find_label(&team_id, current_name)?;
        let input = LinearIssueLabelUpdateInput {
            name: (cmd.name != current_name).then(|| cmd.name.clone()),
            color: cmd.color.clone(),
            description: cmd.description.clone(),
        };
        let query = "mutation IssueLabelUpdate($id: String!, $input: IssueLabelUpdateInput!) { issueLabelUpdate(id: $id, input: $input) { success issueLabel { id name color description } } }";
        let data: Data = self.graphql(query, json!({ "id": label.id, "input": input }))?;
        Ok(linear_label_to_ref(label_from_payload(
            data.issue_label_update,
            "issueLabelUpdate",
        )?))
    }

    fn delete_label(&self, name: &str) -> DomainResult<()> {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "issueLabelDelete")]
            issue_label_delete: LinearDeletePayload,
        }
        let team_id = self.default_team_id_for_label_mutation()?;
        let label = self.find_label(&team_id, name)?;
        let query =
            "mutation IssueLabelDelete($id: String!) { issueLabelDelete(id: $id) { success } }";
        let data: Data = self.graphql(query, json!({ "id": label.id }))?;
        if data.issue_label_delete.success {
            Ok(())
        } else {
            Err(DomainError::Api {
                status: 400,
                message: "Linear issueLabelDelete returned success=false".to_string(),
            })
        }
    }
}

// ==================== Conversions & Helpers ====================

fn linear_state_type_to_stage(state_type: &str) -> StageCategory {
    match state_type {
        "triage" => StageCategory::Triage,
        "backlog" | "unstarted" => StageCategory::Todo,
        "started" => StageCategory::InProgress,
        "completed" => StageCategory::Done,
        "canceled" => StageCategory::Canceled,
        _ => StageCategory::Todo,
    }
}

fn stage_to_linear_types(stage: StageCategory) -> &'static [&'static str] {
    match stage {
        StageCategory::Triage => &["triage"],
        StageCategory::Todo => &["unstarted", "backlog"],
        StageCategory::InProgress | StageCategory::Blocked | StageCategory::Review => &["started"],
        StageCategory::Done => &["completed"],
        StageCategory::Canceled => &["canceled"],
    }
}

fn linear_priority_to_level(priority: i64) -> PriorityLevel {
    match priority {
        1 => PriorityLevel::Urgent,
        2 => PriorityLevel::High,
        3 => PriorityLevel::Normal,
        4 => PriorityLevel::Low,
        _ => PriorityLevel::None,
    }
}

fn priority_level_to_linear(level: PriorityLevel) -> i64 {
    match level {
        PriorityLevel::Urgent => 1,
        PriorityLevel::High => 2,
        PriorityLevel::Normal => 3,
        PriorityLevel::Low => 4,
        PriorityLevel::None => 0,
    }
}

fn priority_label(priority: i64) -> &'static str {
    match priority {
        1 => "Urgent",
        2 => "High",
        3 => "Medium",
        4 => "Low",
        _ => "No priority",
    }
}

fn parse_priority(value: &str) -> Option<i64> {
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "none" | "no priority" => Some(0),
        "1" | "urgent" => Some(1),
        "2" | "high" => Some(2),
        "3" | "medium" | "normal" => Some(3),
        "4" | "low" => Some(4),
        _ => None,
    }
}

fn state_type_alias(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "develop" | "started" | "start" | "in progress" | "progress" => Some("started"),
        "done" | "complete" | "completed" | "resolved" | "closed" => Some("completed"),
        _ => None,
    }
}

fn format_cycle(cycle: &LinearCycle) -> String {
    cycle.name.clone().unwrap_or_else(|| {
        let label = cycle
            .number
            .map(format_estimate)
            .unwrap_or_else(|| cycle.id.clone());
        format!("Cycle {label}")
    })
}

fn format_estimate(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn number_from_f64(value: f64) -> Option<Number> {
    if value.is_finite() && value.fract() == 0.0 {
        Some(Number::from(value as i64))
    } else {
        Number::from_f64(value)
    }
}

fn linear_user_to_actor(user: &LinearUser) -> ActorRef {
    ActorRef {
        id: Some(user.id.clone()),
        handle: user.email.clone().unwrap_or_else(|| user.name.clone()),
        name: Some(
            user.display_name
                .clone()
                .unwrap_or_else(|| user.name.clone()),
        ),
    }
}

fn linear_team_to_project(team: LinearTeam) -> Project {
    Project {
        id: team.id,
        key: team.key,
        name: team.name,
        description: team.description,
    }
}

fn linear_label_to_ref(label: LinearIssueLabel) -> LabelRef {
    LabelRef {
        id: Some(label.id),
        name: label.name,
        color: label.color,
        description: label.description,
    }
}

fn linear_comment_to_domain(comment: LinearComment) -> Comment {
    Comment {
        id: comment.id,
        body: comment.body,
        author: comment.user.as_ref().map(linear_user_to_actor),
        created_at: Some(comment.created_at),
    }
}

fn linear_issue_to_item(issue: LinearIssue) -> WorkItem {
    let status = match &issue.state {
        Some(state) => WorkflowStatus {
            name: state.name.clone(),
            stage: linear_state_type_to_stage(&state.state_type),
        },
        None => WorkflowStatus {
            name: "Unknown".to_string(),
            stage: StageCategory::Todo,
        },
    };
    let priority = if issue.priority == 0 && issue.priority_label.is_none() {
        None
    } else {
        Some(Priority {
            name: issue
                .priority_label
                .unwrap_or_else(|| priority_label(issue.priority).to_string()),
            level: linear_priority_to_level(issue.priority),
        })
    };

    let mut attributes = BTreeMap::new();
    let cycle_display = issue.cycle.as_ref().map(format_cycle);
    let project_name = issue.project.as_ref().map(|p| p.name.clone());
    let milestone = cycle_display.clone().or_else(|| project_name.clone());

    if let Some(proj) = project_name {
        attributes.insert("Project".to_string(), AttributeValue::Enum(proj));
    }
    if let Some(cycle) = cycle_display {
        attributes.insert("Cycle".to_string(), AttributeValue::Enum(cycle));
    }
    if let Some(estimate) = issue.estimate
        && let Some(num) = number_from_f64(estimate)
    {
        attributes.insert("Estimate".to_string(), AttributeValue::Number(num));
    }
    if let Some(due_date) = issue.due_date.filter(|d| !d.is_empty()) {
        let val = NaiveDate::parse_from_str(&due_date, "%Y-%m-%d")
            .map(AttributeValue::Date)
            .unwrap_or(AttributeValue::Text(due_date));
        attributes.insert("Due Date".to_string(), val);
    }
    if let Some(creator) = &issue.creator {
        attributes.insert(
            "Creator".to_string(),
            AttributeValue::User(linear_user_to_actor(creator)),
        );
    }

    let assignees = issue
        .assignee
        .as_ref()
        .map(|u| vec![linear_user_to_actor(u)])
        .unwrap_or_default();
    let labels = issue
        .labels
        .nodes
        .into_iter()
        .map(linear_label_to_ref)
        .collect();
    let version = Some(issue.updated_at.to_rfc3339());

    WorkItem {
        id: issue.id,
        key: issue.identifier,
        project: ProjectRef {
            id: issue.team.id,
            key: issue.team.key,
            name: Some(issue.team.name),
        },
        kind: None,
        milestone,
        title: issue.title,
        body: issue.description.filter(|s| !s.is_empty()),
        body_lossy: false,
        status,
        priority,
        assignees,
        labels,
        parent_key: issue.parent.map(|p| p.identifier),
        attributes,
        url: issue.url,
        version,
        created_at: issue.created_at,
        updated_at: issue.updated_at,
        resolved_at: issue.completed_at.or(issue.canceled_at),
    }
}

fn team_details_to_schema(details: &LinearTeamDetails) -> ProjectSchema {
    let mut sorted_states = details.states.nodes.clone();
    sorted_states.sort_by(|l, r| {
        l.position
            .partial_cmp(&r.position)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut seen_stages = BTreeSet::new();
    let states = sorted_states
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let stage = linear_state_type_to_stage(&s.state_type);
            let is_default_for_stage = seen_stages.insert(stage);
            StatusSchemaDef {
                name: s.name.clone(),
                stage,
                ordinal: idx as i32,
                is_default_for_stage,
                allowed_from: None,
                required_attributes: Vec::new(),
            }
        })
        .collect();

    let priorities = vec![
        Priority {
            name: "No priority".to_string(),
            level: PriorityLevel::None,
        },
        Priority {
            name: "Urgent".to_string(),
            level: PriorityLevel::Urgent,
        },
        Priority {
            name: "High".to_string(),
            level: PriorityLevel::High,
        },
        Priority {
            name: "Medium".to_string(),
            level: PriorityLevel::Normal,
        },
        Priority {
            name: "Low".to_string(),
            level: PriorityLevel::Low,
        },
    ];

    let fields = vec![
        FieldSchemaDef {
            id: "project".to_string(),
            name: "Project".to_string(),
            aliases: Vec::new(),
            value_type: FieldValueType::SingleEnum,
            required_on_create: false,
            read_only_hint: None,
            allowed_values: details
                .projects
                .nodes
                .iter()
                .map(|p| p.name.clone())
                .collect(),
            values_exhaustive: false,
        },
        FieldSchemaDef {
            id: "estimate".to_string(),
            name: "Estimate".to_string(),
            aliases: Vec::new(),
            value_type: FieldValueType::Number,
            required_on_create: false,
            read_only_hint: None,
            allowed_values: Vec::new(),
            values_exhaustive: false,
        },
        FieldSchemaDef {
            id: "due_date".to_string(),
            name: "Due Date".to_string(),
            aliases: Vec::new(),
            value_type: FieldValueType::Date,
            required_on_create: false,
            read_only_hint: None,
            allowed_values: Vec::new(),
            values_exhaustive: false,
        },
    ];

    let assignable_users = details
        .members
        .nodes
        .iter()
        .map(linear_user_to_actor)
        .collect();

    ProjectSchema {
        project_key: details.key.clone(),
        is_project_independent: false,
        exhaustive_fields: true,
        status_field_name: "Status".to_string(),
        states,
        priorities,
        kinds: Vec::new(),
        fields,
        assignable_users,
        server_templates: Vec::new(),
    }
}

fn linear_history_to_events(nodes: Vec<LinearIssueHistory>) -> Vec<HistoryEvent> {
    let mut events = Vec::new();
    for node in nodes {
        let Some(at) = node.created_at else {
            continue;
        };
        let author = node.actor.as_ref().map(linear_user_to_actor);

        let from_state = node.from_state.as_ref().map(|s| s.name.clone());
        let to_state = node.to_state.as_ref().map(|s| s.name.clone());
        if to_state.is_some() && to_state != from_state {
            events.push(HistoryEvent {
                at,
                author: author.clone(),
                field: canonical_field_name("state"),
                from: from_state,
                to: to_state,
            });
        }

        let from_assignee = node
            .from_assignee
            .as_ref()
            .map(|u| u.display_name.clone().unwrap_or_else(|| u.name.clone()));
        let to_assignee = node
            .to_assignee
            .as_ref()
            .map(|u| u.display_name.clone().unwrap_or_else(|| u.name.clone()));
        if (from_assignee.is_some() || to_assignee.is_some()) && from_assignee != to_assignee {
            events.push(HistoryEvent {
                at,
                author: author.clone(),
                field: "assignee".to_string(),
                from: from_assignee,
                to: to_assignee,
            });
        }

        if (node.from_priority.is_some() || node.to_priority.is_some())
            && node.from_priority != node.to_priority
        {
            events.push(HistoryEvent {
                at,
                author: author.clone(),
                field: "priority".to_string(),
                from: node.from_priority.map(|p| priority_label(p).to_string()),
                to: node.to_priority.map(|p| priority_label(p).to_string()),
            });
        }

        if (node.from_title.is_some() || node.to_title.is_some())
            && node.from_title != node.to_title
        {
            events.push(HistoryEvent {
                at,
                author: author.clone(),
                field: "title".to_string(),
                from: node.from_title,
                to: node.to_title,
            });
        }
    }
    events.sort_by(|a, b| b.at.cmp(&a.at));
    events
}

fn linear_link_types() -> Vec<LinkTypeDef> {
    vec![
        LinkTypeDef {
            id: "related".to_string(),
            name: "Relates".to_string(),
            outward: Some("relates to".to_string()),
            inward: Some("relates to".to_string()),
            directed: false,
        },
        LinkTypeDef {
            id: "blocks".to_string(),
            name: "Blocks".to_string(),
            outward: Some("blocks".to_string()),
            inward: Some("is blocked by".to_string()),
            directed: true,
        },
        LinkTypeDef {
            id: "duplicate".to_string(),
            name: "Duplicates".to_string(),
            outward: Some("duplicates".to_string()),
            inward: Some("is duplicated by".to_string()),
            directed: true,
        },
        LinkTypeDef {
            id: "similar".to_string(),
            name: "Similar".to_string(),
            outward: Some("is similar to".to_string()),
            inward: Some("is similar to".to_string()),
            directed: false,
        },
    ]
}

fn linear_relations_to_domain(
    current_issue_id: &str,
    relations: LinearIssueRelations,
) -> Vec<Relation> {
    let mut out = Vec::new();
    if let Some(parent) = relations.parent {
        out.push(Relation {
            id: format!("linear-parent:{}", parent.id),
            kind: RelationKind::ChildOf,
            direction: Some("INWARD".to_string()),
            target_key: parent.identifier,
            target_id: Some(parent.id),
            target_title: Some(parent.title),
            native_type: Some("parent".to_string()),
        });
    }
    for child in relations.children {
        out.push(Relation {
            id: format!("linear-child:{}", child.id),
            kind: RelationKind::ParentOf,
            direction: Some("OUTWARD".to_string()),
            target_key: child.identifier,
            target_id: Some(child.id),
            target_title: Some(child.title),
            native_type: Some("subtask".to_string()),
        });
    }
    for rel in relations.relations {
        let is_source = rel.issue.id == current_issue_id;
        let other = if is_source {
            rel.related_issue
        } else {
            rel.issue
        };
        let (kind, direction) = match (rel.relation_type.as_str(), is_source) {
            ("blocks", true) => (RelationKind::Blocks, "OUTWARD"),
            ("blocks", false) => (RelationKind::BlockedBy, "INWARD"),
            ("duplicate", true) => (RelationKind::Duplicates, "OUTWARD"),
            ("duplicate", false) => (RelationKind::DuplicatedBy, "INWARD"),
            ("similar", _) => (RelationKind::Custom("similar".to_string()), "BOTH"),
            _ => (RelationKind::RelatesTo, "BOTH"),
        };
        out.push(Relation {
            id: rel.id,
            kind,
            direction: Some(direction.to_string()),
            target_key: other.identifier,
            target_id: Some(other.id),
            target_title: Some(other.title),
            native_type: Some(rel.relation_type),
        });
    }
    out
}

#[derive(Default)]
struct ParsedNativeQuery {
    team: Option<String>,
    state: Option<String>,
    state_type_in: Option<Vec<String>>,
    state_type_nin: Option<Vec<String>>,
    labels: Vec<String>,
    assignee: Option<String>,
    priority: Option<i64>,
    text: Vec<String>,
}

fn parse_linear_native_query(query: &str) -> ParsedNativeQuery {
    let mut parsed = ParsedNativeQuery::default();
    for token in query.split_whitespace() {
        if let Some(name) = token.strip_prefix('#') {
            match name.to_ascii_lowercase().as_str() {
                "unresolved" | "open" => {
                    parsed.state_type_nin = Some(vec!["completed".into(), "canceled".into()]);
                }
                "resolved" | "closed" => {
                    parsed.state_type_in = Some(vec!["completed".into(), "canceled".into()]);
                }
                other => parsed.labels.push(other.to_string()),
            }
        } else if let Some((k, v)) = token.split_once(':')
            && !k.is_empty()
            && !v.is_empty()
        {
            match k.to_ascii_lowercase().as_str() {
                "project" | "team" => parsed.team = Some(v.to_string()),
                "state" | "status" | "stage" => parsed.state = Some(v.to_string()),
                "label" | "labels" | "tag" => parsed.labels.push(v.to_string()),
                "assignee" => parsed.assignee = Some(v.to_string()),
                "priority" => parsed.priority = parse_priority(v),
                _ => parsed.text.push(token.to_string()),
            }
        } else {
            parsed.text.push(token.to_string());
        }
    }
    parsed
}

fn build_filter_from_parsed(
    parsed: &ParsedNativeQuery,
    team_id: Option<&str>,
    assignee_id: Option<&str>,
) -> Option<Value> {
    let mut conditions: Vec<Value> = filter_with_team(team_id).into_iter().collect();
    if let Some(state) = parsed.state.as_deref() {
        conditions.push(json!({ "state": { "name": { "eqIgnoreCase": state } } }));
    }
    if let Some(types) = &parsed.state_type_in {
        conditions.push(json!({ "state": { "type": { "in": types } } }));
    }
    if let Some(types) = &parsed.state_type_nin {
        conditions.push(json!({ "state": { "type": { "nin": types } } }));
    }
    for label in &parsed.labels {
        conditions.push(json!({ "labels": { "name": { "eqIgnoreCase": label } } }));
    }
    if let Some(id) = assignee_id {
        conditions.push(json!({ "assignee": { "id": { "eq": id } } }));
    } else if let Some(a) = parsed.assignee.as_deref() {
        conditions.push(json!({
            "or": [
                { "assignee": { "name": { "eqIgnoreCase": a } } },
                { "assignee": { "displayName": { "eqIgnoreCase": a } } },
                { "assignee": { "email": { "eqIgnoreCase": a } } }
            ]
        }));
    }
    if let Some(p) = parsed.priority {
        conditions.push(json!({ "priority": { "eq": p } }));
    }
    match conditions.len() {
        0 => None,
        1 => conditions.pop(),
        _ => Some(json!({ "and": conditions })),
    }
}

fn filter_with_team(team_id: Option<&str>) -> Option<Value> {
    team_id.map(|id| json!({ "team": { "id": { "eq": id } } }))
}

fn collect_pages<T>(
    what: &str,
    mut after: Option<String>,
    mut fetch_page: impl FnMut(Option<&str>) -> DomainResult<LinearConnection<T>>,
) -> DomainResult<Vec<T>> {
    let mut nodes = Vec::new();
    for _ in 0..MAX_PAGES {
        let page = fetch_page(after.as_deref())?;
        nodes.extend(page.nodes);
        if !page.page_info.has_next_page {
            return Ok(nodes);
        }
        if page.page_info.end_cursor.is_none() || page.page_info.end_cursor == after {
            return Err(DomainError::PaginationStalled(format!(
                "Linear {what} cursor did not advance"
            )));
        }
        after = page.page_info.end_cursor;
    }
    Err(DomainError::PaginationStalled(format!(
        "Linear {what} did not terminate after {MAX_PAGES} pages"
    )))
}

fn issue_from_payload(payload: LinearIssuePayload, op: &str) -> DomainResult<LinearIssue> {
    if payload.success {
        payload.issue.ok_or_else(|| DomainError::Api {
            status: 400,
            message: format!("Linear {op} returned no issue"),
        })
    } else {
        Err(DomainError::Api {
            status: 400,
            message: format!("Linear {op} returned success=false"),
        })
    }
}

fn label_from_payload(
    payload: LinearIssueLabelPayload,
    op: &str,
) -> DomainResult<LinearIssueLabel> {
    if payload.success {
        payload.issue_label.ok_or_else(|| DomainError::Api {
            status: 400,
            message: format!("Linear {op} returned no issue label"),
        })
    } else {
        Err(DomainError::Api {
            status: 400,
            message: format!("Linear {op} returned success=false"),
        })
    }
}

fn rate_limited() -> DomainError {
    DomainError::Api {
        status: 429,
        message: "Linear API rate limit exceeded".to_string(),
    }
}

fn error_message(json: &Value) -> Option<String> {
    if let Some(errors) = json.get("errors").and_then(|v| v.as_array()) {
        let msgs: Vec<&str> = errors
            .iter()
            .filter_map(|e| e.get("message").and_then(|m| m.as_str()))
            .collect();
        if !msgs.is_empty() {
            return Some(msgs.join("; "));
        }
    }
    json.get("message")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn team_matches(team: &LinearTeam, identifier: &str) -> bool {
    team.id == identifier
        || team.key.eq_ignore_ascii_case(identifier)
        || unicode_eq_ignore_case(&team.name, identifier)
}

fn user_matches(user: &LinearUser, identifier: &str) -> bool {
    user.id == identifier
        || unicode_eq_ignore_case(&user.name, identifier)
        || user
            .display_name
            .as_deref()
            .is_some_and(|n| unicode_eq_ignore_case(n, identifier))
        || user
            .email
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case(identifier))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_http::{MockHttp, Response as MockResponse};

    fn sample_issue_json(id: &str, key: &str, state_type: &str, state_name: &str) -> Value {
        json!({
            "id": id,
            "identifier": key,
            "title": "Fix GraphQL timeout",
            "description": "Occurs on large queries",
            "priority": 2,
            "priorityLabel": "High",
            "estimate": 3.0,
            "dueDate": "2026-06-01",
            "url": format!("https://linear.app/acme/issue/{key}"),
            "createdAt": "2026-05-01T10:00:00Z",
            "updatedAt": "2026-05-02T12:00:00Z",
            "completedAt": null,
            "canceledAt": null,
            "team": { "id": "t-1", "key": "ENG", "name": "Engineering", "description": "Core" },
            "state": { "id": "s-1", "name": state_name, "type": state_type, "position": 1.0 },
            "assignee": { "id": "u-1", "name": "alice", "displayName": "Alice", "email": "alice@example.com" },
            "creator": { "id": "u-2", "name": "bob", "displayName": "Bob", "email": "bob@example.com" },
            "cycle": { "id": "c-1", "number": 12.0, "name": "Cycle 12" },
            "project": { "id": "p-1", "name": "v3.0", "slugId": "v3", "description": null },
            "parent": { "id": "i-0", "identifier": "ENG-1", "title": "Epic" },
            "labels": {
                "nodes": [{ "id": "l-1", "name": "bug", "color": "#ff0000", "description": "Bug" }],
                "pageInfo": { "hasNextPage": false, "endCursor": null }
            }
        })
    }

    #[test]
    fn capabilities_omit_knowledge_attachments_and_ddl() {
        let server = MockHttp::start(0, |_| MockResponse::not_found());
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        let caps = adapter.capabilities();
        assert_eq!(caps.backend_kind, "linear");
        assert!(caps.deletable_items);
        assert!(!caps.knowledge_base);
        assert!(!caps.item_attachments);
        assert!(!caps.schema_ddl);
        assert!(adapter.as_deletable().is_some());
        assert!(adapter.as_graph().is_some());
        assert!(adapter.as_history().is_some());
        assert!(adapter.as_label_write().is_some());
        assert!(adapter.as_knowledge().is_none());
        assert!(adapter.as_attachments().is_none());
        assert!(adapter.as_schema_admin().is_none());
    }

    #[test]
    fn get_item_maps_state_types_priority_milestone_and_attributes() {
        let issue = sample_issue_json("i-1", "ENG-42", "started", "In Progress");
        let server = MockHttp::once(MockResponse::ok(
            json!({ "data": { "issue": issue } }).to_string(),
        ));
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        let item = adapter.get_item("ENG-42").unwrap();

        assert_eq!(item.id, "i-1");
        assert_eq!(item.key, "ENG-42");
        assert_eq!(item.status.name, "In Progress");
        assert_eq!(item.status.stage, StageCategory::InProgress);
        assert_eq!(item.priority.as_ref().unwrap().level, PriorityLevel::High);
        assert_eq!(item.milestone.as_deref(), Some("Cycle 12"));
        assert_eq!(item.parent_key.as_deref(), Some("ENG-1"));
        assert_eq!(
            item.url.as_deref(),
            Some("https://linear.app/acme/issue/ENG-42")
        );
        assert_eq!(
            item.attributes.get("Estimate"),
            Some(&AttributeValue::Number(Number::from(3)))
        );
        assert_eq!(
            item.attributes.get("Due Date"),
            Some(&AttributeValue::Date(
                NaiveDate::from_ymd_opt(2026, 6, 1).unwrap()
            ))
        );
        assert_eq!(item.assignees[0].handle, "alice@example.com");
        assert_eq!(item.labels[0].name, "bug");

        let reqs = server.join();
        assert_eq!(reqs[0].header("authorization"), Some("lin_key"));
    }

    #[test]
    fn state_type_stage_mapping_covers_all_linear_types() {
        assert_eq!(linear_state_type_to_stage("triage"), StageCategory::Triage);
        assert_eq!(linear_state_type_to_stage("backlog"), StageCategory::Todo);
        assert_eq!(linear_state_type_to_stage("unstarted"), StageCategory::Todo);
        assert_eq!(
            linear_state_type_to_stage("started"),
            StageCategory::InProgress
        );
        assert_eq!(linear_state_type_to_stage("completed"), StageCategory::Done);
        assert_eq!(
            linear_state_type_to_stage("canceled"),
            StageCategory::Canceled
        );
    }

    #[test]
    fn search_items_compiles_filter_spec_and_returns_cursor() {
        let issue = sample_issue_json("i-1", "ENG-42", "unstarted", "Todo");
        let server = MockHttp::responses([
            MockResponse::ok(json!({ "data": { "team": { "id": "t-1", "key": "ENG", "name": "Engineering", "description": null } } }).to_string()),
            MockResponse::ok(
                json!({
                    "data": {
                        "issues": {
                            "nodes": [issue],
                            "pageInfo": { "hasNextPage": true, "endCursor": "cur-2" }
                        }
                    }
                })
                .to_string(),
            ),
        ]);
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        let page = adapter
            .search_items(
                &QueryInput::Filter(Box::new(FilterSpec {
                    project: Some("ENG".into()),
                    stages_not_in: vec![StageCategory::Done, StageCategory::Canceled],
                    priorities_in: vec![PriorityLevel::Urgent, PriorityLevel::High],
                    labels_all: vec!["bug".into()],
                    sort: Some(SortOrder::CreatedDesc),
                    ..Default::default()
                })),
                PageReq::new(10),
            )
            .unwrap();

        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next_cursor.as_deref(), Some("cur-2"));

        let reqs = server.join();
        let body = reqs[1].body_json();
        assert!(
            body["query"]
                .as_str()
                .unwrap()
                .contains("orderBy: createdAt")
        );
        assert!(body["variables"]["filter"]["and"].is_array());
    }

    #[test]
    fn search_items_rejects_unsupported_ready_dag_filter() {
        let server = MockHttp::start(0, |_| MockResponse::not_found());
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        let err = adapter
            .search_items(
                &QueryInput::Filter(Box::new(FilterSpec {
                    is_ready: Some(true),
                    ..Default::default()
                })),
                PageReq::new(10),
            )
            .unwrap_err();
        assert!(matches!(err, DomainError::UnsupportedFilter(_)));
    }

    #[test]
    fn project_schema_marks_default_for_stage() {
        let server = MockHttp::responses([
            MockResponse::ok(json!({ "data": { "team": { "id": "t-1", "key": "ENG", "name": "Engineering", "description": null } } }).to_string()),
            MockResponse::ok(
                json!({
                    "data": {
                        "team": {
                            "id": "t-1", "key": "ENG", "name": "Engineering", "description": null,
                            "states": {
                                "nodes": [
                                    { "id": "s2", "name": "In Review", "type": "started", "position": 2.0 },
                                    { "id": "s1", "name": "In Progress", "type": "started", "position": 1.0 },
                                    { "id": "s3", "name": "Done", "type": "completed", "position": 3.0 }
                                ],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            },
                            "members": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                            "labels": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                            "projects": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } }
                        }
                    }
                })
                .to_string(),
            ),
        ]);
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        let schema = adapter.project_schema("ENG").unwrap();
        assert_eq!(schema.states[0].name, "In Progress");
        assert!(schema.states[0].is_default_for_stage);
        assert_eq!(schema.states[1].name, "In Review");
        assert!(!schema.states[1].is_default_for_stage);
        assert_eq!(schema.states[2].name, "Done");
        assert!(schema.states[2].is_default_for_stage);
        let _ = server.join();
    }

    #[test]
    fn list_history_decomposes_multi_change_node() {
        let issue = sample_issue_json("i-1", "ENG-42", "started", "In Progress");
        let server = MockHttp::responses([
            MockResponse::ok(json!({ "data": { "issue": issue } }).to_string()),
            MockResponse::ok(
                json!({
                    "data": {
                        "issue": {
                            "history": {
                                "nodes": [{
                                    "createdAt": "2026-05-02T10:00:00Z",
                                    "actor": { "id": "u-1", "name": "alice", "displayName": "Alice", "email": "alice@example.com" },
                                    "fromState": { "name": "Todo" },
                                    "toState": { "name": "In Progress" },
                                    "fromPriority": 3,
                                    "toPriority": 1
                                }],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            }
                        }
                    }
                })
                .to_string(),
            ),
        ]);
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        let events = adapter.list_history("ENG-42").unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].field, "status");
        assert_eq!(events[0].from.as_deref(), Some("Todo"));
        assert_eq!(events[0].to.as_deref(), Some("In Progress"));
        assert_eq!(events[1].field, "priority");
        assert_eq!(events[1].from.as_deref(), Some("Medium"));
        assert_eq!(events[1].to.as_deref(), Some("Urgent"));
        let _ = server.join();
    }

    #[test]
    fn list_relations_maps_parent_child_and_inverse_relations() {
        let issue = sample_issue_json("i-1", "ENG-42", "started", "In Progress");
        let server = MockHttp::responses([
            MockResponse::ok(json!({ "data": { "issue": issue } }).to_string()),
            MockResponse::ok(
                json!({
                    "data": {
                        "issue": {
                            "parent": { "id": "i-p", "identifier": "ENG-1", "title": "Parent" },
                            "children": {
                                "nodes": [{ "id": "i-c", "identifier": "ENG-99", "title": "Child" }],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            },
                            "relations": {
                                "nodes": [{
                                    "id": "r-1",
                                    "type": "blocks",
                                    "issue": { "id": "i-1", "identifier": "ENG-42", "title": "Self" },
                                    "relatedIssue": { "id": "i-2", "identifier": "ENG-43", "title": "Other" }
                                }],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            },
                            "inverseRelations": {
                                "nodes": [{
                                    "id": "r-2",
                                    "type": "blocks",
                                    "issue": { "id": "i-3", "identifier": "ENG-44", "title": "Blocker" },
                                    "relatedIssue": { "id": "i-1", "identifier": "ENG-42", "title": "Self" }
                                }],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            }
                        }
                    }
                })
                .to_string(),
            ),
        ]);
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        let rels = adapter.list_relations("ENG-42").unwrap();
        assert_eq!(rels.len(), 4);
        assert_eq!(rels[0].kind, RelationKind::ChildOf);
        assert_eq!(rels[1].kind, RelationKind::ParentOf);
        assert_eq!(rels[2].kind, RelationKind::Blocks);
        assert_eq!(rels[3].kind, RelationKind::BlockedBy);
        let _ = server.join();
    }

    #[test]
    fn rate_limit_429_and_graphql_error_map_to_429() {
        let server = MockHttp::responses([
            MockResponse::status(429, "{}"),
            MockResponse::ok(
                json!({
                    "errors": [{ "message": "slow down", "extensions": { "code": "RATELIMITED" } }]
                })
                .to_string(),
            ),
        ]);
        let adapter = LinearAdapter::with_base_url(&server.url(), "lin_key", false);
        assert!(matches!(
            adapter.get_item("ENG-1"),
            Err(DomainError::Api { status: 429, .. })
        ));
        assert!(matches!(
            adapter.get_item("ENG-1"),
            Err(DomainError::Api { status: 429, .. })
        ));
        let _ = server.join();
    }
}
