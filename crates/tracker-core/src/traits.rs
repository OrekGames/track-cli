use crate::error::Result;
use crate::models::*;
use crate::validation::{ValidationRules, ValueCheck};

/// Offset window used by the default `*_all_*` auto-pagination methods.
const AUTO_PAGINATION_PAGE_SIZE: usize = 100;

/// Error for an operation a backend does not implement.
fn unsupported<T>(message: &str) -> Result<T> {
    Err(crate::error::TrackerError::Unsupported(message.to_string()))
}

/// Common trait for all issue tracker backends
///
/// This trait defines the operations that any issue tracker backend must implement.
/// Each backend (YouTrack, Jira, etc.) provides its own implementation.
pub trait IssueTracker: Send + Sync {
    // ========== Issue Operations ==========

    /// Get an issue by its ID
    fn get_issue(&self, id: &str) -> Result<Issue>;

    /// Search for issues using the backend's query language
    fn search_issues(&self, query: &str, limit: usize, skip: usize) -> Result<SearchResult<Issue>>;

    /// Get the count of issues matching a query, without fetching the issues themselves.
    /// Returns None if the backend does not support count queries.
    /// Default implementation returns None (opt-in per backend).
    fn get_issue_count(&self, _query: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    /// Fetch all issues matching `query`, auto-paginating up to `max_results`.
    ///
    /// The default implementation pages through [`Self::search_issues`] in
    /// offset windows of 100, deduplicating by issue id and failing with
    /// [`crate::TrackerError::PaginationStalled`] if a full page yields no
    /// new issues. Backends with cursor-based search APIs (Jira Cloud
    /// `/search/jql`, Linear) should override this with a native cursor walk
    /// so a full scan costs O(pages) requests instead of O(pages²) through
    /// offset emulation.
    ///
    /// Returns fewer than `max_results` items only when the results run out:
    /// [`crate::pagination::fetch_capped`] relies on this to tell a result cut
    /// at the cap from a complete one, so overrides must keep it.
    fn search_all_issues(&self, query: &str, max_results: usize) -> Result<Vec<Issue>> {
        crate::pagination::fetch_all_pages_keyed(
            |offset, limit| self.search_issues(query, limit, offset).map(|r| r.items),
            AUTO_PAGINATION_PAGE_SIZE,
            max_results,
            |issue: &Issue| issue.id.clone(),
        )
    }

    /// Create a new issue
    fn create_issue(&self, issue: &CreateIssue) -> Result<Issue>;

    /// Update an existing issue
    fn update_issue(&self, id: &str, update: &UpdateIssue) -> Result<Issue>;

    /// Delete an issue
    fn delete_issue(&self, id: &str) -> Result<()>;

    // ========== Attachment Operations ==========

    /// List attachments on an issue.
    fn list_issue_attachments(&self, _issue_id: &str) -> Result<Vec<IssueAttachment>> {
        unsupported("Issue attachments are not supported by this backend")
    }

    /// Upload one or more files to an issue.
    fn add_issue_attachment(
        &self,
        _issue_id: &str,
        _upload: &AttachmentUpload,
    ) -> Result<Vec<IssueAttachment>> {
        unsupported("Issue attachment upload is not supported by this backend")
    }

    /// Add a comment with one or more native attachments to an issue.
    fn add_issue_comment_attachment(
        &self,
        _issue_id: &str,
        _text: &str,
        _upload: &AttachmentUpload,
    ) -> Result<Comment> {
        unsupported("Issue comment attachment upload is not supported by this backend")
    }

    /// Whether this backend supports native attachments on issue comments.
    fn supports_issue_comment_attachments(&self) -> bool {
        false
    }

    // ========== Project Operations ==========

    /// List all projects
    fn list_projects(&self) -> Result<Vec<Project>>;

    /// Get a project by ID
    fn get_project(&self, id: &str) -> Result<Project>;

    /// Create a new project
    fn create_project(&self, project: &CreateProject) -> Result<Project>;

    /// Resolve a project identifier (shortName or ID) to internal ID
    fn resolve_project_id(&self, identifier: &str) -> Result<String>;

    /// Get custom fields defined for a project
    fn get_project_custom_fields(&self, project_id: &str) -> Result<Vec<ProjectCustomField>>;

    /// List users that can be assigned to issues in a project
    fn list_project_users(&self, _project_id: &str) -> Result<Vec<User>> {
        // Default implementation returns empty list
        Ok(Vec::new())
    }

    // ========== Custom Field Admin Operations ==========

    /// List all custom field definitions (instance-wide)
    fn list_custom_field_definitions(&self) -> Result<Vec<CustomFieldDefinition>> {
        unsupported("Custom field management not supported by this backend")
    }

    /// Create a new custom field definition
    fn create_custom_field(&self, _field: &CreateCustomField) -> Result<CustomFieldDefinition> {
        unsupported("Custom field creation not supported by this backend")
    }

    /// List all bundles of a given type
    fn list_bundles(&self, _bundle_type: BundleType) -> Result<Vec<BundleDefinition>> {
        unsupported("Bundle management not supported by this backend")
    }

    /// Create a new bundle with values
    fn create_bundle(&self, _bundle: &CreateBundle) -> Result<BundleDefinition> {
        unsupported("Bundle creation not supported by this backend")
    }

    /// Add values to an existing bundle
    fn add_bundle_values(
        &self,
        _bundle_id: &str,
        _bundle_type: BundleType,
        _values: &[CreateBundleValue],
    ) -> Result<Vec<BundleValueDefinition>> {
        unsupported("Bundle modification not supported by this backend")
    }

    /// Attach a custom field to a project
    fn attach_field_to_project(
        &self,
        _project_id: &str,
        _attachment: &AttachFieldToProject,
    ) -> Result<ProjectCustomField> {
        unsupported("Field attachment not supported by this backend")
    }

    // ========== Tag Operations ==========

    /// List all available tags
    fn list_tags(&self) -> Result<Vec<IssueTag>>;

    /// Create a new tag/label
    fn create_tag(&self, _tag: &CreateTag) -> Result<IssueTag> {
        unsupported("Tag creation not supported by this backend")
    }

    /// Delete a tag/label by name
    fn delete_tag(&self, _name: &str) -> Result<()> {
        unsupported("Tag deletion not supported by this backend")
    }

    /// Update a tag/label (name, color, description)
    fn update_tag(&self, _current_name: &str, _tag: &CreateTag) -> Result<IssueTag> {
        unsupported("Tag update not supported by this backend")
    }

    // ========== Link Operations ==========

    /// List all available issue link types
    fn list_link_types(&self) -> Result<Vec<IssueLinkType>> {
        // Default implementation returns empty list
        Ok(Vec::new())
    }

    /// Get links for an issue
    fn get_issue_links(&self, issue_id: &str) -> Result<Vec<IssueLink>>;

    /// Link two issues together
    ///
    /// * `source` - Source issue ID
    /// * `target` - Target issue ID
    /// * `link_type` - Link type name (e.g., "Relates", "Depend", "Subtask")
    /// * `direction` - Link direction ("OUTWARD", "INWARD", "BOTH")
    fn link_issues(
        &self,
        source: &str,
        target: &str,
        link_type: &str,
        direction: &str,
    ) -> Result<()>;

    /// Create a subtask link (child is subtask of parent)
    fn link_subtask(&self, child: &str, parent: &str) -> Result<()>;

    /// Remove a link by its link ID (as returned by `get_issue_links`).
    fn unlink_issues(&self, _source: &str, _link_id: &str) -> Result<()> {
        unsupported("Unlinking issues is not supported by this backend")
    }

    // ========== Comment Operations ==========

    /// Add a comment to an issue
    fn add_comment(&self, issue_id: &str, text: &str) -> Result<Comment>;

    /// Get an issue's comments: on the built-in backends, only the first page
    /// (up to 100). For the whole thread use [`Self::get_all_comments`].
    fn get_comments(&self, issue_id: &str) -> Result<Vec<Comment>>;

    /// Get a page of comments for an issue using offset pagination.
    ///
    /// Backends with page-based or cursor-based APIs should adapt those native
    /// mechanisms so callers can rely on `limit` and `skip` as an offset window.
    fn get_comments_page(&self, issue_id: &str, limit: usize, skip: usize) -> Result<Vec<Comment>> {
        Ok(self
            .get_comments(issue_id)?
            .into_iter()
            .skip(skip)
            .take(limit)
            .collect())
    }

    /// Fetch all comments on an issue, auto-paginating up to `max_results`.
    ///
    /// The default implementation pages through [`Self::get_comments_page`] in
    /// offset windows of 100, deduplicating by comment id and failing with
    /// [`crate::TrackerError::PaginationStalled`] if a full page yields no new
    /// comments. Backends whose native APIs are cursor-based, or whose
    /// `get_comments_page` emulates offsets client-side, should override this
    /// with a native one-pass walk.
    ///
    /// Returns fewer than `max_results` items only when the results run out:
    /// [`crate::pagination::fetch_capped`] relies on this to tell a result cut
    /// at the cap from a complete one, so overrides must keep it.
    fn get_all_comments(&self, issue_id: &str, max_results: usize) -> Result<Vec<Comment>> {
        crate::pagination::fetch_all_pages_keyed(
            |offset, limit| self.get_comments_page(issue_id, limit, offset),
            AUTO_PAGINATION_PAGE_SIZE,
            max_results,
            |comment: &Comment| comment.id.clone(),
        )
    }

    // ========== History Operations ==========

    /// Get an issue's change history (the field-transition timeline).
    ///
    /// Returns field changes — status transitions, assignee changes, etc. —
    /// ordered newest-first. Optional: backends without a changelog/activity
    /// API return an error by default.
    fn get_issue_history(&self, _issue_id: &str) -> Result<Vec<IssueHistoryEvent>> {
        unsupported("Issue history is not supported by this backend")
    }

    // ========== Validation ==========

    /// How field names in an update can be checked against the schema.
    ///
    /// The default is lenient: an unknown name is only a warning, because a
    /// write path may accept names its schema does not list.
    fn validation_rules(&self) -> ValidationRules {
        ValidationRules::default()
    }

    /// Whether the write path accepts `value` for `field`.
    ///
    /// The default trusts a value list the backend marked complete and
    /// otherwise declines to judge. Backends whose write path accepts more
    /// than the list (aliases, ids) override this with the same resolver the
    /// write path uses.
    fn check_field_value(&self, field: &ProjectCustomField, value: &str) -> ValueCheck {
        if field.values_complete {
            crate::validation::check_membership(field, value)
        } else {
            ValueCheck::Unknown
        }
    }

    /// True when every project has the same schema and reading it costs no
    /// request, so the project of an issue need not be looked up first.
    fn schema_is_project_independent(&self) -> bool {
        false
    }

    // ========== Identity ==========

    /// The user the configured credentials authenticate as.
    ///
    /// `Ok(None)` (the default) means the backend has no way to tell.
    fn current_user(&self) -> Result<Option<User>> {
        Ok(None)
    }

    // ========== Web UI ==========

    /// Browser URL of `issue_id`, or of the issue list when `issue_id` is `None`.
    ///
    /// `Ok(None)` (the default) means the web UI is served from the configured
    /// tracker URL itself, as with YouTrack and Jira. Backends configured with
    /// a separate API URL (GitHub, GitLab) override this.
    fn web_url(&self, _issue_id: Option<&str>) -> Result<Option<String>> {
        Ok(None)
    }

    // ========== Workflow defaults ==========

    /// State `track issue start` moves issues to when no `--state` is given.
    ///
    /// The default is the in-progress stage of YouTrack's agile projects;
    /// other backends override it with their own name for that state, so the
    /// update verifies cleanly against the state the issue ends up in.
    fn default_start_state(&self) -> &'static str {
        "Develop"
    }

