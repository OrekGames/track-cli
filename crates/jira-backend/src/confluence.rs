//! Confluence REST API v2 client

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracker_core::http::{self, read_json};
use tracker_core::{AttachmentUpload, Result, TrackerError};
use ureq::typestate::{WithBody, WithoutBody};
use ureq::{Agent, RequestBuilder};

use crate::client::basic_auth_header;
use crate::markdown::storage::html_escape;
use crate::models::confluence::*;

/// Confluence REST API client
///
/// Confluence uses the same authentication as Jira (Basic Auth with email + API token).
/// The API is available at `https://{domain}/wiki/api/v2` for Cloud instances.
pub struct ConfluenceClient {
    agent: Agent,
    base_url: String,
    auth_header: String,
}

impl ConfluenceClient {
    /// Create a new Confluence client
    ///
    /// The base_url should be the Confluence wiki URL (e.g., "https://example.atlassian.net/wiki")
    /// For Jira Cloud, Confluence is typically at the same domain with /wiki path.
    pub fn new(base_url: &str, email: &str, api_token: &str) -> Self {
        // Ensure base_url ends with /wiki for proper API path construction
        let base_url = base_url.trim_end_matches('/');
        let base_url = if base_url.ends_with("/wiki") {
            base_url.to_string()
        } else {
            format!("{}/wiki", base_url)
        };

        Self {
            agent: http::agent(),
            base_url,
            auth_header: basic_auth_header(email, api_token),
        }
    }

    /// Get the v2 API URL
    fn api_v2_url(&self, path: &str) -> String {
        format!("{}/api/v2{}", self.base_url, path)
    }

    /// Get the v1 API URL (for search with CQL)
    fn api_v1_url(&self, path: &str) -> String {
        format!("{}/rest/api{}", self.base_url, path)
    }

