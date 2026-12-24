//! Knowledge base document (`track article` / `track doc`) handlers over
//! optional `KnowledgePort` and `AttachmentPort`.

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use serde::Serialize;

use crate::adapters::http::{fetch_capped, get_max_results};
use crate::app::AppContext;
use crate::cli::{
    ArticleAttachArgs, ArticleCommands, ArticleCommentArgs, ArticleCreateArgs, ArticleUpdateArgs,
};
use crate::domain::{BodyPatch, CreateDoc, DocPatch, Document, LabelPatch, PageReq, Patch};
use crate::errors::CliError;
use crate::output::{Fetched, PageTotal, Presenter};

pub fn handle_article(
    ctx: &AppContext<'_>,
    action: &ArticleCommands,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let kb = ctx.backend.as_knowledge().ok_or_else(|| {
        CliError::unsupported("Knowledge base", &ctx.backend.capabilities().backend_kind)
    })?;

    match action {
        ArticleCommands::Get { id } => {
            let doc = kb
                .get_doc(id)
                .with_context(|| format!("Failed to fetch document '{id}'"))?;
            presenter.render_item(&doc)
        }
        ArticleCommands::List {
            project,
            limit,
            skip,
            cursor,
            all,
        } => {
            let (docs, next_cursor, total, fetched) = if *all {
                let capped = fetch_capped(get_max_results(), |max| {
                    let mut out = Vec::new();
                    let mut cur: Option<String> = None;
                    while out.len() < max {
                        let need = max - out.len();
                        let page = kb.list_docs(
                            project.as_deref(),
                            PageReq::new(need.min(100)).with_cursor(cur),
                        )?;
                        let empty = page.items.is_empty();
                        out.extend(page.items);
                        match page.next_cursor {
                            Some(next) if !empty => cur = Some(next),
                            _ => break,
                        }
                    }
                    Ok(out)
                })
                .context("Failed to list documents")?;
                presenter.progress(&format!("Fetched {} documents", capped.items.len()));
                let fetched = Fetched::from_all(Some(&capped));
                (capped.items, None, None, fetched)
            } else if cursor.is_some() {
                let page = kb
                    .list_docs(
                        project.as_deref(),
                        PageReq::new(*limit).with_cursor(cursor.clone()),
                    )
                    .context("Failed to list documents")?;
                (page.items, page.next_cursor, page.total, Fetched::Page)
            } else {
                let (items, next, total) =
                    fetch_offset_docs(|req| kb.list_docs(project.as_deref(), req), *limit, *skip)
                        .context("Failed to list documents")?;
                (items, next, total, Fetched::Page)
            };

            let shown = docs.len();
            presenter.render_list(&docs)?;
            presenter.render_page_hint(
                shown,
                *limit,
                *skip,
                next_cursor.as_deref(),
                total.map(PageTotal::Live),
                fetched,
            );
            Ok(())
        }
        ArticleCommands::Search {
            query,
            limit,
            skip,
            cursor,
            all,
        } => {
            let (docs, next_cursor, total, fetched) = if *all {
                let capped = fetch_capped(get_max_results(), |max| {
                    let mut out = Vec::new();
                    let mut cur: Option<String> = None;
                    while out.len() < max {
                        let need = max - out.len();
                        let page =
                            kb.search_docs(query, PageReq::new(need.min(100)).with_cursor(cur))?;
                        let empty = page.items.is_empty();
                        out.extend(page.items);
                        match page.next_cursor {
                            Some(next) if !empty => cur = Some(next),
                            _ => break,
                        }
                    }
                    Ok(out)
                })
                .with_context(|| format!("Failed to search documents with query '{query}'"))?;
                presenter.progress(&format!("Fetched {} documents", capped.items.len()));
                let fetched = Fetched::from_all(Some(&capped));
                (capped.items, None, None, fetched)
            } else if cursor.is_some() {
                let page = kb
                    .search_docs(query, PageReq::new(*limit).with_cursor(cursor.clone()))
                    .with_context(|| format!("Failed to search documents with query '{query}'"))?;
                (page.items, page.next_cursor, page.total, Fetched::Page)
            } else {
                let (items, next, total) =
                    fetch_offset_docs(|req| kb.search_docs(query, req), *limit, *skip)
                        .with_context(|| {
                            format!("Failed to search documents with query '{query}'")
                        })?;
                (items, next, total, Fetched::Page)
            };

            let shown = docs.len();
            presenter.render_list(&docs)?;
            presenter.render_page_hint(
                shown,
                *limit,
                *skip,
                next_cursor.as_deref(),
                total.map(PageTotal::Live),
                fetched,
            );
            Ok(())
        }
        ArticleCommands::Create(args) => handle_create(ctx, kb, args, presenter),
        ArticleCommands::Update(args) => handle_update(kb, args, presenter),
        ArticleCommands::Delete { id } => {
            kb.delete_doc(id)
                .with_context(|| format!("Failed to delete document '{id}'"))?;
            if presenter.is_json() {
                presenter.render_json(&serde_json::json!({
                    "success": true,
                    "message": "Document deleted",
                }))
            } else {
                presenter.render_text(&format!("Document {} deleted.\n", id.cyan().bold()))
            }
        }
        ArticleCommands::Tree { id } => handle_tree(kb, id, presenter),
        ArticleCommands::Move { id, parent } => {
            if !ctx.backend.capabilities().knowledge_hierarchy {
                return Err(CliError::unsupported(
                    "Moving documents in a hierarchy",
                    &ctx.backend.capabilities().backend_kind,
                )
                .into());
            }
            let doc = kb
                .move_doc(id, parent.as_deref())
                .with_context(|| format!("Failed to move document '{id}'"))?;
            if !presenter.is_json() {
                match parent {
                    Some(p) => presenter.render_text(&format!(
                        "Document {} moved to parent {}.\n",
                        id.cyan().bold(),
                        p.cyan()
                    ))?,
                    None => presenter
                        .render_text(&format!("Document {} moved to root.\n", id.cyan().bold()))?,
                }
            }
            presenter.render_item(&doc)
        }
        ArticleCommands::Attachments { id } => {
            let attachments_port = ctx.backend.as_attachments().ok_or_else(|| {
                CliError::unsupported(
                    "Document attachments",
                    &ctx.backend.capabilities().backend_kind,
                )
            })?;
            let list = attachments_port
                .list_doc_attachments(id)
                .with_context(|| format!("Failed to list attachments for document '{id}'"))?;
            presenter.render_list(&list)
        }
        ArticleCommands::Attach(args) => handle_attach(ctx, args, presenter),
        ArticleCommands::Comment(args) => handle_comment(ctx, kb, args, presenter),
        ArticleCommands::Comments { id, limit, all } => {
            if !ctx.backend.capabilities().knowledge_comments {
                return Err(CliError::unsupported(
                    "Document comments",
                    &ctx.backend.capabilities().backend_kind,
                )
                .into());
            }
            let (comments, fetched) = if *all {
                let capped = fetch_capped(get_max_results(), |max| {
                    let mut out = Vec::new();
                    let mut cur: Option<String> = None;
                    while out.len() < max {
                        let need = max - out.len();
                        let page =
                            kb.list_doc_comments(id, PageReq::new(need.min(100)).with_cursor(cur))?;
                        let empty = page.items.is_empty();
                        out.extend(page.items);
                        match page.next_cursor {
                            Some(next) if !empty => cur = Some(next),
                            _ => break,
                        }
                    }
                    Ok(out)
                })
                .with_context(|| format!("Failed to fetch comments for document '{id}'"))?;
                let fetched = Fetched::from_all(Some(&capped));
                (capped.items, fetched)
            } else {
                let page = kb
                    .list_doc_comments(id, PageReq::new(*limit))
                    .with_context(|| format!("Failed to fetch comments for document '{id}'"))?;
                (page.items, Fetched::Page)
            };
            let shown = comments.len();
            presenter.render_list(&comments)?;
            presenter.render_cap_notice(shown, fetched);
            Ok(())
        }
    }
}

