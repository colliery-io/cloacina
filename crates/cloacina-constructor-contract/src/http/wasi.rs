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

//! The WASI 0.3 transport of [`send`]: `wasi:http/client@0.3.0` through the
//! `wasip3` crate. Built only for `wasm32-wasip3`.
//!
//! It is not `fidius_guest::http::p3`, because that client reads the whole
//! body into memory. This one streams the body into a [`BodySink`].

use core::future::Future;
use core::pin::pin;
use core::task::Poll;

use wasip3::http::client;
use wasip3::http::types::{
    ErrorCode, Fields, Method, Request as WasiRequest, RequestOptions, Response as WasiResponse,
    Scheme,
};
use wasip3::wit_bindgen::StreamResult;

use super::{Body, BodySink, HttpError, HttpErrorKind, INLINE_LIMIT, Request, Response};

/// The size of one read of the response body.
const READ_CHUNK: usize = 64 * 1024;

/// Send `request` and read its response.
///
/// Gives a [`Response`] for any status: call
/// [`Response::error_for_status`] to fail on a status from 400 to 599. The
/// body follows the rules of the module docs.
pub async fn send(request: Request) -> Result<Response, HttpError> {
    let label = request.label();
    let invalid = |what: &str| HttpError::new(HttpErrorKind::Invalid, format!("{label}: {what}"));

    let (scheme, rest) = if let Some(rest) = request.url.strip_prefix("http://") {
        (Scheme::Http, rest)
    } else if let Some(rest) = request.url.strip_prefix("https://") {
        (Scheme::Https, rest)
    } else {
        return Err(invalid("the URL must start with http:// or https://"));
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) if rest[i..].starts_with('?') => (&rest[..i], format!("/{}", &rest[i..])),
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(invalid("the URL has no host"));
    }

    let method = match request.method.as_str() {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "DELETE" => Method::Delete,
        "PATCH" => Method::Patch,
        "OPTIONS" => Method::Options,
        "" => return Err(invalid("the method is empty")),
        other => Method::Other(other.to_string()),
    };

    let headers = Fields::new();
    for (name, value) in &request.headers {
        headers
            .append(name, value.as_bytes())
            .map_err(|e| invalid(&format!("header `{name}`: {e:?}")))?;
    }

    // wasi:http durations are nanoseconds: one bound for the connect, the
    // first byte and each wait between bytes.
    let options = request.timeout.map(|d| {
        let ns = d.as_nanos().min(u64::MAX as u128) as u64;
        let options = RequestOptions::new();
        let _ = options.set_connect_timeout(Some(ns));
        let _ = options.set_first_byte_timeout(Some(ns));
        let _ = options.set_between_bytes_timeout(Some(ns));
        options
    });

    let (body_tx, body_rx) = if request.body.is_empty() {
        (None, None)
    } else {
        let (tx, rx) = wasip3::wit_stream::new::<u8>();
        (Some(tx), Some(rx))
    };
    let (trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
    drop(trailers_tx);
    let (wasi_request, _transmitted) = WasiRequest::new(headers, body_rx, trailers_rx, options);
    wasi_request
        .set_method(&method)
        .map_err(|()| invalid("the method is not valid"))?;
    wasi_request
        .set_scheme(Some(&scheme))
        .map_err(|()| invalid("the scheme is not valid"))?;
    wasi_request
        .set_authority(Some(authority))
        .map_err(|()| invalid("the host is not valid"))?;
    wasi_request
        .set_path_with_query(Some(&path))
        .map_err(|()| invalid("the path is not valid"))?;

    let body = request.body;
    let write_body = async move {
        if let Some(mut tx) = body_tx
            && !tx.write_all(body).await.is_empty()
        {
            return Err(());
        }
        Ok(())
    };
    let (sent, written) = join(client::send(wasi_request), write_body).await;
    let response = sent.map_err(|code| transport_error(&label, &code))?;
    if written.is_err() {
        return Err(HttpError::new(
            HttpErrorKind::Connection,
            format!("{label}: the server stopped reading the request body"),
        ));
    }

    read_response(label, request.large_body_dir.as_deref(), response).await
}