    /// State `track issue complete` moves issues to when no `--state` is given.
    fn default_complete_state(&self) -> &'static str {
        "Done"
    }
}

/// Trait for knowledge base / wiki operations
///
/// This trait is separate from IssueTracker because not all backends may support
/// a knowledge base. YouTrack has a built-in Knowledge Base, while Jira uses
/// Confluence as a separate product.
///
/// Backends that support both issues and articles can implement both traits.
pub trait KnowledgeBase: Send + Sync {
    // ========== Article CRUD Operations ==========

    /// Get an article by its ID (database ID or readable ID like PROJ-A-1)
    fn get_article(&self, id: &str) -> Result<Article>;

    /// List articles, optionally filtered by project
    ///
    /// * `project_id` - Optional project ID or shortName to filter by
    /// * `limit` - Maximum number of articles to return
    /// * `skip` - Number of articles to skip (for pagination)
    fn list_articles(
        &self,
        project_id: Option<&str>,
        limit: usize,
        skip: usize,
    ) -> Result<Vec<Article>>;

    /// Search articles using the backend's query language
    fn search_articles(&self, query: &str, limit: usize, skip: usize) -> Result<Vec<Article>>;

    /// Fetch all articles, auto-paginating up to `max_results`.
    ///
    /// The default implementation pages through [`Self::list_articles`] in
    /// offset windows of 100, deduplicating by article id and failing with
    /// [`crate::TrackerError::PaginationStalled`] if a full page yields no
    /// new articles. Backends with native cursor or full-scan APIs should
    /// override this to avoid replaying earlier pages through offset emulation.
    ///
    /// Returns fewer than `max_results` items only when the results run out:
    /// [`crate::pagination::fetch_capped`] relies on this to tell a result cut
    /// at the cap from a complete one, so overrides must keep it.
    fn list_all_articles(
        &self,
        project_id: Option<&str>,
        max_results: usize,
    ) -> Result<Vec<Article>> {
        crate::pagination::fetch_all_pages_keyed(
            |offset, limit| self.list_articles(project_id, limit, offset),
            AUTO_PAGINATION_PAGE_SIZE,
            max_results,
            |article: &Article| article.id.clone(),
        )
    }

