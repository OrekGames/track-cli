//! Pure-Rust `git` CLI manager for GitHub Wiki repositories.
//!
//! Replaces `git2`, `walkdir`, `serde_yaml`, and `deunicode` with direct
//! `std::process::Command::new("git")` calls, `std::fs::read_dir` recursion,
//! an inline 2-field YAML frontmatter parser/writer, and a pure-Rust slug helper.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use chrono::{DateTime, Utc};

use super::web_base_url;
use crate::adapters::http::without_secrets;
use crate::domain::{
    AttachmentUpload, AttachmentUploadFile, DomainError, DomainResult, ManagedAttachmentEntry,
    ManagedAttachments, base64_encode, contains_ignore_case,
};

const ATTACHMENT_ROOT: &str = ".track-attachments";

/// Every wiki failure surfaces as `API error (500): Wiki error: ...`.
fn wiki_error(message: impl std::fmt::Display) -> DomainError {
    DomainError::Api {
        status: 500,
        message: format!("Wiki error: {message}"),
    }
}

/// YAML front matter (`title`, `tags`, and preserved unknown lines) for wiki pages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FrontMatter {
    title: Option<String>,
    tags: Vec<String>,
    extra: Vec<String>,
}

/// Represents a wiki page stored as a Markdown file in the wiki git repository.
#[derive(Debug, Clone)]
pub struct WikiPage {
    /// Page slug (relative path without `.md`, slash-separated).
    pub slug: String,
    /// Page title (from front matter or filename).
    pub title: String,
    /// Markdown content (without front matter).
    pub content: String,
    /// Parent directory slug (if nested).
    pub parent: Option<String>,
    /// Tags from front matter.
    pub tags: Vec<String>,
    /// Unknown YAML front matter lines preserved verbatim across rewrites.
    pub(crate) extra_frontmatter: Vec<String>,
    /// Creation timestamp (earliest commit touching the page).
    pub created: DateTime<Utc>,
    /// Last update timestamp (latest commit touching the page).
    pub updated: DateTime<Utc>,
    /// Author of the latest commit touching the page.
    pub author: Option<String>,
}

impl WikiPage {
    /// Whether the title, content, or any tag contains `query_lower`
    /// (which must already be lowercased) case-insensitively.
    pub(crate) fn matches_query(&self, query_lower: &str) -> bool {
        contains_ignore_case(&self.title, query_lower)
            || contains_ignore_case(&self.content, query_lower)
            || self
                .tags
                .iter()
                .any(|tag| contains_ignore_case(tag, query_lower))
    }
}

/// Attachment managed inside a wiki repository's `.track-attachments/` tree.
#[derive(Debug, Clone)]
pub struct WikiAttachment {
    pub name: String,
    pub path: String,
    pub size: i64,
    pub mime_type: Option<String>,
    pub url: Option<String>,
    pub markdown: String,
}

fn has_windows_drive_prefix(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Validate a slug to prevent path traversal and access to reserved wiki paths.
///
/// Permits benign double dots inside a filename (e.g. `"v1..v2"`), while
/// rejecting empty slugs, NULs, backslashes, drive prefixes, `.`, `..`, root
/// prefixes, `.git`, `.track-attachments`, and `_`-prefixed special pages.
pub(crate) fn validate_slug(slug: &str) -> DomainResult<()> {
    if slug.is_empty()
        || slug.starts_with('/')
        || slug.starts_with('\\')
        || slug.contains('\\')
        || slug.contains('\0')
        || has_windows_drive_prefix(slug)
    {
        return Err(wiki_error(format!("Invalid slug: '{slug}'")));
    }

    let mut saw_normal = false;
    for component in Path::new(slug).components() {
        match component {
            Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir => {
                return Err(wiki_error(format!("Invalid slug: '{slug}'")));
            }
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.is_empty()
                    || s == ".git"
                    || s == ATTACHMENT_ROOT
                    || s.starts_with('_')
                    || has_windows_drive_prefix(&s)
                {
                    return Err(wiki_error(format!("Invalid slug: '{slug}'")));
                }
                saw_normal = true;
            }
        }
    }

    if !saw_normal {
        return Err(wiki_error(format!("Invalid slug: '{slug}'")));
    }
    Ok(())
}

/// Manages a GitHub wiki as a local cached Git repository via the `git` CLI.
pub struct GitHubWiki {
    owner: String,
    repo: String,
    token: String,
    git_base_url: String,
    wiki_url_override: Option<String>,
    cache_dir: PathBuf,
    initialized: Mutex<bool>,
    page_cache: Mutex<HashMap<PathBuf, WikiPage>>,
}

impl GitHubWiki {
    /// Create a new `GitHubWiki` (lightweight, no I/O) for the repository served
    /// by the REST API at `api_base_url`.
    pub fn new(api_base_url: &str, owner: &str, repo: &str, token: &str) -> Self {
        let cache_dir = Self::get_cache_dir(owner, repo);

        Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            token: token.to_string(),
            git_base_url: web_base_url(api_base_url),
            wiki_url_override: None,
            cache_dir,
            initialized: Mutex::new(false),
            page_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Create a `GitHubWiki` with a specific cache directory, pre-initialized.
    /// For testing only — skips clone/fetch on first use.
    #[cfg(test)]
    pub(crate) fn new_with_cache_dir(
        owner: &str,
        repo: &str,
        token: &str,
        cache_dir: PathBuf,
    ) -> Self {
        Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            token: token.to_string(),
            git_base_url: "https://github.com".to_string(),
            wiki_url_override: None,
            cache_dir,
            initialized: Mutex::new(true),
            page_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Create an uninitialized `GitHubWiki` pointing at a custom remote URL (e.g. a
    /// local bare repository path) and cache directory, for testing clone & fetch flows.
    #[cfg(test)]
    pub(crate) fn new_with_remote_url(
        remote_url: impl Into<String>,
        owner: &str,
        repo: &str,
        token: &str,
        cache_dir: PathBuf,
    ) -> Self {
        let remote_url = remote_url.into();
        let git_base_url = remote_url.trim_end_matches('/').to_string();
        Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            token: token.to_string(),
            git_base_url,
            wiki_url_override: Some(remote_url),
            cache_dir,
            initialized: Mutex::new(false),
            page_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Get cache directory for this wiki.
    fn get_cache_dir(owner: &str, repo: &str) -> PathBuf {
        let base_dir = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());

        base_dir
            .join(".cache")
            .join("track")
            .join("wikis")
            .join(owner)
            .join(repo)
    }

    /// Get wiki repository URL (credentials are never embedded in the URL).
    pub(crate) fn wiki_url(&self) -> String {
        if let Some(ref url) = self.wiki_url_override {
            return url.clone();
        }
        format!(
            "{}/{}/{}.wiki.git",
            self.git_base_url, self.owner, self.repo
        )
    }

    /// Build a `git` command with non-interactive guards and, when talking to an
    /// `http://` or `https://` wiki with a non-empty token, host-scoped
    /// `GIT_CONFIG_*` Basic auth header injection.
    ///
    /// Returns the configured [`Command`] along with the optional base64 secret
    /// string so callers can redact both the raw token and base64 credential from
    /// any captured stdout/stderr.
    fn build_git_command(&self, args: &[&str]) -> (Command, Option<String>) {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never");

        let url = self.wiki_url();
        let is_http = url.starts_with("http://") || url.starts_with("https://");
        let b64 = if is_http && !self.token.is_empty() {
            let b64 = base64_encode(format!("{}:x-oauth-basic", self.token).as_bytes());
            let origin = self.git_base_url.trim_end_matches('/');
            let base_count = std::env::var("GIT_CONFIG_COUNT")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            cmd.env("GIT_CONFIG_COUNT", (base_count + 1).to_string())
                .env(
                    format!("GIT_CONFIG_KEY_{base_count}"),
                    format!("http.{origin}/.extraHeader"),
                )
                .env(
                    format!("GIT_CONFIG_VALUE_{base_count}"),
                    format!("Authorization: Basic {b64}"),
                );
            Some(b64)
        } else {
            None
        };

        (cmd, b64)
    }

    /// Redact both raw token and base64 credential from captured git output.
    fn redact(&self, text: &str, b64: Option<&str>) -> String {
        match b64 {
            Some(secret) => without_secrets(text, &[&self.token, secret]),
            None => without_secrets(text, &[&self.token]),
        }
    }

    /// Execute a `git` command, returning redacted stdout on success or a redacted
    /// error message on failure.
    fn run_git(&self, args: &[&str]) -> Result<String, String> {
        let (mut cmd, b64) = self.build_git_command(args);
        let output = cmd.output().map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                "git executable not found on PATH".to_string()
            } else {
                self.redact(&err.to_string(), b64.as_deref())
            }
        })?;

        let stdout = self.redact(&String::from_utf8_lossy(&output.stdout), b64.as_deref());
        let stderr = self.redact(&String::from_utf8_lossy(&output.stderr), b64.as_deref());

        if output.status.success() {
            Ok(stdout)
        } else {
            let detail = stderr.trim();
            let detail = if detail.is_empty() {
                stdout.trim()
            } else {
                detail
            };
            if detail.is_empty() {
                Err(format!("git exited with status {}", output.status))
            } else {
                Err(detail.to_string())
            }
        }
    }

