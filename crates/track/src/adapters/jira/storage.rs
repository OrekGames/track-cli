//! Bidirectional Markdown <-> Confluence XHTML storage format conversion,
//! lossiness detection, and lossless append helpers.

/// Convert Confluence storage format (XHTML) to plain text.
///
/// Tags are stripped (line breaks and closing block tags become newlines) and
/// entities in text are decoded. CDATA sections, which hold code macro bodies,
/// are copied verbatim.
pub(crate) fn storage_to_text(storage: &str) -> String {
    const CDATA_START: &str = "<![CDATA[";
    const CDATA_END: &str = "]]>";

    let mut output = String::with_capacity(storage.len());
    let mut rest = storage;
    while let Some(tag_start) = rest.find('<') {
        output.push_str(&decode_html_entities(&rest[..tag_start]));
        rest = &rest[tag_start..];
        if let Some(cdata) = rest.strip_prefix(CDATA_START) {
            let (body, after) = cdata.split_once(CDATA_END).unwrap_or((cdata, ""));
            output.push_str(body);
            rest = after;
        } else {
            let tag_end = rest.find('>').map_or(rest.len(), |i| i + 1);
            output.push_str(text_for_tag(&rest[..tag_end]));
            rest = &rest[tag_end..];
        }
    }
    output.push_str(&decode_html_entities(rest));

    while output.contains("\n\n\n") {
        output = output.replace("\n\n\n", "\n\n");
    }

    output
        .trim()
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns `true` when Confluence storage XHTML contains rich macros or
/// structured tags whose markup is lost during [`storage_to_text`] projection.
pub(crate) fn storage_is_lossy(storage: &str) -> bool {
    let lower = storage.to_ascii_lowercase();
    [
        "<ac:",
        "<ri:",
        "<table",
        "<a ",
        "<img",
        "<time",
        "<ul",
        "<ol",
        "<h1",
        "<h2",
        "<h3",
        "<h4",
        "<h5",
        "<h6",
        "<blockquote",
        "<pre",
        "<code",
        "<strong",
        "<em",
        "<del",
        "<hr",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Append converted Markdown to existing raw Confluence storage XHTML without
/// disturbing existing `<ac:*>` macros or markup.
pub(crate) fn append_markdown_to_storage(existing: Option<&str>, markdown: &str) -> String {
    let appended = markdown_to_storage(markdown);
    match existing.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prev) => format!("{prev}{appended}"),
        None => appended,
    }
}

fn text_for_tag(tag: &str) -> &'static str {
    let name = tag
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim_end_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or_default();
    match name.to_ascii_lowercase().as_str() {
        "br" | "/p" | "/div" | "/li" | "/h4" | "/h5" | "/h6" | "/tr" | "/blockquote" | "/pre"
        | "hr" => "\n",
        "/td" | "/th" => " | ",
        "/h1" | "/h2" | "/h3" => "\n\n",
        _ => "",
    }
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Convert Markdown to Confluence storage format (XHTML).
pub(crate) fn markdown_to_storage(markdown: &str) -> String {
    use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

    if looks_like_confluence_storage(markdown) {
        return markdown.to_string();
    }

    let parser = Parser::new_ext(
        markdown,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS,
    );

    let mut result = String::new();
    let mut code_block: Option<(String, String)> = None;
    let mut image: Option<(String, String)> = None;
    let mut in_table_head = false;

    for event in parser {
        if let Some((_, body)) = code_block.as_mut() {
            match event {
                Event::End(TagEnd::CodeBlock) => {
                    let (language, body) = code_block.take().expect("code block is open");
                    result.push_str(&storage_code_macro(&language, &body));
                }
                Event::Text(text)
                | Event::Code(text)
                | Event::Html(text)
                | Event::InlineHtml(text)
                | Event::InlineMath(text)
                | Event::DisplayMath(text) => body.push_str(&text),
                Event::SoftBreak | Event::HardBreak => body.push('\n'),
                _ => {}
            }
            continue;
        }

        if let Some((_, alt_text)) = image.as_mut() {
            match event {
                Event::End(TagEnd::Image) => {
                    let (url, alt_text) = image.take().expect("image is open");
                    result.push_str(&format!(
                        "<ac:image ac:alt=\"{}\"><ri:url ri:value=\"{}\" /></ac:image>",
                        html_escape(&alt_text),
                        html_escape(&url)
                    ));
                }
                Event::Text(text) | Event::Code(text) => alt_text.push_str(&text),
                Event::SoftBreak | Event::HardBreak => alt_text.push(' '),
                _ => {}
            }
            continue;
        }

        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => result.push_str("<p>"),
                Tag::Heading { level, .. } => {
                    result.push_str(&format!("<{}>", heading_tag(level)));
                }
                Tag::BlockQuote(_) => result.push_str("<blockquote>"),
                Tag::CodeBlock(kind) => {
                    let language = match kind {
                        CodeBlockKind::Fenced(lang) => lang.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    code_block = Some((language, String::new()));
                }
                Tag::List(Some(start)) => {
                    if start == 1 {
                        result.push_str("<ol>");
                    } else {
                        result.push_str(&format!("<ol start=\"{start}\">"));
                    }
                }
                Tag::List(None) => result.push_str("<ul>"),
                Tag::Item => result.push_str("<li>"),
                Tag::Emphasis => result.push_str("<em>"),
                Tag::Strong => result.push_str("<strong>"),
                Tag::Strikethrough => result.push_str("<del>"),
                Tag::Superscript => result.push_str("<sup>"),
                Tag::Subscript => result.push_str("<sub>"),
                Tag::Link { dest_url, .. } => {
                    result.push_str(&format!("<a href=\"{}\">", html_escape(&dest_url)));
                }
                Tag::Image { dest_url, .. } => {
                    image = Some((dest_url.to_string(), String::new()));
                }
                Tag::Table(_) => result.push_str("<table><tbody>"),
                Tag::TableHead => in_table_head = true,
                Tag::TableRow => result.push_str("<tr>"),
                Tag::TableCell => {
                    result.push_str(if in_table_head { "<th>" } else { "<td>" });
                }
                Tag::DefinitionList => result.push_str("<dl>"),
                Tag::DefinitionListTitle => result.push_str("<dt>"),
                Tag::DefinitionListDefinition => result.push_str("<dd>"),
                Tag::HtmlBlock | Tag::FootnoteDefinition(_) | Tag::MetadataBlock(_) => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => result.push_str("</p>"),
                TagEnd::Heading(level) => {
                    result.push_str(&format!("</{}>", heading_tag(level)));
                }
                TagEnd::BlockQuote(_) => result.push_str("</blockquote>"),
                TagEnd::CodeBlock => {}
                TagEnd::List(true) => result.push_str("</ol>"),
                TagEnd::List(false) => result.push_str("</ul>"),
                TagEnd::Item => result.push_str("</li>"),
                TagEnd::Emphasis => result.push_str("</em>"),
                TagEnd::Strong => result.push_str("</strong>"),
                TagEnd::Strikethrough => result.push_str("</del>"),
                TagEnd::Superscript => result.push_str("</sup>"),
                TagEnd::Subscript => result.push_str("</sub>"),
                TagEnd::Link => result.push_str("</a>"),
                TagEnd::Image => {}
                TagEnd::Table => result.push_str("</tbody></table>"),
                TagEnd::TableHead => in_table_head = false,
                TagEnd::TableRow => result.push_str("</tr>"),
                TagEnd::TableCell => {
                    result.push_str(if in_table_head { "</th>" } else { "</td>" });
                }
                TagEnd::DefinitionList => result.push_str("</dl>"),
                TagEnd::DefinitionListTitle => result.push_str("</dt>"),
                TagEnd::DefinitionListDefinition => result.push_str("</dd>"),
                TagEnd::HtmlBlock | TagEnd::FootnoteDefinition | TagEnd::MetadataBlock(_) => {}
            },
            Event::Text(text) => result.push_str(&html_escape(&text)),
            Event::Code(text) => {
                result.push_str(&format!("<code>{}</code>", html_escape(&text)));
            }
            Event::InlineMath(text) => {
                result.push_str(&format!("<code>{}</code>", html_escape(&text)));
            }
            Event::DisplayMath(text) => {
                result.push_str("<p><code>");
                result.push_str(&html_escape(&text));
                result.push_str("</code></p>");
            }
            Event::Html(html) | Event::InlineHtml(html) => result.push_str(&html),
            Event::FootnoteReference(reference) => {
                result.push_str(&format!("<sup>{}</sup>", html_escape(&reference)));
            }
            Event::SoftBreak => result.push('\n'),
            Event::HardBreak => result.push_str("<br/>"),
            Event::Rule => result.push_str("<hr/>"),
            Event::TaskListMarker(checked) => {
                result.push_str(if checked { "[x] " } else { "[ ] " });
            }
        }
    }

    result
}

