/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! A local HTTP test server with scripted answers (CLOACINA-T-1334).
//!
//! The tests and the certify harnesses of the HTTP providers (`http`, `slack`,
//! `pagerduty`) use it in place of the real service. It runs in the test
//! process, on `127.0.0.1` and a free port, with threads from `std`. It needs
//! no external account, no container and no async runtime. It speaks plain
//! HTTP/1.1, not HTTPS.
//!
//! ```
//! use cloacina_testing::http_server::{Reply, TestServer};
//!
//! let server = TestServer::start();
//! server.on("GET", "/items", Reply::json(200, &serde_json::json!({"items": [1, 2]})));
//! server.on("POST", "/hook", Reply::status(204));
//! server.on("GET", "/busy", Reply::rate_limited("30"));
//! server.on("GET", "/big", Reply::large(200, 3 * 1024 * 1024));
//! // The first request gets a 429, each later one a 200.
//! server.on_sequence("GET", "/later", vec![Reply::rate_limited("3"), Reply::status(200)]);
//!
//! let url = server.url("/items"); // http://127.0.0.1:<port>/items
//! # assert!(url.starts_with("http://127.0.0.1:"));
//! // ... the provider sends its requests ...
//! let seen = server.requests(); // each request, in order
//! # assert!(seen.is_empty());
//! ```
//!
//! A request with no route gets a 404 with the text `no route`. Each answer
//! closes the connection.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The body of a [`Reply`].
#[derive(Debug, Clone)]
pub enum ReplyBody {
    /// These bytes.
    Bytes(Vec<u8>),
    /// `len` bytes made by [`large_body_byte`], written in pieces, never held
    /// in memory as one buffer.
    Large(u64),
}

/// A scripted answer.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The status code.
    pub status: u16,
    /// The headers, as (name, value) pairs. The server adds `content-length`
    /// and `connection`.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: ReplyBody,
    /// A wait before the answer.
    pub delay: Option<Duration>,
}

impl Reply {
    /// `status` with an empty body.
    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: ReplyBody::Bytes(Vec::new()),
            delay: None,
        }
    }

    /// `status` with a JSON body and `content-type: application/json`.
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        Self::bytes(status, value.to_string().into_bytes())
            .header("content-type", "application/json")
    }

    /// `status` with a text body and `content-type: text/plain`.
    pub fn text(status: u16, text: &str) -> Self {
        Self::bytes(status, text.as_bytes().to_vec())
            .header("content-type", "text/plain; charset=utf-8")
    }

    /// `status` with these bytes as the body.
    pub fn bytes(status: u16, body: Vec<u8>) -> Self {
        Self {
            body: ReplyBody::Bytes(body),
            ..Self::status(status)
        }
    }

    /// `status` with a body of `len` bytes; byte `i` is
    /// [`large_body_byte`]`(i)`.
    pub fn large(status: u16, len: u64) -> Self {
        Self {
            body: ReplyBody::Large(len),
            ..Self::status(status)
        }
        .header("content-type", "application/octet-stream")
    }

    /// A 429 with the header `Retry-After: <retry_after>`.
    pub fn rate_limited(retry_after: &str) -> Self {
        Self::text(429, "too many requests").header("retry-after", retry_after)
    }

    /// Add a header.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// Wait `delay` before the answer.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }
}

/// Byte `i` of a [`Reply::large`] body.
pub fn large_body_byte(i: u64) -> u8 {
    (i % 251) as u8
}

/// A request that the server received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    /// The method.
    pub method: String,
    /// The path, with the query.
    pub path: String,
    /// The headers, as (name, value) pairs; names in lower case.
    pub headers: Vec<(String, String)>,
    /// The body (after chunked decoding).
    pub body: Vec<u8>,
    /// When the server read the request.
    pub received_at: Instant,
}

impl RecordedRequest {
    /// The value of the first header named `name` (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body as UTF-8 text (lossy).
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Default)]
struct State {
    /// The replies of a route, in order. The last one answers each later
    /// request.
    routes: HashMap<(String, String), Vec<Reply>>,
    requests: Vec<RecordedRequest>,
}

/// The server. It stops when you drop it.
pub struct TestServer {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl TestServer {
    /// Start a server on `127.0.0.1` and a free port.
    ///
    /// # Panics
    ///
    /// When the server cannot bind a port.
    pub fn start() -> Self {
        Self::start_on(0)
    }

