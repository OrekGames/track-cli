use crate::cli::{ArticleCommands, OutputFormat};
use crate::output::{
    Fetched, output_cap_notice, output_json, output_list, output_page_hint, output_progress,
    output_result,
};
use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use tracker_core::{
    CreateArticle, IssueTracker, KnowledgeBase, UpdateArticle, fetch_capped, get_max_results,
};

pub fn handle_article(
    issue_client: &dyn IssueTracker,
    kb_client: &dyn KnowledgeBase,
    action: &ArticleCommands,
    format: OutputFormat,
) -> Result<()> {
    match action {
        ArticleCommands::Get { id } => handle_get(kb_client, id, format),
        ArticleCommands::List {
            project,
            limit,
            skip,
            all,
        } => handle_list(kb_client, project.as_deref(), *limit, *skip, *all, format),
        ArticleCommands::Search {
            query,
            limit,
            skip,
            all,
        } => handle_search(kb_client, query, *limit, *skip, *all, format),
        ArticleCommands::Create {
            project,
            summary,
            content,
            body_file,
            content_file,
            parent,
            tags,
        } => {
            let file = body_file.as_deref().or(content_file.as_deref());
            let resolved_content = super::resolve_body(content.as_deref(), file)?;
            handle_create(
                issue_client,
                kb_client,
                project,
                summary,
                resolved_content.as_deref(),
                parent.as_deref(),
                tags,
                format,
            )
        }
        ArticleCommands::Update {
            id,
            summary,
            content,
            body_file,
            content_file,
            tags,
        } => {
            let file = body_file.as_deref().or(content_file.as_deref());
            let resolved_content = super::resolve_body(content.as_deref(), file)?;
            handle_update(
                kb_client,
                id,
                summary.as_deref(),
                resolved_content.as_deref(),
                tags,
                format,
            )
        }
        ArticleCommands::Delete { id } => handle_delete(kb_client, id, format),
        ArticleCommands::Tree { id } => handle_tree(kb_client, id, format),
        ArticleCommands::Move { id, parent } => {
            handle_move(kb_client, id, parent.as_deref(), format)
        }
        ArticleCommands::Attachments { id } => handle_attachments(kb_client, id, format),
        ArticleCommands::Attach {
            id,
            paths,
            name,
            mime_type,
            comment,
            silent,
            minor_edit,
        } => handle_attach(
            kb_client,
            id,
            paths,
            name.as_deref(),
            mime_type.as_deref(),
            comment.as_deref(),
            *silent,
            *minor_edit,
            format,
        ),
        ArticleCommands::Comment {
            id,
            text,
            body_file,
            attach,
            name,
            mime_type,
            silent,
        } => {
            let resolved_text = super::resolve_body(text.as_deref(), body_file.as_deref())?
                .ok_or_else(|| anyhow!("Comment text is required"))?;
            handle_comment(
                kb_client,
                id,
                &resolved_text,
                attach,
                name.as_deref(),
                mime_type.as_deref(),
                *silent,
                format,
            )
        }
        ArticleCommands::Comments { id, limit, all } => {
            handle_comments(kb_client, id, *limit, *all, format)
        }
    }
}

fn handle_get(client: &dyn KnowledgeBase, id: &str, format: OutputFormat) -> Result<()> {
    let article = client
        .get_article(id)
        .with_context(|| format!("Failed to fetch article '{}'", id))?;

    output_result(&article, format)?;
    Ok(())
}

fn handle_list(
    client: &dyn KnowledgeBase,
    project: Option<&str>,
    limit: usize,
    skip: usize,
    all: bool,
    format: OutputFormat,
) -> Result<()> {
    let (articles, fetched) = if all {
        let res = fetch_capped(get_max_results(), |max| {
            client.list_all_articles(project, max)
        })
        .context("Failed to list articles (pagination)")?;
        output_progress(&format!("Fetched {} articles", res.items.len()), format);
        let fetched = Fetched::from_all(Some(&res));
        (res.items, fetched)
    } else {
        let articles = client
            .list_articles(project, limit, skip)
            .context("Failed to list articles")?;
        (articles, Fetched::Page)
    };

    output_list(&articles, format)?;
    output_page_hint(articles.len(), limit, skip, None, fetched);
    Ok(())
}