fn handle_create(
    ctx: &AppContext<'_>,
    kb: &dyn crate::ports::KnowledgePort,
    args: &ArticleCreateArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let file = args.body_file.as_deref().or(args.content_file.as_deref());
    let body = super::resolve_body(args.body.as_deref(), file)?;
    let project_key = if args.project.chars().all(|c| c.is_ascii_digit()) {
        args.project.clone()
    } else {
        ctx.lookup()
            .resolve_project_key(&args.project)
            .with_context(|| format!("Failed to resolve project '{}'", args.project))?
    };

    let cmd = CreateDoc {
        project_key,
        title: args.title.clone(),
        body,
        parent_key: args.parent.clone(),
        labels: args.labels.clone(),
    };
    let doc = kb.create_doc(&cmd).context("Failed to create document")?;
    presenter.render_item(&doc)
}

fn handle_update(
    kb: &dyn crate::ports::KnowledgePort,
    args: &ArticleUpdateArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let body = if let Some(append) = args.append_body.as_deref() {
        Patch::Set(BodyPatch::Append(append.to_string()))
    } else {
        let file = args.body_file.as_deref().or(args.content_file.as_deref());
        match super::resolve_body(args.body.as_deref(), file)? {
            Some(md) => Patch::Set(BodyPatch::Replace(md)),
            None => Patch::Unchanged,
        }
    };
    let labels = if args.labels.is_empty() {
        LabelPatch::Unchanged
    } else {
        LabelPatch::Replace(args.labels.clone())
    };
    let patch = DocPatch {
        title: args.title.clone(),
        body,
        labels,
    };
    let doc = kb
        .patch_doc(&args.id, &patch)
        .with_context(|| format!("Failed to update document '{}'", args.id))?;
    presenter.render_item(&doc)
}

