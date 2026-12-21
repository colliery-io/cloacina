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

//! The shared base of the HTTP providers (CLOACINA-T-1334, COLLIERY-I-0698).
//!
//! Turn it on with the feature `http`. A provider built for `wasm32-wasip3`
//! sends a request with `send` (an `async fn`). The request goes through the
//! WASI 0.3 `wasi:http/client` interface, so the host checks it against the
//! member's `http` grant before it leaves the process. There is no native
//! build.
//!
//! # The rules
//!
//! | Case | Result |
//! |---|---|
//! | A body of at most [`INLINE_LIMIT`] (1 MiB) | [`Body::Inline`] |
//! | A larger body, with [`Request::large_body_dir`] set | the body goes to a file in that directory: [`Body::File`] |
//! | A larger body, with no directory | [`HttpErrorKind::TooLarge`] |
//! | Status 429 | [`Response::error_for_status`] fails with the `Retry-After` wait |
//! | Another status from 400 to 599 | [`Response::error_for_status`] fails with the status and a body excerpt |
//! | A refused connection, a DNS error, a TLS error | [`HttpErrorKind::Connection`] |
//! | A timeout | [`HttpErrorKind::Timeout`] |
//! | A host that the `http` grant does not name | [`HttpErrorKind::Denied`] |
//!
//! The call does not retry. A failed call fails the task, and the retry policy
//! of the task decides (COLLIERY-I-0698, H4). A 429 has one more rule
//! (CLOACINA-T-1354): its error tells the host how to retry. The method
//! [`HttpError::into_constructor_error`] with `retry_on_429` false (the
//! default, and what `?` gives) asks for no retry. With true, it asks for a
//! retry after the `Retry-After` wait. The call does not follow redirects: a
//! 3xx status comes back as a response.
//!
//! For a status from 400 to 599, the call reads at most [`INLINE_LIMIT`] bytes
//! of the body, and the body never goes to a file.
//!
//! An error message names the method and the host of the request, never its
//! path or query. A URL can hold a secret (a webhook URL, for example).
//!
//! # The large-body file
//!
//! The file is `<large_body_dir>/http-<16 hex digits>.body`. The call writes it
//! as `<name>.part`, and renames it when the body is complete. So a reader never
//! sees half a file. The member needs a read-write `fs` grant on the
//! directory: `fs = ["rw:<dir>"]`. Nothing deletes the file: the next task
//! reads it, and the workflow cleans the directory.
//!
//! [`INLINE_LIMIT`]: <crate::http::INLINE_LIMIT>
//! [`Body::Inline`]: <crate::http::Body::Inline>
//! [`Body::File`]: <crate::http::Body::File>
//! [`Request::large_body_dir`]: <crate::http::Request::large_body_dir>
//! [`HttpErrorKind::TooLarge`]: <crate::http::HttpErrorKind::TooLarge>
//! [`Response::error_for_status`]: <crate::http::Response::error_for_status>
//! [`HttpErrorKind::Connection`]: <crate::http::HttpErrorKind::Connection>
//! [`HttpErrorKind::Timeout`]: <crate::http::HttpErrorKind::Timeout>
//! [`HttpErrorKind::Denied`]: <crate::http::HttpErrorKind::Denied>
//! [`HttpError::into_constructor_error`]: <crate::http::HttpError::into_constructor_error>

use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::ConstructorError;

#[cfg(all(target_arch = "wasm32", target_env = "p3"))]
mod wasi;
#[cfg(all(target_arch = "wasm32", target_env = "p3"))]
pub use wasi::send;

/// The largest body that stays in memory and goes into the context: 1 MiB.
pub const INLINE_LIMIT: usize = 1 << 20;

/// The most bytes of an error body that go into an error message.
pub const EXCERPT_LIMIT: usize = 256;

/// An outbound request.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// The method in upper case, for example `GET` or `POST`.
    pub method: String,
    /// The full URL: `http://host[:port]/path?query` or `https://...`.
    pub url: String,
    /// The request headers, as (name, value) pairs.
    pub headers: Vec<(String, String)>,
    /// The request body. Empty for no body.
    pub body: Vec<u8>,
    /// The limit for the connect, the first byte and each wait between bytes.
    /// `None`: the host's default.
    pub timeout: Option<Duration>,
    /// The directory for a body larger than [`INLINE_LIMIT`]. `None`: a larger
    /// body fails the call.
    pub large_body_dir: Option<PathBuf>,
}

