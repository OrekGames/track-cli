//! Portable structured query filters, native query wrappers, and cursor pagination.

use super::error::{DomainError, DomainResult};
use super::item::{PriorityLevel, StageCategory};
use chrono::{DateTime, Utc};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashSet;
use std::fmt;

/// Default cap for `--all` fetches when `TRACK_MAX_RESULTS` is unset.
pub const DEFAULT_MAX_RESULTS: usize = 1000;

/// Maximum pages requested by [`fetch_pages_to_end`], [`fetch_cursor_pages`],
/// [`fetch_window`], or [`paginate_numbered_pages`] before aborting a stalled walk.
pub const MAX_PAGES: usize = 10_000;

/// Assignee predicate for [`FilterSpec`].
///
/// Deserializes `"me"` -> `Me`, `"unassigned" | "none"` -> `Unassigned`,
/// any other string `s` -> `User(s)`, and `{"user": "<literal>"}` as an
/// escape hatch for literal usernames matching reserved keywords.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssigneeFilter {
    Me,
    Unassigned,
    User(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssigneeUserWire<S> {
    user: S,
}

impl Serialize for AssigneeFilter {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Me => serializer.serialize_str("me"),
            Self::Unassigned => serializer.serialize_str("unassigned"),
            Self::User(name) => {
                if matches!(name.as_str(), "me" | "unassigned" | "none") {
                    AssigneeUserWire {
                        user: name.as_str(),
                    }
                    .serialize(serializer)
                } else {
                    serializer.serialize_str(name)
                }
            }
        }
    }
}

impl<'de> Deserialize<'de> for AssigneeFilter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AssigneeFilterVisitor;

        impl<'de> Visitor<'de> for AssigneeFilterVisitor {
            type Value = AssigneeFilter;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "\"me\", \"unassigned\", \"none\", a user string, or {\"user\": \"<literal>\"}",
                )
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(match v {
                    "me" => AssigneeFilter::Me,
                    "unassigned" | "none" => AssigneeFilter::Unassigned,
                    other => AssigneeFilter::User(other.to_string()),
                })
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(match v.as_str() {
                    "me" => AssigneeFilter::Me,
                    "unassigned" | "none" => AssigneeFilter::Unassigned,
                    _ => AssigneeFilter::User(v),
                })
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                let wire: AssigneeUserWire<String> =
                    AssigneeUserWire::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(AssigneeFilter::User(wire.user))
            }
        }

        deserializer.deserialize_any(AssigneeFilterVisitor)
    }
}

/// Sort order for work item searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    UpdatedDesc,
    CreatedDesc,
    PriorityDesc,
}

/// Portable structured filter compiled natively by each backend adapter.
///
/// Uses `#[serde(deny_unknown_fields)]` so typos in workflow packs or
/// declarative plan dedupe filters fail loudly instead of silently turning
/// into match-everything queries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages_in: Vec<StageCategory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages_not_in: Vec<StageCategory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses_in: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub priorities_in: Vec<PriorityLevel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds_in: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<AssigneeFilter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels_all: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels_any: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_since: Option<DateTime<Utc>>,
    /// True = unblocked in dependency DAG (requires `FilterCaps::ready_dag`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_ready: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SortOrder>,
}

impl FilterSpec {
    /// Returns `true` when no predicate or sort field is populated.
    pub fn is_empty(&self) -> bool {
        self.project.is_none()
            && self.stages_in.is_empty()
            && self.stages_not_in.is_empty()
            && self.statuses_in.is_empty()
            && self.priorities_in.is_empty()
            && self.kinds_in.is_empty()
            && self.assignee.is_none()
            && self.labels_all.is_empty()
            && self.labels_any.is_empty()
            && self.milestone.is_none()
            && self.parent_key.is_none()
            && self.text.is_none()
            && self.updated_since.is_none()
            && self.is_ready.is_none()
            && self.sort.is_none()
    }
}

/// Query passed to [`crate::ports::CorePort::search_items`] and `count_items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum QueryInput {
    /// Portable structured filter compiled natively by each adapter.
    Filter(Box<FilterSpec>),
    /// Backend-native query string passed verbatim (JQL, YouTrack query, GitHub search, etc.).
    Native {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
}

