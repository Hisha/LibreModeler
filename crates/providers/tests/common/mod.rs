//! Minimal mock HTTP server for provider adapter tests (LM-011 A1).
//!
//! A single-purpose `TcpListener` on 127.0.0.1 that parses just enough
//! HTTP/1.1 (request line, headers, Content-Length body) to record the
//! request and invoke a configurable responder. No external test
//! dependencies; every test gets an isolated server on an ephemeral port.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One request as recorded by the server.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    /// HTTP method (always `POST` for these tests).
    pub method: String,
    /// Request target, e.g. `/v1/chat/completions`.
    pub path: String,
    /// Header name/value pairs (names lowercased for matching).
    pub headers: Vec<(String, String)>,
    /// Raw request body.
    pub body: String,
}

impl RecordedRequest {
    /// Finds a header value by name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// The response a [`MockServer`] should produce for one request.
#[derive(Debug, Clone)]
pub struct MockReply {
    /// HTTP status code.
    pub status: u16,
    /// Response body.
    pub body: String,
    /// How long to wait before responding (simulates slow endpoints).
    pub delay: Duration,
}

impl MockReply {
    /// A 200 JSON reply with the given body and no delay.
    pub fn json(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    /// A reply with an explicit status, JSON body and no delay.
    pub fn status(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    /// Adds a response delay (builder style).
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

/// Shared server state: recorded requests plus the stopped flag.
#[derive(Debug, Default)]
struct ServerState {
    requests: Vec<RecordedRequest>,
}

/// A running mock server. Drop (or [`MockServer::shutdown`]) stops it.
pub struct MockServer {
    addr: String,
    state: Arc<Mutex<ServerState>>,
    stopped: Arc<AtomicBool>,
}

impl MockServer {
    /// Starts a server whose responses are decided by `responder`.
    pub fn start<F>(responder: F) -> Self
    where
        F: Fn(&RecordedRequest) -> MockReply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock server must bind");
        let port = listener.local_addr().expect("mock server addr").port();
        let state = Arc::new(Mutex::new(ServerState::default()));
        let stopped = Arc::new(AtomicBool::new(false));

        let thread_state = Arc::clone(&state);
        let thread_stopped = Arc::clone(&stopped);
        let responder = Arc::new(responder);
        std::thread::Builder::new()
            .name(format!("mock-server-{port}"))
            .spawn(move || {
                for stream in listener.incoming() {
                    if thread_stopped.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else {
                        break;
                    };
                    let state = Arc::clone(&thread_state);
                    let responder = Arc::clone(&responder);
                    // One thread per connection: a slow responder must not
                    // block the accept loop (timeout tests rely on this).
                    std::thread::spawn(move || {
                        let _ = handle_connection(stream, &state, &*responder);
                    });
                }
            })
            .expect("mock server thread must spawn");

        Self {
            addr: format!("http://127.0.0.1:{port}"),
            state,
            stopped,
        }
    }

    /// The base URL to configure the adapter with (no trailing slash).
    pub fn base_url(&self) -> &str {
        &self.addr
    }

    /// All requests recorded so far (snapshot).
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().expect("state lock").requests.clone()
    }

    /// The number of requests recorded so far.
    pub fn request_count(&self) -> usize {
        self.state.lock().expect("state lock").requests.len()
    }

    /// Stops the server: sets the flag and wakes the accept loop with a
    /// dummy connection. Best-effort; safe to call more than once.
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Ok(address) = self.addr.parse::<std::net::SocketAddr>() {
            let _ = TcpStream::connect(address);
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Handles one connection: parse the request, record it, reply.
fn handle_connection(
    mut stream: TcpStream,
    state: &Mutex<ServerState>,
    responder: &dyn Fn(&RecordedRequest) -> MockReply,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);

    // Request line.
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    // Headers.
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_owned();
            if name == "content-length" {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }

    // Body.
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }
    let body = String::from_utf8_lossy(&body).into_owned();

    let request = RecordedRequest {
        method,
        path,
        headers,
        body,
    };
    state
        .lock()
        .expect("state lock")
        .requests
        .push(request.clone());

    let reply = responder(&request);
    if !reply.delay.is_zero() {
        std::thread::sleep(reply.delay);
    }
    write_reply(&mut stream, &reply)?;
    // Half-close so the client sees a complete response, then drop.
    let _ = stream.flush();
    Ok(())
}

/// Writes a simple HTTP/1.1 response with `Connection: close`.
fn write_reply(stream: &mut TcpStream, reply: &MockReply) -> std::io::Result<()> {
    let reason = match reply.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let body = reply.body.as_bytes();
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.status,
        reason,
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()?;
    // Shut down the write half so the client's read completes.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Ok(())
}

/// Waits until `predicate` holds for the recorded requests, or times out.
/// Returns the snapshot when satisfied.
pub fn wait_for_requests(
    server: &MockServer,
    timeout: Duration,
    predicate: impl Fn(&[RecordedRequest]) -> bool,
) -> Option<Vec<RecordedRequest>> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let snapshot = server.requests();
        if predicate(&snapshot) {
            return Some(snapshot);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A valid chat-completions success body with the given assistant text.
pub fn completion_json(text: &str) -> String {
    serde_json::json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12}
    })
    .to_string()
}
