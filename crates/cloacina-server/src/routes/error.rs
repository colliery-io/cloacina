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

//! The standard API error answers.
//!
//! All REST API errors use [`ApiError`]. Thus each error answer is consistent,
//! machine-readable, and has a request correlation id.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

/// The standard API error answer.
///
/// All error responses follow this format:
/// ```json
/// {
///   "error": "human-readable message",
///   "code": "machine_readable_code"
/// }
/// ```
///
/// The request id goes in the `x-request-id` response header (set by
/// request_id_middleware), not in the response body.
#[derive(Debug)]
pub struct ApiError {
    /// The HTTP status of the response.
    pub status: StatusCode,
    /// The machine-readable code, in the `code` field of the body.
    pub code: &'static str,
    /// The human-readable message, in the `error` field of the body.
    pub message: String,
}

impl ApiError {
    /// Makes an API error.
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    // -- Common error constructors --

    /// Makes an error with the status 400 Bad Request and `code`.
    pub fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    /// Makes an error with the status 404 Not Found and `code`.
    pub fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }

    /// Makes an error with the status 403 Forbidden and `code`.
    pub fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, message)
    }

    /// 409: the request conflicts with the current state. An example is a named
    /// workflow instance with a name that is already in use (CLOACINA-T-0894).
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    /// Makes an error with the status 401 Unauthorized and the code `unauthorized`.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }

    /// Makes an error with the status 500 and the code `internal_error`. The
    /// caller sees `message`. For the text of an internal error, use
    /// [`ApiError::internal_logged`].
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
    }

    /// 500 for a failure whose detail must not reach the caller: the text of a
    /// database, pool or other internal error (CLOACINA-T-1035).
    ///
    /// The body holds `what` (a fixed text that names the operation) and nothing
    /// of `detail`. The function logs `detail` at error level in the request span.
    /// Thus the log line carries the request id that the `x-request-id` response
    /// header gives the caller.
    pub fn internal_logged(what: &str, detail: impl std::fmt::Display) -> Self {
        tracing::error!(error = %detail, "{what}");
        Self::internal(internal_message(what))
    }
}

/// The body text of [`ApiError::internal_logged`].
pub(crate) fn internal_message(what: &str) -> String {
    format!(
        "internal error: {what}; the server log has the detail under this response's x-request-id"
    )
}

/// The code of an [`ApiError`], in the extensions of its response. The
/// authorization middleware reads it for the audit row of a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ErrorCode(pub(crate) &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = cloacina_api_types::ErrorBody {
            error: self.message,
            code: self.code.to_string(),
        };
        let mut response = (self.status, Json(body)).into_response();
        response.extensions_mut().insert(ErrorCode(self.code));
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1035: the text of the cause never reaches the body.
    #[test]
    fn internal_logged_keeps_the_detail_out_of_the_body() {
        let detail = "duplicate key value violates unique constraint \"api_keys_pkey\"";
        let e = ApiError::internal_logged("failed to list tenants", detail);
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(e.code, "internal_error");
        assert!(e.message.contains("failed to list tenants"));
        assert!(e.message.contains("x-request-id"));
        assert!(!e.message.contains("duplicate key"));
        assert!(!e.message.contains("api_keys_pkey"));
    }
}
