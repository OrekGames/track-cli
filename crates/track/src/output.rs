//! Stateless `v3.0` output presenter (`-o text | jsonl` + `--select`).
//!
//! Zero process-global flags: callers pass an immutable [`OutputOpts`] into
//! [`Presenter`], which buffers stdout through a single `BufWriter<StdoutLock>`
//! per render call.

use std::io::{BufWriter, Write};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::app::IncludeWarning;
use crate::domain::{
    Attachment, BundleDefinition, Capped, Comment, CustomFieldDefinition, Document, FieldSchemaDef,
    HistoryEvent, LabelRef, Project, Relation, WorkItem, unicode_eq_ignore_case,
};

/// Environment variable selecting default output format when `-o` is omitted.
pub const OUTPUT_ENV: &str = "TRACK_OUTPUT";

/// Rendering mode selected from `-o` / `TRACK_OUTPUT` (defaults to [`RenderMode::Text`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderMode {
    #[default]
    Text,
    Jsonl,
}

impl RenderMode {
    pub const fn is_json(self) -> bool {
        matches!(self, Self::Jsonl)
    }
}

/// `--select` field projection configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub paths: Vec<Vec<String>>,
    /// True for read-only commands (miss -> `SelectNoMatch` error); false for
    /// writes (miss -> stderr warning + full JSON document).
    pub must_match: bool,
}

/// Immutable output configuration constructed once in `entrypoint.rs`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputOpts {
    pub mode: RenderMode,
    pub selection: Option<Selection>,
    pub verbose: bool,
}

impl OutputOpts {
    pub fn new(mode: RenderMode, selection: Option<Selection>) -> Self {
        Self {
            mode,
            selection,
            verbose: false,
        }
    }

    pub const fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }
}

/// Stateless presenter writing to stdout/stderr according to [`OutputOpts`].
#[derive(Debug, Clone, Copy)]
pub struct Presenter<'a> {
    opts: &'a OutputOpts,
    #[cfg(test)]
    capture: Option<&'a std::fs::File>,
}

impl<'a> Presenter<'a> {
    pub const fn new(opts: &'a OutputOpts) -> Self {
        Self {
            opts,
            #[cfg(test)]
            capture: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn recording(opts: &'a OutputOpts, file: &'a std::fs::File) -> Self {
        Self {
            opts,
            capture: Some(file),
        }
    }

    /// Each stream holds a single lock. Tests can record a command's own
    /// output without redirecting stdout for concurrent commands.
    pub(crate) fn writer(&self) -> BufWriter<impl Write + '_> {
        #[cfg(not(test))]
        let sink = std::io::stdout().lock();
        #[cfg(test)]
        let sink: Box<dyn Write + '_> = match self.capture {
            Some(file) => Box::new(file),
            None => Box::new(std::io::stdout().lock()),
        };
        BufWriter::new(sink)
    }

