//! Synchronous HTTP transport, JSON/status error mapping, multipart uploads,
//! secret redaction, and pagination helpers shared by all tracker adapters.

use std::collections::HashSet;
use std::env;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::Agent;
use ureq::unversioned::multipart::{Form, Part};

use crate::domain::doc::AttachmentUploadFile;
use crate::domain::error::{DomainError, DomainResult};
use crate::domain::query::Capped;

/// A response from a tracker API.
pub type Response = ureq::http::Response<ureq::Body>;

/// Default global HTTP timeout for tracker requests.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default cap for `--all` fetches when `TRACK_MAX_RESULTS` is unset.
pub const DEFAULT_MAX_RESULTS: usize = 1000;

/// Maximum pages requested by [`fetch_pages_to_end`] or [`fetch_cursor_pages`]
/// before aborting a stalled walk.
const MAX_PAGES: usize = 10_000;

/// Build an HTTP agent with [`crate::adapters::tls::tls_config`], a 30-second
/// overall timeout, and non-2xx responses returned verbatim so
/// [`check_response`] can read the API's error body.
pub fn agent(use_system_certs: bool) -> Agent {
    agent_with_timeout(use_system_certs, DEFAULT_TIMEOUT)
}

/// Build an HTTP agent with a custom overall request timeout.
pub fn agent_with_timeout(use_system_certs: bool, timeout: Duration) -> Agent {
    Agent::config_builder()
        .tls_config(crate::adapters::tls::tls_config(use_system_certs))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Replace occurrences of `secret` with `<redacted>` so errors and logs never
/// echo credentials or tokens.
pub fn without_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "<redacted>")
    }
}

/// Convert a `ureq::Error` into [`DomainError::Http`], keeping `ureq`'s text
/// verbatim so diagnostics can detect certificate issues (e.g. `UnknownIssuer`).
pub fn map_ureq_err(err: ureq::Error) -> DomainError {
    DomainError::Http(err.to_string())
}

/// Convert a `ureq::Error` into [`DomainError::Http`] with `secret` redacted.
pub fn map_ureq_err_redacted(err: ureq::Error, secret: &str) -> DomainError {
    DomainError::Http(without_secret(&err.to_string(), secret))
}

/// Pass a 2xx response through and turn any other status into a [`DomainError`].
///
/// `401` becomes [`DomainError::Unauthorized`] (dropping the response body).
/// Any other non-2xx status becomes [`DomainError::Api`] whose message is what
/// `extract_message` finds in the JSON body (used as-is, even when empty),
/// else the raw response text, else `HTTP <status>` when the body is empty or
/// unreadable.
pub fn check_response(
    mut response: Response,
    extract_message: fn(&Value) -> Option<String>,
) -> DomainResult<Response> {
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }

    let body = response
        .body_mut()
        .read_to_string()
        .unwrap_or_else(|_| String::new());

    let message = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|json| extract_message(&json))
        .unwrap_or_else(|| {
            if body.is_empty() {
                format!("HTTP {status}")
            } else {
                body
            }
        });

    if status == 401 {
        Err(DomainError::Unauthorized)
    } else {
        Err(DomainError::Api { status, message })
    }
}

/// Decode a successful response's JSON body.
///
/// Reads the full body into memory first under `ureq`'s 10 MB limit so read
/// failures become [`DomainError::Http`] and only invalid/unexpected JSON
/// becomes [`DomainError::Parse`].
pub fn read_json<T: DeserializeOwned>(mut response: Response) -> DomainResult<T> {
    let body = response.body_mut().read_to_vec().map_err(map_ureq_err)?;
    serde_json::from_slice(&body).map_err(|err| DomainError::Parse(err.to_string()))
}

/// Multipart part holding `file`, named and typed from its path unless the
/// upload overrides them.
pub fn file_part<'a>(file: &AttachmentUploadFile) -> DomainResult<Part<'a>> {
    let mut part = Part::file(&file.path).map_err(|err| DomainError::Io(err.to_string()))?;
    if let Some(name) = &file.name {
        part = part.file_name(name);
    }
    if let Some(mime_type) = &file.mime_type {
        part = part.mime_str(mime_type).map_err(map_ureq_err)?;
    }
    Ok(part)
}

/// Multipart form with each of `files` as a [`file_part`] named `field`.
pub fn file_form<'a>(field: &'a str, files: &[AttachmentUploadFile]) -> DomainResult<Form<'a>> {
    files.iter().try_fold(Form::new(), |form, file| {
        Ok(form.part(field, file_part(file)?))
    })
}

