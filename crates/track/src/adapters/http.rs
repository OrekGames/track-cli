//! Synchronous HTTP transport, JSON/status error mapping, multipart uploads,
//! secret redaction, and pagination helpers shared by all tracker adapters.

use std::env;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::typestate::{WithBody, WithoutBody};
use ureq::unversioned::multipart::{Form, Part};
use ureq::{Agent, RequestBuilder};

use crate::domain::doc::AttachmentUploadFile;
use crate::domain::error::{DomainError, DomainResult};
pub use crate::domain::query::{
    DEFAULT_MAX_RESULTS, RawPage, fetch_cursor_pages, fetch_pages_to_end,
};

/// A response from a tracker API.
pub type Response = ureq::http::Response<ureq::Body>;

/// Default global HTTP timeout for tracker requests.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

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

/// Replace raw and URL-encoded occurrences of every non-empty secret in
/// `secrets` with `<redacted>` so errors and logs never echo credentials.
pub fn without_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        out = out.replace(secret, "<redacted>");
        let encoded = urlencoding::encode(secret);
        if encoded != *secret {
            out = out.replace(encoded.as_ref(), "<redacted>");
        }
    }
    out
}

/// Replace occurrences of `secret` (raw and URL-encoded) with `<redacted>` so
/// errors and logs never echo credentials or tokens.
pub fn without_secret(text: &str, secret: &str) -> String {
    without_secrets(text, &[secret])
}

/// Convert a `ureq::Error` into [`DomainError::Http`], keeping `ureq`'s text
/// verbatim so diagnostics can detect certificate issues (e.g. `UnknownIssuer`).
pub fn map_ureq_err(err: ureq::Error) -> DomainError {
    DomainError::Http(err.to_string())
}

/// Pass a 2xx response through and turn any other status into a [`DomainError`],
/// scrubbing `secrets` (raw and URL-encoded) from error messages.
///
/// `401` becomes [`DomainError::Unauthorized`] (dropping the response body).
/// Any other non-2xx status becomes [`DomainError::Api`] whose message is what
/// `extract_message` finds in the JSON body (used as-is, even when empty),
/// else the raw response text, else `HTTP <status>` when the body is empty or
/// unreadable.
pub fn check_response_with_secrets(
    mut response: Response,
    extract_message: fn(&Value) -> Option<String>,
    secrets: &[&str],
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
        Err(DomainError::Api {
            status,
            message: without_secrets(&message, secrets),
        })
    }
}

/// Pass a 2xx response through and turn any other status into a [`DomainError`].
#[cfg(test)]
pub fn check_response(
    response: Response,
    extract_message: fn(&Value) -> Option<String>,
) -> DomainResult<Response> {
    check_response_with_secrets(response, extract_message, &[])
}

/// Decode a successful response's JSON body, scrubbing `secrets` from errors
/// and returning a clear [`DomainError::Parse`] error on empty/204 bodies.
pub fn read_json_with_secrets<T: DeserializeOwned>(
    mut response: Response,
    secrets: &[&str],
) -> DomainResult<T> {
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_vec()
        .map_err(|err| DomainError::Http(without_secrets(&err.to_string(), secrets)))?;
    if status == 204 || body.is_empty() {
        return Err(DomainError::Parse(format!(
            "expected JSON response body, got empty body (HTTP {status})"
        )));
    }
    serde_json::from_slice(&body)
        .map_err(|err| DomainError::Parse(without_secrets(&err.to_string(), secrets)))
}

/// Decode a successful response's JSON body.
#[cfg(test)]
pub fn read_json<T: DeserializeOwned>(response: Response) -> DomainResult<T> {
    read_json_with_secrets(response, &[])
}

/// Authenticated synchronous HTTP client that attaches an auth header and
/// scrubs configured secrets (raw and URL-encoded) from every error.
#[derive(Clone)]
pub struct AuthedHttp {
    agent: Agent,
    auth_header_name: String,
    auth_header_value: String,
    secrets: Vec<String>,
    extract_message: fn(&Value) -> Option<String>,
}

impl AuthedHttp {
    pub fn new(
        agent: Agent,
        auth_header_name: impl Into<String>,
        auth_header_value: impl Into<String>,
        secrets: Vec<String>,
        extract_message: fn(&Value) -> Option<String>,
    ) -> Self {
        Self {
            agent,
            auth_header_name: auth_header_name.into(),
            auth_header_value: auth_header_value.into(),
            secrets,
            extract_message,
        }
    }

    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    pub fn secrets(&self) -> &[String] {
        &self.secrets
    }

    fn secret_refs(&self) -> Vec<&str> {
        self.secrets.iter().map(String::as_str).collect()
    }

    pub fn authorized<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        if self.auth_header_name.is_empty() || self.auth_header_value.is_empty() {
            request
        } else {
            request.header(&self.auth_header_name, &self.auth_header_value)
        }
    }

    pub fn redact(&self, text: &str) -> String {
        let refs = self.secret_refs();
        without_secrets(text, &refs)
    }

    pub fn map_err(&self, err: ureq::Error) -> DomainError {
        DomainError::Http(self.redact(&err.to_string()))
    }

    pub fn check_response(&self, response: Response) -> DomainResult<Response> {
        let refs = self.secret_refs();
        check_response_with_secrets(response, self.extract_message, &refs)
    }

    pub fn read_json<T: DeserializeOwned>(&self, response: Response) -> DomainResult<T> {
        let refs = self.secret_refs();
        read_json_with_secrets(response, &refs)
    }

    pub fn call(&self, request: RequestBuilder<WithoutBody>) -> DomainResult<Response> {
        let response = self
            .authorized(request)
            .call()
            .map_err(|err| self.map_err(err))?;
        self.check_response(response)
    }

    pub fn send_json(
        &self,
        request: RequestBuilder<WithBody>,
        body: &impl Serialize,
    ) -> DomainResult<Response> {
        let response = self
            .authorized(request)
            .header("Content-Type", "application/json")
            .send_json(body)
            .map_err(|err| self.map_err(err))?;
        self.check_response(response)
    }

    pub fn delete(&self, url: &str) -> DomainResult<()> {
        let _ = self.call(self.agent.delete(url))?;
        Ok(())
    }
}