/// Named query template advertised by a server schema or workflow pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowQueryDef {
    pub name: String,
    pub description: String,
    pub query: QueryInput,
}

/// Cursor-based page request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageReq {
    pub limit: usize,
    pub cursor: Option<String>,
}

impl PageReq {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            cursor: None,
        }
    }

    pub fn with_cursor(mut self, cursor: Option<String>) -> Self {
        self.cursor = cursor;
        self
    }
}

/// Single page returned from a paginated port call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

impl<T> Page<T> {
    pub fn from_items(items: Vec<T>) -> Self {
        Self {
            items,
            next_cursor: None,
            total: None,
        }
    }

    pub fn with_total(items: Vec<T>, total: u64) -> Self {
        Self {
            items,
            next_cursor: None,
            total: Some(total),
        }
    }

    /// Slice an in-memory collection into a single [`Page`] using numeric offset cursors.
    pub fn paginate_vec(items: Vec<T>, offset: usize, limit: usize) -> Self {
        let total = items.len();
        let page_items: Vec<T> = items.into_iter().skip(offset).take(limit).collect();
        let next_offset = offset.saturating_add(page_items.len());
        let next_cursor = (limit > 0 && next_offset < total).then(|| next_offset.to_string());
        Self {
            items: page_items,
            next_cursor,
            total: Some(total as u64),
        }
    }

    pub fn has_more(&self) -> bool {
        self.next_cursor.is_some()
    }
}

/// Result of a capped `--all` fetch, indicating whether the cap was hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capped<T> {
    pub items: Vec<T>,
    pub capped: bool,
}

/// One page of a backend's native paging for [`fetch_pages_to_end`] and
/// [`fetch_window`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPage<T> {
    pub items: Vec<T>,
    /// True when no further page follows this one.
    pub last: bool,
}

/// Result of [`fetch_window`], indicating whether trailing items from the final
/// fetched page were dropped to satisfy `limit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowPage<T> {
    pub items: Vec<T>,
    pub truncated_tail: bool,
}

/// One 1-based page returned from a numbered REST API (e.g. GitHub/GitLab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberedPage<T> {
    /// Kept items after any client-side filtering (e.g. excluding PRs).
    pub items: Vec<T>,
    /// Number of raw items returned by the server before client-side filtering.
    pub raw_len: usize,
    /// Optional server-reported total item count.
    pub total: Option<u64>,
}

/// Parse a non-negative integer offset cursor (`None` -> `0`).
///
/// Rejects non-numeric cursors with [`DomainError::InvalidInput`] instead of
/// silently resetting to `0`.
pub fn parse_offset_cursor(cursor: Option<&str>) -> DomainResult<usize> {
    match cursor {
        None => Ok(0),
        Some(raw) => raw.trim().parse::<usize>().map_err(|_| {
            DomainError::InvalidInput(format!(
                "Invalid pagination cursor '{raw}': expected a non-negative integer offset"
            ))
        }),
    }
}

/// Fetch pages until one is marked [`RawPage::last`] and return all items in
/// order. Fails with [`DomainError::PaginationStalled`] after [`MAX_PAGES`]
/// requests.
pub fn fetch_pages_to_end<T, F>(what: &str, mut fetch_page: F) -> DomainResult<Vec<T>>
where
    F: FnMut() -> DomainResult<RawPage<T>>,
{
    let mut items = Vec::new();
    for _ in 0..MAX_PAGES {
        let page = fetch_page()?;
        items.extend(page.items);
        if page.last {
            return Ok(items);
        }
    }
    Err(DomainError::PaginationStalled(format!(
        "{what} did not terminate after {MAX_PAGES} pages"
    )))
}

