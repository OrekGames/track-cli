//! Confluence REST API v2/v1 client embedded inside [`super::JiraAdapter`] when
//! knowledge base support is configured.

use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ureq::typestate::{WithBody, WithoutBody};
use ureq::{Agent, RequestBuilder};

use super::storage::{
    append_markdown_to_storage, html_escape, markdown_to_storage, storage_is_lossy, storage_to_text,
};
use super::{basic_auth_header, parse_jira_datetime};
use crate::adapters::http::{self, map_ureq_err, read_json};
use crate::domain::*;

/// Internal Confluence REST client used by [`super::JiraAdapter`].
pub(crate) struct ConfluenceClient {
    agent: Agent,
    base_url: String,
    auth_header: String,
}

impl ConfluenceClient {
    pub(crate) fn new(
        base_url: &str,
        email: &str,
        api_token: &str,
        use_system_certs: bool,
    ) -> Self {
        let base_url = base_url.trim_end_matches('/');
        let base_url = if base_url.ends_with("/wiki") {
            base_url.to_string()
        } else {
            format!("{base_url}/wiki")
        };

        Self {
            agent: http::agent(use_system_certs),
            base_url,
            auth_header: basic_auth_header(email, api_token),
        }
    }

    pub(crate) fn rebuild_agent(&mut self, use_system_certs: bool) {
        self.agent = http::agent(use_system_certs);
    }

    fn api_v2_url(&self, path: &str) -> String {
        format!("{}/api/v2{path}", self.base_url)
    }

    fn api_v1_url(&self, path: &str) -> String {
        format!("{}/rest/api{path}", self.base_url)
    }