    /// Run a `git` command in `self.cache_dir` (`git -C <cache_dir> ...`).
    fn run_git_in_cache(&self, args: &[&str]) -> Result<String, String> {
        let cache_str = self.cache_dir.to_string_lossy();
        let mut full_args = Vec::with_capacity(args.len() + 2);
        full_args.push("-C");
        full_args.push(cache_str.as_ref());
        full_args.extend_from_slice(args);
        self.run_git(&full_args)
    }

    /// Initialize wiki repository (clone or fetch).
    pub fn ensure_initialized(&self) -> DomainResult<()> {
        let mut initialized = self
            .initialized
            .lock()
            .map_err(|_| wiki_error("Failed to acquire initialization lock"))?;

        if *initialized {
            return Ok(());
        }

        if self.cache_dir.exists() {
            self.fetch_and_merge()?;
        } else {
            self.clone_wiki()?;
        }

        *initialized = true;
        Ok(())
    }

    /// Clone the wiki repository (`master` branch, falling back to plain clone for empty repos).
    fn clone_wiki(&self) -> DomainResult<()> {
        self.clear_cache();
        if let Some(parent) = self.cache_dir.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| wiki_error(format!("Failed to create cache directory: {e}")))?;
        }

        let url = self.wiki_url();
        let dir = self.cache_dir.to_string_lossy();
        let result = self.run_git(&[
            "clone",
            "--branch",
            "master",
            "--single-branch",
            "--",
            &url,
            &dir,
        ]);
        if let Err(err) = result {
            let lower = err.to_ascii_lowercase();
            let missing_master = lower.contains("remote branch master not found")
                || lower.contains("couldn't find remote ref master")
                || lower.contains("did not match any file");
            if missing_master {
                let _ = fs::remove_dir_all(&self.cache_dir);
                self.run_git(&["clone", "--", &url, &dir]).map_err(|e| {
                    wiki_error(format!(
                        "Failed to clone wiki (wiki may not exist or may be disabled): {e}"
                    ))
                })?;
                return Ok(());
            }
            return Err(wiki_error(format!(
                "Failed to clone wiki (wiki may not exist or may be disabled): {err}"
            )));
        }

        Ok(())
    }

    /// Fetch latest `master` and fast-forward merge.
    fn fetch_and_merge(&self) -> DomainResult<()> {
        self.clear_cache();

        if let Err(fetch_err) = self.run_git_in_cache(&["fetch", "origin", "master"]) {
            let lower = fetch_err.to_ascii_lowercase();
            let remote_empty = lower.contains("couldn't find remote ref master")
                || lower.contains("remote branch master not found");
            if remote_empty
                && self
                    .run_git_in_cache(&["rev-parse", "--verify", "HEAD"])
                    .is_err()
            {
                return Ok(());
            }
            return Err(wiki_error(format!("Failed to fetch: {fetch_err}")));
        }

        if let Err(merge_err) = self.run_git_in_cache(&["merge", "--ff-only", "FETCH_HEAD"]) {
            let is_ancestor = self
                .run_git_in_cache(&["merge-base", "--is-ancestor", "HEAD", "FETCH_HEAD"])
                .is_ok();
            if !is_ancestor {
                return Err(wiki_error(
                    "Wiki has diverged; non-fast-forward merge required. \
                     Delete the cache at ~/.cache/track/wikis/ and retry.",
                ));
            }
            return Err(wiki_error(format!("Failed to fast-forward: {merge_err}")));
        }

        Ok(())
    }

    /// List all wiki pages.
    pub fn list_pages(&self) -> DomainResult<Vec<WikiPage>> {
        self.ensure_initialized()?;

        let mut pages = Vec::new();
        self.collect_pages_in(&self.cache_dir, &mut pages)?;
        pages.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(pages)
    }

    /// Recursively collect `.md` wiki pages under `dir` using `fs::read_dir`
    /// without following symlinks.
    fn collect_pages_in(&self, dir: &Path, pages: &mut Vec<WikiPage>) -> DomainResult<()> {
        let entries =
            fs::read_dir(dir).map_err(|e| wiki_error(format!("Failed to read directory: {e}")))?;

        for entry in entries {
            let entry =
                entry.map_err(|e| wiki_error(format!("Failed to read directory entry: {e}")))?;
            let path = entry.path();

            if self.should_skip_path(&path) {
                continue;
            }

            let file_type = entry
                .file_type()
                .map_err(|e| wiki_error(format!("Failed to inspect file type: {e}")))?;
            if file_type.is_symlink() {
                continue;
            }

            if file_type.is_dir() {
                self.collect_pages_in(&path, pages)?;
            } else if file_type.is_file()
                && path.extension().and_then(|s| s.to_str()) == Some("md")
                && let Ok(page) = self.read_page(&path)
            {
                pages.push(page);
            }
        }

        Ok(())
    }

    /// Check if path should be skipped.
    pub(crate) fn should_skip_path(&self, path: &Path) -> bool {
        let path_str = path.to_string_lossy().replace('\\', "/");

        if path_str.contains("/.git/") || path_str.ends_with("/.git") {
            return true;
        }

        if let Some(filename) = path.file_name() {
            let filename_str = filename.to_string_lossy();
            if filename_str.starts_with('_') {
                return true; // _Sidebar.md, _Header.md, _Footer.md
            }
        }

        if path_str.contains(&format!("/{ATTACHMENT_ROOT}/"))
            || path_str.ends_with(&format!("/{ATTACHMENT_ROOT}"))
        {
            return true;
        }

        false
    }

    fn clear_cache(&self) {
        if let Ok(mut cache) = self.page_cache.lock() {
            cache.clear();
        }
    }

    fn invalidate_path(&self, path: &Path) {
        if let Ok(mut cache) = self.page_cache.lock() {
            cache.remove(path);
        }
    }

    /// Read a wiki page from disk.
    fn read_page(&self, path: &Path) -> DomainResult<WikiPage> {
        if let Ok(cache) = self.page_cache.lock()
            && let Some(page) = cache.get(path)
        {
            return Ok(page.clone());
        }

        let content = fs::read_to_string(path)
            .map_err(|e| wiki_error(format!("Failed to read file: {e}")))?;

        let (front_matter, content) = parse_markdown_with_frontmatter(&content);

        let relative_path = path
            .strip_prefix(&self.cache_dir)
            .map_err(|_| wiki_error("Invalid path"))?;

        let slug = normalize_git_path(&relative_path.with_extension(""));

        let parent = relative_path.parent().and_then(|p| {
            if p == Path::new("") {
                None
            } else {
                Some(normalize_git_path(p))
            }
        });

        let title = front_matter
            .title
            .clone()
            .or_else(|| {
                path.file_stem()
                    .map(|s| s.to_string_lossy().replace('-', " "))
            })
            .unwrap_or_else(|| slug.clone());

        let (created, updated, author) = self.get_file_timestamps(path)?;

        let page = WikiPage {
            slug,
            title,
            content,
            parent,
            tags: front_matter.tags,
            extra_frontmatter: front_matter.extra,
            created,
            updated,
            author,
        };

        if let Ok(mut cache) = self.page_cache.lock() {
            cache.insert(path.to_path_buf(), page.clone());
        }

        Ok(page)
    }

    /// Get file timestamps and latest author via `git log --format=%at%x09%an -- <path>`.
    fn get_file_timestamps(
        &self,
        path: &Path,
    ) -> DomainResult<(DateTime<Utc>, DateTime<Utc>, Option<String>)> {
        let relative_path = path
            .strip_prefix(&self.cache_dir)
            .map_err(|_| wiki_error("Invalid path"))?;
        let rel_str = normalize_git_path(relative_path);

        let output = self
            .run_git_in_cache(&["log", "--format=%at%x09%an", "--", &rel_str])
            .map_err(|e| wiki_error(format!("Failed to read git history: {e}")))?;

        let mut first_entry: Option<(DateTime<Utc>, String)> = None;
        let mut last_ts: Option<DateTime<Utc>> = None;

        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some((epoch_str, author)) = trimmed.split_once('\t') else {
                continue;
            };
            let Ok(secs) = epoch_str.parse::<i64>() else {
                continue;
            };
            let ts = DateTime::from_timestamp(secs, 0).unwrap_or_else(Utc::now);
            if first_entry.is_none() {
                let author_name = if author.is_empty() {
                    "Unknown".to_string()
                } else {
                    author.to_string()
                };
                first_entry = Some((ts, author_name));
            }
            last_ts = Some(ts);
        }

        match first_entry {
            Some((updated, author)) => {
                let created = last_ts.unwrap_or(updated);
                Ok((created, updated, Some(author)))
            }
            None => {
                let now = Utc::now();
                Ok((now, now, None))
            }
        }
    }

    /// Get a specific page by slug.
    pub fn get_page(&self, slug: &str) -> DomainResult<WikiPage> {
        validate_slug(slug)?;
        self.ensure_initialized()?;

        let page_path = self.cache_dir.join(format!("{slug}.md"));

        if !page_path.exists() {
            return Err(wiki_error(format!("Page '{slug}' not found")));
        }

        self.read_page(&page_path)
    }

    /// Create a new wiki page.
    pub fn create_page(
        &self,
        slug: &str,
        title: &str,
        content: &str,
        tags: Vec<String>,
    ) -> DomainResult<WikiPage> {
        validate_slug(slug)?;
        self.ensure_initialized()?;

        let page_path = self.cache_dir.join(format!("{slug}.md"));

        if page_path.exists() {
            return Err(wiki_error(format!("Page '{slug}' already exists")));
        }

        if let Some(parent) = page_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| wiki_error(format!("Failed to create directory: {e}")))?;
        }

        let markdown = generate_markdown_with_frontmatter(slug, title, content, &tags, &[]);

        fs::write(&page_path, markdown)
            .map_err(|e| wiki_error(format!("Failed to write file: {e}")))?;
        self.invalidate_path(&page_path);

        self.commit_and_push(&format!("Create {slug}"), &[&page_path])?;

        self.read_page(&page_path)
    }

    /// Update an existing wiki page.
    pub fn update_page(
        &self,
        slug: &str,
        title: Option<&str>,
        content: Option<&str>,
        tags: Option<Vec<String>>,
    ) -> DomainResult<WikiPage> {
        validate_slug(slug)?;
        self.ensure_initialized()?;

        let page_path = self.cache_dir.join(format!("{slug}.md"));

        if !page_path.exists() {
            return Err(wiki_error(format!("Page '{slug}' not found")));
        }

        let existing = self.read_page(&page_path)?;

        let new_title = title.unwrap_or(&existing.title);
        let new_content = content.unwrap_or(&existing.content);
        let new_tags = tags.unwrap_or(existing.tags);

        let markdown = generate_markdown_with_frontmatter(
            slug,
            new_title,
            new_content,
            &new_tags,
            &existing.extra_frontmatter,
        );

        fs::write(&page_path, markdown)
            .map_err(|e| wiki_error(format!("Failed to write file: {e}")))?;
        self.invalidate_path(&page_path);

        self.commit_and_push(&format!("Update {slug}"), &[&page_path])?;

        self.read_page(&page_path)
    }

    /// Delete a wiki page.
    pub fn delete_page(&self, slug: &str) -> DomainResult<()> {
        validate_slug(slug)?;
        self.ensure_initialized()?;

        let page_path = self.cache_dir.join(format!("{slug}.md"));

        if !page_path.exists() {
            return Err(wiki_error(format!("Page '{slug}' not found")));
        }

        fs::remove_file(&page_path)
            .map_err(|e| wiki_error(format!("Failed to delete file: {e}")))?;
        self.invalidate_path(&page_path);

        self.commit_and_push(&format!("Delete {slug}"), &[&page_path])?;

        Ok(())
    }

    /// List attachments from the managed markdown block on a page.
    pub fn list_attachments(&self, slug: &str) -> DomainResult<Vec<WikiAttachment>> {
        let page = self.get_page(slug)?;
        Ok(ManagedAttachments::parse(&page.content)
            .into_iter()
            .map(|entry| {
                let disk_path = self.cache_dir.join(&entry.url);
                let size = disk_path
                    .metadata()
                    .map(|metadata| metadata.len() as i64)
                    .unwrap_or(0);
                WikiAttachment {
                    mime_type: guess_mime_type(&entry.url),
                    markdown: entry.markdown,
                    name: entry.name,
                    path: entry.url.clone(),
                    size,
                    url: Some(entry.url),
                }
            })
            .collect())
    }

    /// Copy files into the wiki repository and update the page's managed attachment block.
    pub fn add_attachments(
        &self,
        slug: &str,
        upload: &AttachmentUpload,
    ) -> DomainResult<Vec<WikiAttachment>> {
        if upload.comment.is_some() {
            return Err(wiki_error(
                "GitHub wiki attachment fallback does not support --comment",
            ));
        }

        validate_slug(slug)?;
        self.ensure_initialized()?;

        let page_path = self.cache_dir.join(format!("{slug}.md"));
        if !page_path.exists() {
            return Err(wiki_error(format!("Page '{slug}' not found")));
        }

        let page = self.read_page(&page_path)?;
        let mut existing = ManagedAttachments::parse(&page.content);
        let mut uploaded = Vec::new();
        let mut changed_paths = Vec::new();

        for file in &upload.files {
            let name = attachment_file_name(file)?;
            let relative_path = attachment_relative_path(slug, &name);
            let destination = self.cache_dir.join(&relative_path);

            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    wiki_error(format!("Failed to create attachment directory: {e}"))
                })?;
            }

            fs::copy(&file.path, &destination)
                .map_err(|e| wiki_error(format!("Failed to copy attachment: {e}")))?;

            let path = normalize_git_path(&relative_path);
            let entry = ManagedAttachmentEntry::link(&name, &path);
            existing.retain(|e| e.url != path);
            let markdown = entry.markdown.clone();
            existing.push(entry);

            let size = destination
                .metadata()
                .map(|metadata| metadata.len() as i64)
                .unwrap_or(0);
            let mime_type = file.mime_type.clone().or_else(|| guess_mime_type(&path));

            uploaded.push(WikiAttachment {
                name,
                path: path.clone(),
                size,
                mime_type,
                url: Some(path),
                markdown,
            });
            changed_paths.push(destination);
        }

        let updated_content = ManagedAttachments::replace(&page.content, &existing);
        let markdown = generate_markdown_with_frontmatter(
            slug,
            &page.title,
            &updated_content,
            &page.tags,
            &page.extra_frontmatter,
        );
        fs::write(&page_path, markdown)
            .map_err(|e| wiki_error(format!("Failed to update page: {e}")))?;
        changed_paths.push(page_path);

        let changed_refs: Vec<&Path> = changed_paths.iter().map(PathBuf::as_path).collect();
        self.commit_and_push(&format!("Attach files to {slug}"), changed_refs.as_slice())?;

        Ok(uploaded)
    }

    /// Move a page to a new parent directory (or root when `new_parent` is `None`).
    pub fn move_page(&self, slug: &str, new_parent: Option<&str>) -> DomainResult<WikiPage> {
        validate_slug(slug)?;
        if let Some(parent) = new_parent {
            validate_slug(parent)?;
        }
        self.ensure_initialized()?;

        let old_path = self.cache_dir.join(format!("{slug}.md"));

        if !old_path.exists() {
            return Err(wiki_error(format!("Page '{slug}' not found")));
        }

        let filename = Path::new(slug)
            .file_name()
            .ok_or_else(|| wiki_error("Invalid slug"))?
            .to_string_lossy();

        let new_slug = match new_parent {
            Some(parent) => format!("{parent}/{filename}"),
            None => filename.into_owned(),
        };
        let new_path = self.cache_dir.join(format!("{new_slug}.md"));

        if new_path == old_path {
            return self.read_page(&old_path);
        }
        if new_path.exists() {
            return Err(wiki_error(format!("Page '{new_slug}' already exists")));
        }

        if let Some(parent) = new_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| wiki_error(format!("Failed to create directory: {e}")))?;
        }

        fs::rename(&old_path, &new_path)
            .map_err(|e| wiki_error(format!("Failed to move file: {e}")))?;
        self.invalidate_path(&old_path);
        self.invalidate_path(&new_path);

        self.commit_and_push(
            &format!("Move {slug} to {}", new_parent.unwrap_or("root")),
            &[&old_path, &new_path],
        )?;

        self.read_page(&new_path)
    }

    /// Stage, commit, and push `paths` to `origin/master`.
    ///
    /// Skips committing when the working tree has no staged changes. If `git push`
    /// fails, rolls back with `git reset --hard HEAD~1` + `git clean -fd -- <paths>`
    /// (and resets `*initialized = false` if `cache_dir` must be deleted on an
    /// initial-commit failure) so local cache never diverges or keeps unpublished files.
    fn commit_and_push(&self, message: &str, paths: &[&Path]) -> DomainResult<()> {
        self.clear_cache();

        let mut rel_paths = Vec::with_capacity(paths.len());
        for path in paths {
            let relative_path = path
                .strip_prefix(&self.cache_dir)
                .map_err(|_| wiki_error("Invalid path"))?;
            rel_paths.push(normalize_git_path(relative_path));
        }

        let mut add_args = Vec::with_capacity(rel_paths.len() + 3);
        add_args.push("add");
        add_args.push("-A");
        add_args.push("--");
        for rel in &rel_paths {
            add_args.push(rel.as_str());
        }
        self.run_git_in_cache(&add_args)
            .map_err(|e| wiki_error(format!("Failed to stage files: {e}")))?;

        let status = self
            .run_git_in_cache(&["status", "--porcelain"])
            .map_err(|e| wiki_error(format!("Failed to inspect git status: {e}")))?;
        if status.trim().is_empty() {
            return Ok(());
        }

        self.run_git_in_cache(&[
            "-c",
            "user.name=track-cli",
            "-c",
            "user.email=track@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            message,
        ])
        .map_err(|e| wiki_error(format!("Failed to commit: {e}")))?;

        if let Err(push_err) = self.run_git_in_cache(&["push", "origin", "HEAD:refs/heads/master"])
        {
            let reset_ok = self
                .run_git_in_cache(&["reset", "--hard", "HEAD~1"])
                .is_ok();
            if reset_ok {
                let mut clean_args = Vec::with_capacity(rel_paths.len() + 3);
                clean_args.push("clean");
                clean_args.push("-fd");
                clean_args.push("--");
                for rel in &rel_paths {
                    clean_args.push(rel.as_str());
                }
                let _ = self.run_git_in_cache(&clean_args);
            } else {
                let _ = fs::remove_dir_all(&self.cache_dir);
                if let Ok(mut initialized) = self.initialized.lock() {
                    *initialized = false;
                }
            }
            return Err(wiki_error(format!("Failed to push to master: {push_err}")));
        }

        Ok(())
    }

    /// Search pages by title, content, or tag.
    pub fn search_pages(&self, query: &str) -> DomainResult<Vec<WikiPage>> {
        let query_lower = query.to_lowercase();
        let mut pages = self.list_pages()?;
        pages.retain(|page| page.matches_query(&query_lower));
        Ok(pages)
    }

    /// Get child pages directly under a parent directory slug.
    pub fn get_child_pages(&self, parent_slug: &str) -> DomainResult<Vec<WikiPage>> {
        let pages = self.list_pages()?;
        Ok(pages
            .into_iter()
            .filter(|page| page.parent.as_deref() == Some(parent_slug))
            .collect())
    }

    /// Fast local check for direct `.md` child pages without spawning `git log`.
    pub(crate) fn has_child_pages(&self, parent_slug: &str) -> DomainResult<bool> {
        validate_slug(parent_slug)?;
        self.ensure_initialized()?;

        let dir = self.cache_dir.join(parent_slug);
        if !dir.is_dir() {
            return Ok(false);
        }
        let entries =
            fs::read_dir(dir).map_err(|e| wiki_error(format!("Failed to read directory: {e}")))?;
        for entry in entries {
            let entry =
                entry.map_err(|e| wiki_error(format!("Failed to read directory entry: {e}")))?;
            let path = entry.path();
            if self.should_skip_path(&path) {
                continue;
            }
            let file_type = entry
                .file_type()
                .map_err(|e| wiki_error(format!("Failed to inspect file type: {e}")))?;
            if file_type.is_file() && path.extension().and_then(|s| s.to_str()) == Some("md") {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

// ============================================================================
// Pure-Rust Helpers: Path Normalization, Frontmatter, Slugify
// ============================================================================

fn normalize_git_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn default_stem_title(slug: &str) -> String {
    Path::new(slug)
        .file_stem()
        .map(|s| s.to_string_lossy().replace('-', " "))
        .unwrap_or_else(|| slug.to_string())
}

/// Parse `--- ... ---` YAML frontmatter supporting `title`, `tags`, and preserving unknown keys.
fn parse_markdown_with_frontmatter(content: &str) -> (FrontMatter, String) {
    let lines: Vec<&str> = content.lines().collect();

    if lines.first() == Some(&"---")
        && let Some(end_idx) = lines.iter().skip(1).position(|&line| line == "---")
    {
        let yaml_lines = &lines[1..end_idx + 1];
        if let Some(front_matter) = parse_frontmatter_lines(yaml_lines) {
            let content_start = (end_idx + 2).min(lines.len());
            let mut content_lines = &lines[content_start..];
            if content_lines.first() == Some(&"") {
                content_lines = &content_lines[1..];
            }
            return (front_matter, content_lines.join("\n"));
        }
    }

    (FrontMatter::default(), content.to_string())
}

fn parse_frontmatter_lines(lines: &[&str]) -> Option<FrontMatter> {
    let mut fm = FrontMatter::default();
    let mut in_tags = false;
    let mut in_extra = false;

    for raw in lines {
        let trimmed = raw.trim();
        let is_indented = raw.starts_with([' ', '\t']);

        if trimmed.is_empty() || trimmed.starts_with('#') {
            if in_extra {
                fm.extra.push((*raw).to_string());
            }
            continue;
        }

        if let Some(item) = trimmed.strip_prefix("- ") {
            if in_tags {
                fm.tags.push(unquote_yaml_scalar(item.trim()));
                continue;
            }
            if in_extra {
                fm.extra.push((*raw).to_string());
                continue;
            }
            return None;
        }

        if is_indented && in_extra {
            fm.extra.push((*raw).to_string());
            continue;
        }

        in_tags = false;
        in_extra = false;
        let (key, val) = trimmed.split_once(':')?;
        let val = val.trim();
        match key.trim() {
            "title" => {
                if !val.is_empty() && val != "null" && val != "~" {
                    fm.title = Some(unquote_yaml_scalar(val));
                }
            }
            "tags" => {
                if val.is_empty() {
                    in_tags = true;
                } else if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                {
                    for item in split_yaml_inline_list(inner) {
                        if !item.is_empty() {
                            fm.tags.push(unquote_yaml_scalar(&item));
                        }
                    }
                } else {
                    fm.extra.push((*raw).to_string());
                    in_extra = true;
                }
            }
            _ => {
                fm.extra.push((*raw).to_string());
                in_extra = true;
            }
        }
    }

    Some(fm)
}

fn split_yaml_inline_list(inner: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = inner.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('"') => {
                current.push(c);
                if c == '\\' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else if c == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                current.push(c);
                if c == '\'' {
                    if chars.peek() == Some(&'\'') {
                        current.push(chars.next().unwrap());
                    } else {
                        quote = None;
                    }
                }
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    current.push(c);
                }
                ',' => {
                    items.push(current.trim().to_string());
                    current.clear();
                }
                _ => current.push(c),
            },
            Some(_) => unreachable!(),
        }
    }

    let tail = current.trim();
    if !tail.is_empty() {
        items.push(tail.to_string());
    }
    items
}