/// Fetch cursor-paged items up to `max_results`, reporting whether a further
/// page existed. Terminates on empty pages, detects repeated cursors, and caps
/// iterations at [`MAX_PAGES`].
pub fn fetch_cursor_pages<T, F>(max_results: usize, mut fetch_page: F) -> DomainResult<Capped<T>>
where
    F: FnMut(Option<&str>, usize) -> DomainResult<(Vec<T>, Option<String>)>,
{
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen_cursors: HashSet<String> = HashSet::new();

    for _ in 0..MAX_PAGES {
        let need = max_results.saturating_add(1).saturating_sub(items.len());
        if need == 0 {
            items.truncate(max_results);
            return Ok(Capped {
                items,
                capped: true,
            });
        }

        let (page_items, next_cursor) = fetch_page(cursor.as_deref(), need)?;
        let empty = page_items.is_empty();
        items.extend(page_items);

        if items.len() > max_results {
            items.truncate(max_results);
            return Ok(Capped {
                items,
                capped: true,
            });
        }

        if empty {
            return Ok(Capped {
                items,
                capped: false,
            });
        }

        match next_cursor {
            None => {
                return Ok(Capped {
                    items,
                    capped: false,
                });
            }
            Some(next) => {
                if !seen_cursors.insert(next.clone()) {
                    return Err(DomainError::PaginationStalled(format!(
                        "cursor '{next}' repeated; backend pagination may be broken"
                    )));
                }
                cursor = Some(next);
            }
        }
    }

    Err(DomainError::PaginationStalled(format!(
        "cursor walk did not terminate after {MAX_PAGES} pages"
    )))
}

/// Collect `limit` items starting `skip` items in, by walking native pages in
/// order. `fetch_page` receives how many items are still wanted (remaining
/// skip + remaining limit). Terminates immediately on empty pages and reports
/// whether trailing items from the final page were dropped.
pub fn fetch_window<T, F>(
    limit: usize,
    skip: usize,
    mut fetch_page: F,
) -> DomainResult<WindowPage<T>>
where
    F: FnMut(usize) -> DomainResult<RawPage<T>>,
{
    let mut items = Vec::new();
    let mut remaining_skip = skip;
    let mut truncated_tail = false;

    if limit == 0 {
        return Ok(WindowPage {
            items,
            truncated_tail: false,
        });
    }

    for _ in 0..MAX_PAGES {
        let need = limit - items.len();
        let page = fetch_page(remaining_skip.saturating_add(need))?;
        if page.items.is_empty() {
            return Ok(WindowPage {
                items,
                truncated_tail,
            });
        }

        if remaining_skip >= page.items.len() {
            remaining_skip -= page.items.len();
        } else {
            let available = page.items.len() - remaining_skip;
            let take = need.min(available);
            items.extend(page.items.into_iter().skip(remaining_skip).take(take));
            if available > take {
                truncated_tail = true;
            }
            remaining_skip = 0;
        }

        if items.len() >= limit || page.last {
            return Ok(WindowPage {
                items,
                truncated_tail,
            });
        }
    }

    Err(DomainError::PaginationStalled(format!(
        "window walk did not terminate after {MAX_PAGES} pages"
    )))
}

fn parse_numbered_cursor(
    cursor: Option<&str>,
    limit: usize,
    max_per_page: usize,
) -> DomainResult<(usize, usize, usize)> {
    let max_per_page = max_per_page.max(1);
    let default_per_page = limit.clamp(1, max_per_page);
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((1, 0, default_per_page));
    };

    if let Ok(offset) = raw.parse::<usize>() {
        return Ok((
            (offset / max_per_page) + 1,
            offset % max_per_page,
            max_per_page,
        ));
    }

    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() == 3
        && let (Ok(page), Ok(skip), Ok(per_page)) = (
            parts[0].parse::<usize>(),
            parts[1].parse::<usize>(),
            parts[2].parse::<usize>(),
        )
        && page >= 1
        && (1..=max_per_page).contains(&per_page)
    {
        return Ok((page, skip, per_page));
    }

    Err(DomainError::InvalidInput(format!(
        "Invalid pagination cursor '{raw}': expected offset or '<page>:<skip>:<per_page>'"
    )))
}