    fn authorized<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        request
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
    }

    fn call(&self, request: RequestBuilder<WithoutBody>) -> DomainResult<http::Response> {
        let response = self.authorized(request).call().map_err(map_ureq_err)?;
        self.check_response(response)
    }

    fn send_json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder<WithBody>,
        body: &impl Serialize,
    ) -> DomainResult<T> {
        let response = self
            .authorized(request)
            .header("Content-Type", "application/json")
            .send_json(body)
            .map_err(map_ureq_err)?;
        read_json(self.check_response(response)?)
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        read_json(self.call(self.agent.get(url))?)
    }

    fn check_response(&self, response: http::Response) -> DomainResult<http::Response> {
        http::check_response(response, error_message).map_err(|err| match err {
            DomainError::Api { status: 404, .. } => DomainError::Api {
                status: 404,
                message: "Not found".to_string(),
            },
            other => other,
        })
    }

    fn get_raw_page(&self, page_id: &str) -> DomainResult<ConfluencePage> {
        let url = format!(
            "{}?body-format=storage",
            self.api_v2_url(&format!("/pages/{page_id}"))
        );
        self.get_json(&url)
    }

    pub(crate) fn get_doc(&self, key: &str) -> DomainResult<Document> {
        self.get_raw_page(key)
            .map(|p| confluence_page_to_doc(p, &self.base_url))
    }

    pub(crate) fn list_docs(
        &self,
        project_key: Option<&str>,
        page: PageReq,
    ) -> DomainResult<Page<Document>> {
        let limit = if page.limit == 0 { 50 } else { page.limit };
        let mut url = format!(
            "{}?limit={limit}&body-format=storage&status=current",
            self.api_v2_url("/pages")
        );
        if let Some(sid) = project_key {
            url.push_str(&format!("&space-id={}", urlencoding::encode(sid)));
        }
        if let Some(cursor) = page.cursor.as_deref() {
            url.push_str(&format!("&cursor={}", urlencoding::encode(cursor)));
        }

        let resp: ConfluencePageList = self.get_json(&url)?;
        let next_cursor = if resp.results.is_empty() {
            None
        } else {
            resp.links.as_ref().and_then(extract_next_cursor)
        };
        let items = resp
            .results
            .into_iter()
            .map(|p| confluence_page_to_doc(p, &self.base_url))
            .collect();
        Ok(Page {
            items,
            next_cursor,
            total: None,
        })
    }

    pub(crate) fn search_docs(&self, query: &str, page: PageReq) -> DomainResult<Page<Document>> {
        let limit = if page.limit == 0 { 25 } else { page.limit };
        let start = page
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);

        let cql = format!("type=page AND text~\"{}\"", query.replace('"', "\\\""));
        let url = format!(
            "{}?cql={}&limit={limit}&start={start}&expand=content.space",
            self.api_v1_url("/search"),
            urlencoding::encode(&cql),
        );

        let resp: ConfluenceSearchResult = self.get_json(&url)?;
        let total = resp.total_size.and_then(|t| u64::try_from(t).ok());
        let fetched = resp.results.len();
        let items: Vec<Document> = resp
            .results
            .into_iter()
            .filter_map(|hit| {
                hit.content
                    .map(|c| search_content_to_doc(c, &self.base_url))
            })
            .collect();

        let next_cursor = match total {
            Some(t) if ((start + fetched) as u64) < t && fetched > 0 => {
                Some((start + fetched).to_string())
            }
            None if fetched >= limit && fetched > 0 => Some((start + fetched).to_string()),
            _ => None,
        };

        Ok(Page {
            items,
            next_cursor,
            total,
        })
    }

    pub(crate) fn create_doc(&self, cmd: &CreateDoc) -> DomainResult<Document> {
        let req = CreateConfluencePage {
            space_id: cmd.project_key.clone(),
            title: cmd.title.clone(),
            parent_id: cmd.parent_key.clone(),
            body: CreateConfluenceBody {
                representation: "storage".to_string(),
                value: cmd
                    .body
                    .as_deref()
                    .map(markdown_to_storage)
                    .unwrap_or_else(|| "<p></p>".to_string()),
            },
            status: Some("current".to_string()),
        };

        let page: ConfluencePage =
            self.send_json(self.agent.post(&self.api_v2_url("/pages")), &req)?;
        Ok(confluence_page_to_doc(page, &self.base_url))
    }

    pub(crate) fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        let current = self.get_raw_page(key)?;
        let current_version = current.version.as_ref().map(|v| v.number).unwrap_or(1);
        let current_status = current
            .status
            .clone()
            .unwrap_or_else(|| "current".to_string());
        let current_storage = current.body.and_then(|b| b.storage).and_then(|s| s.value);

        let next_storage = match &patch.body {
            Patch::Unchanged => current_storage,
            Patch::Clear => Some("<p></p>".to_string()),
            Patch::Set(BodyPatch::Replace(md)) => Some(markdown_to_storage(md)),
            Patch::Set(BodyPatch::Append(md)) => {
                Some(append_markdown_to_storage(current_storage.as_deref(), md))
            }
        };

        let req = UpdateConfluencePage {
            id: key.to_string(),
            title: Some(patch.title.clone().unwrap_or(current.title)),
            body: next_storage.map(|value| CreateConfluenceBody {
                representation: "storage".to_string(),
                value,
            }),
            version: UpdateConfluenceVersion {
                number: current_version + 1,
                message: None,
            },
            status: Some(current_status),
        };

        let url = self.api_v2_url(&format!("/pages/{key}"));
        let updated: ConfluencePage = self.send_json(self.agent.put(&url), &req)?;
        Ok(confluence_page_to_doc(updated, &self.base_url))
    }

    pub(crate) fn delete_doc(&self, key: &str) -> DomainResult<()> {
        let url = self.api_v2_url(&format!("/pages/{key}"));
        self.call(self.agent.delete(&url))?;
        Ok(())
    }

    pub(crate) fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        let url = format!(
            "{}?limit=100",
            self.api_v2_url(&format!("/pages/{parent_key}/children"))
        );
        let resp: ConfluenceChildrenResponse = self.get_json(&url)?;
        Ok(resp
            .results
            .into_iter()
            .map(|p| confluence_page_to_doc(p, &self.base_url))
            .collect())
    }

    pub(crate) fn move_doc(
        &self,
        _key: &str,
        _new_parent_key: Option<&str>,
    ) -> DomainResult<Document> {
        Err(DomainError::Unsupported(
            "Confluence does not support moving pages via API yet; move the page in Confluence instead"
                .to_string(),
        ))
    }

    pub(crate) fn list_doc_comments(
        &self,
        key: &str,
        page: PageReq,
    ) -> DomainResult<Page<Comment>> {
        let limit = if page.limit == 0 { 100 } else { page.limit };
        let mut url = format!(
            "{}?limit={limit}&body-format=storage",
            self.api_v2_url(&format!("/pages/{key}/footer-comments"))
        );
        if let Some(cursor) = page.cursor.as_deref() {
            url.push_str(&format!("&cursor={}", urlencoding::encode(cursor)));
        }

        let resp: ConfluenceCommentList = self.get_json(&url)?;
        let next_cursor = if resp.results.is_empty() {
            None
        } else {
            resp.links.as_ref().and_then(extract_next_cursor)
        };
        let items = resp
            .results
            .into_iter()
            .map(confluence_comment_to_domain)
            .collect();
        Ok(Page {
            items,
            next_cursor,
            total: None,
        })
    }

    pub(crate) fn add_doc_comment(&self, key: &str, body: &str) -> DomainResult<Comment> {
        let req = CreateConfluenceComment {
            page_id: key.to_string(),
            body: CreateConfluenceBody {
                representation: "storage".to_string(),
                value: format!("<p>{}</p>", html_escape(body)),
            },
        };
        let comment: ConfluenceComment =
            self.send_json(self.agent.post(&self.api_v2_url("/footer-comments")), &req)?;
        Ok(confluence_comment_to_domain(comment))
    }

    pub(crate) fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        let url = format!(
            "{}?limit=100",
            self.api_v2_url(&format!("/pages/{doc_key}/attachments"))
        );
        let resp: ConfluenceAttachmentList = self.get_json(&url)?;
        Ok(resp
            .results
            .into_iter()
            .map(confluence_attachment_to_domain)
            .collect())
    }

    pub(crate) fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        let url = self.api_v1_url(&format!("/content/{doc_key}/child/attachment"));
        let mut form = http::file_form("file", &upload.files)?;
        if let Some(comment) = upload.comment.as_deref() {
            form = form.text("comment", comment);
        }
        if upload.minor_edit {
            form = form.text("minorEdit", "true");
        }
        let response = self
            .authorized(self.agent.post(&url))
            .header("X-Atlassian-Token", "nocheck")
            .send(form)
            .map_err(map_ureq_err)?;
        let uploaded: ConfluenceAttachmentUploadResponse =
            read_json(self.check_response(response)?)?;
        Ok(uploaded
            .results
            .into_iter()
            .map(confluence_uploaded_to_domain)
            .collect())
    }
}