    /// Search all articles, auto-paginating up to `max_results`.
    ///
    /// The default implementation pages through [`Self::search_articles`] in
    /// offset windows of 100, deduplicating by article id and failing with
    /// [`crate::TrackerError::PaginationStalled`] if a full page yields no
    /// new articles.
    ///
    /// Returns fewer than `max_results` items only when the results run out:
    /// [`crate::pagination::fetch_capped`] relies on this to tell a result cut
    /// at the cap from a complete one, so overrides must keep it.
    fn search_all_articles(&self, query: &str, max_results: usize) -> Result<Vec<Article>> {
        crate::pagination::fetch_all_pages_keyed(
            |offset, limit| self.search_articles(query, limit, offset),
            AUTO_PAGINATION_PAGE_SIZE,
            max_results,
            |article: &Article| article.id.clone(),
        )
    }

    /// Create a new article
    fn create_article(&self, article: &CreateArticle) -> Result<Article>;

    /// Update an existing article
    fn update_article(&self, id: &str, update: &UpdateArticle) -> Result<Article>;

    /// Delete an article
    fn delete_article(&self, id: &str) -> Result<()>;

    // ========== Hierarchy Operations ==========

    /// Get child articles of a parent article
    fn get_child_articles(&self, parent_id: &str) -> Result<Vec<Article>>;