/// Paginate a 1-based numbered REST endpoint (e.g. GitHub/GitLab) using a
/// `"{page}:{skip}:{per_page}"` cursor that pins `per_page` across requests
/// and refills across filtered pages until `req.limit` items are collected or
/// the backend is exhausted.
///
/// Also accepts plain numeric offset cursors for backward compatibility.
pub fn paginate_numbered_pages<T, F>(
    req: &PageReq,
    max_per_page: usize,
    mut fetch_page: F,
) -> DomainResult<Page<T>>
where
    F: FnMut(usize, usize) -> DomainResult<NumberedPage<T>>,
{
    if req.limit == 0 {
        return Ok(Page::from_items(Vec::new()));
    }

    let (mut page, mut in_page_skip, per_page) =
        parse_numbered_cursor(req.cursor.as_deref(), req.limit, max_per_page)?;

    let mut collected = Vec::new();
    let mut total: Option<u64> = None;
    let mut next_cursor: Option<String> = None;

    for _ in 0..MAX_PAGES {
        if collected.len() >= req.limit {
            break;
        }
        let result = fetch_page(page, per_page)?;
        if total.is_none() {
            total = result.total;
        }
        let last_raw_page = result.raw_len == 0 || result.raw_len < per_page;

        if in_page_skip >= result.items.len() {
            in_page_skip -= result.items.len();
            page += 1;
            if last_raw_page {
                return Ok(Page {
                    items: collected,
                    next_cursor: None,
                    total,
                });
            }
            continue;
        }

        let need = req.limit - collected.len();
        let available = result.items.len() - in_page_skip;
        let take = available.min(need);
        collected.extend(result.items.into_iter().skip(in_page_skip).take(take));

        if take < available {
            next_cursor = Some(format!("{page}:{}:{per_page}", in_page_skip + take));
            return Ok(Page {
                items: collected,
                next_cursor,
                total,
            });
        }

        in_page_skip = 0;
        page += 1;

        if last_raw_page {
            return Ok(Page {
                items: collected,
                next_cursor: None,
                total,
            });
        }

        if collected.len() >= req.limit {
            let reached_total =
                total.is_some_and(|t| ((page - 1) as u64).saturating_mul(per_page as u64) >= t);
            if !reached_total {
                next_cursor = Some(format!("{page}:0:{per_page}"));
            }
            return Ok(Page {
                items: collected,
                next_cursor,
                total,
            });
        }
    }

    Err(DomainError::PaginationStalled(format!(
        "numbered page walk did not terminate after {MAX_PAGES} pages"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_spec_denies_unknown_fields() {
        let valid =
            r#"{"project":"PROJ","stages_not_in":["done","canceled"],"sort":"updated_desc"}"#;
        let parsed: FilterSpec = serde_json::from_str(valid).unwrap();
        assert!(!parsed.is_empty());
        assert_eq!(parsed.project.as_deref(), Some("PROJ"));
        assert_eq!(
            parsed.stages_not_in,
            vec![StageCategory::Done, StageCategory::Canceled]
        );
        assert_eq!(parsed.sort, Some(SortOrder::UpdatedDesc));

        // Typo must fail loudly
        let typo = r#"{"project":"PROJ","stage_not_in":["done"]}"#;
        assert!(serde_json::from_str::<FilterSpec>(typo).is_err());

        // Empty filter reports is_empty() == true
        let empty: FilterSpec = serde_json::from_str("{}").unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn assignee_filter_serde_and_escape_hatch() {
        let me: AssigneeFilter = serde_json::from_str(r#""me""#).unwrap();
        assert_eq!(me, AssigneeFilter::Me);
        assert_eq!(serde_json::to_string(&me).unwrap(), r#""me""#);

        let un: AssigneeFilter = serde_json::from_str(r#""unassigned""#).unwrap();
        assert_eq!(un, AssigneeFilter::Unassigned);
        assert_eq!(serde_json::to_string(&un).unwrap(), r#""unassigned""#);

        let none: AssigneeFilter = serde_json::from_str(r#""none""#).unwrap();
        assert_eq!(none, AssigneeFilter::Unassigned);

        let user: AssigneeFilter = serde_json::from_str(r#""alice""#).unwrap();
        assert_eq!(user, AssigneeFilter::User("alice".into()));
        assert_eq!(serde_json::to_string(&user).unwrap(), r#""alice""#);

        for reserved in ["me", "unassigned", "none"] {
            let u = AssigneeFilter::User(reserved.into());
            let json = serde_json::to_string(&u).unwrap();
            assert_eq!(json, format!(r#"{{"user":"{reserved}"}}"#));
            let back: AssigneeFilter = serde_json::from_str(&json).unwrap();
            assert_eq!(back, u);
        }

        assert!(serde_json::from_str::<AssigneeFilter>(r#"{"user":"alice","extra":1}"#).is_err());
    }

    #[test]
    fn query_input_filter_round_trip_and_unknown_field_rejection() {
        let q = QueryInput::Filter(Box::new(FilterSpec {
            project: Some("PROJ".into()),
            assignee: Some(AssigneeFilter::Me),
            ..Default::default()
        }));
        let json = serde_json::to_string(&q).unwrap();
        assert!(json.contains(r#""mode":"filter""#));
        let back: QueryInput = serde_json::from_str(&json).unwrap();
        assert_eq!(back, q);

        // Unknown field inside internally-tagged QueryInput::Filter still rejected
        let bad = r#"{"mode":"filter","project":"PROJ","stage_not_in":["done"]}"#;
        assert!(serde_json::from_str::<QueryInput>(bad).is_err());

        // WorkflowQueryDef rejects unknown fields
        let bad_def = r#"{"name":"open","description":"d","query":{"mode":"native","query":"x"},"extra":true}"#;
        assert!(serde_json::from_str::<WorkflowQueryDef>(bad_def).is_err());
    }

    #[test]
    fn parse_offset_cursor_and_paginate_vec() {
        assert_eq!(parse_offset_cursor(None).unwrap(), 0);
        assert_eq!(parse_offset_cursor(Some(" 42 ")).unwrap(), 42);
        assert!(matches!(
            parse_offset_cursor(Some("abc")),
            Err(DomainError::InvalidInput(_))
        ));
        assert!(matches!(
            parse_offset_cursor(Some("-1")),
            Err(DomainError::InvalidInput(_))
        ));

        let p1 = Page::paginate_vec(vec![1, 2, 3, 4, 5], 0, 2);
        assert_eq!(p1.items, vec![1, 2]);
        assert_eq!(p1.next_cursor.as_deref(), Some("2"));
        assert_eq!(p1.total, Some(5));

        let p2 = Page::paginate_vec(vec![1, 2, 3, 4, 5], 4, 2);
        assert_eq!(p2.items, vec![5]);
        assert_eq!(p2.next_cursor, None);

        let p_zero = Page::paginate_vec(vec![1, 2], 0, 0);
        assert!(p_zero.items.is_empty());
        assert_eq!(p_zero.next_cursor, None);
    }

    #[test]
    fn fetch_cursor_pages_handles_complete_capped_empty_and_repeat() {
        let mut calls = 0;
        let complete = fetch_cursor_pages(10, |cursor, _| {
            calls += 1;
            match cursor {
                None => Ok((vec![1, 2], Some("c1".into()))),
                Some("c1") => Ok((vec![3, 4], None)),
                _ => panic!("unexpected cursor"),
            }
        })
        .unwrap();
        assert_eq!(complete.items, vec![1, 2, 3, 4]);
        assert!(!complete.capped);
        assert_eq!(calls, 2);

        let capped = fetch_cursor_pages(3, |cursor, _| match cursor {
            None => Ok((vec![1, 2], Some("c1".into()))),
            Some("c1") => Ok((vec![3, 4], Some("c2".into()))),
            _ => panic!("should stop once capped"),
        })
        .unwrap();
        assert_eq!(capped.items, vec![1, 2, 3]);
        assert!(capped.capped);

        let mut empty_calls = 0;
        let empty = fetch_cursor_pages::<i32, _>(10, |_, _| {
            empty_calls += 1;
            Ok((Vec::new(), Some("never-ending".into())))
        })
        .unwrap();
        assert!(empty.items.is_empty());
        assert!(!empty.capped);
        assert_eq!(empty_calls, 1);

        let stalled = fetch_cursor_pages::<i32, _>(10, |_, _| Ok((vec![1], Some("same".into()))));
        assert!(matches!(stalled, Err(DomainError::PaginationStalled(_))));
    }

    #[test]
    fn fetch_pages_to_end_and_window() {
        let mut calls = 0;
        let err = fetch_pages_to_end("'/labels'", || {
            calls += 1;
            Ok(RawPage {
                items: vec![calls],
                last: false,
            })
        })
        .unwrap_err();
        assert_eq!(calls, MAX_PAGES);
        assert!(matches!(err, DomainError::PaginationStalled(_)));

        let mut pages = vec![
            RawPage {
                items: vec![1, 2, 3],
                last: false,
            },
            RawPage {
                items: vec![4, 5, 6],
                last: false,
            },
            RawPage {
                items: vec![7, 8, 9],
                last: false,
            },
        ]
        .into_iter();
        let windowed = fetch_window(3, 4, |_| Ok(pages.next().unwrap())).unwrap();
        assert_eq!(windowed.items, vec![5, 6, 7]);
        assert!(windowed.truncated_tail);

        let exact = fetch_window(3, 0, |_| {
            Ok(RawPage {
                items: vec![1, 2, 3],
                last: false,
            })
        })
        .unwrap();
        assert_eq!(exact.items, vec![1, 2, 3]);
        assert!(!exact.truncated_tail);

        let mut zero_calls = 0;
        let empty = fetch_window::<i32, _>(0, 5, |_| {
            zero_calls += 1;
            Ok(RawPage {
                items: vec![1],
                last: false,
            })
        })
        .unwrap();
        assert!(empty.items.is_empty());
        assert!(!empty.truncated_tail);
        assert_eq!(zero_calls, 0);

        let mut empty_page_calls = 0;
        let terminated = fetch_window::<i32, _>(5, 0, |_| {
            empty_page_calls += 1;
            Ok(RawPage {
                items: Vec::new(),
                last: false,
            })
        })
        .unwrap();
        assert!(terminated.items.is_empty());
        assert!(!terminated.truncated_tail);
        assert_eq!(empty_page_calls, 1);
    }

    #[test]
    fn paginate_numbered_pages_pins_per_page_and_refills_filtered_pages() {
        let mut seen = Vec::new();
        let p1 = paginate_numbered_pages(&PageReq::new(2), 100, |page, per_page| {
            seen.push((page, per_page));
            match page {
                1 => Ok(NumberedPage {
                    items: vec!["a"],
                    raw_len: 2,
                    total: None,
                }),
                2 => Ok(NumberedPage {
                    items: vec!["b", "c"],
                    raw_len: 2,
                    total: None,
                }),
                _ => panic!("unexpected page {page}"),
            }
        })
        .unwrap();
        assert_eq!(p1.items, vec!["a", "b"]);
        assert_eq!(p1.next_cursor.as_deref(), Some("2:1:2"));
        assert_eq!(seen, vec![(1, 2), (2, 2)]);

        let p2 = paginate_numbered_pages(
            &PageReq::new(5).with_cursor(p1.next_cursor),
            100,
            |page, per_page| {
                assert_eq!(per_page, 2, "per_page must stay pinned from cursor");
                match page {
                    2 => Ok(NumberedPage {
                        items: vec!["b", "c"],
                        raw_len: 2,
                        total: None,
                    }),
                    3 => Ok(NumberedPage {
                        items: vec!["d"],
                        raw_len: 1,
                        total: None,
                    }),
                    _ => panic!("unexpected page {page}"),
                }
            },
        )
        .unwrap();
        assert_eq!(p2.items, vec!["c", "d"]);
        assert_eq!(p2.next_cursor, None);

        assert!(matches!(
            paginate_numbered_pages::<i32, _>(
                &PageReq::new(2).with_cursor(Some("0:0:2".into())),
                100,
                |_, _| Ok(NumberedPage {
                    items: vec![],
                    raw_len: 0,
                    total: None,
                })
            ),
            Err(DomainError::InvalidInput(_))
        ));
    }
}