fn error_message(json: &Value) -> Option<String> {
    let mut messages = Vec::new();
    if let Some(msg) = json.get("message").and_then(|m| m.as_str()) {
        messages.push(msg.to_string());
    }
    if let Some(errors) = json.get("errors").and_then(|e| e.as_array()) {
        for e in errors {
            if let Some(msg) = e.get("message").and_then(|m| m.as_str()) {
                messages.push(msg.to_string());
            }
        }
    }
    (!messages.is_empty()).then(|| messages.join("; "))
}

fn extract_next_cursor(links: &ConfluencePaginationLinks) -> Option<String> {
    let next = links.next.as_ref()?;
    let query = next
        .split_once('?')
        .map_or(next.as_str(), |(_, query)| query);

    query.split('&').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        if key == "cursor" {
            urlencoding::decode(value).ok().map(|v| v.into_owned())
        } else {
            None
        }
    })
}

fn confluence_page_to_doc(page: ConfluencePage, wiki_base_url: &str) -> Document {
    let raw_storage = page
        .body
        .as_ref()
        .and_then(|b| b.storage.as_ref())
        .and_then(|s| s.value.as_deref());
    let body = raw_storage.map(storage_to_text);
    let body_lossy = raw_storage.is_some_and(storage_is_lossy);

    let created_at = parse_jira_datetime(&page.created_at).unwrap_or_else(Utc::now);
    let updated_at = page
        .version
        .as_ref()
        .and_then(|v| parse_jira_datetime(&v.created_at))
        .unwrap_or(created_at);

    let space_id = page.space_id.unwrap_or_default();
    let url = page
        .links
        .as_ref()
        .and_then(|l| l.web_ui.as_deref())
        .map(|web_ui| {
            if web_ui.starts_with("http://") || web_ui.starts_with("https://") {
                web_ui.to_string()
            } else {
                format!("{wiki_base_url}{web_ui}")
            }
        });

    Document {
        id: page.id.clone(),
        key: page.id,
        project: ProjectRef {
            id: space_id.clone(),
            key: space_id,
            name: None,
        },
        title: page.title,
        body,
        body_lossy,
        parent: page.parent_id.map(|pid| DocRef {
            id: pid.clone(),
            key: pid,
            title: None,
        }),
        has_children: false,
        labels: Vec::new(),
        author: page.author_id.map(|id| ActorRef {
            id: Some(id.clone()),
            handle: id,
            name: None,
        }),
        url,
        created_at,
        updated_at,
    }
}