    pub const fn opts(&self) -> &'a OutputOpts {
        self.opts
    }

    pub const fn is_verbose(&self) -> bool {
        self.opts.verbose
    }

    pub const fn is_json(&self) -> bool {
        self.opts.mode.is_json()
    }

    /// Write `value` as compact JSONL, applying `--select` when set.
    pub fn render_json<T: Serialize + ?Sized>(&self, value: &T) -> anyhow::Result<()> {
        let mut writer = self.writer();
        self.write_json_value(&mut writer, value)?;
        writer.flush()?;
        Ok(())
    }

    /// Serialize `value` into a writer with `--select` and compact JSONL formatting.
    pub fn write_json_value<W: Write, T: Serialize + ?Sized>(
        &self,
        writer: &mut W,
        value: &T,
    ) -> anyhow::Result<()> {
        let Some(selection) = &self.opts.selection else {
            return write_json(writer, value);
        };
        let (projected, matched) = select_from(serde_json::to_value(value)?, &selection.paths);
        if matched {
            return write_json(writer, &projected);
        }
        let missed = no_match_message(&selection.paths);
        if selection.must_match {
            return Err(crate::errors::CliError::new(
                crate::errors::CliCode::SelectNoMatch,
                missed,
            )
            .with_hint("Run the command once without --select to see the field names.")
            .into());
        }
        self.warn(&[format!(
            "{missed}. The command succeeded; its whole JSON output follows, with the field names to select from."
        )]);
        write_json(writer, value)
    }

    /// Return a `SelectNoMatch` error using the active `--select` paths, if any.
    pub fn select_no_match_error(&self) -> Option<anyhow::Error> {
        let selection = self.opts.selection.as_ref()?;
        Some(
            crate::errors::CliError::new(
                crate::errors::CliCode::SelectNoMatch,
                no_match_message(&selection.paths),
            )
            .with_hint("Run the command once without --select to see the field names.")
            .into(),
        )
    }

    /// Render one JSONL line for streaming commands (`issue inspect -o jsonl`),
    /// returning `(line, matched)` where `matched` is true when `--select` is
    /// unset or matched at least one field.
    pub fn jsonl_line<T: Serialize + ?Sized>(&self, value: &T) -> anyhow::Result<(String, bool)> {
        match &self.opts.selection {
            None => Ok((serde_json::to_string(value)?, true)),
            Some(selection) => {
                let (projected, matched) =
                    select_from(serde_json::to_value(value)?, &selection.paths);
                Ok((serde_json::to_string(&projected)?, matched))
            }
        }
    }

    /// Render a single domain item in Text or Jsonl mode.
    pub fn render_item<T: Serialize + Displayable>(&self, item: &T) -> anyhow::Result<()> {
        match self.opts.mode {
            RenderMode::Jsonl => self.render_json(item),
            RenderMode::Text => self.render_text(&item.display()),
        }
    }

    /// Render domain rows (with optional header, without a `# N shown` footer)
    /// for paged callers right before `render_page_hint` / `render_cap_notice`.
    pub fn render_rows<T: Serialize + Displayable>(&self, items: &[T]) -> anyhow::Result<()> {
        match self.opts.mode {
            RenderMode::Jsonl => self.render_json(items),
            RenderMode::Text => {
                let mut writer = self.writer();
                if let Some(header) = T::list_header().filter(|_| !items.is_empty()) {
                    writeln!(writer, "{header}")?;
                }
                for item in items {
                    writeln!(writer, "{}", item.display_row())?;
                }
                writer.flush()?;
                Ok(())
            }
        }
    }

    /// Render a complete unpaged list of domain items through a single buffered `StdoutLock`.
    pub fn render_list<T: Serialize + Displayable>(&self, items: &[T]) -> anyhow::Result<()> {
        match self.opts.mode {
            RenderMode::Jsonl => self.render_json(items),
            RenderMode::Text => {
                let mut writer = self.writer();
                if let Some(header) = T::list_header().filter(|_| !items.is_empty()) {
                    writeln!(writer, "{header}")?;
                }
                for item in items {
                    writeln!(writer, "{}", item.display_row())?;
                }
                writeln!(writer, "# {} shown, complete", items.len())?;
                writer.flush()?;
                Ok(())
            }
        }
    }

    /// Write plain text + trailing newline via a buffered `StdoutLock`.
    pub fn render_text(&self, text: &str) -> anyhow::Result<()> {
        let mut writer = self.writer();
        writeln!(writer, "{}", text.trim_end_matches('\n'))?;
        writer.flush()?;
        Ok(())
    }

    /// Write plain lowercase warnings to stderr so stdout remains clean/parseable.
    pub fn warn(&self, warnings: &[String]) {
        for warning in warnings {
            eprintln!("warning: {warning}");
        }
    }

    /// Render pagination/completeness footer (stdout in `-o text`; stderr warning if capped in `-o jsonl`).
    pub fn render_page_hint(
        &self,
        shown: usize,
        limit: usize,
        skip: usize,
        next_cursor: Option<&str>,
        total: Option<PageTotal>,
        fetched: Fetched,
    ) {
        if !self.is_json() {
            let next_skip = next_page_skip(shown, limit, skip, fetched);
            let line = text_page_footer(shown, next_skip, next_cursor, total.as_ref(), fetched);
            let _ = self.render_text(&line);
        } else if let Fetched::Capped { cap } = fetched {
            eprintln!(
                "warning: {shown} results shown (cut at TRACK_MAX_RESULTS={cap}); more exist: narrow the query or raise TRACK_MAX_RESULTS"
            );
        }
    }

    /// Render `--all` completeness / cap notice for non-query lists (comments, etc.).
    pub fn render_cap_notice(&self, shown: usize, fetched: Fetched) {
        if !self.is_json() {
            match fetched {
                Fetched::Capped { cap } => {
                    let _ = self.render_text(&text_capped_footer(shown, cap, false));
                }
                Fetched::All => {
                    let _ = self.render_text(&format!("# {shown} shown, complete"));
                }
                Fetched::Page => {}
            }
        } else if let Fetched::Capped { cap } = fetched {
            eprintln!(
                "warning: {shown} results shown (cut at TRACK_MAX_RESULTS={cap}); more exist: raise TRACK_MAX_RESULTS"
            );
        }
    }
}

// ============================================================================
// `--select` Field Projection (`#20` §2.1 Fixes — Zero `add_flat_fields`)
// ============================================================================

fn no_match_message(paths: &[Vec<String>]) -> String {
    let shown: Vec<String> = paths.iter().map(|path| path.join(".")).collect();
    format!(
        "--select matched nothing: no '{}' in this command's JSON output",
        shown.join("', '")
    )
}

fn select_from(value: Value, paths: &[Vec<String>]) -> (Value, bool) {
    let projected = project_value(&value, paths);
    let matched_nothing = match (&value, &projected) {
        (Value::Array(source), Value::Array(items)) => {
            !source.is_empty() && items.iter().all(is_empty_object)
        }
        (_, projected) => is_empty_object(projected),
    };
    (projected, !matched_nothing)
}

fn is_empty_object(value: &Value) -> bool {
    value.as_object().is_some_and(Map::is_empty)
}

/// Known nullable object fields on canonical v3.0 domain models where selecting a
/// child property (e.g. `priority.name` when `"priority": null`) should project
/// `{"priority": null}` instead of failing with `SelectNoMatch`.
fn is_nullable_object_field(name: &str) -> bool {
    matches!(
        name,
        "priority" | "parent" | "author" | "current_user" | "snapshot"
    )
}

/// Parse `--select` as comma-separated dotted paths. Double quotes preserve
/// `.` and `,` inside a segment (e.g. `attributes."Story Points".value`).
pub fn parse_select_paths(select: &str) -> Vec<Vec<String>> {
    fn end_segment(segment: &mut String, was_quoted: &mut bool, path: &mut Vec<String>) {
        let text = if *was_quoted {
            segment.clone()
        } else {
            segment.trim().to_string()
        };
        if !text.is_empty() {
            path.push(text);
        }
        segment.clear();
        *was_quoted = false;
    }

    let mut paths: Vec<Vec<String>> = Vec::new();
    let mut path: Vec<String> = Vec::new();
    let mut segment = String::new();
    let mut quoted = false;
    let mut was_quoted = false;
    for ch in select.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                was_quoted = true;
            }
            '.' if !quoted => end_segment(&mut segment, &mut was_quoted, &mut path),
            ',' if !quoted => {
                end_segment(&mut segment, &mut was_quoted, &mut path);
                if !path.is_empty() {
                    paths.push(std::mem::take(&mut path));
                }
            }
            _ => segment.push(ch),
        }
    }
    end_segment(&mut segment, &mut was_quoted, &mut path);
    if !path.is_empty() {
        paths.push(path);
    }
    paths
}