    /// Start a server on `127.0.0.1` and `port`. Port 0: a free port.
    ///
    /// A fixed port is for a harness whose URLs and grants are literals, as
    /// in `constructor!(config = {..}, grants = {..})`.
    ///
    /// # Panics
    ///
    /// When the server cannot bind the port.
    pub fn start_on(port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .unwrap_or_else(|e| panic!("bind the HTTP test server on 127.0.0.1:{port}: {e}"));
        let addr = listener.local_addr().expect("the test server address");
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let accept = {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let state = Arc::clone(&state);
                    std::thread::spawn(move || {
                        let _ = serve(stream, &state);
                    });
                }
            })
        };
        Self {
            addr,
            state,
            stop,
            accept: Some(accept),
        }
    }

    /// The address of the server.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port><path>`.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    /// Answer `method` on `path` (with no query) with `reply`. A later call for
    /// the same method and path replaces the reply.
    pub fn on(&self, method: &str, path: &str, reply: Reply) {
        self.on_sequence(method, path, vec![reply]);
    }

    /// Answer the requests of `method` on `path` with `replies`, in order;
    /// the last reply answers each later request. A later call for the same
    /// method and path replaces the replies.
    ///
    /// # Panics
    ///
    /// When `replies` is empty.
    pub fn on_sequence(&self, method: &str, path: &str, replies: Vec<Reply>) {
        assert!(!replies.is_empty(), "on_sequence needs a reply");
        self.state
            .lock()
            .expect("test server state")
            .routes
            .insert((method.to_ascii_uppercase(), path.to_string()), replies);
    }

    /// Each request received so far, in order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state
            .lock()
            .expect("test server state")
            .requests
            .clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop.
        let _ = TcpStream::connect(self.addr);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

fn serve(stream: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let Some(request) = read_request(&mut reader)? else {
        return Ok(());
    };
    let route_path = request.path.split('?').next().unwrap_or("").to_string();
    let reply = {
        let mut state = state.lock().expect("test server state");
        state.requests.push(request.clone());
        state
            .routes
            .get_mut(&(request.method.clone(), route_path))
            .map(|replies| {
                if replies.len() > 1 {
                    replies.remove(0)
                } else {
                    replies[0].clone()
                }
            })
    }
    .unwrap_or_else(|| Reply::text(404, "no route"));
    if let Some(delay) = reply.delay {
        std::thread::sleep(delay);
    }
    write_reply(stream, &reply)
}

fn read_request(reader: &mut impl BufRead) -> std::io::Result<Option<RecordedRequest>> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let (method, path) = (method.to_string(), path.to_string());

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let header = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    };

    let body = if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        read_chunked(reader)?
    } else {
        let len: usize = header("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0; len];
        reader.read_exact(&mut body)?;
        body
    };
    Ok(Some(RecordedRequest {
        method,
        path,
        headers,
        body,
        received_at: Instant::now(),
    }))
}

fn read_chunked(reader: &mut impl BufRead) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut size = String::new();
        reader.read_line(&mut size)?;
        let size = size.trim().split(';').next().unwrap_or("");
        let size = usize::from_str_radix(size, 16)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if size == 0 {
            // Trailers, then the empty line.
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 || line.trim_end().is_empty() {
                    return Ok(body);
                }
            }
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        let mut crlf = [0; 2];
        reader.read_exact(&mut crlf)?;
    }
}