    /// Move an article to a new parent (or to root if new_parent_id is None)
    fn move_article(&self, article_id: &str, new_parent_id: Option<&str>) -> Result<Article>;

    // ========== Attachment Operations ==========

    /// List attachments on an article
    fn list_article_attachments(&self, article_id: &str) -> Result<Vec<ArticleAttachment>>;

    /// Upload one or more files to an article.
    fn add_article_attachment(
        &self,
        _article_id: &str,
        _upload: &AttachmentUpload,
    ) -> Result<Vec<ArticleAttachment>> {
        unsupported("Article attachment upload is not supported by this backend")
    }

    // ========== Comment Operations ==========

    /// Get every comment on an article, paging through the backend's API as
    /// needed. `article comments --all` caps this list itself, so a backend
    /// that stopped at its first page would cut it silently.
    fn get_article_comments(&self, article_id: &str) -> Result<Vec<Comment>>;

    /// Add a comment to an article
    fn add_article_comment(&self, article_id: &str, text: &str) -> Result<Comment>;

    /// Add a comment with one or more native attachments to an article.
    fn add_article_comment_attachment(
        &self,
        _article_id: &str,
        _text: &str,
        _upload: &AttachmentUpload,
    ) -> Result<Comment> {
        unsupported("Article comment attachment upload is not supported by this backend")
    }

