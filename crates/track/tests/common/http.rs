//! A small HTTP/1.1 server for tests that point `track` at a fake backend.
//!
//! [`MockHttp::start`] binds `127.0.0.1` on a free port before it returns, so
//! a test can run `track` against [`MockHttp::url`] at once. A server thread
//! answers each request with the handler's [`Response`] and records the
//! [`Request`] before it answers, so once `track` has exited,
//! [`MockHttp::requests`] holds every request it sent. After `max_requests`
//! requests the server stops and closes its port, so further requests are
//! refused once it has shut down, and [`MockHttp::join`] waits for that point.
//! `join` only returns once all `max_requests` have arrived, so use
//! [`MockHttp::requests`] instead with a server that may get fewer. Dropping
//! the handle stops the server too, and re-raises a panic from the handler.
//!
//! The constructors cover the common cases: [`MockHttp::json`] (one body for
//! up to three requests), [`MockHttp::once`] (one response),
//! [`MockHttp::sequence`] (one body per request, in order) and
//! [`MockHttp::routes`] (a body by request target, 404 otherwise).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// How long the server waits for a client to send a request, or to close
/// its side once answered, before it gives up on that connection.
const READ_TIMEOUT: Duration = Duration::from_secs(3);

/// How long [`MockHttp::join`] waits for the server's last request.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long dropping a [`MockHttp`] waits for its thread to end, so that a
/// handler panic can be re-raised. Covers a request still being read and
/// answered (two [`READ_TIMEOUT`]s); an idle server ends at once.
const DROP_WAIT: Duration = Duration::from_secs(10);

/// A request the server received.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The request target: the path and query, e.g. `/api/issues?$top=1`.
    pub target: String,
    /// The headers, in the order sent, with names as sent.
    pub headers: Vec<(String, String)>,
    /// The body, as given by `Content-Length` or chunked encoding.
    pub body: Vec<u8>,
}

impl Request {
    /// The target without its query string.
    pub fn path(&self) -> &str {
        self.target
            .split_once('?')
            .map_or(self.target.as_str(), |(path, _)| path)
    }

    /// The query string, without the `?`.
    pub fn query(&self) -> Option<&str> {
        self.target.split_once('?').map(|(_, query)| query)
    }

    /// The raw (not percent-decoded) value of the first query parameter
    /// `name`.
    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query()?.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key == name).then_some(value)
        })
    }

    /// The value of the first header `name`, compared without regard to case,
    /// with surrounding whitespace trimmed.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The body as text (invalid UTF-8 replaced).
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body parsed as JSON. Panics if it is not JSON.
    pub fn body_json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "{} {} body is not valid JSON ({e}): {}",
                self.method,
                self.target,
                self.body_text()
            )
        })
    }
}