fn search_content_to_doc(content: ConfluenceSearchContent, wiki_base_url: &str) -> Document {
    let space_id = content
        .space
        .as_ref()
        .and_then(|s| s.id.map(|id| id.to_string()))
        .unwrap_or_default();
    let space_key = content
        .space
        .as_ref()
        .and_then(|s| s.key.clone())
        .unwrap_or_else(|| space_id.clone());
    let url = content
        .links
        .as_ref()
        .and_then(|l| l.web_ui.as_deref())
        .map(|web_ui| format!("{wiki_base_url}{web_ui}"));
    let now = Utc::now();

    Document {
        id: content.id.clone(),
        key: content.id,
        project: ProjectRef {
            id: space_id,
            key: space_key,
            name: content.space.as_ref().and_then(|s| s.name.clone()),
        },
        title: content.title.unwrap_or_default(),
        body: None,
        body_lossy: false,
        parent: None,
        has_children: false,
        labels: Vec::new(),
        author: None,
        url,
        created_at: now,
        updated_at: now,
    }
}

fn confluence_comment_to_domain(comment: ConfluenceComment) -> Comment {
    let body = comment
        .body
        .as_ref()
        .and_then(|b| b.storage.as_ref())
        .and_then(|s| s.value.as_deref())
        .map(storage_to_text)
        .unwrap_or_default();
    let created_at = parse_jira_datetime(&comment.created_at);
    let author = comment.version.and_then(|v| {
        v.author_id.map(|id| ActorRef {
            id: Some(id.clone()),
            handle: id,
            name: None,
        })
    });
    Comment {
        id: comment.id,
        body,
        author,
        created_at,
    }
}

fn confluence_attachment_to_domain(att: ConfluenceAttachment) -> Attachment {
    Attachment {
        id: att.id,
        name: att.title,
        size: att.file_size.unwrap_or(0),
        mime_type: att.media_type,
        url: att.links.and_then(|l| l.download),
        created_at: parse_jira_datetime(&att.created_at),
        author: None,
        comment_id: None,
        markdown: None,
    }
}