fn handle_tree(
    kb: &dyn crate::ports::KnowledgePort,
    id: &str,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let parent = kb
        .get_doc(id)
        .with_context(|| format!("Failed to fetch document '{id}'"))?;
    let children = kb
        .list_child_docs(id)
        .with_context(|| format!("Failed to fetch child documents for '{id}'"))?;

    if presenter.is_json() {
        #[derive(Serialize)]
        struct DocTree {
            document: Document,
            children: Vec<Document>,
        }
        presenter.render_json(&DocTree {
            document: parent,
            children,
        })
    } else {
        let mut out = format!(
            "{} - {}\n",
            parent.key.cyan().bold(),
            parent.title.white().bold()
        );
        for child in &children {
            out.push_str(&format!("  {} - {}\n", child.key.cyan(), child.title));
        }
        if children.is_empty() {
            out.push_str(&format!("  {}\n", "(no children)".dimmed()));
        }
        presenter.render_text(&out)
    }
}

fn handle_attach(
    ctx: &AppContext<'_>,
    args: &ArticleAttachArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let attachments_port = ctx.backend.as_attachments().ok_or_else(|| {
        CliError::unsupported(
            "Document attachments",
            &ctx.backend.capabilities().backend_kind,
        )
    })?;
    let upload = super::attachments::build_attachment_upload(
        &args.paths,
        args.name.as_deref(),
        args.mime_type.as_deref(),
        args.comment.as_deref(),
        args.silent,
        args.minor_edit,
    )?;
    let uploaded = attachments_port
        .upload_doc_attachments(&args.id, &upload)
        .with_context(|| format!("Failed to upload attachment(s) to document '{}'", args.id))?;
    presenter.render_list(&uploaded)
}

fn handle_comment(
    ctx: &AppContext<'_>,
    kb: &dyn crate::ports::KnowledgePort,
    args: &ArticleCommentArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    if !ctx.backend.capabilities().knowledge_comments {
        return Err(CliError::unsupported(
            "Document comments",
            &ctx.backend.capabilities().backend_kind,
        )
        .into());
    }
    if !args.attach.is_empty() {
        return Err(CliError::unsupported(
            "Document comment attachments",
            &ctx.backend.capabilities().backend_kind,
        )
        .into());
    }
    let body = super::resolve_body(args.text.as_deref(), args.body_file.as_deref())?
        .ok_or_else(|| anyhow!("Comment text is required"))?;
    let comment = kb
        .add_doc_comment(&args.id, &body)
        .with_context(|| format!("Failed to add comment to document '{}'", args.id))?;
    presenter.render_item(&comment)
}

fn fetch_offset_docs<F>(
    mut fetch: F,
    limit: usize,
    skip: usize,
) -> crate::domain::DomainResult<(Vec<Document>, Option<String>, Option<u64>)>
where
    F: FnMut(PageReq) -> crate::domain::DomainResult<crate::domain::Page<Document>>,
{
    let mut items = Vec::new();
    let mut remaining_skip = skip;
    let mut cursor: Option<String> = None;
    let mut total: Option<u64> = None;

    while items.len() < limit {
        let need = (limit - items.len())
            .saturating_add(remaining_skip)
            .min(100);
        let page = fetch(PageReq::new(need).with_cursor(cursor))?;
        if total.is_none() {
            total = page.total;
        }
        let next = page.next_cursor;
        if remaining_skip >= page.items.len() {
            remaining_skip -= page.items.len();
        } else {
            let take = limit - items.len();
            items.extend(page.items.into_iter().skip(remaining_skip).take(take));
            remaining_skip = 0;
        }
        cursor = next;
        if cursor.is_none() {
            break;
        }
    }

    Ok((items, cursor, total))
}