/// A response for the server to send. It is always sent with
/// `Content-Length` and `Connection: close`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// The reason phrase; `None` sends the standard one for `status`.
    pub reason: Option<String>,
    /// Headers sent before `Content-Length` and `Connection`.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// `200 OK` with `body` as `application/json`.
    pub fn ok(body: impl Into<String>) -> Self {
        Self::status(200, body)
    }

    /// `status` with `body` as `application/json`.
    pub fn status(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            reason: None,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.into().into_bytes(),
        }
    }

    /// `404 Not Found` with no body and no `Content-Type`.
    pub fn not_found() -> Self {
        Self {
            status: 404,
            reason: None,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// This response with the header `name: value` added.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// This response with the headers in `headers` added, in order.
    pub fn with_headers<N, V>(mut self, headers: impl IntoIterator<Item = (N, V)>) -> Self
    where
        N: Into<String>,
        V: Into<String>,
    {
        self.headers.extend(
            headers
                .into_iter()
                .map(|(name, value)| (name.into(), value.into())),
        );
        self
    }

    /// This response with the reason phrase `reason`.
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    fn to_bytes(&self) -> Vec<u8> {
        let reason = self
            .reason
            .as_deref()
            .unwrap_or_else(|| standard_reason(self.status));
        let mut head = format!("HTTP/1.1 {} {reason}\r\n", self.status);
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            self.body.len()
        ));
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

fn standard_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

/// A running mock server. See the [module documentation](self).
#[must_use = "the server stops when its handle is dropped"]
pub struct MockHttp {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    max_requests: usize,
    done: Option<mpsc::Receiver<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MockHttp {
    /// Serve up to `max_requests` requests, answering each with `handler`.
    /// The port is bound when this returns.
    pub fn start<F>(max_requests: usize, mut handler: F) -> Self
    where
        F: FnMut(&Request) -> Response + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("failed to bind a mock HTTP port");
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let thread = {
            let requests = Arc::clone(&requests);
            let stop = Arc::clone(&stop);
            let running = Arc::clone(&running);
            thread::spawn(move || {
                // Dropped when this thread ends, also by a panic in `handler`,
                // which is what `join` waits for.
                let _done = done_tx;
                let _running = ClearOnDrop(running);
                let mut served = 0;
                while served < max_requests {
                    let Ok((stream, _)) = listener.accept() else {
                        continue;
                    };
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    // A connection that closes without sending a request does
                    // not count as one.
                    let Some(request) = read_request(&stream) else {
                        continue;
                    };
                    // Record before answering, so the request is visible by
                    // the time the client has its response.
                    requests.lock().unwrap().push(request.clone());
                    let response = handler(&request);
                    let _ = (&stream).write_all(&response.to_bytes());
                    let _ = (&stream).flush();
                    close(&stream);
                    served += 1;
                }
            })
        };

        Self {
            addr,
            requests,
            stop,
            running,
            max_requests,
            done: Some(done_rx),
            thread: Some(thread),
        }
    }

    /// Answer up to three requests with `body` as `200` JSON. Three covers
    /// commands that make a count request before a search, or fetch a field
    /// list first.
    pub fn json(body: impl Into<String>) -> Self {
        Self::repeat(3, Response::ok(body))
    }

    /// Answer up to `max_requests` requests with `response`.
    pub fn repeat(max_requests: usize, response: Response) -> Self {
        Self::start(max_requests, move |_| response.clone())
    }

    /// Answer exactly one request with `response`.
    pub fn once(response: Response) -> Self {
        Self::repeat(1, response)
    }

    /// Answer one request per body, in order, each as `200` JSON, then stop.
    pub fn sequence<B: Into<String>>(bodies: impl IntoIterator<Item = B>) -> Self {
        let responses: Vec<Response> = bodies.into_iter().map(Response::ok).collect();
        Self::responses(responses)
    }

    /// Answer one request per response, in order, then stop.
    pub fn responses(responses: impl IntoIterator<Item = Response>) -> Self {
        let mut responses: std::collections::VecDeque<Response> = responses.into_iter().collect();
        Self::start(responses.len(), move |_| {
            responses.pop_front().expect("more requests than responses")
        })
    }

    /// Answer up to `max_requests` requests with the body of the first route
    /// whose pattern the request target contains, as `200` JSON, or with
    /// [`Response::not_found`] when none does. Put more specific patterns
    /// first.
    pub fn routes<P, B>(max_requests: usize, routes: impl IntoIterator<Item = (P, B)>) -> Self
    where
        P: Into<String>,
        B: Into<String>,
    {
        let routes: Vec<(String, String)> = routes
            .into_iter()
            .map(|(pattern, body)| (pattern.into(), body.into()))
            .collect();
        Self::start(max_requests, move |request| {
            routes
                .iter()
                .find(|(pattern, _)| request.target.contains(pattern.as_str()))
                .map_or_else(Response::not_found, |(_, body)| Response::ok(body.clone()))
        })
    }

    /// The port the server listens on.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `http://127.0.0.1:<port>`, without a trailing slash.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Every request answered so far, oldest first.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// The target of every request answered so far, oldest first.
    pub fn targets(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.target.clone())
            .collect()
    }

    /// Wait until the server has answered all `max_requests` requests and
    /// stopped, and return what it received. Panics if it has not done so
    /// within 30 seconds, or if the handler panicked.
    pub fn join(mut self) -> Vec<Request> {
        let done = self.done.take().unwrap();
        if let Err(mpsc::RecvTimeoutError::Timeout) = done.recv_timeout(JOIN_TIMEOUT) {
            // One snapshot: locking `self.requests` again while a guard from
            // the format arguments is alive would deadlock this thread.
            let requests = self.requests();
            panic!(
                "mock HTTP server expected {} requests but got {} within {JOIN_TIMEOUT:?}: {requests:#?}",
                self.max_requests,
                requests.len(),
            );
        }
        if let Err(panic) = self.thread.take().unwrap().join() {
            std::panic::resume_unwind(panic);
        }
        self.requests()
    }
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept so the thread sees `stop` and closes the port. Only
        // while it runs: connecting to a closed port takes seconds on Windows.
        if self.running.load(Ordering::SeqCst) {
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        }
        // `join` already took both and reported any panic.
        let (Some(done), Some(thread)) = (self.done.take(), self.thread.take()) else {
            return;
        };
        // Wait a bounded time for the thread to end (it may be finishing a
        // request), then re-raise a handler panic, which would otherwise
        // reach the test only as a dropped connection. Not while the test is
        // already panicking: a second panic aborts the process.
        if let Err(mpsc::RecvTimeoutError::Timeout) = done.recv_timeout(DROP_WAIT) {
            return;
        }
        if let Err(panic) = thread.join()
            && !thread::panicking()
        {
            std::panic::resume_unwind(panic);
        }
    }
}

struct ClearOnDrop(Arc<AtomicBool>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Read one request: the head, then a body by `Content-Length` or chunked
/// encoding. `None` when the client sent no request line.
fn read_request(stream: &TcpStream) -> Option<Request> {
    // Accepted sockets inherit non-blocking mode on some platforms.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let mut reader = BufReader::new(stream);

    let mut request_line = String::new();
    // Skip blank lines before the request line (RFC 9112 2.2).
    while request_line.trim().is_empty() {
        request_line.clear();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return None;
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    let mut request = Request {
        method,
        target,
        headers,
        body: Vec::new(),
    };
    let chunked = request
        .header("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
    if chunked {
        request.body = read_chunked(&mut reader);
    } else if let Some(length) = request
        .header("content-length")
        .and_then(|value| value.parse::<usize>().ok())
    {
        let mut body = vec![0; length];
        let mut filled = 0;
        while filled < length {
            match reader.read(&mut body[filled..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => filled += n,
            }
        }
        body.truncate(filled);
        request.body = body;
    }
    Some(request)
}

fn read_chunked(reader: &mut impl BufRead) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        if reader.read_line(&mut size_line).unwrap_or(0) == 0 {
            break;
        }
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            break;
        };
        if size == 0 {
            // Trailers, up to the blank line that ends the body.
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        let mut chunk = vec![0; size];
        if reader.read_exact(&mut chunk).is_err() {
            break;
        }
        body.extend_from_slice(&chunk);
        let mut crlf = String::new();
        let _ = reader.read_line(&mut crlf);
    }
    body
}

/// Close the connection without a reset: shut down the write side, then
/// read until the client closes. Closing a socket with unread data makes
/// Windows send RST, which the client reports as "connection forcibly
/// closed" instead of reading the response.
fn close(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let mut reader = stream;
    let mut discard = [0; 1024];
    while let Ok(n) = reader.read(&mut discard) {
        if n == 0 {
            break;
        }
    }
}
