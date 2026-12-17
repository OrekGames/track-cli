//! The shared mock HTTP server in `common::http`, checked on its own and
//! with `track` as the client.

use predicates::prelude::*;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

mod common;
use common::http::{MockHttp, Response};
use common::{temp_dir, track_in};

const ISSUE_JSON: &str = r#"{"id":"1-1","idReadable":"DEMO-1","summary":"From the mock","project":{"id":"0-1","shortName":"DEMO"},"customFields":[],"tags":[],"created":1640000000000,"updated":1640000000000}"#;

/// Send `request` as is to `server` and return the whole response.
fn send(server: &MockHttp, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn get(server: &MockHttp, target: &str) -> String {
    send(
        server,
        &format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic abc\r\n\r\n"),
    )
}

#[test]
fn json_answers_three_requests_with_crlf_responses_then_closes_its_port() {
    let server = MockHttp::json(r#"{"a":1}"#);
    for _ in 0..3 {
        assert_eq!(
            get(&server, "/x"),
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{\"a\":1}"
        );
    }
    let port = server.port();
    let requests = server.join();
    assert_eq!(requests.len(), 3);
    // A `track` child spawned by a concurrent test can hold a copy of the
    // listener between fork and exec, so the port may accept briefly.
    assert_port_closes(port);
}

fn assert_port_closes(port: u16) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", port)).is_ok() {
        assert!(std::time::Instant::now() < deadline, "port still open");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn requests_are_captured_with_headers_query_and_body() {
    let server = MockHttp::once(Response::ok("{}"));
    send(
        &server,
        "POST /api/issues?fields=id&$top=5 HTTP/1.1\r\nHost: localhost\r\nauthorization: Bearer t\r\nContent-Length: 13\r\n\r\n{\"summary\":1}",
    );
    let requests = server.join();
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.target, "/api/issues?fields=id&$top=5");
    assert_eq!(request.path(), "/api/issues");
    assert_eq!(request.query_param("$top"), Some("5"));
    assert_eq!(request.query_param("missing"), None);
    assert_eq!(request.header("Authorization"), Some("Bearer t"));
    assert_eq!(request.body_text(), r#"{"summary":1}"#);
    assert_eq!(request.body_json()["summary"], 1);
}

#[test]
fn chunked_bodies_are_read_whole() {
    let server = MockHttp::once(Response::ok("{}"));
    send(
        &server,
        "PUT /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
    );
    assert_eq!(server.join()[0].body_text(), "hello world");
}

#[test]
fn sequence_answers_in_order() {
    let server = MockHttp::sequence(["first", "second"]);
    assert!(get(&server, "/").ends_with("\r\n\r\nfirst"));
    assert!(get(&server, "/").ends_with("\r\n\r\nsecond"));
    assert_eq!(server.join().len(), 2);
}

#[test]
fn routes_match_the_first_pattern_and_fall_back_to_404() {
    let server = MockHttp::routes(3, [("$skip=100", "page 2"), ("/comments", "page 1")]);
    assert!(get(&server, "/comments?$skip=100").ends_with("page 2"));
    assert!(get(&server, "/comments?$skip=0").ends_with("page 1"));
    assert_eq!(
        get(&server, "/other"),
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    assert_eq!(
        server.targets(),
        ["/comments?$skip=100", "/comments?$skip=0", "/other"]
    );
}

#[test]
fn custom_status_reason_and_headers_are_sent() {
    let server = MockHttp::once(
        Response::status(403, r#"{"message":"no"}"#)
            .with_header("x-ratelimit-remaining", "0")
            .with_headers([("X-Total", "10")]),
    );
    assert_eq!(
        get(&server, "/"),
        "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nx-ratelimit-remaining: 0\r\nX-Total: 10\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"message\":\"no\"}"
    );

    let server = MockHttp::once(Response::status(429, "").with_reason("Slow Down"));
    assert!(get(&server, "/").starts_with("HTTP/1.1 429 Slow Down\r\n"));
}

#[test]
fn the_handler_sees_each_request() {
    let server = MockHttp::start(2, |request| {
        match (request.method.as_str(), request.path()) {
            ("GET", "/issue") => Response::ok("got"),
            _ => Response::status(405, ""),
        }
    });
    assert!(get(&server, "/issue").ends_with("got"));
    assert!(get(&server, "/nope").starts_with("HTTP/1.1 405 "));
    server.join();
}

#[test]
fn a_connection_without_a_request_does_not_count() {
    let server = MockHttp::once(Response::ok("x"));
    drop(TcpStream::connect(("127.0.0.1", server.port())).unwrap());
    assert!(get(&server, "/").ends_with("x"));
    assert_eq!(server.join().len(), 1);
}

#[test]
fn dropping_the_server_closes_its_port() {
    let server = MockHttp::json("{}");
    let port = server.port();
    drop(server);
    // The thread closes the listener once woken; give it a moment.
    assert_port_closes(port);
}

#[test]
#[should_panic(expected = "handler failed")]
fn join_reports_a_handler_panic() {
    let server = MockHttp::start(1, |_| panic!("handler failed"));
    let _ = TcpStream::connect(("127.0.0.1", server.port()))
        .and_then(|mut stream| stream.write_all(b"GET / HTTP/1.1\r\n\r\n"));
    server.join();
}

#[test]
#[should_panic(expected = "handler failed")]
fn dropping_the_server_reports_a_handler_panic() {
    let server = MockHttp::start(1, |_| panic!("handler failed"));
    let _ = TcpStream::connect(("127.0.0.1", server.port()))
        .and_then(|mut stream| stream.write_all(b"GET / HTTP/1.1\r\n\r\n"));
    // Let the request reach the handler before the drop stops the server.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while server.requests().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "request never arrived"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(server);
}

#[test]
fn track_reads_an_issue_from_the_server() {
    let dir = temp_dir();
    let server = MockHttp::json(ISSUE_JSON);
    track_in(&dir)
        .args(["-b", "youtrack", "--url"])
        .arg(server.url())
        .args(["--token", "test-token", "issue", "get", "DEMO-1"])
        .timeout(Duration::from_secs(10))
        .assert()
        .success()
        .stdout(predicate::str::contains("From the mock"));
    let requests = server.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.path() == "/api/issues/DEMO-1"),
        "{requests:#?}"
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer test-token")
    );
}

/// `require_live_config!` returns its value exactly when the live config is
/// missing.
#[test]
fn require_live_config_returns_only_without_the_live_config() {
    fn unit(reached: &mut bool) {
        require_live_config!();
        *reached = true;
    }
    fn value() -> Option<()> {
        require_live_config!(None);
        Some(())
    }
    let mut reached = false;
    unit(&mut reached);
    assert_eq!(reached, common::live_config_exists());
    assert_eq!(value().is_some(), common::live_config_exists());
}