fn handle_search(
    client: &dyn KnowledgeBase,
    query: &str,
    limit: usize,
    skip: usize,
    all: bool,
    format: OutputFormat,
) -> Result<()> {
    let (articles, fetched) = if all {
        let res = fetch_capped(get_max_results(), |max| {
            client.search_all_articles(query, max)
        })
        .with_context(|| {
            format!(
                "Failed to search articles with query '{}' (pagination)",
                query
            )
        })?;
        output_progress(&format!("Fetched {} articles", res.items.len()), format);
        let fetched = Fetched::from_all(Some(&res));
        (res.items, fetched)
    } else {
        let articles = client
            .search_articles(query, limit, skip)
            .with_context(|| format!("Failed to search articles with query '{}'", query))?;
        (articles, Fetched::Page)
    };

    output_list(&articles, format)?;
    output_page_hint(articles.len(), limit, skip, None, fetched);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_create(
    issue_client: &dyn IssueTracker,
    kb_client: &dyn KnowledgeBase,
    project: &str,
    summary: &str,
    content: Option<&str>,
    parent: Option<&str>,
    tags: &[String],
    format: OutputFormat,
) -> Result<()> {
    // For Confluence (Jira backend), space IDs are numeric and should be used directly
    // For YouTrack, we need to resolve the project shortName to internal ID
    let project_id = if project.chars().all(|c| c.is_ascii_digit()) {
        // Numeric ID - use directly (Confluence space ID)
        project.to_string()
    } else {
        // Named project - resolve via issue tracker
        issue_client
            .resolve_project_id(project)
            .with_context(|| format!("Failed to resolve project '{}'", project))?
    };

    // Resolve parent article ID if provided (fetch article to get internal ID)
    let parent_article_id = if let Some(parent_id) = parent {
        let parent_article = kb_client
            .get_article(parent_id)
            .with_context(|| format!("Failed to resolve parent article '{}'", parent_id))?;
        Some(parent_article.id)
    } else {
        None
    };

    let create = CreateArticle {
        project_id,
        summary: summary.to_string(),
        content: content.map(String::from),
        parent_article_id,
        tags: tags.to_vec(),
    };

    let article = kb_client
        .create_article(&create)
        .context("Failed to create article")?;

    output_result(&article, format)?;
    Ok(())
}

fn handle_update(
    client: &dyn KnowledgeBase,
    id: &str,
    summary: Option<&str>,
    content: Option<&str>,
    tags: &[String],
    format: OutputFormat,
) -> Result<()> {
    let update = UpdateArticle {
        summary: summary.map(String::from),
        content: content.map(String::from),
        tags: tags.to_vec(),
    };

    let article = client
        .update_article(id, &update)
        .with_context(|| format!("Failed to update article '{}'", id))?;

    output_result(&article, format)?;
    Ok(())
}

fn handle_delete(client: &dyn KnowledgeBase, id: &str, format: OutputFormat) -> Result<()> {
    client
        .delete_article(id)
        .with_context(|| format!("Failed to delete article '{}'", id))?;

    match format {
        // Same shape as `issue delete` so JSON consumers can parse stdout.
        OutputFormat::Json => output_json(&serde_json::json!({
            "success": true,
            "message": "Article deleted",
        }))?,
        OutputFormat::Text => println!("Article {} deleted.", id.cyan().bold()),
    }
    Ok(())
}

fn handle_tree(client: &dyn KnowledgeBase, id: &str, format: OutputFormat) -> Result<()> {
    // First get the parent article
    let parent = client
        .get_article(id)
        .with_context(|| format!("Failed to fetch article '{}'", id))?;

    // Then get children
    let children = client
        .get_child_articles(id)
        .with_context(|| format!("Failed to fetch child articles for '{}'", id))?;

    match format {
        OutputFormat::Json => {
            #[derive(serde::Serialize)]
            struct ArticleTree {
                article: tracker_core::Article,
                children: Vec<tracker_core::Article>,
            }
            let tree = ArticleTree {
                article: parent,
                children,
            };
            output_json(&tree)?;
        }
        OutputFormat::Text => {
            println!(
                "{} - {}",
                parent.id_readable.cyan().bold(),
                parent.summary.white().bold()
            );
            for child in &children {
                println!("  {} - {}", child.id_readable.cyan(), child.summary);
            }
            if children.is_empty() {
                println!("  {}", "(no children)".dimmed());
            }
        }
    }

    Ok(())
}

fn handle_move(
    client: &dyn KnowledgeBase,
    id: &str,
    new_parent: Option<&str>,
    format: OutputFormat,
) -> Result<()> {
    let article = client
        .move_article(id, new_parent)
        .with_context(|| format!("Failed to move article '{}'", id))?;

    // The confirmation line is text-only: in JSON mode stdout must hold just the article.
    if format == OutputFormat::Text {
        match new_parent {
            Some(parent) => println!(
                "Article {} moved to parent {}.",
                id.cyan().bold(),
                parent.cyan()
            ),
            None => println!("Article {} moved to root.", id.cyan().bold()),
        }
    }

    output_result(&article, format)?;
    Ok(())
}

fn handle_attachments(client: &dyn KnowledgeBase, id: &str, format: OutputFormat) -> Result<()> {
    let attachments = client
        .list_article_attachments(id)
        .with_context(|| format!("Failed to list attachments for article '{}'", id))?;

    output_list(&attachments, format)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_attach(
    client: &dyn KnowledgeBase,
    id: &str,
    paths: &[std::path::PathBuf],
    name: Option<&str>,
    mime_type: Option<&str>,
    comment: Option<&str>,
    silent: bool,
    minor_edit: bool,
    format: OutputFormat,
) -> Result<()> {
    let upload = super::attachments::build_attachment_upload(
        paths, name, mime_type, comment, silent, minor_edit,
    )?;

    let attachments = client
        .add_article_attachment(id, &upload)
        .with_context(|| format!("Failed to upload attachment(s) to article '{}'", id))?;

    output_list(&attachments, format)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_comment(
    client: &dyn KnowledgeBase,
    id: &str,
    text: &str,
    attach: &[std::path::PathBuf],
    name: Option<&str>,
    mime_type: Option<&str>,
    silent: bool,
    format: OutputFormat,
) -> Result<()> {
    let comment = if attach.is_empty() {
        client
            .add_article_comment(id, text)
            .with_context(|| format!("Failed to add comment to article '{}'", id))?
    } else {
        if !client.supports_article_comment_attachments() {
            return Err(anyhow!(
                "Article comment attachment upload is not supported by this backend"
            ));
        }

        let upload = super::attachments::build_attachment_upload(
            attach, name, mime_type, None, silent, false,
        )?;

        client
            .add_article_comment_attachment(id, text, &upload)
            .with_context(|| format!("Failed to add comment attachment(s) to article '{}'", id))?
    };

    output_result(&comment, format)?;
    Ok(())
}

fn handle_comments(
    client: &dyn KnowledgeBase,
    id: &str,
    limit: usize,
    all: bool,
    format: OutputFormat,
) -> Result<()> {
    let context = || format!("Failed to fetch comments for article '{}'", id);

    // Backends return an article's comments in one call, so --all applies
    // the cap to that list, like every other --all.
    let (comments, fetched) = if all {
        let res = fetch_capped(get_max_results(), |_| client.get_article_comments(id))
            .with_context(context)?;
        let fetched = Fetched::from_all(Some(&res));
        (res.items, fetched)
    } else {
        let comments = client.get_article_comments(id).with_context(context)?;
        (comments.into_iter().take(limit).collect(), Fetched::Page)
    };

    output_list(&comments, format)?;
    output_cap_notice(comments.len(), fetched);
    Ok(())
}