    /// Add the authentication and JSON `Accept` headers every request carries.
    fn authorized<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        request
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
    }

    /// Send a request without a body (GET, DELETE); error on a non-2xx status.
    fn call(&self, request: RequestBuilder<WithoutBody>) -> Result<http::Response> {
        self.check_response(self.authorized(request).call()?)
    }

    /// Send `body` as JSON (POST, PUT) and deserialize the JSON response.
    fn send_json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder<WithBody>,
        body: &impl Serialize,
    ) -> Result<T> {
        let response = self
            .authorized(request)
            .header("Content-Type", "application/json")
            .send_json(body)?;
        read_json(self.check_response(response)?)
    }

    /// GET `url` and deserialize its JSON response.
    fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        read_json(self.call(self.agent.get(url))?)
    }

    /// Check response status and return error if not successful
    fn check_response(&self, response: http::Response) -> Result<http::Response> {
        http::check_response(response, error_message).map_err(|err| match err {
            // Every 404 is reported as "Not found"; Confluence's own message is dropped.
            TrackerError::Api { status: 404, .. } => TrackerError::Api {
                status: 404,
                message: "Not found".to_string(),
            },
            other => other,
        })
    }

    // ==================== Page Operations ====================

    /// Get a page by ID
    pub fn get_page(&self, page_id: &str) -> Result<ConfluencePage> {
        let url = format!(
            "{}?body-format=storage",
            self.api_v2_url(&format!("/pages/{}", page_id))
        );
        self.get_json(&url)
    }

    /// List pages, optionally filtered by space
    pub fn list_pages(
        &self,
        space_id: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<ConfluencePageList> {
        let mut url = format!(
            "{}?limit={}&body-format=storage&status=current",
            self.api_v2_url("/pages"),
            limit
        );

        if let Some(sid) = space_id {
            url.push_str(&format!("&space-id={}", sid));
        }

        if let Some(c) = cursor {
            url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }

        self.get_json(&url)
    }

    /// Search pages using CQL (v1 API)
    pub fn search_pages(
        &self,
        query: &str,
        limit: usize,
        start: usize,
    ) -> Result<ConfluenceSearchResult> {
        // Use CQL to search for pages
        let cql = format!("type=page AND text~\"{}\"", query.replace('"', "\\\""));
        let cql_encoded = urlencoding::encode(&cql);

        let url = format!(
            "{}?cql={}&limit={}&start={}&expand=content.space",
            self.api_v1_url("/search"),
            cql_encoded,
            limit,
            start
        );
        self.get_json(&url)
    }

    /// Create a new page
    pub fn create_page(&self, page: &CreateConfluencePage) -> Result<ConfluencePage> {
        self.send_json(self.agent.post(&self.api_v2_url("/pages")), page)
    }

    /// Update an existing page
    pub fn update_page(
        &self,
        page_id: &str,
        update: &UpdateConfluencePage,
    ) -> Result<ConfluencePage> {
        let url = self.api_v2_url(&format!("/pages/{}", page_id));
        self.send_json(self.agent.put(&url), update)
    }

    /// Delete a page
    pub fn delete_page(&self, page_id: &str) -> Result<()> {
        let url = self.api_v2_url(&format!("/pages/{}", page_id));
        self.call(self.agent.delete(&url))?;
        Ok(())
    }

    /// Get child pages of a parent page
    pub fn get_child_pages(
        &self,
        parent_id: &str,
        limit: usize,
    ) -> Result<ConfluenceChildrenResponse> {
        let url = format!(
            "{}?limit={}",
            self.api_v2_url(&format!("/pages/{}/children", parent_id)),
            limit
        );
        self.get_json(&url)
    }

    // ==================== Comment Operations ====================

    /// Get one page of a page's footer comments, starting at `cursor` (from
    /// the previous page's `next` link) or at the first comment.
    pub fn get_page_comments(
        &self,
        page_id: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<ConfluenceCommentList> {
        let mut url = format!(
            "{}?limit={}&body-format=storage",
            self.api_v2_url(&format!("/pages/{}/footer-comments", page_id)),
            limit
        );
        if let Some(c) = cursor {
            url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        self.get_json(&url)
    }

    /// Add a footer comment to a page
    pub fn add_page_comment(&self, page_id: &str, body: &str) -> Result<ConfluenceComment> {
        let comment = CreateConfluenceComment {
            page_id: page_id.to_string(),
            body: CreateConfluenceBody {
                representation: "storage".to_string(),
                value: format!("<p>{}</p>", html_escape(body)),
            },
        };
        self.send_json(
            self.agent.post(&self.api_v2_url("/footer-comments")),
            &comment,
        )
    }

    // ==================== Attachment Operations ====================

    /// List attachments on a page
    pub fn get_page_attachments(
        &self,
        page_id: &str,
        limit: usize,
    ) -> Result<ConfluenceAttachmentList> {
        let url = format!(
            "{}?limit={}",
            self.api_v2_url(&format!("/pages/{}/attachments", page_id)),
            limit
        );
        self.get_json(&url)
    }

    /// Upload attachments to any Confluence content entity (page or comment).
    pub fn add_content_attachments(
        &self,
        content_id: &str,
        upload: &AttachmentUpload,
    ) -> Result<Vec<ConfluenceAttachmentUpload>> {
        let url = self.api_v1_url(&format!("/content/{}/child/attachment", content_id));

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
            .send(form)?;
        let uploaded: ConfluenceAttachmentUploadResponse =
            read_json(self.check_response(response)?)?;
        Ok(uploaded.results)
    }
}

/// Confluence's top-level `message`, then each `errors[].message`, joined with "; ".
fn error_message(json: &Value) -> Option<String> {
    let mut messages = Vec::new();

    // Confluence error format: {"message": "...", "statusCode": 404}
    if let Some(msg) = json.get("message").and_then(|m| m.as_str()) {
        messages.push(msg.to_string());
    }

    // Also check for errors array
    if let Some(errors) = json.get("errors").and_then(|e| e.as_array()) {
        for e in errors {
            if let Some(msg) = e.get("message").and_then(|m| m.as_str()) {
                messages.push(msg.to_string());
            }
        }
    }

    if messages.is_empty() {
        None
    } else {
        Some(messages.join("; "))
    }
}