impl Request {
    /// A request with `method` to `url`, with no headers and no body.
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into().to_ascii_uppercase(),
            url: url.into(),
            ..Self::default()
        }
    }

    /// Add a header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Set the body.
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// Set the timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Set the directory for a large body.
    pub fn large_body_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.large_body_dir = Some(dir.into());
        self
    }

    /// `<METHOD> <scheme>://<host>`: how an error names the request.
    pub fn label(&self) -> String {
        format!("{} {}", self.method, url_origin(&self.url))
    }
}

/// The scheme and the host (with the port) of `url`, with no user, path or
/// query.
fn url_origin(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        None => return "<no scheme>".to_string(),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}://{host}")
}

/// A response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// A body of at most [`INLINE_LIMIT`] bytes.
    Inline(Vec<u8>),
    /// A larger body, in this file.
    File {
        /// The file.
        path: PathBuf,
        /// The size of the body in bytes.
        len: u64,
    },
}

impl Body {
    /// The bytes of an inline body. `None` for a file.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Body::Inline(bytes) => Some(bytes),
            Body::File { .. } => None,
        }
    }

    /// The size of the body in bytes.
    pub fn len(&self) -> u64 {
        match self {
            Body::Inline(bytes) => bytes.len() as u64,
            Body::File { len, .. } => *len,
        }
    }

    /// `true` for an empty body.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A response.
#[derive(Debug, Clone)]
pub struct Response {
    /// The status code.
    pub status: u16,
    /// The response headers, as (name, value) pairs. The names are in lower
    /// case.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Body,
    /// `true` when the call read only the first [`INLINE_LIMIT`] bytes of an
    /// error body.
    pub body_truncated: bool,
    /// `<METHOD> <scheme>://<host>` of the request, for error messages.
    pub label: String,
}