fn unquote_yaml_scalar(s: &str) -> String {
    if let Some(inner) = s.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if let Some(inner) = s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        inner.replace("''", "'")
    } else {
        s.to_string()
    }
}

fn format_yaml_scalar(s: &str) -> String {
    let needs_quotes = s.is_empty()
        || s.starts_with(' ')
        || s.ends_with(' ')
        || s.ends_with(':')
        || s.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`',
        ])
        || s.contains(": ")
        || s.contains(" #")
        || s.contains(['\n', '\r', '\t', '"', '\\'])
        || matches!(s, "null" | "~" | "true" | "false" | "True" | "False");

    if !needs_quotes {
        return s.to_string();
    }

    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Generate markdown with YAML front matter whenever tags, extra keys, or a
/// non-default title (differing from the slug's stem title) are present.
fn generate_markdown_with_frontmatter(
    slug: &str,
    title: &str,
    content: &str,
    tags: &[String],
    extra: &[String],
) -> String {
    let has_custom_title = title != default_stem_title(slug);
    if tags.is_empty() && extra.is_empty() && !has_custom_title {
        return content.to_string();
    }

    let mut yaml_lines = Vec::new();
    if has_custom_title || !tags.is_empty() {
        yaml_lines.push(format!("title: {}", format_yaml_scalar(title)));
    }
    if !tags.is_empty() {
        let mut tags_block = "tags:".to_string();
        for tag in tags {
            tags_block.push_str("\n- ");
            tags_block.push_str(&format_yaml_scalar(tag));
        }
        yaml_lines.push(tags_block);
    }
    yaml_lines.extend(extra.iter().cloned());
    format!("---\n{}\n---\n\n{content}", yaml_lines.join("\n"))
}

/// Generate a deterministic, URL-safe, all-ASCII slug from arbitrary Unicode text.
///
/// - Preserves `/` as a wiki hierarchy path separator.
/// - Transliterates accented Latin and Cyrillic characters into natural ASCII
///   equivalents (`"Café au lait"` -> `"cafe-au-lait"`, `"Открыто"` -> `"otkryto"`).
/// - Encodes any other non-ASCII alphanumeric script (CJK, Hiragana, Hangul, etc.)
///   as deterministic ASCII tokens so distinct non-ASCII titles never collide.
pub(crate) fn slugify(text: &str) -> String {
    let mut raw = String::with_capacity(text.len());
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() || ch == '/' {
            raw.push(ch);
        } else if let Some(translit) = transliterate_char(ch) {
            raw.push_str(translit);
        } else if ch.is_alphanumeric() {
            raw.push_str(&format!("u{:x}", ch as u32));
        } else {
            raw.push('-');
        }
    }

    let mut result = String::with_capacity(raw.len());
    let mut prev_hyphen = false;
    for ch in raw.chars() {
        if ch == '-' {
            if !prev_hyphen {
                result.push('-');
            }
            prev_hyphen = true;
        } else {
            result.push(ch);
            prev_hyphen = false;
        }
    }
    result.trim_matches('-').to_string()
}

fn transliterate_char(ch: char) -> Option<&'static str> {
    Some(match ch {
        // Accented Latin
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'þ' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        // Cyrillic
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' => "g",
        'д' => "d",
        'е' | 'ё' => "e",
        'ж' => "zh",
        'з' => "z",
        'и' | 'й' => "i",
        'к' => "k",
        'л' => "l",
        'м' => "m",
        'н' => "n",
        'о' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' => "u",
        'ф' => "f",
        'х' => "kh",
        'ц' => "ts",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "shch",
        'ъ' | 'ь' => "",
        'ы' => "y",
        'э' => "e",
        'ю' => "yu",
        'я' => "ya",
        _ => return None,
    })
}

// ============================================================================
// Attachment Block Helpers
// ============================================================================

fn attachment_file_name(file: &AttachmentUploadFile) -> DomainResult<String> {
    let name = file
        .name
        .as_deref()
        .map(str::to_string)
        .or_else(|| {
            file.path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .ok_or_else(|| wiki_error("Attachment file name is required"))?;

    if name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
        || name.trim().is_empty()
    {
        return Err(wiki_error(format!("Invalid attachment file name '{name}'")));
    }

    Ok(name)
}

fn attachment_relative_path(slug: &str, name: &str) -> PathBuf {
    Path::new(ATTACHMENT_ROOT).join(slug).join(name)
}

fn guess_mime_type(path: &str) -> Option<String> {
    match Path::new(path).extension().and_then(|ext| ext.to_str()) {
        Some("gif") => Some("image/gif".to_string()),
        Some("jpg" | "jpeg") => Some("image/jpeg".to_string()),
        Some("md") => Some("text/markdown".to_string()),
        Some("pdf") => Some("application/pdf".to_string()),
        Some("png") => Some("image/png".to_string()),
        Some("txt") => Some("text/plain".to_string()),
        Some("webp") => Some("image/webp".to_string()),
        _ => None,
    }
}

// ============================================================================
// Unit Tests (Pure `git` CLI — zero `git2`, `walkdir`, `serde_yaml`, `deunicode`)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn run_test_git(dir: Option<&Path>, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        if let Some(d) = dir {
            cmd.arg("-C").arg(d);
        }
        let output = cmd
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, content).expect("write");
    }

    fn commit_as(repo_dir: &Path, author: &str, email: &str, message: &str) {
        run_test_git(Some(repo_dir), &["add", "-A"]);
        run_test_git(
            Some(repo_dir),
            &[
                "-c",
                &format!("user.name={author}"),
                "-c",
                &format!("user.email={email}"),
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                message,
            ],
        );
    }

    /// Initialize a bare repo on `master`, seed it with initial wiki pages, and clone
    /// into `cache_dir` returning a pre-initialized `GitHubWiki`.
    fn setup_wiki(temp: &TempDir) -> (GitHubWiki, PathBuf) {
        let bare_path = temp.path().join("bare.git");
        let work_path = temp.path().join("work");

        run_test_git(
            None,
            &[
                "init",
                "--bare",
                "--initial-branch=master",
                bare_path.to_str().unwrap(),
            ],
        );
        run_test_git(
            None,
            &[
                "init",
                "--initial-branch=master",
                work_path.to_str().unwrap(),
            ],
        );

        write_file(&work_path.join("Home.md"), "# Home\nWelcome");
        write_file(&work_path.join("_Sidebar.md"), "# Sidebar");
        write_file(
            &work_path.join("Tutorials/Getting-Started.md"),
            "---\ntitle: Getting Started\ntags:\n  - intro\n  - setup\n---\n\n# Hello",
        );

        commit_as(&work_path, "tester", "tester@example.com", "Initial wiki");
        run_test_git(
            Some(&work_path),
            &["remote", "add", "origin", bare_path.to_str().unwrap()],
        );
        run_test_git(Some(&work_path), &["push", "origin", "master"]);

        let cache_dir = temp.path().join("cache");
        run_test_git(
            None,
            &[
                "clone",
                "--branch",
                "master",
                bare_path.to_str().unwrap(),
                cache_dir.to_str().unwrap(),
            ],
        );

        let wiki = GitHubWiki::new_with_cache_dir("owner", "repo", "token", cache_dir.clone());
        (wiki, cache_dir)
    }

    fn api_error(err: DomainError) -> (u16, String) {
        match err {
            DomainError::Api { status, message } => (status, message),
            other => panic!("Expected Api error, got: {other:?}"),
        }
    }

    #[test]
    fn base64_encode_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(
            base64_encode(b"ghp_secret:x-oauth-basic"),
            "Z2hwX3NlY3JldDp4LW9hdXRoLWJhc2lj"
        );
    }

    #[test]
    fn auth_env_injected_only_for_http_with_non_empty_token() {
        let http_wiki = GitHubWiki::new("https://api.github.com", "o", "r", "ghp_tok123");
        let (cmd, b64) = http_wiki.build_git_command(&["status"]);
        let b64 = b64.expect("expected b64 secret for https wiki");
        let envs: HashMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert_eq!(envs.get("GIT_CONFIG_COUNT").map(String::as_str), Some("1"));
        assert_eq!(
            envs.get("GIT_CONFIG_KEY_0").map(String::as_str),
            Some("http.https://github.com/.extraHeader")
        );
        assert_eq!(
            envs.get("GIT_CONFIG_VALUE_0").map(String::as_str),
            Some(format!("Authorization: Basic {b64}").as_str())
        );
        assert_eq!(
            envs.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            envs.get("GCM_INTERACTIVE").map(String::as_str),
            Some("never")
        );

        // Secret redaction scrubs both raw token and base64 payload.
        let leaked = format!("fatal: auth failed for ghp_tok123 and Basic {b64}");
        let scrubbed = http_wiki.redact(&leaked, Some(&b64));
        assert!(!scrubbed.contains("ghp_tok123"));
        assert!(!scrubbed.contains(&b64));

        // Empty token -> no GIT_CONFIG_* injection.
        let empty_tok = GitHubWiki::new("https://api.github.com", "o", "r", "");
        let (cmd_empty, b64_empty) = empty_tok.build_git_command(&["status"]);
        assert!(b64_empty.is_none());
        assert!(!cmd_empty.get_envs().any(|(k, _)| k == "GIT_CONFIG_COUNT"));

        // Local filesystem path -> no GIT_CONFIG_* injection.
        let local = GitHubWiki::new_with_remote_url(
            "/tmp/bare.git",
            "o",
            "r",
            "ghp_tok123",
            PathBuf::from("/tmp/cache"),
        );
        let (cmd_local, b64_local) = local.build_git_command(&["status"]);
        assert!(b64_local.is_none());
        assert!(!cmd_local.get_envs().any(|(k, _)| k == "GIT_CONFIG_COUNT"));
    }

    #[test]
    fn clone_and_fetch_and_merge_round_trip() {
        let temp = TempDir::new().expect("tempdir");
        let bare_path = temp.path().join("bare.git");
        let work_path = temp.path().join("work");
        let cache_dir = temp.path().join("cloned-cache");

        run_test_git(
            None,
            &[
                "init",
                "--bare",
                "--initial-branch=master",
                bare_path.to_str().unwrap(),
            ],
        );
        run_test_git(
            None,
            &[
                "init",
                "--initial-branch=master",
                work_path.to_str().unwrap(),
            ],
        );
        write_file(&work_path.join("Home.md"), "v1");
        commit_as(&work_path, "alice", "alice@example.com", "v1");
        run_test_git(
            Some(&work_path),
            &["remote", "add", "origin", bare_path.to_str().unwrap()],
        );
        run_test_git(Some(&work_path), &["push", "origin", "master"]);

        // First initialization clones from bare_path.
        let wiki = GitHubWiki::new_with_remote_url(
            bare_path.to_str().unwrap(),
            "owner",
            "repo",
            "token",
            cache_dir.clone(),
        );
        assert_eq!(wiki.get_page("Home").expect("clone get").content, "v1");

        // Push a new remote commit, then open a fresh GitHubWiki pointing at the
        // existing cache_dir so ensure_initialized runs fetch_and_merge.
        write_file(&work_path.join("Home.md"), "v2");
        commit_as(&work_path, "bob", "bob@example.com", "v2");
        run_test_git(Some(&work_path), &["push", "origin", "master"]);

        let wiki2 = GitHubWiki::new_with_remote_url(
            bare_path.to_str().unwrap(),
            "owner",
            "repo",
            "token",
            cache_dir,
        );
        let page = wiki2.get_page("Home").expect("fetch get");
        assert_eq!(page.content, "v2");
        assert_eq!(page.author.as_deref(), Some("bob"));
    }

    #[test]
    fn fetch_and_merge_reports_diverged_wiki() {
        let temp = TempDir::new().expect("tempdir");
        let bare_path = temp.path().join("bare.git");
        let work_path = temp.path().join("work");
        let cache_dir = temp.path().join("cache");

        run_test_git(
            None,
            &[
                "init",
                "--bare",
                "--initial-branch=master",
                bare_path.to_str().unwrap(),
            ],
        );
        run_test_git(
            None,
            &[
                "init",
                "--initial-branch=master",
                work_path.to_str().unwrap(),
            ],
        );
        write_file(&work_path.join("Home.md"), "base");
        commit_as(&work_path, "alice", "alice@example.com", "base");
        run_test_git(
            Some(&work_path),
            &["remote", "add", "origin", bare_path.to_str().unwrap()],
        );
        run_test_git(Some(&work_path), &["push", "origin", "master"]);
        run_test_git(
            None,
            &[
                "clone",
                "--branch",
                "master",
                bare_path.to_str().unwrap(),
                cache_dir.to_str().unwrap(),
            ],
        );

        // Diverge local cache and remote independently.
        write_file(&cache_dir.join("Local.md"), "local");
        commit_as(&cache_dir, "local", "local@example.com", "local commit");
        write_file(&work_path.join("Remote.md"), "remote");
        commit_as(&work_path, "remote", "remote@example.com", "remote commit");
        run_test_git(Some(&work_path), &["push", "origin", "master"]);

        let wiki = GitHubWiki::new_with_remote_url(
            bare_path.to_str().unwrap(),
            "owner",
            "repo",
            "token",
            cache_dir,
        );
        let err = wiki.get_page("Home").unwrap_err();
        let (status, msg) = api_error(err);
        assert_eq!(status, 500);
        assert!(msg.contains("Wiki has diverged"), "{msg}");
    }

    #[test]
    fn wiki_manager_crud_and_listing() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, _cache_dir) = setup_wiki(&temp);

        let pages = wiki.list_pages().expect("list pages");
        assert!(pages.iter().any(|p| p.slug == "Home"));
        assert!(!pages.iter().any(|p| p.slug.contains("_Sidebar")));
        assert!(pages.iter().any(|p| p.slug == "Tutorials/Getting-Started"));

        let page = wiki
            .get_page("Tutorials/Getting-Started")
            .expect("get page");
        assert_eq!(page.title, "Getting Started");
        assert_eq!(page.tags, vec!["intro".to_string(), "setup".to_string()]);
        assert_eq!(page.parent, Some("Tutorials".to_string()));

        let created = wiki
            .create_page("New-Page", "New Page", "Body", vec!["tag1".to_string()])
            .expect("create page");
        assert_eq!(created.title, "New Page");

        let updated = wiki
            .update_page(
                "New-Page",
                Some("New Title"),
                Some("Updated"),
                Some(vec!["tag2".to_string()]),
            )
            .expect("update page");
        assert_eq!(updated.title, "New Title");
        assert_eq!(updated.tags, vec!["tag2".to_string()]);

        let moved = wiki
            .move_page("New-Page", Some("Guides"))
            .expect("move page");
        assert_eq!(moved.slug, "Guides/New-Page");
        assert_eq!(moved.parent, Some("Guides".to_string()));

        wiki.delete_page("Guides/New-Page").expect("delete page");
        assert!(wiki.get_page("Guides/New-Page").is_err());
    }

    #[test]
    fn validate_slug_rejects_path_traversal_absolute_empty_and_null() {
        for bad in [
            "../../../etc/passwd",
            "foo/../bar",
            "..",
            ".",
            "./foo",
            "/etc/passwd",
            "\\windows\\system32",
            "foo\\bar",
            "C:foo",
            "C:/foo",
            ".git",
            ".git/config",
            ".git/hooks/post-commit",
            ".track-attachments/foo",
            "_Sidebar",
            "dir/_Footer",
            "",
            "foo\0bar",
        ] {
            assert!(
                validate_slug(bad).is_err(),
                "expected invalid slug: {bad:?}"
            );
        }

        for good in ["Home", "Tutorials/Getting-Started", "my-page", "v1..v2"] {
            assert!(validate_slug(good).is_ok(), "expected valid slug: {good:?}");
        }
    }

    #[test]
    fn get_page_rejects_path_traversal() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, _) = setup_wiki(&temp);

        assert!(wiki.get_page("../../../etc/passwd").is_err());
        assert!(wiki.get_page(".git/config").is_err());
    }

    #[test]
    fn search_pages_finds_content_title_and_tag() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, _) = setup_wiki(&temp);

        assert!(
            wiki.search_pages("Welcome")
                .expect("content")
                .iter()
                .any(|p| p.slug == "Home")
        );
        assert!(
            wiki.search_pages("Getting Started")
                .expect("title")
                .iter()
                .any(|p| p.slug == "Tutorials/Getting-Started")
        );
        assert!(
            wiki.search_pages("intro")
                .expect("tag")
                .iter()
                .any(|p| p.slug == "Tutorials/Getting-Started")
        );
    }

    #[test]
    fn parse_empty_frontmatter_and_frontmatter_as_last_content() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, cache_dir) = setup_wiki(&temp);

        write_file(
            &cache_dir.join("EmptyFm.md"),
            "---\ntitle: Empty FM\ntags: []\n---\n\nSome content",
        );
        write_file(&cache_dir.join("FmOnly.md"), "---\ntitle: Only FM\n---");
        commit_as(&cache_dir, "test", "test@example.com", "add fm fixtures");

        let empty_fm = wiki.get_page("EmptyFm").expect("get EmptyFm");
        assert_eq!(empty_fm.title, "Empty FM");
        assert!(empty_fm.tags.is_empty());
        assert_eq!(empty_fm.content, "Some content");

        let fm_only = wiki.get_page("FmOnly").expect("get FmOnly");
        assert_eq!(fm_only.title, "Only FM");
        assert!(fm_only.content.is_empty());
    }

    #[test]
    fn frontmatter_quotes_special_yaml_characters_round_trip() {
        let md = generate_markdown_with_frontmatter(
            "guide-setup",
            "Guide: Setup & \"Config\"",
            "Body text",
            &["tag:one".to_string(), "a # b".to_string()],
            &[],
        );
        let (fm, body) = parse_markdown_with_frontmatter(&md);
        assert_eq!(fm.title.as_deref(), Some("Guide: Setup & \"Config\""));
        assert_eq!(fm.tags, vec!["tag:one", "a # b"]);
        assert_eq!(body, "Body text");

        // Tagless page with custom title emits frontmatter and preserves trailing colon.
        let tagless =
            generate_markdown_with_frontmatter("api-v2", "API v2.0: Auth:", "Docs", &[], &[]);
        assert!(tagless.starts_with("---\n"));
        assert!(tagless.contains(r#"title: "API v2.0: Auth:""#));
        let (fm2, body2) = parse_markdown_with_frontmatter(&tagless);
        assert_eq!(fm2.title.as_deref(), Some("API v2.0: Auth:"));
        assert_eq!(body2, "Docs");

        // Unknown keys and inline quoted tags containing commas survive round-trip.
        let raw = "---\ntitle: Custom\nauthor: alice\nmeta:\n  nested: true\ntags: [\"a, b\", 'c, d', plain]\n---\n\nHello";
        let (fm3, body3) = parse_markdown_with_frontmatter(raw);
        assert_eq!(fm3.title.as_deref(), Some("Custom"));
        assert_eq!(fm3.tags, vec!["a, b", "c, d", "plain"]);
        assert_eq!(fm3.extra, vec!["author: alice", "meta:", "  nested: true"]);
        assert_eq!(body3, "Hello");
        let rewritten =
            generate_markdown_with_frontmatter("custom", "Custom", &body3, &fm3.tags, &fm3.extra);
        assert!(rewritten.contains("author: alice\nmeta:\n  nested: true"));
    }

    #[test]
    fn wiki_errors_map_to_api_500() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, _) = setup_wiki(&temp);

        let err = wiki.get_page("nonexistent").unwrap_err();
        let (status, message) = api_error(err);
        assert_eq!(status, 500);
        assert!(message.starts_with("Wiki error: "), "{message}");
        assert!(message.contains("not found"), "{message}");

        assert!(wiki.delete_page("nonexistent").is_err());

        let upload = AttachmentUpload {
            files: Vec::new(),
            comment: Some("note".to_string()),
            silent: false,
            minor_edit: true,
        };
        let failures = [
            (wiki.get_page("../escape").map(|_| ()), "Invalid slug"),
            (
                wiki.create_page("Home", "Home", "Body", Vec::new())
                    .map(|_| ()),
                "already exists",
            ),
            (
                wiki.add_attachments("Home", &upload).map(|_| ()),
                "does not support --comment",
            ),
        ];
        for (result, expected) in failures {
            let (status, message) = api_error(result.unwrap_err());
            assert_eq!(status, 500, "{message}");
            assert!(message.starts_with("Wiki error: "), "{message}");
            assert!(message.contains(expected), "{message}");
        }
    }

    #[test]
    fn special_pages_and_ignored_files_skipped() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, cache_dir) = setup_wiki(&temp);

        write_file(&cache_dir.join("document.txt"), "Some text content");
        write_file(
            &cache_dir.join(".track-attachments/attachment.md"),
            "Attachment content",
        );
        write_file(
            &cache_dir.join(".git/custom_dir/git_internal.md"),
            "Git internal content",
        );

        let pages = wiki.list_pages().expect("list pages");
        let slugs: Vec<String> = pages.into_iter().map(|p| p.slug).collect();
        assert_eq!(slugs, vec!["Home", "Tutorials/Getting-Started"]);

        assert!(wiki.should_skip_path(Path::new(r"C:\foo\.git\bar.md")));
        assert!(wiki.should_skip_path(Path::new(r"C:\foo\.track-attachments\img.png")));
        assert!(!wiki.should_skip_path(Path::new(r"C:\foo\normal_page.md")));
    }

    #[test]
    fn child_pages_detected_and_leaf_has_none() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, _) = setup_wiki(&temp);

        let children = wiki.get_child_pages("Tutorials").expect("children");
        assert!(
            children
                .iter()
                .any(|p| p.slug == "Tutorials/Getting-Started")
        );

        assert!(wiki.get_child_pages("Home").expect("leaf").is_empty());
    }

    #[test]
    fn rewriting_a_page_with_front_matter_keeps_its_content() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, _) = setup_wiki(&temp);

        let created = wiki
            .create_page("Tagged", "Tagged", "Body", vec!["tag".to_string()])
            .expect("create page");
        assert_eq!(created.content, "Body");

        wiki.update_page("Tagged", Some("Renamed"), None, None)
            .expect("first update");
        let updated = wiki
            .update_page("Tagged", Some("Renamed again"), None, None)
            .expect("second update");
        assert_eq!(updated.content, "Body");
    }

    #[test]
    fn page_history_reflects_commits_that_touched_the_page() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, _) = setup_wiki(&temp);

        wiki.create_page("Other", "Other", "Body", Vec::new())
            .expect("create page");

        let home = wiki.get_page("Home").expect("get Home");
        assert_eq!(home.author.as_deref(), Some("tester"));
        let other = wiki.get_page("Other").expect("get Other");
        assert_eq!(other.author.as_deref(), Some("track-cli"));
    }

    #[test]
    fn move_page_keeps_dots_and_refuses_overwrite() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, cache_dir) = setup_wiki(&temp);
        wiki.create_page("Release-1.2", "Release 1.2", "Notes", Vec::new())
            .expect("create page");

        let moved = wiki
            .move_page("Release-1.2", Some("Archive"))
            .expect("move page");
        assert_eq!(moved.slug, "Archive/Release-1.2");
        assert!(cache_dir.join("Archive/Release-1.2.md").exists());

        wiki.create_page("Guides/Home", "Home", "Guides home", Vec::new())
            .expect("create Guides/Home");
        assert!(wiki.move_page("Home", Some("Guides")).is_err());

        let existing = wiki.get_page("Guides/Home").expect("destination kept");
        assert_eq!(existing.content, "Guides home");
        assert!(wiki.get_page("Home").is_ok(), "source should stay in place");
    }

    #[test]
    fn rejected_push_is_an_error_and_rolls_back_local_commit() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, cache_dir) = setup_wiki(&temp);
        let head_before = run_test_git(Some(&cache_dir), &["rev-parse", "HEAD"]);

        fs::write(temp.path().join("bare.git/refs/heads/master.lock"), "")
            .expect("lock remote ref");

        let result = wiki.create_page("Unpublished", "Unpublished", "Body", Vec::new());

        let err = result.expect_err("push rejection should fail the write");
        assert!(
            err.to_string().contains("rejected") || err.to_string().contains("cannot lock ref"),
            "got: {err}"
        );

        // Local HEAD must be rolled back and untracked unpublished file removed.
        let head_after = run_test_git(Some(&cache_dir), &["rev-parse", "HEAD"]);
        assert_eq!(head_after, head_before);
        assert!(
            !cache_dir.join("Unpublished.md").exists(),
            "rollback must clean untracked Unpublished.md"
        );
    }

    #[test]
    fn wiki_url_uses_the_web_host_of_the_api() {
        let cases = [
            ("https://api.github.com", "https://github.com/o/r.wiki.git"),
            (
                "https://github.example.com/api/v3",
                "https://github.example.com/o/r.wiki.git",
            ),
            (
                "https://api.octocorp.ghe.com",
                "https://octocorp.ghe.com/o/r.wiki.git",
            ),
        ];
        for (api_url, expected) in cases {
            let wiki = GitHubWiki::new(api_url, "o", "r", "token");
            assert_eq!(wiki.wiki_url(), expected, "API URL {api_url}");
        }
    }

    #[test]
    fn managed_attachments_are_added_and_listed() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, cache_dir) = setup_wiki(&temp);
        let source = temp.path().join("diagram.png");
        fs::write(&source, b"png body").expect("write attachment");

        let upload = AttachmentUpload {
            files: vec![AttachmentUploadFile {
                path: source,
                name: Some("diagram.png".to_string()),
                mime_type: Some("image/png".to_string()),
            }],
            comment: None,
            silent: false,
            minor_edit: true,
        };

        let uploaded = wiki.add_attachments("Home", &upload).expect("upload");
        assert_eq!(uploaded.len(), 1);
        assert_eq!(uploaded[0].name, "diagram.png");
        assert_eq!(uploaded[0].mime_type.as_deref(), Some("image/png"));

        let copied = cache_dir.join(".track-attachments/Home/diagram.png");
        assert!(copied.exists());

        let page = wiki.get_page("Home").expect("get page");
        assert!(page.content.contains("track:attachments:start"));
        assert!(
            page.content
                .contains("[diagram.png](.track-attachments/Home/diagram.png)")
        );

        let listed = wiki.list_attachments("Home").expect("list attachments");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "diagram.png");
    }

    #[test]
    fn slugify_handles_ascii_latin_cyrillic_and_cjk() {
        assert_eq!(slugify("Getting Started"), "getting-started");
        assert_eq!(slugify("API Reference"), "api-reference");
        assert_eq!(slugify("Hello  -  World"), "hello-world");
        assert_eq!(slugify("--Hello--"), "hello");
        assert_eq!(slugify("Parent/Child"), "parent/child");
        assert_eq!(slugify("Café au lait"), "cafe-au-lait");
        assert_eq!(slugify("Crème brûlée"), "creme-brulee");
        assert_eq!(slugify("Geöffnet"), "geoffnet");
        assert_eq!(slugify("Открыто"), "otkryto");
        assert_eq!(slugify("В работе"), "v-rabote");

        let a = slugify("はじめに");
        let b = slugify("使い方");
        let c = slugify("完了");
        for slug in [&a, &b, &c] {
            assert!(!slug.is_empty());
            assert!(slug.is_ascii(), "expected ASCII slug, got {slug:?}");
        }
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(b, c);
    }

    #[test]
    fn tagless_custom_title_noop_commit_and_has_child_pages() {
        let temp = TempDir::new().expect("tempdir");
        let (wiki, cache_dir) = setup_wiki(&temp);

        let created = wiki
            .create_page("api-v2-auth", "API v2.0: Auth", "Docs", Vec::new())
            .expect("create tagless custom title page");
        assert_eq!(created.title, "API v2.0: Auth");
        assert_eq!(
            wiki.get_page("api-v2-auth").unwrap().title,
            "API v2.0: Auth"
        );

        // Idempotent update with identical bytes must skip git commit instead of failing.
        let head_before = run_test_git(Some(&cache_dir), &["rev-parse", "HEAD"]);
        let updated = wiki
            .update_page("api-v2-auth", Some("API v2.0: Auth"), Some("Docs"), None)
            .expect("idempotent update succeeds");
        assert_eq!(updated.title, "API v2.0: Auth");
        let head_after = run_test_git(Some(&cache_dir), &["rev-parse", "HEAD"]);
        assert_eq!(head_after, head_before);

        assert!(wiki.has_child_pages("Tutorials").unwrap());
        assert!(!wiki.has_child_pages("Home").unwrap());
    }

    #[test]
    fn clone_and_create_on_empty_wiki_repo() {
        let temp = TempDir::new().expect("tempdir");
        let bare_path = temp.path().join("empty.git");
        let cache_dir = temp.path().join("empty-cache");
        run_test_git(
            None,
            &[
                "init",
                "--bare",
                "--initial-branch=master",
                bare_path.to_str().unwrap(),
            ],
        );

        let wiki = GitHubWiki::new_with_remote_url(
            bare_path.to_str().unwrap(),
            "owner",
            "repo",
            "tok",
            cache_dir,
        );
        assert!(wiki.list_pages().unwrap().is_empty());
        let created = wiki
            .create_page("Home", "Home", "First page", Vec::new())
            .expect("create initial page on empty wiki");
        assert_eq!(created.content, "First page");
    }
}
