//! Bidirectional Markdown <-> Atlassian Document Format (ADF) conversion,
//! lossiness detection, and lossless block append helpers.

use serde_json::{Map, Value, json};

/// Remove HTML tags from a string, returning the inner text.
fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Convert a Markdown string to an ADF document (`{"type": "doc", "version": 1, "content": [...]}`).
///
/// Parses CommonMark + GFM and maps constructs to ADF node types:
/// headings, paragraphs, bullet/ordered/task lists, blockquotes, code blocks,
/// tables, horizontal rules, images (as links), and inline marks
/// (strong, em, strikethrough, code, links).
pub(crate) fn markdown_to_adf(text: &str) -> Value {
    use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

    let parser = Parser::new_ext(
        text,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES,
    );

    let mut block_stack: Vec<(String, Vec<Value>)> = Vec::new();
    let mut doc_content: Vec<Value> = Vec::new();
    let mut inline_buf: Vec<Value> = Vec::new();
    let mut mark_stack: Vec<String> = Vec::new();
    let mut link_stack: Vec<String> = Vec::new();
    let mut image_has_text = false;
    let mut in_table_head = false;
    let mut html_block = String::new();
    let mut local_id: u32 = 0;
    let mut next_id = || {
        local_id += 1;
        local_id.to_string()
    };

    let link_mark = |href: &str| json!({ "type": "link", "attrs": { "href": href } });

    fn push_block(
        node: Value,
        block_stack: &mut [(String, Vec<Value>)],
        doc_content: &mut Vec<Value>,
    ) {
        match block_stack.last_mut() {
            Some((_, parent)) => parent.push(node),
            None => doc_content.push(node),
        }
    }

    let flush_inline = |inline_buf: &mut Vec<Value>,
                        block_stack: &mut Vec<(String, Vec<Value>)>,
                        doc_content: &mut Vec<Value>| {
        if inline_buf.is_empty() {
            return;
        }
        let nodes = std::mem::take(inline_buf);
        if let Some((_, content)) = block_stack.last_mut() {
            content.extend(nodes);
        } else {
            doc_content.push(json!({ "type": "paragraph", "content": nodes }));
        }
    };

    let flush_list_item_inline_as_paragraph =
        |inline_buf: &mut Vec<Value>, block_stack: &mut Vec<(String, Vec<Value>)>| {
            if inline_buf.is_empty() {
                return;
            }

            if let Some((key, content)) = block_stack.last_mut()
                && key == "listItem"
            {
                let nodes = std::mem::take(inline_buf);
                content.push(json!({ "type": "paragraph", "content": nodes }));
            }
        };

    for event in parser {
        if let Event::Start(
            Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::Table(_),
        ) = &event
        {
            flush_list_item_inline_as_paragraph(&mut inline_buf, &mut block_stack);
        }

        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                let lvl = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                block_stack.push((format!("heading:{lvl}"), Vec::new()));
            }
            Event::End(TagEnd::Heading(_)) => {
                flush_inline(&mut inline_buf, &mut block_stack, &mut doc_content);
                if let Some((key, content)) = block_stack.pop() {
                    let level: u64 = key.split(':').nth(1).unwrap_or("1").parse().unwrap_or(1);
                    let node = json!({
                        "type": "heading",
                        "attrs": { "level": level },
                        "content": content
                    });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::Paragraph) => {
                block_stack.push(("paragraph".to_string(), Vec::new()));
            }
            Event::End(TagEnd::Paragraph) => {
                flush_inline(&mut inline_buf, &mut block_stack, &mut doc_content);
                if let Some((_, content)) = block_stack.pop() {
                    let node = json!({ "type": "paragraph", "content": content });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::BlockQuote(_)) => {
                block_stack.push(("blockquote".to_string(), Vec::new()));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                if let Some((_, content)) = block_stack.pop() {
                    let node = json!({ "type": "blockquote", "content": content });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::List(None)) => {
                block_stack.push(("bulletList".to_string(), Vec::new()));
            }
            Event::End(TagEnd::List(false)) => {
                if let Some((key, content)) = block_stack.pop() {
                    let node = if key == "taskList" {
                        json!({ "type": "taskList", "attrs": { "localId": next_id() }, "content": content })
                    } else {
                        json!({ "type": "bulletList", "content": content })
                    };
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::List(Some(start))) => {
                block_stack.push((format!("orderedList:{start}"), Vec::new()));
            }
            Event::End(TagEnd::List(true)) => {
                if let Some((key, content)) = block_stack.pop() {
                    let order: u64 = key.split(':').nth(1).unwrap_or("1").parse().unwrap_or(1);
                    let node = json!({
                        "type": "orderedList",
                        "attrs": { "order": order },
                        "content": content
                    });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::Item) => {
                block_stack.push(("listItem".to_string(), Vec::new()));
            }
            Event::End(TagEnd::Item) => {
                let is_task_item = block_stack
                    .last()
                    .is_some_and(|(key, _)| key.starts_with("taskItem:"));
                if is_task_item {
                    flush_inline(&mut inline_buf, &mut block_stack, &mut doc_content);
                } else {
                    flush_list_item_inline_as_paragraph(&mut inline_buf, &mut block_stack);
                }
                if let Some((key, content)) = block_stack.pop() {
                    let node = match key.strip_prefix("taskItem:") {
                        Some(state) => json!({
                            "type": "taskItem",
                            "attrs": { "localId": next_id(), "state": state },
                            "content": content
                        }),
                        None => json!({ "type": "listItem", "content": content }),
                    };
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    pulldown_cmark::CodeBlockKind::Fenced(lang) => lang.to_string(),
                    pulldown_cmark::CodeBlockKind::Indented => String::new(),
                };
                block_stack.push((format!("codeBlock:{lang}"), Vec::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((key, content)) = block_stack.pop() {
                    let lang = key.split_once(':').map(|x| x.1).unwrap_or("").to_string();
                    let node = if lang.is_empty() {
                        json!({ "type": "codeBlock", "content": content })
                    } else {
                        json!({
                            "type": "codeBlock",
                            "attrs": { "language": lang },
                            "content": content
                        })
                    };
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::Strong) => mark_stack.push("strong".to_string()),
            Event::End(TagEnd::Strong) => {
                mark_stack.retain(|m| m != "strong");
            }

            Event::Start(Tag::Emphasis) => mark_stack.push("em".to_string()),
            Event::End(TagEnd::Emphasis) => {
                mark_stack.retain(|m| m != "em");
            }

            Event::Start(Tag::Strikethrough) => mark_stack.push("strike".to_string()),
            Event::End(TagEnd::Strikethrough) => {
                mark_stack.retain(|m| m != "strike");
            }

            Event::Start(Tag::Link { dest_url, .. }) => {
                link_stack.push(dest_url.to_string());
                if !mark_stack.iter().any(|m| m == "link") {
                    mark_stack.push("link".to_string());
                }
            }
            Event::End(TagEnd::Link) => {
                link_stack.pop();
                if link_stack.is_empty() {
                    mark_stack.retain(|m| m != "link");
                }
            }

            Event::Start(Tag::Image { dest_url, .. }) => {
                link_stack.push(dest_url.to_string());
                image_has_text = false;
                if !mark_stack.iter().any(|m| m == "link") {
                    mark_stack.push("link".to_string());
                }
            }
            Event::End(TagEnd::Image) => {
                let image_href = link_stack.pop().unwrap_or_default();
                let active_href = link_stack.last().cloned().unwrap_or(image_href.clone());
                if !image_has_text && !active_href.is_empty() {
                    let display = if !image_href.is_empty() {
                        image_href
                    } else {
                        active_href.clone()
                    };
                    inline_buf.push(json!({
                        "type": "text",
                        "text": display,
                        "marks": [link_mark(&active_href)]
                    }));
                }
                if link_stack.is_empty() {
                    mark_stack.retain(|m| m != "link");
                }
                image_has_text = false;
            }

            Event::TaskListMarker(checked) => {
                let state = if checked { "DONE" } else { "TODO" };
                for entry in block_stack.iter_mut().rev() {
                    if entry.0 == "listItem" {
                        entry.0 = format!("taskItem:{state}");
                        break;
                    }
                }
                for entry in block_stack.iter_mut().rev() {
                    if entry.0 == "bulletList" {
                        entry.0 = "taskList".to_string();
                        break;
                    }
                }
            }

            Event::Start(Tag::Table(_)) => {
                block_stack.push(("table".to_string(), Vec::new()));
            }
            Event::End(TagEnd::Table) => {
                if let Some((_, content)) = block_stack.pop() {
                    let node = json!({ "type": "table", "content": content });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::TableHead) => {
                in_table_head = true;
                block_stack.push(("tableRow".to_string(), Vec::new()));
            }
            Event::End(TagEnd::TableHead) => {
                in_table_head = false;
                if let Some((_, content)) = block_stack.pop() {
                    let node = json!({ "type": "tableRow", "content": content });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::TableRow) => {
                block_stack.push(("tableRow".to_string(), Vec::new()));
            }
            Event::End(TagEnd::TableRow) => {
                if let Some((_, content)) = block_stack.pop() {
                    let node = json!({ "type": "tableRow", "content": content });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Start(Tag::TableCell) => {
                let cell_type = if in_table_head {
                    "tableHeader"
                } else {
                    "tableCell"
                };
                block_stack.push((cell_type.to_string(), Vec::new()));
            }
            Event::End(TagEnd::TableCell) => {
                flush_inline(&mut inline_buf, &mut block_stack, &mut doc_content);
                if let Some((key, content)) = block_stack.pop() {
                    let is_inline = content
                        .first()
                        .and_then(|n| n.get("type"))
                        .and_then(|t| t.as_str())
                        .map(|t| t == "text" || t == "hardBreak")
                        .unwrap_or(false);
                    let cell_content = if is_inline || content.is_empty() {
                        vec![json!({ "type": "paragraph", "content": content })]
                    } else {
                        content
                    };
                    let node = json!({ "type": key, "attrs": {}, "content": cell_content });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            Event::Text(t) => {
                if !link_stack.is_empty() {
                    image_has_text = true;
                }
                let mut emitted_link = false;
                let mut marks: Vec<Value> = Vec::with_capacity(mark_stack.len());
                for m in &mark_stack {
                    if m == "link" {
                        if !emitted_link && let Some(href) = link_stack.last() {
                            emitted_link = true;
                            marks.push(link_mark(href));
                        }
                    } else {
                        marks.push(json!({ "type": m }));
                    }
                }

                let node = if marks.is_empty() {
                    json!({ "type": "text", "text": t.as_ref() })
                } else {
                    json!({ "type": "text", "text": t.as_ref(), "marks": marks })
                };

                if block_stack
                    .last()
                    .map(|(k, _)| k.starts_with("codeBlock"))
                    .unwrap_or(false)
                {
                    if let Some((_, content)) = block_stack.last_mut() {
                        content.push(node);
                    }
                } else {
                    inline_buf.push(node);
                }
            }

            Event::Code(t) => {
                if !link_stack.is_empty() {
                    image_has_text = true;
                }
                let mut marks = vec![json!({ "type": "code" })];
                if let Some(href) = link_stack.last() {
                    marks.push(link_mark(href));
                }
                inline_buf.push(json!({ "type": "text", "text": t.as_ref(), "marks": marks }));
            }

            Event::SoftBreak => {
                inline_buf.push(json!({ "type": "text", "text": " " }));
            }

            Event::HardBreak => {
                inline_buf.push(json!({ "type": "hardBreak" }));
            }

            Event::Rule => {
                flush_list_item_inline_as_paragraph(&mut inline_buf, &mut block_stack);
                flush_inline(&mut inline_buf, &mut block_stack, &mut doc_content);
                push_block(
                    json!({ "type": "rule" }),
                    &mut block_stack,
                    &mut doc_content,
                );
            }

            Event::InlineHtml(_) => {}

            Event::Html(raw) => html_block.push_str(&raw),
            Event::End(TagEnd::HtmlBlock) => {
                let html = std::mem::take(&mut html_block);
                let text = strip_html_tags(&html)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text.is_empty() {
                    let node = json!({
                        "type": "paragraph",
                        "content": [{ "type": "text", "text": text }]
                    });
                    push_block(node, &mut block_stack, &mut doc_content);
                }
            }

            _ => {}
        }
    }

    flush_inline(&mut inline_buf, &mut block_stack, &mut doc_content);

    json!({ "type": "doc", "version": 1, "content": doc_content })
}

/// Extract plain text from an ADF document.
pub(crate) fn adf_to_text(adf: &Value) -> String {
    fn attr<'a>(node: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
        node.get("attrs")?.get(key)?.as_str()
    }

    fn extract_text(value: &Value) -> String {
        match value {
            Value::Object(obj) => {
                let node_type = obj.get("type").and_then(|t| t.as_str()).unwrap_or("");

                match node_type {
                    "text" => obj
                        .get("text")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string(),
                    "hardBreak" => "\n".to_string(),
                    "inlineCard" => attr(obj, "url").unwrap_or_default().to_string(),
                    "blockCard" | "embedCard" => {
                        format!("{}\n\n", attr(obj, "url").unwrap_or_default())
                    }
                    "mention" | "status" => attr(obj, "text").unwrap_or_default().to_string(),
                    "emoji" => attr(obj, "text")
                        .or_else(|| attr(obj, "shortName"))
                        .unwrap_or_default()
                        .to_string(),
                    "date" => attr(obj, "timestamp")
                        .and_then(|ms| ms.parse().ok())
                        .and_then(chrono::DateTime::from_timestamp_millis)
                        .map(|date| date.format("%Y-%m-%d").to_string())
                        .unwrap_or_default(),
                    "paragraph" | "heading" | "codeBlock" | "blockquote" => {
                        let inner = obj.get("content").map(extract_text).unwrap_or_default();
                        format!("{}\n\n", inner.trim())
                    }
                    "listItem" | "taskItem" => {
                        let inner = obj.get("content").map(extract_text).unwrap_or_default();
                        format!("- {}\n", inner.trim())
                    }
                    "bulletList" | "orderedList" | "taskList" => {
                        let inner = obj.get("content").map(extract_text).unwrap_or_default();
                        format!("{}\n", inner.trim())
                    }
                    "tableRow" => {
                        let inner = obj.get("content").map(extract_text).unwrap_or_default();
                        format!("{}\n", inner.trim())
                    }
                    "tableHeader" | "tableCell" => {
                        let inner = obj.get("content").map(extract_text).unwrap_or_default();
                        format!("| {} ", inner.trim())
                    }
                    _ => {
                        if let Some(content) = obj.get("content") {
                            extract_text(content)
                        } else {
                            String::new()
                        }
                    }
                }
            }
            Value::Array(arr) => arr.iter().map(extract_text).collect::<Vec<_>>().join(""),
            _ => String::new(),
        }
    }
    extract_text(adf).trim().to_string()
}

/// Returns `true` when an ADF document contains rich nodes or marks whose
/// structure cannot be reconstructed cleanly from [`adf_to_text`] plain text.
///
/// Used to populate `WorkItem.body_lossy` so callers prefer `BodyPatch::Append`
/// over full read-modify-write replacement.
pub(crate) fn adf_is_lossy(adf: &Value) -> bool {
    const LOSSLESS_NODES: &[&str] = &["doc", "paragraph", "text", "hardBreak"];

    fn check(value: &Value) -> bool {
        match value {
            Value::Object(obj) => {
                if let Some(node_type) = obj.get("type").and_then(Value::as_str)
                    && !LOSSLESS_NODES.contains(&node_type)
                {
                    return true;
                }
                if let Some(marks) = obj.get("marks").and_then(Value::as_array)
                    && !marks.is_empty()
                {
                    // `adf_to_text` strips inline marks (links, bold, code, colors, etc.).
                    return true;
                }
                obj.get("content").is_some_and(check)
            }
            Value::Array(arr) => arr.iter().any(check),
            _ => false,
        }
    }

    check(adf)
}

/// Append Markdown blocks to an existing raw ADF document without disturbing
/// any existing ADF nodes (panels, media, mentions, tables, etc.).
pub(crate) fn append_markdown_to_adf(existing: Option<&Value>, markdown: &str) -> Value {
    let appended = markdown_to_adf(markdown);
    let new_blocks = appended
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if let Some(existing_doc) = existing {
        if existing_doc.get("type").and_then(Value::as_str) == Some("doc") {
            let mut doc = existing_doc.clone();
            if let Some(obj) = doc.as_object_mut() {
                let content = obj
                    .entry("content")
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(arr) = content.as_array_mut() {
                    arr.extend(new_blocks);
                    return doc;
                }
            }
        } else if let Value::String(prev) = existing_doc
            && !prev.is_empty()
        {
            let mut doc = markdown_to_adf(prev);
            if let Some(arr) = doc.get_mut("content").and_then(Value::as_array_mut) {
                arr.extend(new_blocks);
                return doc;
            }
        }
    }

    appended
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_block(adf: &Value) -> &Value {
        &adf["content"][0]
    }

    #[test]
    fn plain_text_and_headings() {
        let adf = markdown_to_adf("Hello world");
        assert_eq!(first_block(&adf)["type"], "paragraph");
        assert_eq!(first_block(&adf)["content"][0]["text"], "Hello world");

        let h3 = markdown_to_adf("### Sub");
        assert_eq!(first_block(&h3)["type"], "heading");
        assert_eq!(first_block(&h3)["attrs"]["level"], 3);
    }

    #[test]
    fn inline_marks_code_and_links() {
        let adf = markdown_to_adf("**_both_** and [`parse()`](https://docs.example.com/parse)");
        let nodes = first_block(&adf)["content"].as_array().unwrap();
        assert_eq!(nodes[0]["text"], "both");
        assert_eq!(nodes[2]["text"], "parse()");
        assert_eq!(
            nodes[2]["marks"],
            json!([
                { "type": "code" },
                { "type": "link", "attrs": { "href": "https://docs.example.com/parse" } }
            ])
        );
    }

    #[test]
    fn task_lists_tables_and_nested_lists() {
        let task = markdown_to_adf("- [ ] pending\n- [x] done");
        assert_eq!(first_block(&task)["type"], "taskList");
        assert_eq!(first_block(&task)["content"][0]["attrs"]["state"], "TODO");
        assert_eq!(first_block(&task)["content"][1]["attrs"]["state"], "DONE");

        let table = markdown_to_adf("| A | B |\n|---|---|\n| 1 | 2 |");
        assert_eq!(first_block(&table)["type"], "table");
        assert_eq!(
            first_block(&table)["content"][0]["content"][0]["content"][0]["type"],
            "paragraph"
        );

        let nested = markdown_to_adf("- Run:\n  ```sh\n  make\n  ```");
        let item = &first_block(&nested)["content"][0];
        assert_eq!(item["content"][0]["type"], "paragraph");
        assert_eq!(item["content"][1]["type"], "codeBlock");
    }

    #[test]
    fn adf_to_text_renders_inline_node_attrs() {
        let adf = json!({
            "type": "doc",
            "version": 1,
            "content": [{
                "type": "paragraph",
                "content": [
                    { "type": "mention", "attrs": { "id": "557058:abc", "text": "@Jane Doe" } },
                    { "type": "text", "text": " see " },
                    { "type": "inlineCard", "attrs": { "url": "https://example.atlassian.net/browse/PROJ-1" } },
                    { "type": "text", "text": " " },
                    { "type": "emoji", "attrs": { "shortName": ":smile:", "text": "😄" } },
                    { "type": "text", "text": " " },
                    { "type": "status", "attrs": { "text": "IN REVIEW", "color": "blue" } },
                    { "type": "text", "text": " by " },
                    { "type": "date", "attrs": { "timestamp": "1704067200000" } }
                ]
            }]
        });

        assert_eq!(
            adf_to_text(&adf),
            "@Jane Doe see https://example.atlassian.net/browse/PROJ-1 😄 IN REVIEW by 2024-01-01"
        );
        assert!(adf_is_lossy(&adf));
    }

    #[test]
    fn adf_is_lossy_and_append_preserves_rich_nodes() {
        let plain = markdown_to_adf("Plain paragraph");
        assert!(!adf_is_lossy(&plain));

        let rich = json!({
            "type": "doc",
            "version": 1,
            "content": [
                {
                    "type": "panel",
                    "attrs": { "panelType": "info" },
                    "content": [{
                        "type": "paragraph",
                        "content": [{ "type": "text", "text": "Keep me" }]
                    }]
                }
            ]
        });
        assert!(adf_is_lossy(&rich));

        let combined = append_markdown_to_adf(Some(&rich), "Appended note");
        let blocks = combined["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "panel");
        assert_eq!(blocks[1]["type"], "paragraph");
        assert_eq!(blocks[1]["content"][0]["text"], "Appended note");
    }

    #[test]
    fn adf_is_lossy_flags_structured_blocks() {
        for md in [
            "# Heading",
            "- item",
            "1. item",
            "> quote",
            "```rs\nfn main() {}\n```",
            "---",
            "**bold**",
            "[link](https://example.com)",
        ] {
            let adf = markdown_to_adf(md);
            assert!(adf_is_lossy(&adf), "expected lossy for markdown: {md}");
        }
        let plain = json!({
            "type": "doc",
            "version": 1,
            "content": [{
                "type": "paragraph",
                "content": [
                    { "type": "text", "text": "a" },
                    { "type": "hardBreak" },
                    { "type": "text", "text": "b" }
                ]
            }]
        });
        assert!(!adf_is_lossy(&plain));
    }

    #[test]
    fn markdown_to_adf_handles_altless_image_nested_links_rule_and_string_append() {
        let img = markdown_to_adf("![](https://example.com/pic.png)");
        assert_eq!(
            img["content"][0]["content"][0],
            json!({
                "type": "text",
                "text": "https://example.com/pic.png",
                "marks": [{ "type": "link", "attrs": { "href": "https://example.com/pic.png" } }]
            })
        );

        let linked_img = markdown_to_adf("[![alt](https://img.test/a.png)](https://example.com)");
        let marks = linked_img["content"][0]["content"][0]["marks"]
            .as_array()
            .unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0]["type"], "link");

        let quoted_rule = markdown_to_adf("> hello\n>\n> ---\n>\n> world");
        let bq_content = quoted_rule["content"][0]["content"].as_array().unwrap();
        assert!(bq_content.iter().any(|n| n["type"] == "rule"));
        assert_eq!(quoted_rule["content"].as_array().unwrap().len(), 1);

        let appended = append_markdown_to_adf(Some(&json!("Existing text")), "New line");
        let blocks = appended["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["content"][0]["text"], "Existing text");
        assert_eq!(blocks[1]["content"][0]["text"], "New line");
    }
}