pub(crate) fn project_one(value: &Value, path: &[String]) -> Option<Value> {
    project_one_ctx(value, path, false)
}

fn project_one_ctx(value: &Value, path: &[String], in_attributes: bool) -> Option<Value> {
    if path.is_empty() {
        return Some(value.clone());
    }
    match value {
        Value::Object(map) => {
            let (canonical_key, child) = if let Some(v) = map.get(&path[0]) {
                (path[0].as_str(), v)
            } else if in_attributes {
                map.iter()
                    .find(|(k, _)| unicode_eq_ignore_case(k, &path[0]))
                    .map(|(k, v)| (k.as_str(), v))?
            } else {
                return None;
            };

            let projected = if child.is_null()
                && !path[1..].is_empty()
                && is_nullable_object_field(canonical_key)
            {
                Value::Null
            } else {
                let next_in_attrs = canonical_key == "attributes";
                project_one_ctx(child, &path[1..], next_in_attrs)?
            };

            let mut obj = Map::new();
            obj.insert(canonical_key.to_string(), projected);
            Some(Value::Object(obj))
        }
        Value::Array(items) => {
            if items.is_empty() {
                return None;
            }
            let mut any_hit = false;
            let projected: Vec<Value> = items
                .iter()
                .map(|item| match project_one_ctx(item, path, in_attributes) {
                    Some(v) => {
                        any_hit = true;
                        v
                    }
                    None => Value::Null,
                })
                .collect();
            any_hit.then_some(Value::Array(projected))
        }
        _ => None,
    }
}

pub(crate) fn merge_projected(dst: &mut Value, src: Value) {
    if src.is_null() {
        return;
    }
    if dst.is_null() {
        *dst = src;
        return;
    }
    match (dst, src) {
        (Value::Object(dst_map), Value::Object(src_map)) => {
            for (key, src_val) in src_map {
                if let Some(existing) = dst_map.get_mut(&key) {
                    merge_projected(existing, src_val);
                } else {
                    dst_map.insert(key, src_val);
                }
            }
        }
        (Value::Array(dst_items), Value::Array(src_items)) => {
            if dst_items.len() < src_items.len() {
                dst_items.resize(src_items.len(), Value::Null);
            }
            for (i, src_item) in src_items.into_iter().enumerate() {
                merge_projected(&mut dst_items[i], src_item);
            }
        }
        (dst, src) => {
            *dst = src;
        }
    }
}

pub(crate) fn project_value(value: &Value, paths: &[Vec<String>]) -> Value {
    if let Value::Array(items) = value {
        return Value::Array(
            items
                .iter()
                .map(|item| project_value(item, paths))
                .collect(),
        );
    }
    let mut out = Value::Object(Map::new());
    for path in paths {
        if let Some(piece) = project_one(value, path) {
            merge_projected(&mut out, piece);
        }
    }
    out
}

fn write_json<W: Write, T: Serialize + ?Sized>(writer: &mut W, value: &T) -> anyhow::Result<()> {
    let compact = serde_json::to_vec(value)?;
    for record in jsonl_records(&compact) {
        writer.write_all(record)?;
        writeln!(writer)?;
    }
    Ok(())
}