impl Response {
    /// The value of the first header named `name` (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// `true` for a status from 200 to 299.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Fail for a status from 400 to 599 (see [`status_error`]).
    ///
    /// # Errors
    ///
    /// Returns the [`HttpError`] of [`status_error`] when the status is from
    /// 400 to 599.
    pub fn error_for_status(&self) -> Result<(), HttpError> {
        let excerpt = self.body.as_bytes().unwrap_or(&[]);
        match status_error(
            &self.label,
            self.status,
            self.header("retry-after"),
            excerpt,
        ) {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

/// What kind of failure an [`HttpError`] is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpErrorKind {
    /// Status 429. `retry_after` holds the `Retry-After` header, if any.
    RateLimited {
        /// The `Retry-After` header.
        retry_after: Option<String>,
    },
    /// A status from 400 to 599, other than 429.
    Status(u16),
    /// No connection: DNS, a refused connection, a reset, TLS.
    Connection,
    /// A timeout.
    Timeout,
    /// The host refused the request: the `http` grant does not name it.
    Denied,
    /// A body larger than [`INLINE_LIMIT`], with no directory for it.
    TooLarge,
    /// The call could not write the large-body file.
    File,
    /// The request is not valid (a URL, a method, a header).
    Invalid,
}

/// A failed call. Its message is ready to show to a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpError {
    /// The kind of failure.
    pub kind: HttpErrorKind,
    /// The message.
    pub message: String,
}

impl HttpError {
    /// An error of `kind` with `message`.
    pub fn new(kind: HttpErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

impl HttpError {
    /// The member's error, with the retry hint of a 429 (CLOACINA-T-1354).
    ///
    /// - A 429 with `retry_on_429` false: [`RetryHint::Never`]; the task fails
    ///   with no retry.
    /// - A 429 with `retry_on_429` true: [`RetryHint::After`] the `Retry-After`
    ///   wait (seconds, or an HTTP date from now). The wait is 0 when the header
    ///   is missing or not valid; then the delay of the retry policy applies.
    ///   The retry policy still decides whether to retry.
    /// - Any other error: no hint; the retry policy decides.
    ///
    /// [`RetryHint::Never`]: crate::RetryHint::Never
    /// [`RetryHint::After`]: crate::RetryHint::After
    pub fn into_constructor_error(self, retry_on_429: bool) -> ConstructorError {
        let hint = match &self.kind {
            HttpErrorKind::RateLimited { .. } if !retry_on_429 => Some(crate::RetryHint::Never),
            HttpErrorKind::RateLimited { retry_after } => Some(crate::RetryHint::After {
                secs: retry_after
                    .as_deref()
                    .and_then(|v| retry_after_secs(v, std::time::SystemTime::now()))
                    .unwrap_or(0),
            }),
            _ => None,
        };
        ConstructorError::msg(self.message).with_retry_hint(hint)
    }
}

/// `?` on an [`HttpError`]: [`HttpError::into_constructor_error`] with
/// `retry_on_429` false, so the host does not retry a 429.
impl From<HttpError> for ConstructorError {
    fn from(err: HttpError) -> Self {
        err.into_constructor_error(false)
    }
}

/// The wait of a `Retry-After` value in seconds from `now`: a number of
/// seconds, or an HTTP date (`Wed, 21 Oct 2026 07:28:00 GMT`). A date in the
/// past is 0. `None` for a value that is neither.
pub fn retry_after_secs(value: &str, now: std::time::SystemTime) -> Option<u64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse().ok();
    }
    let at = http_date_secs(value)?;
    let now = now.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(at.saturating_sub(now))
}

/// The Unix time of an IMF-fixdate (RFC 9110): `Sun, 06 Nov 1994 08:49:37 GMT`.
fn http_date_secs(value: &str) -> Option<u64> {
    let (_, rest) = value.split_once(", ")?;
    let mut parts = rest.split(' ');
    let day: u64 = parts.next()?.parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: u64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let (h, m, s): (u64, u64, u64) = (
        clock.next()?.parse().ok()?,
        clock.next()?.parse().ok()?,
        clock.next()?.parse().ok()?,
    );
    if parts.next()? != "GMT" || parts.next().is_some() || year < 1970 {
        return None;
    }
    if !(1..=31).contains(&day) || h > 23 || m > 59 || s > 60 {
        return None;
    }
    // Days from 1970-01-01 to the date (the civil-from-days rule, inverted).
    let (y, mo) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * mo + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = (era * 146_097 + doe).checked_sub(719_468)?;
    Some(days * 86_400 + h * 3_600 + m * 60 + s)
}

/// The error for `status`, or `None` when the status is not from 400 to 599.
///
/// - 429: the message names the `Retry-After` wait, in seconds or as a date.
/// - Another status from 400 to 599: the message holds the status and the
///   first [`EXCERPT_LIMIT`] bytes of `body` (lossy UTF-8, on one line).
pub fn status_error(
    label: &str,
    status: u16,
    retry_after: Option<&str>,
    body: &[u8],
) -> Option<HttpError> {
    if !(400..600).contains(&status) {
        return None;
    }
    if status == 429 {
        let retry_after = retry_after.map(|v| v.trim().to_string());
        let wait = match retry_after.as_deref() {
            Some(v) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => {
                format!("the server asks to wait {v} seconds (Retry-After: {v})")
            }
            Some(v) if !v.is_empty() => {
                format!("the server asks to wait until {v} (Retry-After: {v})")
            }
            _ => "the response has no Retry-After header".to_string(),
        };
        return Some(HttpError::new(
            HttpErrorKind::RateLimited { retry_after },
            format!("{label}: rate limited (HTTP 429): {wait}"),
        ));
    }
    let message = match excerpt(body) {
        Some(text) => format!("{label}: HTTP {status}: {text}"),
        None => format!("{label}: HTTP {status} with an empty body"),
    };
    Some(HttpError::new(HttpErrorKind::Status(status), message))
}

/// The first [`EXCERPT_LIMIT`] bytes of `body` as one line of text, with `...`
/// when the body is longer. `None` for an empty body.
fn excerpt(body: &[u8]) -> Option<String> {
    if body.is_empty() {
        return None;
    }
    let cut = &body[..body.len().min(EXCERPT_LIMIT)];
    let mut text: String = String::from_utf8_lossy(cut)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    text = text.trim().to_string();
    if body.len() > EXCERPT_LIMIT {
        text.push_str("...");
    }
    Some(text)
}

/// Collects a body as it arrives: in memory up to [`INLINE_LIMIT`], then in a
/// file under the large-body directory.
///
/// The sink writes the file as `<name>.part`, and [`BodySink::finish`] renames it.
/// A sink that you drop before `finish` deletes its `.part` file.
#[derive(Debug)]
pub struct BodySink {
    label: String,
    dir: Option<PathBuf>,
    name: String,
    memory: Vec<u8>,
    file: Option<(File, PathBuf)>,
    len: u64,
}

impl BodySink {
    /// A sink for the body of the request `label`. A large body goes to
    /// `<dir>/<name>`.
    pub fn new(label: impl Into<String>, dir: Option<&Path>, name: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            dir: dir.map(Path::to_path_buf),
            name: name.into(),
            memory: Vec::new(),
            file: None,
            len: 0,
        }
    }