/// Return the maximum results limit from `TRACK_MAX_RESULTS` or
/// [`DEFAULT_MAX_RESULTS`].
pub fn get_max_results() -> usize {
    env::var("TRACK_MAX_RESULTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_MAX_RESULTS)
}

/// Fetch up to `max_results` items via `fetch_all` and report whether more
/// items exist beyond the cap.
///
/// Requests `max_results.saturating_add(1)` items so an exact-cap result is
/// still distinguished from a truncated one.
pub fn fetch_capped<T, F>(max_results: usize, fetch_all: F) -> DomainResult<Capped<T>>
where
    F: FnOnce(usize) -> DomainResult<Vec<T>>,
{
    let mut items = fetch_all(max_results.saturating_add(1))?;
    let capped = items.len() > max_results;
    items.truncate(max_results);
    Ok(Capped { items, capped })
}

/// Fetch all pages of an offset-paged resource, deduplicating by `key` and
/// failing with [`DomainError::PaginationStalled`] when a full page adds no
/// new keys.
pub fn fetch_all_pages_keyed<T, F, K>(
    mut fetch_page: F,
    page_size: usize,
    max_results: usize,
    mut key: K,
) -> DomainResult<Vec<T>>
where
    F: FnMut(usize, usize) -> DomainResult<Vec<T>>,
    K: FnMut(&T) -> String,
{
    let mut seen = HashSet::new();
    let mut all_results: Vec<T> = Vec::new();
    let mut current_offset = 0;

    loop {
        let remaining = max_results.saturating_sub(all_results.len());
        if remaining == 0 {
            break;
        }

        let limit = std::cmp::min(page_size, remaining);
        let page_results = fetch_page(current_offset, limit)?;
        let page_len = page_results.len();

        if page_len == 0 {
            break;
        }

        let before = all_results.len();
        for item in page_results {
            if seen.insert(key(&item)) {
                all_results.push(item);
            }
        }

        if page_len < limit {
            break;
        }
        if all_results.len() == before {
            return Err(DomainError::PaginationStalled(
                "page returned no new results; backend pagination may be broken".to_string(),
            ));
        }

        current_offset += page_len;
    }

    Ok(all_results)
}

/// One page of a backend's native paging for [`fetch_pages_to_end`] and
/// [`fetch_window`].
pub struct RawPage<T> {
    pub items: Vec<T>,
    /// True when no further page follows this one.
    pub last: bool,
}

/// Fetch pages until one is marked [`RawPage::last`] and return all items in
/// order. Fails with [`DomainError::PaginationStalled`] after `MAX_PAGES`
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
/// page existed. Detects repeated cursors and caps iterations at `MAX_PAGES`.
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
        items.extend(page_items);

        if items.len() > max_results {
            items.truncate(max_results);
            return Ok(Capped {
                items,
                capped: true,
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
/// skip + remaining limit).
pub fn fetch_window<T, F>(limit: usize, skip: usize, mut fetch_page: F) -> DomainResult<Vec<T>>
where
    F: FnMut(usize) -> DomainResult<RawPage<T>>,
{
    let mut items = Vec::new();
    let mut remaining_skip = skip;

    if limit == 0 {
        return Ok(items);
    }

    for _ in 0..MAX_PAGES {
        let need = limit - items.len();
        let page = fetch_page(remaining_skip.saturating_add(need))?;

        if remaining_skip >= page.items.len() {
            remaining_skip -= page.items.len();
        } else {
            items.extend(page.items.into_iter().skip(remaining_skip).take(need));
            remaining_skip = 0;
        }

        if items.len() >= limit || page.last {
            return Ok(items);
        }
    }

    Err(DomainError::PaginationStalled(format!(
        "window walk did not terminate after {MAX_PAGES} pages"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_http::{MockHttp, Response as MockResponse};
    use std::path::PathBuf;

    struct FailingReader;

    impl std::io::Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("connection reset"))
        }
    }

    fn response(status: u16, body: &str) -> Response {
        ureq::http::Response::builder()
            .status(status)
            .header("Content-Type", "application/json")
            .body(ureq::Body::builder().data(body))
            .unwrap()
    }

    fn unreadable_response(status: u16) -> Response {
        ureq::http::Response::builder()
            .status(status)
            .body(ureq::Body::builder().reader(FailingReader))
            .unwrap()
    }

    fn message(json: &Value) -> Option<String> {
        json.get("message")?.as_str().map(str::to_string)
    }

    fn upload_file(path: impl Into<PathBuf>) -> AttachmentUploadFile {
        AttachmentUploadFile {
            path: path.into(),
            name: None,
            mime_type: None,
        }
    }

    fn existing_file() -> AttachmentUploadFile {
        upload_file(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
    }

    fn missing_file() -> AttachmentUploadFile {
        upload_file(concat!(env!("CARGO_MANIFEST_DIR"), "/does-not-exist.txt"))
    }

    #[test]
    fn without_secret_redacts_non_empty_secret() {
        assert_eq!(
            without_secret("auth failed for tok_12345 (tok_12345)", "tok_12345"),
            "auth failed for <redacted> (<redacted>)"
        );
        assert_eq!(without_secret("plain error", ""), "plain error");
    }

    #[test]
    fn check_response_maps_statuses_correctly() {
        let mut ok = check_response(response(204, "x"), message).unwrap();
        assert_eq!(ok.status().as_u16(), 204);
        assert_eq!(ok.body_mut().read_to_string().unwrap(), "x");

        let unauth = check_response(response(401, r#"{"message":"Bad credentials"}"#), message);
        assert!(matches!(unauth, Err(DomainError::Unauthorized)));

        match check_response(response(400, r#"{"message":"boom"}"#), message) {
            Err(DomainError::Api {
                status: 400,
                message,
            }) => assert_eq!(message, "boom"),
            other => panic!("expected Api(400, boom), got {other:?}"),
        }

        match check_response(response(400, ""), message) {
            Err(DomainError::Api {
                status: 400,
                message,
            }) => assert_eq!(message, "HTTP 400"),
            other => panic!("expected Api(400, HTTP 400), got {other:?}"),
        }

        match check_response(response(502, "bad gateway"), message) {
            Err(DomainError::Api {
                status: 502,
                message,
            }) => assert_eq!(message, "bad gateway"),
            other => panic!("expected Api(502, bad gateway), got {other:?}"),
        }

        match check_response(unreadable_response(500), message) {
            Err(DomainError::Api {
                status: 500,
                message,
            }) => assert_eq!(message, "HTTP 500"),
            other => panic!("expected Api(500, HTTP 500), got {other:?}"),
        }
    }

    #[test]
    fn read_json_distinguishes_parse_and_http_errors() {
        let val: Value = read_json(response(200, r#"{"a":1}"#)).unwrap();
        assert_eq!(val["a"], 1);

        assert!(matches!(
            read_json::<Value>(response(200, "not-json")),
            Err(DomainError::Parse(_))
        ));
        assert!(matches!(
            read_json::<Value>(unreadable_response(200)),
            Err(DomainError::Http(ref msg)) if msg.contains("connection reset")
        ));
    }

    #[test]
    fn file_part_and_form_handle_errors() {
        assert!(matches!(
            file_part(&missing_file()),
            Err(DomainError::Io(_))
        ));
        let bad_mime = AttachmentUploadFile {
            mime_type: Some("not a mime".to_string()),
            ..existing_file()
        };
        assert!(matches!(
            file_part(&bad_mime),
            Err(DomainError::Http(ref msg)) if msg.starts_with("invalid MIME type")
        ));
        assert!(matches!(
            file_form("file", &[existing_file(), missing_file()]),
            Err(DomainError::Io(_))
        ));
        let comment = String::from("note");
        assert!(
            file_form("file", &[existing_file()])
                .map(|form| form.text("comment", &comment))
                .is_ok()
        );
    }

    #[test]
    fn fetch_capped_distinguishes_exact_and_overflow() {
        let data: Vec<i32> = (1..=20).collect();
        let exact = fetch_capped(20, |max| Ok(data.iter().copied().take(max).collect())).unwrap();
        assert_eq!(exact.items.len(), 20);
        assert!(!exact.capped);

        let more: Vec<i32> = (1..=21).collect();
        let over = fetch_capped(20, |max| Ok(more.iter().copied().take(max).collect())).unwrap();
        assert_eq!(over.items.len(), 20);
        assert!(over.capped);
    }

    #[test]
    fn fetch_all_pages_keyed_dedups_and_detects_stall() {
        let data: Vec<i32> = (1..=20).collect();
        let deduped = fetch_all_pages_keyed(
            |offset, limit| {
                let start = offset.saturating_sub(2);
                Ok(data[start..].iter().copied().take(limit).collect())
            },
            10,
            100,
            |i| i.to_string(),
        )
        .unwrap();
        assert_eq!(deduped, data);

        let stalled = fetch_all_pages_keyed(
            |_, limit| Ok((1..=limit as i32).collect()),
            10,
            100,
            |i| i.to_string(),
        );
        assert!(matches!(stalled, Err(DomainError::PaginationStalled(_))));
    }

    #[test]
    fn fetch_cursor_pages_handles_complete_capped_and_repeat() {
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
        assert_eq!(windowed, vec![5, 6, 7]);

        let mut zero_calls = 0;
        let empty = fetch_window::<i32, _>(0, 5, |_| {
            zero_calls += 1;
            Ok(RawPage {
                items: vec![1],
                last: false,
            })
        })
        .unwrap();
        assert!(empty.is_empty());
        assert_eq!(zero_calls, 0);

        let mut stalled_calls = 0;
        let stalled_err = fetch_window::<i32, _>(5, 0, |_| {
            stalled_calls += 1;
            Ok(RawPage {
                items: Vec::new(),
                last: false,
            })
        })
        .unwrap_err();
        assert_eq!(stalled_calls, MAX_PAGES);
        assert!(matches!(stalled_err, DomainError::PaginationStalled(_)));
    }

    #[test]
    fn agent_round_trips_against_mock_http() {
        let server = MockHttp::once(MockResponse::ok(r#"{"hello":"world"}"#));
        let client = agent(false);
        let resp = client.get(format!("{}/ping", server.url())).call().unwrap();
        let resp = check_response(resp, message).unwrap();
        let body: Value = read_json(resp).unwrap();
        assert_eq!(body["hello"], "world");
        let reqs = server.join();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path(), "/ping");
    }
}