fn jsonl_records(compact: &[u8]) -> Vec<&[u8]> {
    let Some(inner) = compact
        .strip_prefix(b"[")
        .and_then(|rest| rest.strip_suffix(b"]"))
    else {
        return vec![compact];
    };
    let mut records = Vec::new();
    if inner.is_empty() {
        return records;
    }
    let (mut depth, mut in_string, mut escaped, mut start) = (0usize, false, false, 0);
    for (i, &byte) in inner.iter().enumerate() {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                records.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    records.push(&inner[start..]);
    records
}

// ============================================================================
// Errors, Certificates & Pagination Footers
// ============================================================================

/// Render a failure on stderr and return its [`ErrorReport`].
pub fn output_error(
    err: &anyhow::Error,
    format: crate::errors::ErrorFormat,
    known_project_keys: &[String],
    use_system_certs: bool,
) -> crate::errors::ErrorReport {
    let report = crate::errors::describe_with_context(err, known_project_keys, use_system_certs);
    eprintln!("{}", crate::errors::render(&report, format));
    report
}

/// Advice when TLS certificate validation failed (`UnknownIssuer`).
pub fn untrusted_certificate_tip(error: &str, use_system_certs: bool) -> Option<String> {
    if !error.contains("UnknownIssuer") {
        return None;
    }
    let mut tip = String::from(
        "The server's certificate is not issued by a certificate authority track trusts. \
         If a proxy inspects your HTTPS traffic, set SSL_CERT_FILE to its CA certificate \
         (PEM), or run `track config set system_certs true` to also trust your operating \
         system's certificates.",
    );
    for err in crate::adapters::tls::load_errors(use_system_certs) {
        tip.push_str(&format!("\nCould not load certificates: {err}"));
    }
    Some(tip)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageTotal {
    Live(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetched {
    Page,
    All,
    Capped { cap: usize },
}

impl Fetched {
    pub fn from_all<T>(all: Option<&Capped<T>>) -> Self {
        match all {
            None => Self::Page,
            Some(result) if result.capped => Self::Capped {
                cap: result.items.len(),
            },
            Some(_) => Self::All,
        }
    }
}

fn next_page_skip(shown: usize, limit: usize, skip: usize, fetched: Fetched) -> Option<usize> {
    (fetched == Fetched::Page && shown > 0 && shown >= limit).then_some(skip + shown)
}

fn capped_remedy(query: bool) -> &'static str {
    if query {
        "narrow the query or raise"
    } else {
        "raise"
    }
}

fn text_capped_footer(shown: usize, cap: usize, query: bool) -> String {
    format!(
        "# {shown} shown, cut at TRACK_MAX_RESULTS={cap}; more exist: {} TRACK_MAX_RESULTS",
        capped_remedy(query)
    )
}

fn text_page_footer(
    shown: usize,
    next_skip: Option<usize>,
    next_cursor: Option<&str>,
    total: Option<&PageTotal>,
    fetched: Fetched,
) -> String {
    if let Fetched::Capped { cap } = fetched {
        return text_capped_footer(shown, cap, true);
    }
    if next_cursor.is_none() && next_skip.is_none() {
        return format!("# {shown} shown, complete");
    }
    let of_total = match total {
        Some(PageTotal::Live(total)) => format!(" of {total}"),
        None => String::new(),
    };
    if let Some(cursor) = next_cursor {
        format!(
            "# {shown} shown{of_total}; more may exist: --cursor {cursor}, or --all for everything"
        )
    } else {
        let next_skip = next_skip.unwrap_or(shown);
        format!(
            "# {shown} shown{of_total}; more may exist: --skip {next_skip}, or --all for everything"
        )
    }
}

// ============================================================================
// Compact Text Helpers & Bounded Lists
// ============================================================================

pub const MAX_VALUE_CHARS: usize = 60;

/// Sanitize arbitrary tracker text onto one safe line with a character cap.
pub fn clean(value: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(value.len());
    let mut last_was_space = true;
    for ch in value.chars() {
        let ch = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if ch == ' ' {
            if !last_was_space {
                cleaned.push(' ');
            }
            last_was_space = true;
        } else {
            cleaned.push(ch);
            last_was_space = false;
        }
    }
    let cleaned = cleaned.trim_end();
    if cleaned.chars().count() <= max_chars {
        return cleaned.to_string();
    }
    let mut cut: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Strip control characters and collapse tabs/newlines to single spaces for
/// single-line TSV rows and metadata values without truncating.
pub fn clean_inline(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut pending_space = false;
    for ch in value.chars() {
        if matches!(ch, '\t' | '\r' | '\n' | ' ') {
            if !out.is_empty() {
                pending_space = true;
            }
        } else if ch.is_control() {
            // Drop NUL, ESC, and other C0/C1 control characters.
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// Prefix every non-empty line in `text` with `prefix` (leaving empty lines empty
/// so there is never trailing whitespace).
fn indent_block(text: &str, prefix: &str) -> String {
    text.lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{prefix}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A list bounded to a display budget, explicitly counting hidden entries.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CappedList {
    pub shown: Vec<String>,
    pub more: usize,
}

impl CappedList {
    pub fn new<I: IntoIterator<Item = String>>(items: I, max: usize) -> Self {
        let mut shown = Vec::new();
        let mut more = 0;
        for item in items {
            if shown.len() < max {
                shown.push(item);
            } else {
                more += 1;
            }
        }
        Self { shown, more }
    }

    pub fn render(&self, hint: &str) -> String {
        let mut line = self
            .shown
            .iter()
            .map(|item| clean(item, MAX_VALUE_CHARS))
            .collect::<Vec<_>>()
            .join(", ");
        if self.more > 0 {
            line.push_str(&format!(", … +{} more ({hint})", self.more));
        }
        line
    }
}

// ============================================================================
// Unified Compact Text `Displayable` Grammar for v3.0 Domain Models
// ============================================================================

pub trait Displayable {
    fn display(&self) -> String;

    fn display_row(&self) -> String {
        self.display()
    }

    fn list_header() -> Option<&'static str>
    where
        Self: Sized,
    {
        None
    }
}

/// Header of `v3.0` `-o text` work item list tables.
pub const ITEM_HEADER: &str = "# key\tstage\tstatus\tpriority\tassignee\ttitle";

/// One work item TSV row for `-o text` tables.
pub fn item_row(item: &WorkItem) -> String {
    let priority = item
        .priority
        .as_ref()
        .map_or_else(|| "-".to_string(), |p| clean_inline(&p.name));
    let assignees = if item.assignees.is_empty() {
        "-".to_string()
    } else {
        item.assignees
            .iter()
            .map(|a| clean_inline(&a.handle))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        clean_inline(&item.key),
        item.status.stage.as_str(),
        clean_inline(&item.status.name),
        priority,
        assignees,
        clean_inline(&item.title)
    )
}

/// Compact one-line write acknowledgement for `-o text`.
pub fn item_ack(verb: &str, item: &WorkItem) -> String {
    let mut parts = vec![
        format!(
            "{verb} {}  {}",
            clean_inline(&item.key),
            clean_inline(&item.title)
        ),
        format!(
            "status: {} [{}]",
            clean_inline(&item.status.name),
            item.status.stage.as_str()
        ),
    ];
    if let Some(p) = &item.priority {
        parts.push(format!("priority: {}", clean_inline(&p.name)));
    }
    if let Some(kind) = &item.kind {
        parts.push(format!("kind: {}", clean_inline(kind)));
    }
    if !item.assignees.is_empty() {
        let handles: Vec<String> = item
            .assignees
            .iter()
            .map(|a| clean_inline(&a.handle))
            .collect();
        parts.push(format!("assignees: {}", handles.join(", ")));
    }
    if let Some(ms) = &item.milestone {
        parts.push(format!("milestone: {}", clean_inline(ms)));
    }
    for (k, v) in &item.attributes {
        if let Some(text) = v.display_text() {
            parts.push(format!("{}: {}", clean_inline(k), clean_inline(&text)));
        }
    }
    parts.join(" | ")
}

impl Displayable for WorkItem {
    fn display(&self) -> String {
        let mut output = format!("{}  {}", clean_inline(&self.key), clean_inline(&self.title));

        let mut core = vec![format!(
            "status: {} [{}]",
            clean_inline(&self.status.name),
            self.status.stage.as_str()
        )];
        if let Some(p) = &self.priority {
            core.push(format!(
                "priority: {} [{}]",
                clean_inline(&p.name),
                p.level.as_str()
            ));
        }
        if let Some(kind) = &self.kind {
            core.push(format!("kind: {}", clean_inline(kind)));
        }
        if !self.assignees.is_empty() {
            let handles: Vec<String> = self
                .assignees
                .iter()
                .map(|a| clean_inline(&a.handle))
                .collect();
            core.push(format!("assignees: {}", handles.join(", ")));
        }
        if let Some(ms) = &self.milestone {
            core.push(format!("milestone: {}", clean_inline(ms)));
        }
        if let Some(parent) = &self.parent_key {
            core.push(format!("parent: {}", clean_inline(parent)));
        }
        output.push('\n');
        output.push_str(&core.join(" | "));

        let fields: Vec<String> = self
            .attributes
            .iter()
            .filter_map(|(k, v)| {
                v.display_text()
                    .map(|t| format!("{}={}", clean_inline(k), clean_inline(&t)))
            })
            .collect();
        if !fields.is_empty() {
            output.push_str("\nfields: ");
            output.push_str(&fields.join(" | "));
        }

        let mut meta = vec![format!("project: {}", clean_inline(&self.project.key))];
        if !self.labels.is_empty() {
            let names: Vec<String> = self.labels.iter().map(|l| clean_inline(&l.name)).collect();
            meta.push(format!("labels: {}", names.join(", ")));
        }
        meta.push(format!("created: {}", self.created_at.format("%Y-%m-%d")));
        meta.push(format!("updated: {}", self.updated_at.format("%Y-%m-%d")));
        if let Some(resolved) = &self.resolved_at {
            meta.push(format!("resolved: {}", resolved.format("%Y-%m-%d")));
        }
        output.push_str("\nmeta: ");
        output.push_str(&meta.join(" | "));

        if let Some(body) = self.body.as_deref().map(str::trim_end)
            && !body.trim().is_empty()
        {
            if self.body_lossy {
                output.push_str(
                    "\nbody (lossy markdown projection; prefer --append-body on update):\n",
                );
            } else {
                output.push_str("\nbody:\n");
            }
            output.push_str(&indent_block(body, "  "));
        }

        output
    }

    fn display_row(&self) -> String {
        item_row(self)
    }

    fn list_header() -> Option<&'static str> {
        Some(ITEM_HEADER)
    }
}

/// Format a work item detail block with optional relations, subtasks, comments,
/// history, and include warnings (shared by `issue get --full` and `issue inspect`).
pub fn format_work_item_detail(
    item: &WorkItem,
    relations: Option<&[Relation]>,
    subtasks: Option<&[Relation]>,
    comments: Option<&[Comment]>,
    history: Option<&[HistoryEvent]>,
    warnings: &[IncludeWarning],
) -> String {
    let mut out = item.display();

    if let Some(rels) = relations
        && !rels.is_empty()
    {
        out.push_str(&format!("\nrelations ({}):", rels.len()));
        for r in rels {
            let title_part = r
                .target_title
                .as_deref()
                .map(clean_inline)
                .filter(|t| !t.is_empty())
                .map(|t| format!("  {t}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "\n  [{}] {} -> {}{title_part}",
                clean_inline(&r.id),
                r.kind,
                clean_inline(&r.target_key)
            ));
        }
    }

    if let Some(subs) = subtasks
        && !subs.is_empty()
    {
        let keys = subs
            .iter()
            .map(|s| clean_inline(&s.target_key))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\nsubtasks ({}): {keys}", subs.len()));
    }

    if let Some(cs) = comments
        && !cs.is_empty()
    {
        out.push_str(&format!("\ncomments ({}):", cs.len()));
        for c in cs {
            let author = c
                .author
                .as_ref()
                .map(|a| clean_inline(&a.handle))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let date = c
                .created_at
                .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "unknown date".to_string());
            let body = c.body.trim_end();
            if body.is_empty() {
                out.push_str(&format!("\n  [{date}] {author}:"));
            } else {
                out.push_str(&format!(
                    "\n  [{date}] {author}:\n{}",
                    indent_block(body, "    ")
                ));
            }
        }
    }

    if let Some(hs) = history
        && !hs.is_empty()
    {
        out.push_str(&format!("\nhistory ({}):", hs.len()));
        for h in hs {
            out.push_str(&format!("\n  {}", h.display_row()));
        }
    }

    for w in warnings {
        out.push_str(&format!(
            "\nwarning ({}): {}",
            w.include,
            clean_inline(&w.message)
        ));
    }

    out
}

impl Displayable for crate::app::WorkItemView {
    fn display(&self) -> String {
        format_work_item_detail(
            &self.item,
            self.relations.as_deref(),
            None,
            self.comments.as_ref().map(|c| c.items.as_slice()),
            None,
            &self.warnings,
        )
    }
}

impl Displayable for Project {
    fn display(&self) -> String {
        match self
            .description
            .as_deref()
            .map(|d| clean(d, 120))
            .filter(|d| !d.is_empty())
        {
            Some(desc) => format!(
                "{}  {} | {desc}",
                clean_inline(&self.key),
                clean_inline(&self.name)
            ),
            None => format!("{}  {}", clean_inline(&self.key), clean_inline(&self.name)),
        }
    }

    fn display_row(&self) -> String {
        let desc = self
            .description
            .as_deref()
            .map(|d| clean(d, 120))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "-".to_string());
        format!(
            "{}\t{}\t{desc}",
            clean_inline(&self.key),
            clean_inline(&self.name)
        )
    }

    fn list_header() -> Option<&'static str> {
        Some("# key\tname\tdescription")
    }
}

impl Displayable for FieldSchemaDef {
    fn display(&self) -> String {
        let mut kind = format!("{:?}", self.value_type).to_lowercase();
        if self.required_on_create {
            kind.push_str(", required");
        }
        if self.allowed_values.is_empty() {
            format!("{} ({kind})", clean_inline(&self.name))
        } else {
            let vals: Vec<String> = self
                .allowed_values
                .iter()
                .map(|v| clean_inline(v))
                .collect();
            format!("{} ({kind}): {}", clean_inline(&self.name), vals.join(", "))
        }
    }

    fn display_row(&self) -> String {
        let type_lower = format!("{:?}", self.value_type).to_lowercase();
        let req = if self.required_on_create { "yes" } else { "no" };
        let vals = if self.allowed_values.is_empty() {
            "-".to_string()
        } else {
            self.allowed_values
                .iter()
                .map(|v| clean_inline(v))
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!("{}\t{type_lower}\t{req}\t{vals}", clean_inline(&self.name))
    }

    fn list_header() -> Option<&'static str> {
        Some("# field\ttype\trequired\tvalues")
    }
}

impl Displayable for LabelRef {
    fn display(&self) -> String {
        let mut parts = vec![clean_inline(&self.name)];
        if let Some(n) = self.issues_count {
            parts.push(format!("issues: {n}"));
        }
        if let Some(c) = self
            .color
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("color: {c}"));
        }
        if let Some(d) = self
            .description
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
        {
            parts.push(d);
        }
        parts.join(" | ")
    }

    fn display_row(&self) -> String {
        let color = self
            .color
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        let desc = self
            .description
            .as_deref()
            .map(|d| clean(d, 120))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        let desc = match self.issues_count {
            Some(n) if desc == "-" => format!("{n} issues"),
            Some(n) => format!("{desc} ({n} issues)"),
            None => desc,
        };
        format!("{}\t{color}\t{desc}", clean_inline(&self.name))
    }

    fn list_header() -> Option<&'static str> {
        Some("# name\tcolor\tdescription")
    }
}

fn doc_meta(doc: &Document) -> Vec<String> {
    let mut meta = vec![format!("project: {}", clean_inline(&doc.project.key))];
    if let Some(parent) = &doc.parent {
        meta.push(format!("parent: {}", clean_inline(&parent.key)));
    }
    if doc.has_children {
        meta.push("has children".to_string());
    }
    if !doc.labels.is_empty() {
        let names: Vec<String> = doc.labels.iter().map(|l| clean_inline(&l.name)).collect();
        meta.push(format!("labels: {}", names.join(", ")));
    }
    meta.push(format!("created: {}", doc.created_at.format("%Y-%m-%d")));
    meta.push(format!("updated: {}", doc.updated_at.format("%Y-%m-%d")));
    meta
}

impl Displayable for Document {
    fn display(&self) -> String {
        let mut output = format!(
            "{}  {}\nmeta: {}",
            clean_inline(&self.key),
            clean_inline(&self.title),
            doc_meta(self).join(" | ")
        );
        if let Some(body) = self.body.as_deref().map(str::trim_end)
            && !body.trim().is_empty()
        {
            if self.body_lossy {
                output.push_str(
                    "\nbody (lossy markdown projection; prefer --append-body on update):\n",
                );
            } else {
                output.push_str("\nbody:\n");
            }
            output.push_str(&indent_block(body, "  "));
        }
        output
    }

    fn display_row(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}",
            clean_inline(&self.key),
            clean_inline(&self.project.key),
            self.updated_at.format("%Y-%m-%d"),
            clean_inline(&self.title)
        )
    }

    fn list_header() -> Option<&'static str> {
        Some("# key\tproject\tupdated\ttitle")
    }
}