fn write_reply(mut stream: TcpStream, reply: &Reply) -> std::io::Result<()> {
    let len = match &reply.body {
        ReplyBody::Bytes(bytes) => bytes.len() as u64,
        ReplyBody::Large(len) => *len,
    };
    let mut head = format!("HTTP/1.1 {} {}\r\n", reply.status, reason(reply.status));
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "content-length: {len}\r\nconnection: close\r\n\r\n"
    ));
    stream.write_all(head.as_bytes())?;
    match &reply.body {
        ReplyBody::Bytes(bytes) => stream.write_all(bytes)?,
        ReplyBody::Large(len) => {
            let mut chunk = Vec::with_capacity(64 * 1024);
            let mut i = 0u64;
            while i < *len {
                chunk.clear();
                let end = (*len).min(i + 64 * 1024);
                chunk.extend((i..end).map(large_body_byte));
                stream.write_all(&chunk)?;
                i = end;
            }
        }
    }
    stream.flush()?;
    stream.shutdown(Shutdown::Write)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// Send `raw` and read the whole answer: (status, headers, body).
    fn exchange(server: &TestServer, raw: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let mut stream = TcpStream::connect(server.addr()).unwrap();
        stream.write_all(raw).unwrap();
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).unwrap();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (n, v) = line.split_once(':').unwrap();
            headers.push((n.trim().to_string(), v.trim().to_string()));
        }
        let mut body = Vec::new();
        reader.read_to_end(&mut body).unwrap();
        (status, headers, body)
    }

    fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn it_answers_a_set_status_headers_and_a_json_body() {
        let server = TestServer::start();
        server.on(
            "GET",
            "/items",
            Reply::json(201, &serde_json::json!({"ok": true})).header("x-request-id", "r-1"),
        );
        let (status, headers, body) = exchange(
            &server,
            b"GET /items?page=2 HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\n\r\n",
        );
        assert_eq!(status, 201);
        assert_eq!(header(&headers, "x-request-id"), Some("r-1"));
        assert_eq!(header(&headers, "content-type"), Some("application/json"));
        assert_eq!(body, br#"{"ok":true}"#);

        let seen = server.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].path, "/items?page=2");
        assert_eq!(seen[0].header("authorization"), Some("Bearer t"));
    }

    #[test]
    fn it_records_a_fixed_length_and_a_chunked_body() {
        let server = TestServer::start();
        server.on("POST", "/hook", Reply::status(204));
        let (status, _, body) = exchange(
            &server,
            b"POST /hook HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello",
        );
        assert_eq!((status, body.len()), (204, 0));
        exchange(
            &server,
            b"POST /hook HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n4;x=y\r\ndefg\r\n0\r\n\r\n",
        );
        let seen = server.requests();
        assert_eq!(seen[0].body_text(), "hello");
        assert_eq!(seen[1].body_text(), "abcdefg");
    }

    #[test]
    fn it_answers_a_429_with_retry_after() {
        let server = TestServer::start();
        server.on("GET", "/busy", Reply::rate_limited("30"));
        let (status, headers, _) = exchange(&server, b"GET /busy HTTP/1.1\r\n\r\n");
        assert_eq!(status, 429);
        assert_eq!(header(&headers, "retry-after"), Some("30"));
    }

    /// CLOACINA-T-1354: replies in order, the last one repeated, and the
    /// time of each request.
    #[test]
    fn it_answers_a_sequence_in_order_and_repeats_the_last() {
        let server = TestServer::start();
        server.on_sequence(
            "GET",
            "/later",
            vec![Reply::rate_limited("3"), Reply::status(204)],
        );
        let statuses: Vec<u16> = (0..3)
            .map(|_| exchange(&server, b"GET /later HTTP/1.1\r\n\r\n").0)
            .collect();
        assert_eq!(statuses, [429, 204, 204]);
        let seen = server.requests();
        assert!(seen[0].received_at <= seen[1].received_at);
        assert!(seen[1].received_at <= seen[2].received_at);
    }

    #[test]
    fn it_answers_a_large_body() {
        let server = TestServer::start();
        let len = 3 * 1024 * 1024 + 7;
        server.on("GET", "/big", Reply::large(200, len));
        let (status, headers, body) = exchange(&server, b"GET /big HTTP/1.1\r\n\r\n");
        assert_eq!(status, 200);
        assert_eq!(
            header(&headers, "content-length"),
            Some(len.to_string().as_str())
        );
        assert_eq!(body.len() as u64, len);
        assert!(
            body.iter()
                .enumerate()
                .all(|(i, b)| *b == large_body_byte(i as u64))
        );
    }

    #[test]
    fn it_waits_before_a_delayed_answer() {
        let server = TestServer::start();
        server.on(
            "GET",
            "/slow",
            Reply::status(200).delay(Duration::from_millis(300)),
        );
        let start = Instant::now();
        let (status, _, _) = exchange(&server, b"GET /slow HTTP/1.1\r\n\r\n");
        assert_eq!(status, 200);
        assert!(start.elapsed() >= Duration::from_millis(300));
    }

    #[test]
    fn a_request_with_no_route_gets_a_404() {
        let server = TestServer::start();
        let (status, _, body) = exchange(&server, b"DELETE /nothing HTTP/1.1\r\n\r\n");
        assert_eq!((status, body.as_slice()), (404, b"no route".as_slice()));
    }

    #[test]
    fn it_starts_on_a_set_port() {
        let port = {
            let probe = TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let server = TestServer::start_on(port);
        assert_eq!(server.addr().port(), port);
        server.on("GET", "/ok", Reply::status(204));
        let (status, _, _) = exchange(&server, b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(status, 204);
    }

    #[test]
    fn a_dropped_server_stops() {
        let server = TestServer::start();
        let addr = server.addr();
        drop(server);
        assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err());
    }
}