fn confluence_uploaded_to_domain(att: ConfluenceAttachmentUpload) -> Attachment {
    let created_at = att
        .version
        .as_ref()
        .and_then(|v| parse_jira_datetime(&v.when));
    let (mime_type, size) = att
        .metadata
        .map(|m| {
            (
                m.media_type,
                m.extensions.and_then(|e| e.file_size).unwrap_or(0),
            )
        })
        .unwrap_or((None, 0));

    Attachment {
        id: att.id,
        name: att.title,
        size,
        mime_type,
        url: att.links.and_then(|l| l.download),
        created_at,
        author: None,
        comment_id: None,
        markdown: None,
    }
}

// ============================================================================
// Private Confluence Wire Models
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluencePage {
    id: String,
    title: String,
    status: Option<String>,
    space_id: Option<String>,
    parent_id: Option<String>,
    author_id: Option<String>,
    created_at: Option<String>,
    version: Option<ConfluenceVersion>,
    body: Option<ConfluenceBody>,
    #[serde(rename = "_links")]
    links: Option<ConfluenceLinks>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceVersion {
    number: i32,
    author_id: Option<String>,
    created_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceBody {
    storage: Option<ConfluenceBodyValue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceBodyValue {
    value: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ConfluenceLinks {
    #[serde(rename = "webui")]
    web_ui: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluencePageList {
    #[serde(default)]
    results: Vec<ConfluencePage>,
    #[serde(rename = "_links")]
    links: Option<ConfluencePaginationLinks>,
}

#[derive(Debug, Deserialize)]
struct ConfluencePaginationLinks {
    next: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateConfluencePage {
    space_id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    body: CreateConfluenceBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateConfluenceBody {
    representation: String,
    value: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateConfluencePage {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<CreateConfluenceBody>,
    version: UpdateConfluenceVersion,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateConfluenceVersion {
    number: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceComment {
    id: String,
    body: Option<ConfluenceBody>,
    created_at: Option<String>,
    version: Option<ConfluenceVersion>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceCommentList {
    #[serde(default)]
    results: Vec<ConfluenceComment>,
    #[serde(rename = "_links")]
    links: Option<ConfluencePaginationLinks>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateConfluenceComment {
    page_id: String,
    body: CreateConfluenceBody,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceAttachment {
    id: String,
    title: String,
    media_type: Option<String>,
    file_size: Option<i64>,
    created_at: Option<String>,
    #[serde(rename = "_links")]
    links: Option<ConfluenceAttachmentLinks>,
}

#[derive(Debug, Deserialize)]
struct ConfluenceAttachmentLinks {
    download: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceAttachmentList {
    #[serde(default)]
    results: Vec<ConfluenceAttachment>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceAttachmentUploadResponse {
    #[serde(default)]
    results: Vec<ConfluenceAttachmentUpload>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceAttachmentUpload {
    id: String,
    title: String,
    metadata: Option<ConfluenceAttachmentUploadMetadata>,
    version: Option<ConfluenceAttachmentUploadVersion>,
    #[serde(rename = "_links")]
    links: Option<ConfluenceAttachmentLinks>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceAttachmentUploadMetadata {
    media_type: Option<String>,
    extensions: Option<ConfluenceAttachmentUploadExtensions>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceAttachmentUploadExtensions {
    file_size: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ConfluenceAttachmentUploadVersion {
    when: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceSearchResult {
    #[serde(default)]
    results: Vec<ConfluenceSearchHit>,
    total_size: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceSearchHit {
    content: Option<ConfluenceSearchContent>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceSearchContent {
    id: String,
    title: Option<String>,
    space: Option<ConfluenceSearchSpace>,
    #[serde(rename = "_links")]
    links: Option<ConfluenceLinks>,
}

#[derive(Debug, Deserialize)]
struct ConfluenceSearchSpace {
    id: Option<i64>,
    key: Option<String>,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfluenceChildrenResponse {
    #[serde(default)]
    results: Vec<ConfluencePage>,
}
