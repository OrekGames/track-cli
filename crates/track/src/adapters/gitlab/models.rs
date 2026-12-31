//! Private serde DTOs for the GitLab REST v4 and Work Item GraphQL APIs.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabUser {
    pub id: u64,
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabMilestone {
    pub id: u64,
    pub iid: u64,
    pub title: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabIssue {
    pub id: u64,
    pub iid: u64,
    pub project_id: u64,
    pub title: String,
    pub description: Option<String>,
    pub state: String,
    #[serde(default)]
    pub labels: Vec<String>,
    pub assignee: Option<GitLabUser>,
    #[serde(default)]
    pub assignees: Vec<GitLabUser>,
    pub milestone: Option<GitLabMilestone>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub closed_at: Option<String>,
    pub author: Option<GitLabUser>,
    pub web_url: Option<String>,
    #[serde(default)]
    pub confidential: bool,
    pub due_date: Option<String>,
    pub weight: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabIssueLink {
    pub id: u64,
    pub iid: u64,
    pub title: String,
    pub issue_link_id: u64,
    pub link_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CreateGitLabIssue {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee_ids: Option<Vec<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidential: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub(crate) struct UpdateGitLabIssue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_labels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_labels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee_ids: Option<Vec<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<Option<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidential: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CreateGitLabIssueLink {
    pub target_project_id: String,
    pub target_issue_iid: u64,
    pub link_type: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabNote {
    pub id: u64,
    pub body: String,
    pub author: Option<GitLabUser>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    #[serde(default)]
    pub system: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CreateGitLabNote {
    pub body: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabProject {
    pub id: u64,
    pub name: String,
    pub name_with_namespace: Option<String>,
    pub path: Option<String>,
    pub path_with_namespace: Option<String>,
    pub description: Option<String>,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabLabel {
    pub id: u64,
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CreateGitLabLabel {
    pub name: String,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct UpdateGitLabLabel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabUpload {
    pub alt: String,
    pub url: String,
    #[serde(default)]
    pub full_path: Option<String>,
    pub markdown: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabStateEvent {
    pub id: u64,
    pub user: Option<GitLabUser>,
    pub created_at: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabEventLabel {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabLabelEvent {
    pub id: u64,
    pub user: Option<GitLabUser>,
    pub created_at: Option<String>,
    pub action: Option<String>,
    pub label: Option<GitLabEventLabel>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabEventMilestone {
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabMilestoneEvent {
    pub id: u64,
    pub user: Option<GitLabUser>,
    pub created_at: Option<String>,
    pub action: Option<String>,
    pub milestone: Option<GitLabEventMilestone>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabWikiPage {
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub encoding: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CreateGitLabWikiPage {
    pub title: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct UpdateGitLabWikiPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabWikiAttachment {
    pub file_name: String,
    pub file_path: String,
    #[serde(default)]
    pub branch: Option<String>,
    pub link: GitLabWikiAttachmentLink,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct GitLabWikiAttachmentLink {
    pub url: String,
    pub markdown: String,
}