/// Multipart part holding `file`, always passing a sanitized filename
/// (rejecting NUL/CR/LF and percent-encoding `"` and `\`).
pub fn file_part<'a>(file: &AttachmentUploadFile) -> DomainResult<Part<'a>> {
    let effective_name = file
        .name
        .as_deref()
        .or_else(|| file.path.file_name().and_then(|n| n.to_str()))
        .ok_or_else(|| {
            DomainError::InvalidInput(format!(
                "Attachment '{}' has no valid UTF-8 filename",
                file.path.display()
            ))
        })?;
    if effective_name.contains(['\0', '\r', '\n']) {
        return Err(DomainError::InvalidInput(format!(
            "Attachment filename for '{}' cannot contain NUL or newline characters",
            file.path.display()
        )));
    }
    let sanitized = effective_name.replace('"', "%22").replace('\\', "%5C");

    let mut part = Part::file(&file.path).map_err(|err| DomainError::Io(err.to_string()))?;
    part = part.file_name(&sanitized);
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
/// [`DEFAULT_MAX_RESULTS`]. Trims whitespace and ignores non-positive values.
pub fn get_max_results() -> usize {
    env::var("TRACK_MAX_RESULTS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_RESULTS)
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
    fn without_secrets_redacts_raw_and_url_encoded() {
        assert_eq!(
            without_secret("auth failed for tok_12345 (tok_12345)", "tok_12345"),
            "auth failed for <redacted> (<redacted>)"
        );
        assert_eq!(without_secret("plain error", ""), "plain error");
        let secret = "a+b/c=d";
        let encoded = urlencoding::encode(secret);
        assert_eq!(
            without_secrets(&format!("raw={secret} enc={encoded}"), &[secret, ""]),
            "raw=<redacted> enc=<redacted>"
        );
    }

    #[test]
    fn check_response_maps_statuses_and_redacts_secrets() {
        let mut ok = check_response(response(204, "x"), message).unwrap();
        assert_eq!(ok.status().as_u16(), 204);
        assert_eq!(ok.body_mut().read_to_string().unwrap(), "x");

        let unauth = check_response(response(401, r#"{"message":"Bad credentials"}"#), message);
        assert!(matches!(unauth, Err(DomainError::Unauthorized)));

        match check_response_with_secrets(
            response(400, r#"{"message":"bad tok+1"}"#),
            message,
            &["tok+1"],
        ) {
            Err(DomainError::Api {
                status: 400,
                message,
            }) => assert_eq!(message, "bad <redacted>"),
            other => panic!("expected Api(400, redacted), got {other:?}"),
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
    fn read_json_distinguishes_empty_parse_and_http_errors() {
        let val: Value = read_json(response(200, r#"{"a":1}"#)).unwrap();
        assert_eq!(val["a"], 1);

        assert!(matches!(
            read_json::<Value>(response(204, "")),
            Err(DomainError::Parse(ref msg)) if msg.contains("empty body") && msg.contains("204")
        ));
        assert!(matches!(
            read_json::<Value>(response(200, "")),
            Err(DomainError::Parse(ref msg)) if msg.contains("empty body") && msg.contains("200")
        ));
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
    fn file_part_and_form_handle_errors_and_sanitize_filename() {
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
        for bad_name in ["a\rb.txt", "a\nb.txt", "a\0b.txt"] {
            let file = AttachmentUploadFile {
                name: Some(bad_name.to_string()),
                ..existing_file()
            };
            assert!(matches!(
                file_part(&file),
                Err(DomainError::InvalidInput(_))
            ));
        }

        let quoted = AttachmentUploadFile {
            name: Some(r#"a"b\c.txt"#.to_string()),
            ..existing_file()
        };
        let server = MockHttp::once(MockResponse::ok("{}"));
        let client = agent(false);
        let form = file_form("file", &[quoted]).unwrap();
        let _ = client
            .post(format!("{}/upload", server.url()))
            .send(form)
            .unwrap();
        let reqs = server.join();
        let body = reqs[0].body_text();
        assert!(
            body.contains(r#"filename="a%22b%5Cc.txt""#),
            "expected escaped filename in multipart body, got: {body}"
        );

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
    fn authed_http_round_trips_and_redacts() {
        let server = MockHttp::responses([
            MockResponse::ok(r#"{"hello":"world"}"#),
            MockResponse::status(500, r#"{"message":"leaked secret+tok"}"#),
        ]);
        let client = AuthedHttp::new(
            agent(false),
            "Authorization",
            "Bearer secret+tok",
            vec!["secret+tok".into()],
            message,
        );
        let resp = client
            .call(client.agent().get(format!("{}/ping", server.url())))
            .unwrap();
        let body: Value = client.read_json(resp).unwrap();
        assert_eq!(body["hello"], "world");

        let err = client
            .send_json(
                client.agent().post(format!("{}/fail", server.url())),
                &serde_json::json!({}),
            )
            .unwrap_err();
        assert!(matches!(
            err,
            DomainError::Api {
                status: 500,
                ref message
            } if message == "leaked <redacted>"
        ));

        let reqs = server.join();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].header("authorization"), Some("Bearer secret+tok"));
        assert_eq!(reqs[0].path(), "/ping");
        assert_eq!(reqs[1].path(), "/fail");
    }
}