async fn read_response(
    label: String,
    dir: Option<&std::path::Path>,
    response: WasiResponse,
) -> Result<Response, HttpError> {
    let status = response.get_status_code();
    let headers: Vec<(String, String)> = response
        .get_headers()
        .copy_all()
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_ascii_lowercase(),
                String::from_utf8_lossy(&v).into_owned(),
            )
        })
        .collect();
    let is_error = (400..600).contains(&status);

    // Dropping the writer of `res` tells the host the response was handled.
    let (res_tx, res_rx) = wasip3::wit_future::new(|| Ok(()));
    let (mut stream, trailers) = WasiResponse::consume_body(response, res_rx);
    drop(res_tx);

    let name = format!(
        "http-{:016x}.body",
        wasip3::random::random::get_random_u64()
    );
    // An error body is never written to a file.
    let mut sink = BodySink::new(label.clone(), if is_error { None } else { dir }, name);
    let mut truncated = false;
    loop {
        let (result, chunk) = stream.read(Vec::with_capacity(READ_CHUNK)).await;
        if is_error && sink.len() as usize + chunk.len() > INLINE_LIMIT {
            let room = INLINE_LIMIT - sink.len() as usize;
            sink.push(&chunk[..room])?;
            truncated = true;
            break;
        }
        sink.push(&chunk)?;
        match result {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped | StreamResult::Cancelled => break,
        }
    }
    if truncated {
        drop(stream);
        drop(trailers);
    } else {
        trailers
            .await
            .map_err(|code| transport_error(&label, &code))?;
    }
    let body: Body = sink.finish()?;
    Ok(Response {
        status,
        headers,
        body,
        body_truncated: truncated,
        label,
    })
}

/// A clear error for a `wasi:http` error code.
fn transport_error(label: &str, code: &ErrorCode) -> HttpError {
    use HttpErrorKind::{Connection, Denied, Timeout};
    let (kind, what) = match code {
        ErrorCode::HttpRequestDenied => (
            Denied,
            "the host refused the request: the member's `http` grant does not name this host"
                .to_string(),
        ),
        ErrorCode::DnsTimeout => (Timeout, "the DNS lookup timed out".to_string()),
        ErrorCode::DnsError(e) => (
            Connection,
            format!(
                "the DNS lookup failed ({})",
                e.rcode.as_deref().unwrap_or("no code")
            ),
        ),
        ErrorCode::DestinationNotFound => (Connection, "the host was not found".to_string()),
        ErrorCode::DestinationUnavailable => (Connection, "the host is not available".to_string()),
        ErrorCode::DestinationIpProhibited | ErrorCode::DestinationIpUnroutable => {
            (Connection, "the host address cannot be reached".to_string())
        }
        ErrorCode::ConnectionRefused => (Connection, "the connection was refused".to_string()),
        ErrorCode::ConnectionTerminated => {
            (Connection, "the connection was closed early".to_string())
        }
        ErrorCode::ConnectionTimeout => (Timeout, "the connect timed out".to_string()),
        ErrorCode::ConnectionReadTimeout | ErrorCode::HttpResponseTimeout => {
            (Timeout, "the response timed out".to_string())
        }
        ErrorCode::ConnectionWriteTimeout => (Timeout, "the request timed out".to_string()),
        ErrorCode::TlsCertificateError => (
            Connection,
            "TLS: the server certificate is not trusted".to_string(),
        ),
        ErrorCode::TlsProtocolError => (Connection, "TLS: protocol error".to_string()),
        ErrorCode::TlsAlertReceived(alert) => (
            Connection,
            format!(
                "TLS: the server sent an alert ({})",
                alert.alert_message.as_deref().unwrap_or("no message")
            ),
        ),
        ErrorCode::HttpResponseIncomplete => (Connection, "the response ended early".to_string()),
        ErrorCode::InternalError(Some(text)) => (Connection, format!("connection error: {text}")),
        other => (Connection, format!("connection error: {other:?}")),
    };
    HttpError::new(kind, format!("{label}: {what}"))
}

/// Drive two futures at the same time: the request and its body.
async fn join<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let mut a = pin!(a);
    let mut b = pin!(b);
    let mut out_a = None;
    let mut out_b = None;
    core::future::poll_fn(|cx| {
        if out_a.is_none()
            && let Poll::Ready(v) = a.as_mut().poll(cx)
        {
            out_a = Some(v);
        }
        if out_b.is_none()
            && let Poll::Ready(v) = b.as_mut().poll(cx)
        {
            out_b = Some(v);
        }
        match (out_a.take(), out_b.take()) {
            (Some(a), Some(b)) => Poll::Ready((a, b)),
            (a, b) => {
                out_a = a;
                out_b = b;
                Poll::Pending
            }
        }
    })
    .await
}