    /// Add the next bytes of the body.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpError`] of kind `TooLarge` when the body passes the
    /// inline limit and the sink has no directory. Returns an [`HttpError`] too
    /// when a write to the file fails.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), HttpError> {
        self.len += chunk.len() as u64;
        if let Some((file, part)) = self.file.as_mut() {
            return file
                .write_all(chunk)
                .map_err(|e| file_error(&self.label, part, &e));
        }
        if self.memory.len() + chunk.len() <= INLINE_LIMIT {
            self.memory.extend_from_slice(chunk);
            return Ok(());
        }
        let Some(dir) = self.dir.as_ref() else {
            return Err(HttpError::new(
                HttpErrorKind::TooLarge,
                format!(
                    "{}: the response body is larger than {INLINE_LIMIT} bytes (1 MiB) \
                     and the member has no directory for large bodies",
                    self.label
                ),
            ));
        };
        let part = dir.join(format!("{}.part", self.name));
        let mut file = File::create(&part).map_err(|e| file_error(&self.label, &part, &e))?;
        let memory = std::mem::take(&mut self.memory);
        let written = file.write_all(&memory).and_then(|()| file.write_all(chunk));
        let err = written.err().map(|e| file_error(&self.label, &part, &e));
        // Kept even on an error, so that `Drop` deletes the `.part` file.
        self.file = Some((file, part));
        err.map_or(Ok(()), Err)
    }

    /// The size of the body so far, in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// `true` when no bytes came yet.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// End the body: [`Body::Inline`], or [`Body::File`] after the rename of
    /// the `.part` file.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpError`] when the flush or the rename of the `.part`
    /// file fails. The sink then deletes the `.part` file.
    pub fn finish(mut self) -> Result<Body, HttpError> {
        let Some((mut file, part)) = self.file.take() else {
            return Ok(Body::Inline(std::mem::take(&mut self.memory)));
        };
        let path = part.with_file_name(&self.name);
        let done = file
            .flush()
            .and_then(|()| {
                drop(file);
                std::fs::rename(&part, &path)
            })
            .map_err(|e| file_error(&self.label, &path, &e));
        if done.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        done?;
        Ok(Body::File {
            path,
            len: self.len,
        })
    }
}

impl Drop for BodySink {
    fn drop(&mut self) {
        if let Some((file, part)) = self.file.take() {
            drop(file);
            let _ = std::fs::remove_file(part);
        }
    }
}