    /// Whether this backend supports native attachments on article comments.
    fn supports_article_comment_attachments(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::TrackerError;
    use std::sync::Mutex;

    fn test_issue(n: usize) -> Issue {
        Issue {
            id: format!("id-{n}"),
            id_readable: format!("TEST-{n}"),
            summary: format!("Issue {n}"),
            description: None,
            project: ProjectRef {
                id: "proj-1".to_string(),
                name: None,
                short_name: None,
            },
            custom_fields: Vec::new(),
            tags: Vec::new(),
            created: chrono::Utc::now(),
            updated: chrono::Utc::now(),
            resolved: None,
        }
    }

    fn test_article(n: usize) -> Article {
        Article {
            id: format!("article-{n}"),
            id_readable: format!("TEST-A-{n}"),
            summary: format!("Article {n}"),
            content: None,
            project: ProjectRef {
                id: "proj-1".to_string(),
                name: None,
                short_name: None,
            },
            parent_article: None,
            has_children: false,
            tags: Vec::new(),
            created: chrono::Utc::now(),
            updated: chrono::Utc::now(),
            reporter: None,
        }
    }

    /// Offset-window search stub. `ignore_skip` simulates the issue #252
    /// failure mode where the server ignores the offset parameter.
    struct StubTracker {
        issues: Vec<Issue>,
        comments: Vec<Comment>,
        ignore_skip: bool,
        calls: Mutex<Vec<(usize, usize)>>,
        comment_calls: Mutex<Vec<(usize, usize)>>,
    }

    impl StubTracker {
        fn new(count: usize, ignore_skip: bool) -> Self {
            Self {
                issues: (1..=count).map(test_issue).collect(),
                comments: (1..=count).map(test_comment).collect(),
                ignore_skip,
                calls: Mutex::new(Vec::new()),
                comment_calls: Mutex::new(Vec::new()),
            }
        }
    }

    fn test_comment(n: usize) -> Comment {
        Comment {
            id: format!("comment-{n}"),
            text: format!("Comment {n}"),
            author: None,
            created: None,
        }
    }

    struct StubKnowledgeBase {
        articles: Vec<Article>,
        ignore_skip: bool,
        list_calls: Mutex<Vec<(usize, usize)>>,
        search_calls: Mutex<Vec<(usize, usize)>>,
    }

    impl StubKnowledgeBase {
        fn new(count: usize, ignore_skip: bool) -> Self {
            Self {
                articles: (1..=count).map(test_article).collect(),
                ignore_skip,
                list_calls: Mutex::new(Vec::new()),
                search_calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl KnowledgeBase for StubKnowledgeBase {
        fn get_article(&self, _: &str) -> Result<Article> {
            unsupported("get_article")
        }

        fn list_articles(
            &self,
            _: Option<&str>,
            limit: usize,
            skip: usize,
        ) -> Result<Vec<Article>> {
            self.list_calls.lock().unwrap().push((skip, limit));
            let skip = if self.ignore_skip { 0 } else { skip };
            Ok(self
                .articles
                .iter()
                .skip(skip)
                .take(limit)
                .cloned()
                .collect())
        }

        fn search_articles(&self, _: &str, limit: usize, skip: usize) -> Result<Vec<Article>> {
            self.search_calls.lock().unwrap().push((skip, limit));
            let skip = if self.ignore_skip { 0 } else { skip };
            Ok(self
                .articles
                .iter()
                .skip(skip)
                .take(limit)
                .cloned()
                .collect())
        }

        fn create_article(&self, _: &CreateArticle) -> Result<Article> {
            unsupported("create_article")
        }

        fn update_article(&self, _: &str, _: &UpdateArticle) -> Result<Article> {
            unsupported("update_article")
        }

        fn delete_article(&self, _: &str) -> Result<()> {
            unsupported("delete_article")
        }

        fn get_child_articles(&self, _: &str) -> Result<Vec<Article>> {
            unsupported("get_child_articles")
        }

        fn move_article(&self, _: &str, _: Option<&str>) -> Result<Article> {
            unsupported("move_article")
        }

        fn list_article_attachments(&self, _: &str) -> Result<Vec<ArticleAttachment>> {
            unsupported("list_article_attachments")
        }

        fn get_article_comments(&self, _: &str) -> Result<Vec<Comment>> {
            unsupported("get_article_comments")
        }

        fn add_article_comment(&self, _: &str, _: &str) -> Result<Comment> {
            unsupported("add_article_comment")
        }
    }

    impl IssueTracker for StubTracker {
        fn get_issue(&self, _: &str) -> Result<Issue> {
            unimplemented!()
        }
        fn search_issues(
            &self,
            _query: &str,
            limit: usize,
            skip: usize,
        ) -> Result<SearchResult<Issue>> {
            self.calls.lock().unwrap().push((skip, limit));
            let skip = if self.ignore_skip { 0 } else { skip };
            let items = self.issues.iter().skip(skip).take(limit).cloned().collect();
            Ok(SearchResult::from_items(items))
        }
        fn create_issue(&self, _: &CreateIssue) -> Result<Issue> {
            unimplemented!()
        }
        fn update_issue(&self, _: &str, _: &UpdateIssue) -> Result<Issue> {
            unimplemented!()
        }
        fn delete_issue(&self, _: &str) -> Result<()> {
            unimplemented!()
        }
        fn list_projects(&self) -> Result<Vec<Project>> {
            unimplemented!()
        }
        fn get_project(&self, _: &str) -> Result<Project> {
            unimplemented!()
        }
        fn create_project(&self, _: &CreateProject) -> Result<Project> {
            unimplemented!()
        }
        fn resolve_project_id(&self, _: &str) -> Result<String> {
            unimplemented!()
        }
        fn get_project_custom_fields(&self, _: &str) -> Result<Vec<ProjectCustomField>> {
            unimplemented!()
        }
        fn list_tags(&self) -> Result<Vec<IssueTag>> {
            unimplemented!()
        }
        fn get_issue_links(&self, _: &str) -> Result<Vec<IssueLink>> {
            unimplemented!()
        }
        fn link_issues(&self, _: &str, _: &str, _: &str, _: &str) -> Result<()> {
            unimplemented!()
        }
        fn link_subtask(&self, _: &str, _: &str) -> Result<()> {
            unimplemented!()
        }
        fn add_comment(&self, _: &str, _: &str) -> Result<Comment> {
            unimplemented!()
        }
        fn get_comments(&self, _: &str) -> Result<Vec<Comment>> {
            unimplemented!()
        }
        fn get_comments_page(&self, _: &str, limit: usize, skip: usize) -> Result<Vec<Comment>> {
            self.comment_calls.lock().unwrap().push((skip, limit));
            let skip = if self.ignore_skip { 0 } else { skip };
            Ok(self
                .comments
                .iter()
                .skip(skip)
                .take(limit)
                .cloned()
                .collect())
        }
    }

    #[test]
    fn search_all_issues_default_pages_with_offset() {
        let tracker = StubTracker::new(250, false);
        let result = tracker.search_all_issues("query", 1000).unwrap();
        assert_eq!(result.len(), 250);
        assert_eq!(result[0].id, "id-1");
        assert_eq!(result[249].id, "id-250");
        // Same request sequence the old fetch_all_pages closure produced
        assert_eq!(
            *tracker.calls.lock().unwrap(),
            vec![(0, 100), (100, 100), (200, 100)]
        );
    }

    #[test]
    fn search_all_issues_default_respects_max_results() {
        let tracker = StubTracker::new(250, false);
        let result = tracker.search_all_issues("query", 150).unwrap();
        assert_eq!(result.len(), 150);
        assert_eq!(*tracker.calls.lock().unwrap(), vec![(0, 100), (100, 50)]);
    }

    #[test]
    fn search_all_issues_default_errors_when_backend_ignores_skip() {
        // The issue #252 regression: offset ignored => same page forever.
        // Must fail loudly instead of returning truncated data.
        let tracker = StubTracker::new(250, true);
        let result = tracker.search_all_issues("query", 1000);
        assert!(matches!(result, Err(TrackerError::PaginationStalled(_))));
        assert_eq!(tracker.calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn get_all_comments_default_pages_with_offset() {
        let tracker = StubTracker::new(150, false);
        let result = tracker.get_all_comments("TEST-1", 1000).unwrap();
        assert_eq!(result.len(), 150);
        assert_eq!(result[0].id, "comment-1");
        assert_eq!(result[149].id, "comment-150");
        assert_eq!(
            *tracker.comment_calls.lock().unwrap(),
            vec![(0, 100), (100, 100)]
        );
    }

    #[test]
    fn get_all_comments_default_respects_max_results() {
        let tracker = StubTracker::new(250, false);
        let result = tracker.get_all_comments("TEST-1", 125).unwrap();
        assert_eq!(result.len(), 125);
        assert_eq!(
            *tracker.comment_calls.lock().unwrap(),
            vec![(0, 100), (100, 25)]
        );
    }

    #[test]
    fn get_all_comments_default_errors_when_backend_ignores_skip() {
        let tracker = StubTracker::new(250, true);
        let result = tracker.get_all_comments("TEST-1", 1000);
        assert!(matches!(result, Err(TrackerError::PaginationStalled(_))));
        assert_eq!(tracker.comment_calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn list_all_articles_default_respects_max_results() {
        let kb = StubKnowledgeBase::new(250, false);
        let result = kb.list_all_articles(None, 150).unwrap();
        assert_eq!(result.len(), 150);
        assert_eq!(result[0].id, "article-1");
        assert_eq!(result[149].id, "article-150");
        assert_eq!(*kb.list_calls.lock().unwrap(), vec![(0, 100), (100, 50)]);
    }

    #[test]
    fn search_all_articles_default_errors_when_backend_ignores_skip() {
        let kb = StubKnowledgeBase::new(250, true);
        let result = kb.search_all_articles("query", 1000);
        assert!(matches!(result, Err(TrackerError::PaginationStalled(_))));
        assert_eq!(kb.search_calls.lock().unwrap().len(), 2);
    }
}