fn format_attachment_size(size: i64) -> String {
    const KB: i64 = 1024;
    const MB: i64 = 1024 * KB;
    if size > MB {
        format!("{:.1} MB", size as f64 / MB as f64)
    } else if size > KB {
        format!("{:.1} KB", size as f64 / KB as f64)
    } else {
        format!("{size} bytes")
    }
}

impl Displayable for Attachment {
    fn display(&self) -> String {
        let mut parts = vec![clean_inline(&self.name), format_attachment_size(self.size)];
        if let Some(mime) = self
            .mime_type
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
        {
            parts.push(mime);
        }
        if let Some(comment_id) = self
            .comment_id
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("comment: {comment_id}"));
        }
        if let Some(url) = self
            .url
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
        {
            parts.push(url);
        }
        parts.join(" | ")
    }

    fn display_row(&self) -> String {
        let mime = self
            .mime_type
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        let url = self
            .url
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        format!(
            "{}\t{}\t{mime}\t{url}",
            clean_inline(&self.name),
            format_attachment_size(self.size)
        )
    }

    fn list_header() -> Option<&'static str> {
        Some("# name\tsize\tmime\turl")
    }
}

impl Displayable for Comment {
    fn display(&self) -> String {
        let author = self
            .author
            .as_ref()
            .map(|a| clean_inline(&a.handle))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let date = self
            .created_at
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "unknown date".to_string());
        let body = self.body.trim_end();
        if body.is_empty() {
            format!("[{date}] {author}:")
        } else {
            format!("[{date}] {author}:\n{}", indent_block(body, "  "))
        }
    }
}

