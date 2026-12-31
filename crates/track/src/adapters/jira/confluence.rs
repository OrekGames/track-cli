//! Confluence REST API v2/v1 client embedded inside [`super::JiraAdapter`] when
//! knowledge base support is configured.

use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::storage::{
    append_markdown_to_storage, markdown_to_storage, storage_is_lossy, storage_to_text,
};
use super::{basic_auth_secrets, parse_jira_datetime};
use crate::adapters::http::{self, AuthedHttp, RawPage, fetch_pages_to_end};
use crate::domain::query::parse_offset_cursor;
use crate::domain::*;

/// Internal Confluence REST client used by [`super::JiraAdapter`].
pub(crate) struct ConfluenceClient {
    http: AuthedHttp,
    base_url: String,
    auth_header: String,
    space_id_cache: Mutex<HashMap<String, String>>,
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
        let (auth_header, secrets) = basic_auth_secrets(email, api_token);

        Self {
            http: AuthedHttp::new(
                http::agent(use_system_certs),
                "Authorization",
                auth_header.clone(),
                secrets,
                error_message,
            ),
            base_url,
            auth_header,
            space_id_cache: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn rebuild_agent(&mut self, use_system_certs: bool) {
        self.http = AuthedHttp::new(
            http::agent(use_system_certs),
            "Authorization",
            self.auth_header.clone(),
            self.http.secrets().to_vec(),
            error_message,
        );
    }

    fn api_v2_url(&self, path: &str) -> String {
        format!("{}/api/v2{path}", self.base_url)
    }

    fn api_v1_url(&self, path: &str) -> String {
        format!("{}/rest/api{path}", self.base_url)
    }

    fn check_404(err: DomainError) -> DomainError {
        match err {
            DomainError::Api { status: 404, .. } => DomainError::Api {
                status: 404,
                message: "Not found".to_string(),
            },
            other => other,
        }
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> DomainResult<T> {
        let response = self
            .http
            .call(
                self.http
                    .agent()
                    .get(url)
                    .header("Accept", "application/json"),
            )
            .map_err(Self::check_404)?;
        self.http.read_json(response)
    }

    fn send_json<T: DeserializeOwned>(
        &self,
        request: ureq::RequestBuilder<ureq::typestate::WithBody>,
        body: &impl Serialize,
    ) -> DomainResult<T> {
        let response = self
            .http
            .send_json(request.header("Accept", "application/json"), body)
            .map_err(Self::check_404)?;
        self.http.read_json(response)
    }

    fn get_raw_page(&self, page_id: &str) -> DomainResult<ConfluencePage> {
        let enc_id = urlencoding::encode(page_id);
        let url = format!(
            "{}?body-format=storage",
            self.api_v2_url(&format!("/pages/{enc_id}"))
        );
        self.get_json(&url)
    }

    fn resolve_space_id(&self, key_or_id: &str) -> DomainResult<String> {
        if !key_or_id.is_empty() && key_or_id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(key_or_id.to_string());
        }
        let folded = case_key(key_or_id);
        {
            let cache = self
                .space_id_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(id) = cache.get(&folded) {
                return Ok(id.clone());
            }
        }
        let url = format!(
            "{}?keys={}&limit=25",
            self.api_v2_url("/spaces"),
            urlencoding::encode(key_or_id)
        );
        let resp: ConfluenceSpaceList = self.get_json(&url)?;
        let mut cache = self
            .space_id_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        for space in resp.results {
            if let Some(ref k) = space.key {
                cache.insert(case_key(k), space.id.clone());
                if case_key(k) == folded {
                    found = Some(space.id.clone());
                }
            }
            if found.is_none() && space.id == key_or_id {
                found = Some(space.id.clone());
            }
        }
        found.ok_or_else(|| DomainError::ProjectNotFound(key_or_id.to_string()))
    }

    fn get_page_labels(&self, page_id: &str) -> DomainResult<Vec<String>> {
        const PAGE_SIZE: usize = 100;
        let enc_id = urlencoding::encode(page_id);
        let mut start = 0usize;
        let labels = fetch_pages_to_end(&format!("Confluence page '{page_id}' labels"), || {
            let url = format!(
                "{}?limit={PAGE_SIZE}&start={start}",
                self.api_v1_url(&format!("/content/{enc_id}/label"))
            );
            let resp: ConfluenceLabelList = self.get_json(&url)?;
            let fetched = resp.results.len();
            start += fetched;
            let has_next = resp
                .links
                .as_ref()
                .and_then(|l| l.next.as_deref())
                .is_some();
            let last = fetched == 0 || (fetched < PAGE_SIZE && !has_next);
            Ok(RawPage {
                items: resp.results.into_iter().map(|l| l.name).collect(),
                last,
            })
        })?;
        Ok(labels)
    }

    fn add_page_labels(&self, page_id: &str, labels: &[String]) -> DomainResult<()> {
        if labels.is_empty() {
            return Ok(());
        }
        let enc_id = urlencoding::encode(page_id);
        let url = self.api_v1_url(&format!("/content/{enc_id}/label"));
        let body: Vec<Value> = labels
            .iter()
            .map(|name| json!({ "prefix": "global", "name": name }))
            .collect();
        self.http
            .send_json(
                self.http
                    .agent()
                    .post(&url)
                    .header("Accept", "application/json"),
                &body,
            )
            .map_err(Self::check_404)?;
        Ok(())
    }

    fn remove_page_label(&self, page_id: &str, label: &str) -> DomainResult<()> {
        let enc_id = urlencoding::encode(page_id);
        let enc_label = urlencoding::encode(label);
        let url = format!(
            "{}?name={enc_label}",
            self.api_v1_url(&format!("/content/{enc_id}/label"))
        );
        self.http
            .call(
                self.http
                    .agent()
                    .delete(&url)
                    .header("Accept", "application/json"),
            )
            .map_err(Self::check_404)?;
        Ok(())
    }

    fn get_all_v2_pages<R, T>(
        &self,
        what: &str,
        path: &str,
        extract: impl Fn(R) -> (Vec<T>, Option<ConfluencePaginationLinks>),
    ) -> DomainResult<Vec<T>>
    where
        R: DeserializeOwned,
    {
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();
        fetch_pages_to_end(what, || {
            let mut url = format!("{}?limit=100", self.api_v2_url(path));
            if let Some(ref c) = cursor {
                url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
            }
            let resp: R = self.get_json(&url)?;
            let (items, links) = extract(resp);
            let next = if items.is_empty() {
                None
            } else {
                links.as_ref().and_then(extract_next_cursor)
            };
            let last = match next {
                None => true,
                Some(ref next_tok) => {
                    if !seen_cursors.insert(next_tok.clone()) {
                        return Err(DomainError::PaginationStalled(format!(
                            "{what} cursor '{next_tok}' repeated"
                        )));
                    }
                    cursor = Some(next_tok.clone());
                    false
                }
            };
            Ok(RawPage { items, last })
        })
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
        if let Some(sid_or_key) = project_key {
            let sid = self.resolve_space_id(sid_or_key)?;
            url.push_str(&format!("&space-id={}", urlencoding::encode(&sid)));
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
        let start = parse_offset_cursor(page.cursor.as_deref())?;

        let escaped = query
            .replace(['\r', '\n'], " ")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let cql = format!("type=page AND text~\"{escaped}\"");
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
        let space_id = self.resolve_space_id(&cmd.project_key)?;
        let req = CreateConfluencePage {
            space_id,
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
            self.send_json(self.http.agent().post(&self.api_v2_url("/pages")), &req)?;
        let mut doc = confluence_page_to_doc(page, &self.base_url);
        if !cmd.labels.is_empty() {
            self.add_page_labels(&doc.id, &cmd.labels)?;
            doc.labels = names_to_label_refs(&cmd.labels);
        }
        Ok(doc)
    }

    pub(crate) fn patch_doc(&self, key: &str, patch: &DocPatch) -> DomainResult<Document> {
        let needs_page_put = patch.title.is_some() || !matches!(patch.body, Patch::Unchanged);
        let updated_labels = if !patch.labels.is_unchanged() {
            let existing = self.get_page_labels(key)?;
            let next = patch.labels.apply_to(&existing).unwrap_or_default();
            let to_add: Vec<String> = next
                .iter()
                .filter(|n| !existing.iter().any(|e| unicode_eq_ignore_case(e, n)))
                .cloned()
                .collect();
            let to_remove: Vec<String> = existing
                .iter()
                .filter(|e| !next.iter().any(|n| unicode_eq_ignore_case(n, e)))
                .cloned()
                .collect();
            if !to_add.is_empty() {
                self.add_page_labels(key, &to_add)?;
            }
            for label in &to_remove {
                self.remove_page_label(key, label)?;
            }
            Some(next)
        } else {
            None
        };

        let mut doc = if needs_page_put {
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
                parent_id: None,
            };

            let enc_key = urlencoding::encode(key);
            let url = self.api_v2_url(&format!("/pages/{enc_key}"));
            let updated: ConfluencePage = self.send_json(self.http.agent().put(&url), &req)?;
            confluence_page_to_doc(updated, &self.base_url)
        } else {
            self.get_doc(key)?
        };

        if let Some(labels) = updated_labels {
            doc.labels = names_to_label_refs(&labels);
        }
        Ok(doc)
    }

    pub(crate) fn delete_doc(&self, key: &str) -> DomainResult<()> {
        let enc_key = urlencoding::encode(key);
        let url = self.api_v2_url(&format!("/pages/{enc_key}"));
        self.http
            .call(
                self.http
                    .agent()
                    .delete(&url)
                    .header("Accept", "application/json"),
            )
            .map_err(Self::check_404)?;
        Ok(())
    }

    pub(crate) fn list_child_docs(&self, parent_key: &str) -> DomainResult<Vec<Document>> {
        let enc_parent = urlencoding::encode(parent_key);
        let pages = self.get_all_v2_pages(
            &format!("Confluence page '{parent_key}' children"),
            &format!("/pages/{enc_parent}/children"),
            |resp: ConfluenceChildrenResponse| (resp.results, resp.links),
        )?;
        Ok(pages
            .into_iter()
            .map(|p| confluence_page_to_doc(p, &self.base_url))
            .collect())
    }

    pub(crate) fn move_doc(
        &self,
        key: &str,
        new_parent_key: Option<&str>,
    ) -> DomainResult<Document> {
        let current = self.get_raw_page(key)?;
        let current_version = current.version.as_ref().map(|v| v.number).unwrap_or(1);
        let current_status = current
            .status
            .clone()
            .unwrap_or_else(|| "current".to_string());
        let current_storage = current.body.and_then(|b| b.storage).and_then(|s| s.value);

        let req = UpdateConfluencePage {
            id: key.to_string(),
            title: Some(current.title),
            body: current_storage.map(|value| CreateConfluenceBody {
                representation: "storage".to_string(),
                value,
            }),
            version: UpdateConfluenceVersion {
                number: current_version + 1,
                message: None,
            },
            status: Some(current_status),
            parent_id: Some(new_parent_key.map(str::to_string)),
        };

        let enc_key = urlencoding::encode(key);
        let url = self.api_v2_url(&format!("/pages/{enc_key}"));
        let updated: ConfluencePage = self.send_json(self.http.agent().put(&url), &req)?;
        Ok(confluence_page_to_doc(updated, &self.base_url))
    }

    pub(crate) fn list_doc_comments(
        &self,
        key: &str,
        page: PageReq,
    ) -> DomainResult<Page<Comment>> {
        let limit = if page.limit == 0 { 100 } else { page.limit };
        let enc_key = urlencoding::encode(key);
        let mut url = format!(
            "{}?limit={limit}&body-format=storage",
            self.api_v2_url(&format!("/pages/{enc_key}/footer-comments"))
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
                value: markdown_to_storage(body),
            },
        };
        let comment: ConfluenceComment = self.send_json(
            self.http.agent().post(&self.api_v2_url("/footer-comments")),
            &req,
        )?;
        Ok(confluence_comment_to_domain(comment))
    }

    pub(crate) fn list_doc_attachments(&self, doc_key: &str) -> DomainResult<Vec<Attachment>> {
        let enc_key = urlencoding::encode(doc_key);
        let atts = self.get_all_v2_pages(
            &format!("Confluence page '{doc_key}' attachments"),
            &format!("/pages/{enc_key}/attachments"),
            |resp: ConfluenceAttachmentList| (resp.results, resp.links),
        )?;
        Ok(atts
            .into_iter()
            .map(|att| confluence_attachment_to_domain(att, &self.base_url))
            .collect())
    }

    pub(crate) fn upload_doc_attachments(
        &self,
        doc_key: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<Attachment>> {
        let enc_key = urlencoding::encode(doc_key);
        let url = self.api_v1_url(&format!("/content/{enc_key}/child/attachment"));
        let mut form = http::file_form("file", &upload.files)?;
        if let Some(comment) = upload.comment.as_deref() {
            form = form.text("comment", comment);
        }
        if upload.minor_edit {
            form = form.text("minorEdit", "true");
        }
        let response = self
            .http
            .authorized(
                self.http
                    .agent()
                    .post(&url)
                    .header("Accept", "application/json")
                    .header("X-Atlassian-Token", "nocheck"),
            )
            .send(form)
            .map_err(|err| self.http.map_err(err))?;
        let uploaded: ConfluenceAttachmentUploadResponse = self.http.read_json(
            self.http
                .check_response(response)
                .map_err(Self::check_404)?,
        )?;
        Ok(uploaded
            .results
            .into_iter()
            .map(|att| confluence_uploaded_to_domain(att, &self.base_url))
            .collect())
    }
}

fn names_to_label_refs(names: &[String]) -> Vec<LabelRef> {
    names
        .iter()
        .map(|name| LabelRef {
            issues_count: None,
            id: Some(name.clone()),
            name: name.clone(),
            color: None,
            description: None,
        })
        .collect()
}

fn resolve_wiki_url(raw: &str, wiki_base_url: &str) -> String {
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else if raw.starts_with('/') {
        format!("{wiki_base_url}{raw}")
    } else {
        format!("{wiki_base_url}/{raw}")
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
        .map(|web_ui| resolve_wiki_url(web_ui, wiki_base_url));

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
        .map(|web_ui| resolve_wiki_url(web_ui, wiki_base_url));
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

fn confluence_attachment_to_domain(att: ConfluenceAttachment, wiki_base_url: &str) -> Attachment {
    Attachment {
        id: att.id,
        name: att.title,
        size: att.file_size.unwrap_or(0),
        mime_type: att.media_type,
        url: att
            .links
            .and_then(|l| l.download)
            .map(|dl| resolve_wiki_url(&dl, wiki_base_url)),
        created_at: parse_jira_datetime(&att.created_at),
        author: None,
        comment_id: None,
        markdown: None,
    }
}

fn confluence_uploaded_to_domain(
    att: ConfluenceAttachmentUpload,
    wiki_base_url: &str,
) -> Attachment {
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
        url: att
            .links
            .and_then(|l| l.download)
            .map(|dl| resolve_wiki_url(&dl, wiki_base_url)),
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
struct ConfluenceSpaceList {
    #[serde(default)]
    results: Vec<ConfluenceSpace>,
}

#[derive(Debug, Deserialize)]
struct ConfluenceSpace {
    id: String,
    key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ConfluenceLabelList {
    #[serde(default)]
    results: Vec<ConfluenceLabel>,
    #[serde(rename = "_links")]
    links: Option<ConfluencePaginationLinks>,
}

#[derive(Debug, Deserialize)]
struct ConfluenceLabel {
    name: String,
}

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
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<Option<String>>,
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
    #[serde(rename = "_links")]
    links: Option<ConfluencePaginationLinks>,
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
    #[serde(rename = "_links")]
    links: Option<ConfluencePaginationLinks>,
}
