//! Stateless `v3.0` output presenter (`-o text | agent | json | jsonl` + `--select`).
//!
//! Zero process-global flags: callers pass an immutable [`OutputOpts`] into
//! [`Presenter`], which buffers stdout through a single `BufWriter<StdoutLock>`
//! per render call.

use std::io::{BufWriter, IsTerminal, Write};

use colored::Colorize;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::domain::{
    Attachment, BundleDefinition, Capped, Comment, CustomFieldDefinition, Document, FieldSchemaDef,
    HistoryEvent, LabelRef, PriorityLevel, Project, WorkItem, unicode_eq_ignore_case,
};

/// Environment variable selecting default output format when `-o` is omitted.
pub const OUTPUT_ENV: &str = "TRACK_OUTPUT";
/// Value installed by coding-agent hooks (`-o agent`).
pub const OUTPUT_ENV_VALUE: &str = "agent";

/// Rendering mode selected from `-o` / `TRACK_OUTPUT` (defaults to [`RenderMode::Agent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderMode {
    #[default]
    Agent,
    Text,
    Json,
    Jsonl,
}

impl RenderMode {
    pub const fn is_json(self) -> bool {
        matches!(self, Self::Json | Self::Jsonl)
    }

    pub const fn is_jsonl(self) -> bool {
        matches!(self, Self::Jsonl)
    }