impl Displayable for HistoryEvent {
    fn display(&self) -> String {
        self.display_row()
    }

    fn display_row(&self) -> String {
        let author = self
            .author
            .as_ref()
            .map(|a| clean_inline(&a.handle))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let date = self.at.format("%Y-%m-%d %H:%M").to_string();
        let from = self
            .from
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        let to = self
            .to
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        format!(
            "{date}\t{author}\t{}\t{from} -> {to}",
            clean_inline(&self.field)
        )
    }

    fn list_header() -> Option<&'static str> {
        Some("# at\tauthor\tfield\tchange")
    }
}

impl Displayable for CustomFieldDefinition {
    fn display(&self) -> String {
        format!(
            "{}  {} | type: {}",
            clean_inline(&self.id),
            clean_inline(&self.name),
            clean_inline(&self.field_type)
        )
    }

    fn display_row(&self) -> String {
        format!(
            "{}\t{}\t{}",
            clean_inline(&self.id),
            clean_inline(&self.name),
            clean_inline(&self.field_type)
        )
    }

    fn list_header() -> Option<&'static str> {
        Some("# id\tname\ttype")
    }
}

impl Displayable for BundleDefinition {
    fn display(&self) -> String {
        let values_str = if self.values.is_empty() {
            "-".to_string()
        } else {
            self.values
                .iter()
                .map(|v| clean_inline(&v.name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "{}  {} [{}] | values: {values_str}",
            clean_inline(&self.id),
            clean_inline(&self.name),
            clean_inline(&self.bundle_type)
        )
    }

    fn display_row(&self) -> String {
        let values_or_dash = if self.values.is_empty() {
            "-".to_string()
        } else {
            self.values
                .iter()
                .map(|v| clean_inline(&v.name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "{}\t{}\t{}\t{values_or_dash}",
            clean_inline(&self.id),
            clean_inline(&self.name),
            clean_inline(&self.bundle_type)
        )
    }

    fn list_header() -> Option<&'static str> {
        Some("# id\tname\ttype\tvalues")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        ActorRef, AttributeValue, Priority, PriorityLevel, ProjectRef, RelationKind, StageCategory,
        WorkflowStatus,
    };
    use chrono::{TimeZone, Utc};
    use std::collections::BTreeMap;

    fn sample_work_item() -> WorkItem {
        let ts = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        let mut attributes = BTreeMap::new();
        attributes.insert(
            "Components".to_string(),
            AttributeValue::MultiEnum(vec!["TLS".into(), "Auth".into()]),
        );
        attributes.insert("Story Points".to_string(), AttributeValue::int(3));

        WorkItem {
            id: "10234".into(),
            key: "PROJ-123".into(),
            project: ProjectRef {
                id: "0-1".into(),
                key: "PROJ".into(),
                name: Some("Core Engine".into()),
            },
            kind: Some("Bug".into()),
            milestone: Some("v3.0".into()),
            title: "Fix login timeout".into(),
            body: Some("Reproduces when SSL_CERT_FILE is set.\n\nSecond paragraph.".into()),
            body_lossy: false,
            status: WorkflowStatus {
                name: "In Progress".into(),
                stage: StageCategory::InProgress,
            },
            priority: None,
            assignees: vec![
                ActorRef {
                    id: Some("u-1".into()),
                    handle: "jdoe".into(),
                    name: Some("Jane Doe".into()),
                },
                ActorRef {
                    id: Some("u-2".into()),
                    handle: "bob".into(),
                    name: None,
                },
            ],
            labels: vec![LabelRef {
                issues_count: None,
                id: Some("l-1".into()),
                name: "networking".into(),
                color: Some("#d73a4a".into()),
                description: None,
            }],
            parent_key: Some("PROJ-100".into()),
            attributes,
            url: Some("https://tracker.example.com/issue/PROJ-123".into()),
            version: Some("v1".into()),
            created_at: ts,
            updated_at: ts,
            resolved_at: None,
        }
    }

    #[test]
    fn select_fixes_array_miss_nullable_priority_and_case_insensitive_attributes() {
        let item = sample_work_item();
        let val = serde_json::to_value(&item).unwrap();

        // 1. Non-empty array + bogus child key must NOT match (SelectNoMatch)
        let (_, matched) = select_from(val.clone(), &parse_select_paths("assignees.typo"));
        assert!(!matched, "bogus array child key should not match");

        // Valid array child key matches cleanly
        let (projected, matched) =
            select_from(val.clone(), &parse_select_paths("assignees.handle"));
        assert!(matched);
        assert_eq!(
            projected,
            serde_json::json!({"assignees": [{"handle": "jdoe"}, {"handle": "bob"}]})
        );

        // 2. Selecting priority.name when priority is null projects {"priority": null}
        let (projected, matched) =
            select_from(val.clone(), &parse_select_paths("key,priority.name"));
        assert!(matched);
        assert_eq!(
            projected,
            serde_json::json!({"key": "PROJ-123", "priority": null})
        );

        // 3. Case-insensitive attributes lookup emits canonical key
        let (projected, matched) = select_from(
            val,
            &parse_select_paths(
                r#"key,attributes.components.value,attributes."story points".value"#,
            ),
        );
        assert!(matched);
        assert_eq!(
            projected,
            serde_json::json!({
                "key": "PROJ-123",
                "attributes": {
                    "Components": { "value": ["TLS", "Auth"] },
                    "Story Points": { "value": 3 }
                }
            })
        );
    }

    #[test]
    fn compact_text_grammar_renders_fields_meta_indented_body_and_detail_sections() {
        let mut item = sample_work_item();
        item.priority = Some(Priority {
            name: "Major".into(),
            level: PriorityLevel::High,
        });
        item.body_lossy = true;

        assert_eq!(
            item_row(&item),
            "PROJ-123\tin_progress\tIn Progress\tMajor\tjdoe,bob\tFix login timeout"
        );

        let detail = item.display();
        assert!(!detail.contains('\x1b'));
        assert!(detail.contains("PROJ-123  Fix login timeout"));
        assert!(detail.contains("status: In Progress [in_progress] | priority: Major [high]"));
        assert!(detail.contains("\nfields: Components=TLS, Auth | Story Points=3\n"));
        assert!(detail.contains(
            "\nmeta: project: PROJ | labels: networking | created: 2026-05-01 | updated: 2026-05-01\n"
        ));
        assert!(detail.contains(
            "body (lossy markdown projection; prefer --append-body on update):\n  Reproduces when SSL_CERT_FILE is set.\n\n  Second paragraph."
        ));

        let ack = item_ack("updated", &item);
        assert!(ack.starts_with(
            "updated PROJ-123  Fix login timeout | status: In Progress [in_progress]"
        ));

        let ts = Utc.with_ymd_and_hms(2026, 5, 2, 9, 30, 0).unwrap();
        let rel = Relation {
            id: "rel-1".into(),
            kind: RelationKind::Blocks,
            direction: None,
            target_key: "PROJ-124".into(),
            target_id: None,
            target_title: Some("Follow-up".into()),
            native_type: None,
        };
        let sub = Relation {
            id: "sub-1".into(),
            kind: RelationKind::ParentOf,
            direction: None,
            target_key: "PROJ-125".into(),
            target_id: None,
            target_title: None,
            native_type: None,
        };
        let comment = Comment {
            id: "c-1".into(),
            author: Some(ActorRef {
                id: None,
                handle: "jdoe".into(),
                name: None,
            }),
            body: "Line one\n\nLine two".into(),
            created_at: Some(ts),
        };
        let hist = HistoryEvent {
            at: ts,
            author: Some(ActorRef {
                id: None,
                handle: "bob".into(),
                name: None,
            }),
            field: "status".into(),
            from: Some("Open".into()),
            to: Some("In Progress".into()),
        };
        let warn = IncludeWarning {
            include: "history",
            message: "partial".into(),
        };
        let full = format_work_item_detail(
            &item,
            Some(&[rel]),
            Some(&[sub]),
            Some(&[comment]),
            Some(&[hist]),
            &[warn],
        );
        assert!(full.contains("\nrelations (1):\n  [rel-1] blocks -> PROJ-124  Follow-up"));
        assert!(full.contains("\nsubtasks (1): PROJ-125"));
        assert!(
            full.contains(
                "\ncomments (1):\n  [2026-05-02 09:30] jdoe:\n    Line one\n\n    Line two"
            )
        );
        assert!(
            full.contains("\nhistory (1):\n  2026-05-02 09:30\tbob\tstatus\tOpen -> In Progress")
        );
        assert!(full.contains("\nwarning (history): partial"));
    }

    #[test]
    fn presenter_write_json_value_supports_jsonl_empty_arrays_and_select_no_match() {
        let opts = OutputOpts::new(
            RenderMode::Jsonl,
            Some(Selection {
                paths: parse_select_paths("key,title"),
                must_match: true,
            }),
        );
        let presenter = Presenter::new(&opts);
        let items = vec![sample_work_item()];
        let mut buf = Vec::new();
        presenter.write_json_value(&mut buf, &items).unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "{\"key\":\"PROJ-123\",\"title\":\"Fix login timeout\"}\n"
        );

        // Empty top-level array emits 0 lines in JSONL mode
        let plain_jsonl = OutputOpts::new(RenderMode::Jsonl, None);
        let mut empty_buf = Vec::new();
        let empty: Vec<WorkItem> = Vec::new();
        Presenter::new(&plain_jsonl)
            .write_json_value(&mut empty_buf, &empty)
            .unwrap();
        assert!(empty_buf.is_empty());

        let bad_opts = OutputOpts::new(
            RenderMode::Jsonl,
            Some(Selection {
                paths: parse_select_paths("nonexistent"),
                must_match: true,
            }),
        );
        let err = Presenter::new(&bad_opts)
            .write_json_value(&mut Vec::new(), &items[0])
            .unwrap_err();
        assert_eq!(crate::errors::code_of(&err), "select_no_match");
    }

    #[test]
    fn select_rejects_empty_array_child_path_and_allows_nullable_context_fields() {
        let doc = serde_json::json!({
            "labels": [],
            "current_user": null,
            "snapshot": null
        });
        assert!(!select_from(doc.clone(), &parse_select_paths("labels.name")).1);
        let (whole_arr, matched) = select_from(doc.clone(), &parse_select_paths("labels"));
        assert!(matched);
        assert_eq!(whole_arr, serde_json::json!({"labels": []}));

        let (nulls, matched) = select_from(
            doc,
            &parse_select_paths("current_user.handle,snapshot.backend"),
        );
        assert!(matched);
        assert_eq!(
            nulls,
            serde_json::json!({"current_user": null, "snapshot": null})
        );
    }

    #[test]
    fn clean_inline_strips_controls_and_collapses_tabs_and_newlines() {
        assert_eq!(clean_inline("Fix\tlogin\r\nbug\x1b!\0"), "Fix login bug!");
        assert_eq!(clean_inline("  spaced   out  "), "spaced out");
        let long = "a".repeat(200);
        assert_eq!(clean_inline(&long).len(), 200);
    }
}