fn file_error(label: &str, path: &Path, err: &std::io::Error) -> HttpError {
    HttpError::new(
        HttpErrorKind::File,
        format!(
            "{label}: cannot write the large-body file {}: {err} \
             (the member needs a read-write `fs` grant on the directory)",
            path.display()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LABEL: &str = "GET http://127.0.0.1:1";

    #[test]
    fn the_label_holds_no_path_query_or_user() {
        let req = Request::new(
            "post",
            "https://user:pw@hooks.example.com/services/T0/B0/secret?x=1",
        );
        assert_eq!(req.label(), "POST https://hooks.example.com");
        assert_eq!(url_origin("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
    }

    #[test]
    fn a_status_below_400_is_no_error() {
        for status in [100, 200, 204, 301, 304, 399] {
            assert!(
                status_error(LABEL, status, None, b"x").is_none(),
                "{status}"
            );
        }
    }

    #[test]
    fn a_429_names_the_wait() {
        let err = status_error(LABEL, 429, Some("30"), b"").unwrap();
        assert_eq!(
            err.kind,
            HttpErrorKind::RateLimited {
                retry_after: Some("30".into())
            }
        );
        assert!(err.message.contains("wait 30 seconds"), "{}", err.message);

        let date = "Wed, 21 Oct 2026 07:28:00 GMT";
        let err = status_error(LABEL, 429, Some(date), b"").unwrap();
        assert!(
            err.message.contains(&format!("until {date}")),
            "{}",
            err.message
        );

        let err = status_error(LABEL, 429, None, b"").unwrap();
        assert!(err.message.contains("no Retry-After"), "{}", err.message);
    }

    /// CLOACINA-T-1354: by default the host does not retry a 429. With
    /// `retry_on_429`, it retries after the `Retry-After` wait.
    #[test]
    fn a_429_gives_its_retry_hint() {
        use crate::RetryHint;
        let err = || status_error(LABEL, 429, Some("30"), b"").unwrap();

        let default: ConstructorError = err().into();
        assert_eq!(default.retry_hint, Some(RetryHint::Never));
        assert!(default.message.contains("HTTP 429"), "{}", default.message);
        assert!(
            default.message.contains("Retry-After: 30"),
            "{}",
            default.message
        );
        assert_eq!(
            err().into_constructor_error(false).retry_hint,
            Some(RetryHint::Never)
        );
        assert_eq!(
            err().into_constructor_error(true).retry_hint,
            Some(RetryHint::After { secs: 30 })
        );
        // No header: the policy delay applies.
        let bare = status_error(LABEL, 429, None, b"").unwrap();
        assert_eq!(
            bare.into_constructor_error(true).retry_hint,
            Some(RetryHint::After { secs: 0 })
        );
        // Another status: no hint, either way.
        for on in [false, true] {
            let e = status_error(LABEL, 503, None, b"").unwrap();
            assert_eq!(e.into_constructor_error(on).retry_hint, None);
        }
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        use std::time::{Duration, UNIX_EPOCH};
        // 2026-10-21T07:28:00Z
        let at = UNIX_EPOCH + Duration::from_secs(1_792_567_680);
        assert_eq!(
            http_date_secs("Wed, 21 Oct 2026 07:28:00 GMT"),
            Some(1_792_567_680)
        );
        assert_eq!(http_date_secs("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(
            http_date_secs("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(retry_after_secs(" 120 ", at), Some(120));
        let before = at - Duration::from_secs(90);
        assert_eq!(
            retry_after_secs("Wed, 21 Oct 2026 07:28:00 GMT", before),
            Some(90)
        );
        let after = at + Duration::from_secs(5);
        assert_eq!(
            retry_after_secs("Wed, 21 Oct 2026 07:28:00 GMT", after),
            Some(0)
        );
        assert_eq!(retry_after_secs("soon", at), None);
        assert_eq!(retry_after_secs("", at), None);
        assert_eq!(retry_after_secs("Wed, 21 Foo 2026 07:28:00 GMT", at), None);
    }

    #[test]
    fn a_4xx_or_5xx_has_the_status_and_an_excerpt() {
        let err = status_error(LABEL, 404, None, b"{\"error\":\n\"no such thing\"}").unwrap();
        assert_eq!(err.kind, HttpErrorKind::Status(404));
        assert_eq!(
            err.message,
            "GET http://127.0.0.1:1: HTTP 404: {\"error\": \"no such thing\"}"
        );

        let long = vec![b'a'; 1000];
        let err = status_error(LABEL, 503, None, &long).unwrap();
        assert!(
            err.message
                .ends_with(&format!("{}...", "a".repeat(EXCERPT_LIMIT)))
        );

        let err = status_error(LABEL, 500, None, b"").unwrap();
        assert!(err.message.ends_with("HTTP 500 with an empty body"));
    }

    #[test]
    fn a_body_up_to_1_mib_stays_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = BodySink::new(LABEL, Some(dir.path()), "b.body");
        sink.push(&vec![1u8; INLINE_LIMIT - 1]).unwrap();
        sink.push(&[2u8]).unwrap();
        let body = sink.finish().unwrap();
        assert_eq!(body.len(), INLINE_LIMIT as u64);
        assert!(body.as_bytes().is_some());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_larger_body_goes_to_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = BodySink::new(LABEL, Some(dir.path()), "b.body");
        let mut expected = Vec::new();
        for i in 0..40u8 {
            let chunk = vec![i; 64 * 1024];
            sink.push(&chunk).unwrap();
            expected.extend_from_slice(&chunk);
        }
        let body = sink.finish().unwrap();
        let path = dir.path().join("b.body");
        assert_eq!(
            body,
            Body::File {
                path: path.clone(),
                len: expected.len() as u64
            }
        );
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        assert!(!dir.path().join("b.body.part").exists());
    }

    #[test]
    fn a_larger_body_with_no_directory_fails() {
        let mut sink = BodySink::new(LABEL, None, "b.body");
        let err = sink.push(&vec![0u8; INLINE_LIMIT + 1]).unwrap_err();
        assert_eq!(err.kind, HttpErrorKind::TooLarge);
        assert!(
            err.message.contains("larger than 1048576 bytes"),
            "{}",
            err.message
        );
    }

    #[test]
    fn a_dropped_sink_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = BodySink::new(LABEL, Some(dir.path()), "b.body");
        sink.push(&vec![0u8; INLINE_LIMIT + 1]).unwrap();
        assert!(dir.path().join("b.body.part").exists());
        drop(sink);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_directory_names_the_path_and_the_grant() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-dir");
        let mut sink = BodySink::new(LABEL, Some(&missing), "b.body");
        let err = sink.push(&vec![0u8; INLINE_LIMIT + 1]).unwrap_err();
        assert_eq!(err.kind, HttpErrorKind::File);
        assert!(err.message.contains("no-such-dir"), "{}", err.message);
        assert!(err.message.contains("`fs` grant"), "{}", err.message);
    }
}