    pub const fn is_agent(self) -> bool {
        matches!(self, Self::Agent)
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

/// Immutable output configuration constructed once in `bin/track.rs`.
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
}

impl<'a> Presenter<'a> {
    pub const fn new(opts: &'a OutputOpts) -> Self {
        Self { opts }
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

    pub const fn is_agent(&self) -> bool {
        self.opts.mode.is_agent()
    }

    /// Write `value` as pretty JSON or compact JSONL, applying `--select` when set.
    pub fn render_json<T: Serialize + ?Sized>(&self, value: &T) -> anyhow::Result<()> {
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        self.write_json_value(&mut writer, value)?;
        writer.flush()?;
        Ok(())
    }

    /// Serialize `value` into a writer with `--select` and JSON/JSONL formatting.
    pub fn write_json_value<W: Write, T: Serialize + ?Sized>(
        &self,
        writer: &mut W,
        value: &T,
    ) -> anyhow::Result<()> {
        let jsonl = self.opts.mode.is_jsonl();
        let Some(selection) = &self.opts.selection else {
            return write_json(writer, value, jsonl);
        };
        let (projected, matched) = select_from(serde_json::to_value(value)?, &selection.paths);
        if matched {
            return write_json(writer, &projected, jsonl);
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
        write_json(writer, value, jsonl)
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

    /// Render one JSONL line for streaming commands (`issue inspect --jsonl`),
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

    /// Render a single domain item in Text, Agent, JSON, or JSONL mode.
    pub fn render_item<T: Serialize + Displayable>(&self, item: &T) -> anyhow::Result<()> {
        match self.opts.mode {
            RenderMode::Json | RenderMode::Jsonl => self.render_json(item),
            RenderMode::Agent => self.render_text(&item.display_agent()),
            RenderMode::Text => self.render_text(&item.display()),
        }
    }

    /// Render a list of domain items through a single buffered `StdoutLock`.
    pub fn render_list<T: Serialize + Displayable>(&self, items: &[T]) -> anyhow::Result<()> {
        match self.opts.mode {
            RenderMode::Json | RenderMode::Jsonl => self.render_json(items),
            RenderMode::Agent => {
                let stdout = std::io::stdout();
                let mut writer = BufWriter::new(stdout.lock());
                if let Some(header) = T::agent_list_header().filter(|_| !items.is_empty()) {
                    writeln!(writer, "{header}")?;
                }
                for item in items {
                    writeln!(writer, "{}", item.display_agent_row())?;
                }
                writer.flush()?;
                Ok(())
            }
            RenderMode::Text => {
                let stdout = std::io::stdout();
                let mut writer = BufWriter::new(stdout.lock());
                for item in items {
                    writeln!(writer, "{}", item.display())?;
                    writeln!(writer)?;
                }
                writer.flush()?;
                Ok(())
            }
        }
    }

    /// Write plain text + trailing newline via a buffered `StdoutLock`.
    pub fn render_text(&self, text: &str) -> anyhow::Result<()> {
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        writeln!(writer, "{}", text.trim_end_matches('\n'))?;
        writer.flush()?;
        Ok(())
    }

    /// Write warnings to stderr so stdout remains clean/parseable.
    pub fn warn(&self, warnings: &[String]) {
        for warning in warnings {
            eprintln!("{} {}", "⚠ Warning:".yellow().bold(), warning);
        }
    }

    /// Write a progress note to stderr if in human Text mode on a TTY.
    pub fn progress(&self, message: &str) {
        if self.opts.mode == RenderMode::Text && std::io::stdout().is_terminal() {
            eprintln!("{} {}", "→".cyan().bold(), message);
        }
    }

    /// Render pagination/completeness footer (stdout in `-o agent`, stderr otherwise).
    pub fn render_page_hint(
        &self,
        shown: usize,
        limit: usize,
        skip: usize,
        next_cursor: Option<&str>,
        total: Option<PageTotal>,
        fetched: Fetched,
    ) {
        let next_skip = next_page_skip(shown, limit, skip, fetched);
        if self.is_agent() {
            let line = agent_page_footer(shown, next_skip, next_cursor, total.as_ref(), fetched);
            let _ = self.render_text(&line);
        } else if let Fetched::Capped { cap } = fetched {
            eprintln!("{}", capped_hint(shown, cap, true));
        } else if next_cursor.is_some() || next_skip.is_some() {
            eprintln!(
                "{}",
                page_hint(shown, skip, next_skip, next_cursor, total.as_ref())
            );
        }
    }

    /// Render `--all` cap notice for non-query lists (comments, etc.).
    pub fn render_cap_notice(&self, shown: usize, fetched: Fetched) {
        let Fetched::Capped { cap } = fetched else {
            return;
        };
        if self.is_agent() {
            let _ = self.render_text(&agent_capped_footer(shown, cap, false));
        } else {
            eprintln!("{}", capped_hint(shown, cap, false));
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

fn write_json<W: Write, T: Serialize + ?Sized>(
    writer: &mut W,
    value: &T,
    jsonl: bool,
) -> anyhow::Result<()> {
    if !jsonl {
        serde_json::to_writer_pretty(&mut *writer, value)?;
        writeln!(writer)?;
        return Ok(());
    }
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
// Errors, Certificates & Pagination Hints
// ============================================================================

/// Render a failure on stderr and return its [`ErrorReport`].
pub fn output_error(
    err: &anyhow::Error,
    format: crate::errors::ErrorFormat,
    known_project_keys: &[String],
    use_system_certs: bool,
) -> crate::errors::ErrorReport {
    let report = crate::errors::describe_with_context(err, known_project_keys, use_system_certs);
    eprintln!("{}", crate::errors::render(&report, format, true));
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

fn page_hint(
    shown: usize,
    skip: usize,
    next_skip: Option<usize>,
    next_cursor: Option<&str>,
    total: Option<&PageTotal>,
) -> String {
    let total_part = match total {
        Some(PageTotal::Live(total)) => {
            let reached = next_skip.unwrap_or(skip + shown);
            format!(" ({reached} of {total} total)")
        }
        None => String::new(),
    };
    let how = if let Some(cursor) = next_cursor {
        let cursor_flag = format!("--cursor {cursor}").cyan();
        if skip == 0 {
            format!("use {} or {cursor_flag} for next page", "--all".cyan())
        } else {
            format!("use {cursor_flag} for next page")
        }
    } else if let Some(next_skip) = next_skip {
        let skip_flag = format!("--skip {next_skip}").cyan();
        if skip == 0 {
            format!("use {} or {skip_flag} for next page", "--all".cyan())
        } else {
            format!("use {skip_flag} for next page")
        }
    } else {
        format!("use {}", "--all".cyan())
    };
    format!(
        "  {} {shown} results shown{}  ·  {how}",
        "┄┄".dimmed(),
        total_part.dimmed()
    )
}

fn capped_remedy(query: bool) -> &'static str {
    if query {
        "narrow the query or raise"
    } else {
        "raise"
    }
}

pub fn capped_hint(shown: usize, cap: usize, query: bool) -> String {
    format!(
        "  {} {shown} results shown{}  ·  more exist: {} {}",
        "┄┄".dimmed(),
        format!(" (--all stopped at the {cap}-result cap)").dimmed(),
        capped_remedy(query),
        "TRACK_MAX_RESULTS".cyan()
    )
}

fn agent_capped_footer(shown: usize, cap: usize, query: bool) -> String {
    format!(
        "# {shown} shown, cut at TRACK_MAX_RESULTS={cap}; more exist: {} TRACK_MAX_RESULTS",
        capped_remedy(query)
    )
}

fn agent_page_footer(
    shown: usize,
    next_skip: Option<usize>,
    next_cursor: Option<&str>,
    total: Option<&PageTotal>,
    fetched: Fetched,
) -> String {
    if let Fetched::Capped { cap } = fetched {
        return agent_capped_footer(shown, cap, true);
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
// Compact Agent Helpers & Bounded Lists
// ============================================================================

pub const MAX_VALUE_CHARS: usize = 60;

/// Sanitize arbitrary tracker text onto one safe line for agent context.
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
// `Displayable` Implementations for v3.0 Domain Models
// ============================================================================

pub trait Displayable {
    fn display(&self) -> String;

    fn display_agent(&self) -> String {
        self.display()
    }

    fn display_agent_row(&self) -> String {
        self.display_agent()
    }

    fn agent_list_header() -> Option<&'static str>
    where
        Self: Sized,
    {
        None
    }
}

/// Strip control characters and collapse tabs/newlines to single spaces for
/// single-line agent rows and metadata values without truncating.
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

/// Header of `v3.0` `-o agent` work item list tables (`#17` §4.2).
pub const AGENT_ITEM_HEADER: &str = "# key\tstage\tstatus\tpriority\tassignee\ttitle";

/// One work item row for `-o agent` tables.
pub fn agent_item_row(item: &WorkItem) -> String {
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

/// Compact one-line write acknowledgement for `-o agent` (`#17` §4.2).
pub fn agent_item_ack(verb: &str, item: &WorkItem) -> String {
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

fn colorize_priority(priority: &crate::domain::Priority) -> String {
    match priority.level {
        PriorityLevel::Urgent => priority.name.red().bold().to_string(),
        PriorityLevel::High => priority.name.red().to_string(),
        PriorityLevel::Low | PriorityLevel::None => priority.name.dimmed().to_string(),
        PriorityLevel::Normal => priority.name.clone(),
    }
}

impl Displayable for WorkItem {
    fn display(&self) -> String {
        let status_rendered = if self.status.stage.is_terminal() {
            self.status.name.green().to_string()
        } else {
            self.status.name.clone()
        };

        let mut output = format!(
            "{} - {}\n  {}: {} [{}]\n  {}: {}\n  {}: {}\n  {}: {}",
            self.key.cyan().bold(),
            self.title.white().bold(),
            "Status".dimmed(),
            status_rendered,
            self.status.stage.as_str().dimmed(),
            "Project".dimmed(),
            self.project.key,
            "Created".dimmed(),
            self.created_at
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
                .dimmed(),
            "Updated".dimmed(),
            self.updated_at
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
                .dimmed()
        );

        if let Some(resolved) = &self.resolved_at {
            output.push_str(&format!(
                "\n  {}: {}",
                "Resolved".dimmed(),
                resolved.format("%Y-%m-%d %H:%M:%S").to_string().dimmed()
            ));
        }
        if let Some(priority) = &self.priority {
            output.push_str(&format!(
                "\n  {}: {}",
                "Priority".dimmed(),
                colorize_priority(priority)
            ));
        }
        if let Some(kind) = &self.kind {
            output.push_str(&format!("\n  {}: {}", "Kind".dimmed(), kind));
        }
        if !self.assignees.is_empty() {
            let names: Vec<&str> = self.assignees.iter().map(|a| a.handle.as_str()).collect();
            output.push_str(&format!(
                "\n  {}: {}",
                "Assignees".dimmed(),
                names.join(", ")
            ));
        }
        if let Some(milestone) = &self.milestone {
            output.push_str(&format!("\n  {}: {}", "Milestone".dimmed(), milestone));
        }
        if let Some(parent) = &self.parent_key {
            output.push_str(&format!("\n  {}: {}", "Parent".dimmed(), parent.cyan()));
        }
        if !self.labels.is_empty() {
            let label_names: Vec<String> = self
                .labels
                .iter()
                .map(|l| l.name.magenta().to_string())
                .collect();
            output.push_str(&format!(
                "\n  {}: {}",
                "Labels".dimmed(),
                label_names.join(", ")
            ));
        }
        if let Some(body) = &self.body {
            let label = if self.body_lossy {
                "Body (lossy markdown projection)"
            } else {
                "Body"
            };
            output.push_str(&format!("\n  {}: {}", label.dimmed(), body));
        }
        if !self.attributes.is_empty() {
            output.push_str(&format!("\n  {}:", "Attributes".dimmed()));
            for (name, val) in &self.attributes {
                if let Some(text) = val.display_text() {
                    output.push_str(&format!("\n    {}: {}", name.dimmed(), text));
                }
            }
        }
        output
    }

    fn display_agent(&self) -> String {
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

        let attrs: Vec<String> = self
            .attributes
            .iter()
            .filter_map(|(k, v)| {
                v.display_text()
                    .map(|t| format!("{}: {}", clean_inline(k), clean_inline(&t)))
            })
            .collect();
        if !attrs.is_empty() {
            output.push('\n');
            output.push_str(&attrs.join(" | "));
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
        output.push('\n');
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
            output.push_str(body);
        }

        output
    }

    fn display_agent_row(&self) -> String {
        agent_item_row(self)
    }

    fn agent_list_header() -> Option<&'static str> {
        Some(AGENT_ITEM_HEADER)
    }
}

fn render_work_item_view(view: &crate::app::WorkItemView, agent: bool) -> String {
    let mut out = if agent {
        view.item.display_agent()
    } else {
        view.item.display()
    };
    let clean_if_agent = |s: &str| {
        if agent {
            clean_inline(s)
        } else {
            s.to_string()
        }
    };
    if let Some(rels) = &view.relations
        && !rels.is_empty()
    {
        out.push_str("\n\nRelations:");
        for r in rels {
            let title = r
                .target_title
                .as_deref()
                .map(|t| format!(" - {}", clean_if_agent(t)))
                .unwrap_or_default();
            out.push_str(&format!(
                "\n  [{}] {} -> {}{title}",
                clean_if_agent(&r.id),
                r.kind,
                clean_if_agent(&r.target_key)
            ));
        }
    }
    if let Some(comments) = &view.comments
        && !comments.items.is_empty()
    {
        out.push_str(&format!("\n\nComments ({}):", comments.items.len()));
        for c in &comments.items {
            let rendered = if agent {
                c.display_agent()
            } else {
                c.display()
            };
            out.push_str(&format!("\n  {rendered}"));
        }
    }
    let label = if agent { "warning" } else { "Warning" };
    for w in &view.warnings {
        out.push_str(&format!(
            "\n{label} ({}): {}",
            w.include,
            clean_if_agent(&w.message)
        ));
    }
    out
}

impl Displayable for crate::app::WorkItemView {
    fn display(&self) -> String {
        render_work_item_view(self, false)
    }

    fn display_agent(&self) -> String {
        render_work_item_view(self, true)
    }
}

impl Displayable for Project {
    fn display(&self) -> String {
        let mut output = format!(
            "{} ({}) - {}",
            self.key.cyan().bold(),
            self.id.dimmed(),
            self.name.white().bold()
        );
        if let Some(desc) = &self.description {
            output.push_str(&format!("\n  {}: {}", "Description".dimmed(), desc));
        }
        output
    }

    fn display_agent(&self) -> String {
        match &self.description {
            Some(desc) if !desc.trim().is_empty() => format!(
                "{}  {} | {}",
                clean_inline(&self.key),
                clean_inline(&self.name),
                clean(desc, 120)
            ),
            _ => format!("{}  {}", clean_inline(&self.key), clean_inline(&self.name)),
        }
    }
}

impl Displayable for FieldSchemaDef {
    fn display(&self) -> String {
        let required = if self.required_on_create {
            " (required)".yellow().to_string()
        } else {
            String::new()
        };
        format!(
            "{} [{:?}]{}",
            self.name.white().bold(),
            self.value_type,
            required
        )
    }

    fn display_agent(&self) -> String {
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
}

impl Displayable for LabelRef {
    fn display(&self) -> String {
        match &self.id {
            Some(id) => format!("{} ({})", self.name.magenta(), id.dimmed()),
            None => self.name.magenta().to_string(),
        }
    }

    fn display_agent(&self) -> String {
        let name = clean_inline(&self.name);
        match (&self.color, &self.description) {
            (Some(c), Some(d)) => format!("{name} ({}) - {}", clean_inline(c), clean_inline(d)),
            (Some(c), None) => format!("{name} ({})", clean_inline(c)),
            (None, Some(d)) => format!("{name} - {}", clean_inline(d)),
            (None, None) => name,
        }
    }
}

const DOC_PREVIEW_CHARS: usize = 200;

fn doc_agent_meta(doc: &Document) -> Vec<String> {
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
            "{} - {}\n  {}: {}\n  {}: {}\n  {}: {}",
            self.key.cyan().bold(),
            self.title.white().bold(),
            "Project".dimmed(),
            self.project.key,
            "Created".dimmed(),
            self.created_at
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
                .dimmed(),
            "Updated".dimmed(),
            self.updated_at
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
                .dimmed()
        );
        if let Some(parent) = &self.parent {
            output.push_str(&format!("\n  {}: {}", "Parent".dimmed(), parent.key.cyan()));
        }
        if self.has_children {
            output.push_str(&format!(
                "\n  {}: {}",
                "Has children".dimmed(),
                "yes".green()
            ));
        }
        if !self.labels.is_empty() {
            let names: Vec<String> = self
                .labels
                .iter()
                .map(|l| l.name.magenta().to_string())
                .collect();
            output.push_str(&format!("\n  {}: {}", "Labels".dimmed(), names.join(", ")));
        }
        if let Some(body) = &self.body {
            let mut chars = body.chars();
            let preview: String = chars.by_ref().take(DOC_PREVIEW_CHARS).collect();
            let ellipsis = if chars.next().is_some() { "..." } else { "" };
            output.push_str(&format!("\n  {}: {preview}{ellipsis}", "Body".dimmed()));
        }
        output
    }

    fn display_agent(&self) -> String {
        let mut output = format!("{}  {}", clean_inline(&self.key), clean_inline(&self.title));
        output.push('\n');
        output.push_str(&doc_agent_meta(self).join(" | "));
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
            output.push_str(body);
        }
        output
    }

    fn display_agent_row(&self) -> String {
        format!(
            "{}  {} | {}",
            clean_inline(&self.key),
            clean_inline(&self.title),
            doc_agent_meta(self).join(" | ")
        )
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
        let mut output = format!(
            "{} ({}) - {}",
            self.name.white().bold(),
            self.mime_type.as_deref().unwrap_or("unknown").dimmed(),
            format_attachment_size(self.size).dimmed()
        );
        if let Some(comment_id) = &self.comment_id {
            output.push_str(&format!("\n  {}: {}", "Comment".dimmed(), comment_id));
        }
        if let Some(url) = &self.url {
            output.push_str(&format!("\n  {}: {}", "URL".dimmed(), url));
        }
        if let Some(markdown) = &self.markdown {
            output.push_str(&format!("\n  {}: {}", "Markdown".dimmed(), markdown));
        }
        output
    }

    fn display_agent(&self) -> String {
        let mut parts = vec![clean_inline(&self.name), format_attachment_size(self.size)];
        if let Some(mime) = &self.mime_type {
            parts.push(clean_inline(mime));
        }
        if let Some(comment_id) = &self.comment_id {
            parts.push(format!("comment: {}", clean_inline(comment_id)));
        }
        if let Some(url) = &self.url {
            parts.push(clean_inline(url));
        }
        parts.join(" | ")
    }
}

impl Displayable for Comment {
    fn display(&self) -> String {
        let author = self
            .author
            .as_ref()
            .map(|a| a.name.as_deref().unwrap_or(&a.handle))
            .unwrap_or("Unknown");
        let date = self
            .created_at
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "Unknown date".to_string());
        format!("[{}] {} - {}", date.dimmed(), author.cyan(), self.body)
    }

    fn display_agent(&self) -> String {
        let author = self
            .author
            .as_ref()
            .map(|a| clean_inline(&a.handle))
            .unwrap_or_else(|| "unknown".to_string());
        let date = self
            .created_at
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "unknown date".to_string());
        format!("[{date}] {author}: {}", self.body.trim_end())
    }
}

impl Displayable for HistoryEvent {
    fn display(&self) -> String {
        let author = self
            .author
            .as_ref()
            .map(|a| a.name.as_deref().unwrap_or(&a.handle))
            .unwrap_or("Unknown");
        let date = self.at.format("%Y-%m-%d %H:%M").to_string();
        let from = self.from.as_deref().unwrap_or("∅");
        let to = self.to.as_deref().unwrap_or("∅");
        format!(
            "[{}] {} {}: {} → {}",
            date.dimmed(),
            author.cyan(),
            self.field.yellow(),
            from,
            to
        )
    }

    fn display_agent(&self) -> String {
        let author = self
            .author
            .as_ref()
            .map(|a| clean_inline(&a.handle))
            .unwrap_or_else(|| "unknown".to_string());
        let date = self.at.format("%Y-%m-%d %H:%M").to_string();
        let from = self
            .from
            .as_deref()
            .map(clean_inline)
            .unwrap_or_else(|| "-".to_string());
        let to = self
            .to
            .as_deref()
            .map(clean_inline)
            .unwrap_or_else(|| "-".to_string());
        format!(
            "[{date}] {author} {}: {from} -> {to}",
            clean_inline(&self.field)
        )
    }
}

impl Displayable for CustomFieldDefinition {
    fn display(&self) -> String {
        format!(
            "{} [{}] ({})",
            self.name.white().bold(),
            self.field_type.dimmed(),
            self.id.dimmed()
        )
    }

    fn display_agent(&self) -> String {
        format!(
            "{}  {} | type: {}",
            clean_inline(&self.id),
            clean_inline(&self.name),
            clean_inline(&self.field_type)
        )
    }
}

impl Displayable for BundleDefinition {
    fn display(&self) -> String {
        let values: Vec<&str> = self.values.iter().map(|v| v.name.as_str()).collect();
        let values_str = if values.is_empty() {
            "(no values)".dimmed().to_string()
        } else {
            values.join(", ")
        };
        format!(
            "{} [{}] ({})\n  {}: {}",
            self.name.white().bold(),
            self.bundle_type.dimmed(),
            self.id.dimmed(),
            "Values".dimmed(),
            values_str
        )
    }

    fn display_agent(&self) -> String {
        let values_str = if self.values.is_empty() {
            "(no values)".to_string()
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        ActorRef, AttributeValue, Priority, ProjectRef, StageCategory, WorkflowStatus,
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
            body: Some("Reproduces when SSL_CERT_FILE is set.".into()),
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
    fn agent_wire_format_renders_stage_status_multi_assignees_and_lossy_body() {
        let mut item = sample_work_item();
        item.priority = Some(Priority {
            name: "Major".into(),
            level: PriorityLevel::High,
        });
        item.body_lossy = true;

        assert_eq!(
            agent_item_row(&item),
            "PROJ-123\tin_progress\tIn Progress\tMajor\tjdoe,bob\tFix login timeout"
        );

        let detail = item.display_agent();
        assert!(detail.contains("PROJ-123  Fix login timeout"));
        assert!(detail.contains("status: In Progress [in_progress] | priority: Major [high]"));
        assert!(detail.contains("Components: TLS, Auth | Story Points: 3"));
        assert!(
            detail.contains("body (lossy markdown projection; prefer --append-body on update):")
        );

        let ack = agent_item_ack("updated", &item);
        assert!(ack.starts_with(
            "updated PROJ-123  Fix login timeout | status: In Progress [in_progress]"
        ));
    }

    #[test]
    fn presenter_write_json_value_supports_jsonl_and_select_no_match() {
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

        let bad_opts = OutputOpts::new(
            RenderMode::Json,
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