fn looks_like_confluence_storage(input: &str) -> bool {
    let trimmed = input.trim_start();
    let lower = trimmed.to_ascii_lowercase();

    [
        "<ac:",
        "<ri:",
        "<table",
        "<tbody",
        "<thead",
        "<tr",
        "<td",
        "<th",
        "<p",
        "<h1",
        "<h2",
        "<h3",
        "<h4",
        "<h5",
        "<h6",
        "<ul",
        "<ol",
        "<blockquote",
        "<pre",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn heading_tag(level: pulldown_cmark::HeadingLevel) -> &'static str {
    match level {
        pulldown_cmark::HeadingLevel::H1 => "h1",
        pulldown_cmark::HeadingLevel::H2 => "h2",
        pulldown_cmark::HeadingLevel::H3 => "h3",
        pulldown_cmark::HeadingLevel::H4 => "h4",
        pulldown_cmark::HeadingLevel::H5 => "h5",
        pulldown_cmark::HeadingLevel::H6 => "h6",
    }
}

fn storage_code_macro(language: &str, body: &str) -> String {
    let mut result = String::from("<ac:structured-macro ac:name=\"code\">");
    let language = language.trim();

    if !language.is_empty() {
        result.push_str(&format!(
            "<ac:parameter ac:name=\"language\">{}</ac:parameter>",
            html_escape(language)
        ));
    }

    result.push_str("<ac:plain-text-body><![CDATA[");
    result.push_str(&escape_cdata(body));
    result.push_str("]]></ac:plain-text-body></ac:structured-macro>");
    result
}

fn escape_cdata(input: &str) -> String {
    input.replace("]]>", "]]]]><![CDATA[>")
}

pub(crate) fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_to_storage_renders_rich_markdown() {
        let markdown =
            "# Title\n\n| A | B |\n|---|---|\n| 1 | **bold** |\n\n```bash\necho hi\n```\n";
        let storage = markdown_to_storage(markdown);
        assert!(storage.contains("<h1>Title</h1>"));
        assert!(storage.contains("<table><tbody>"));
        assert!(storage.contains("<td><strong>bold</strong></td>"));
        assert!(storage.contains("<ac:structured-macro ac:name=\"code\">"));
        assert!(storage.contains("<ac:plain-text-body><![CDATA[echo hi\n]]>"));
        assert!(storage_is_lossy(&storage));
    }

    #[test]
    fn markdown_to_storage_preserves_native_storage_xml() {
        let native = "<ac:structured-macro ac:name=\"info\"><ac:rich-text-body><p>Hi</p></ac:rich-text-body></ac:structured-macro>";
        assert_eq!(markdown_to_storage(native), native);
    }

    #[test]
    fn storage_to_text_decodes_entities_once_and_keeps_cdata() {
        assert_eq!(
            storage_to_text("<p>Write &amp;lt;br&amp;gt; for a break</p>"),
            "Write &lt;br&gt; for a break"
        );
        let xml = "<p>Example:</p><ac:structured-macro ac:name=\"code\"><ac:plain-text-body><![CDATA[<p>a &amp; b</p><br/>]]></ac:plain-text-body></ac:structured-macro>";
        assert_eq!(storage_to_text(xml), "Example:\n<p>a &amp; b</p><br/>");
    }

    #[test]
    fn append_markdown_to_storage_keeps_existing_macros() {
        let existing = "<ac:structured-macro ac:name=\"info\"><ac:rich-text-body><p>Keep</p></ac:rich-text-body></ac:structured-macro>";
        let combined = append_markdown_to_storage(Some(existing), "Added note");
        assert!(combined.starts_with(existing));
        assert!(combined.ends_with("<p>Added note</p>"));
    }

    #[test]
    fn storage_lossy_markers_tables_and_apostrophes() {
        for sample in [
            "<h4>Heading</h4>",
            "<h5>Heading</h5>",
            "<h6>Heading</h6>",
            "<blockquote>Quote</blockquote>",
            "<pre>block</pre>",
            "<code>inline</code>",
            "<strong>bold</strong>",
            "<em>em</em>",
            "<del>gone</del>",
            "<hr/>",
        ] {
            assert!(
                storage_is_lossy(sample),
                "expected lossy for sample: {sample}"
            );
        }
        assert!(!storage_is_lossy("<p>Plain text</p>"));
        assert_eq!(
            storage_to_text(
                "<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>"
            ),
            "A | B |\n1 | 2 |"
        );
        assert_eq!(
            storage_to_text("<p>It&#39;s Bob&apos;s &amp;#39;test&amp;#39;</p>"),
            "It's Bob's &#39;test&#39;"
        );
    }
}
