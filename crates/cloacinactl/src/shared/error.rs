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

//! The error types and the map to exit codes, by ADR-0003.

use std::fmt;

/// The typed CLI errors. Each variant maps to one exit code.
#[derive(Debug)]
pub(crate) enum CliError {
    /// 1: a mistake of the user (bad flags, validation, bad input).
    UserError(String),
    /// 2: a network error, a server that does not answer, or a transport
    /// failure.
    Network(String),
    /// 3: the resource does not exist. It holds the message of the server.
    NotFound(String),
    /// 4: an auth failure (401/403).
    Auth(String),
    /// 5: the server refused the operation (a 4xx or 5xx of the business
    /// logic).
    ServerReject {
        status: u16,
        body: serde_json::Value,
    },
    /// 1: an IO error, shown to the user.
    Io(std::io::Error),
    /// A raw wrapper for any other error (exit code 1).
    Other(anyhow::Error),
}

impl CliError {
    /// The exit code of this error, by ADR-0003 §6.
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            CliError::UserError(_) => 1,
            CliError::Network(_) => 2,
            CliError::NotFound(_) => 3,
            CliError::Auth(_) => 4,
            CliError::ServerReject { .. } => 5,
            CliError::Io(_) => 1,
            CliError::Other(_) => 1,
        }
    }

    /// Make a `CliError` from a reqwest error. A transport error becomes
    /// Network.
    pub(crate) fn from_reqwest(err: reqwest::Error) -> Self {
        CliError::Network(err.to_string())
    }

    /// Make a `CliError` from the status and body of an HTTP response.
    pub(crate) fn from_status(status: u16, body: serde_json::Value) -> Self {
        match status {
            401 | 403 => CliError::Auth(extract_message(&body)),
            404 => CliError::NotFound(extract_message(&body)),
            400 | 422 => CliError::UserError(extract_message(&body)),
            _ => CliError::ServerReject { status, body },
        }
    }
}

/// CLOACINA-T-0595 / API-06: the standard `ApiError` envelope is
/// `{ code, error }`. See `cloacina-server/src/routes/error.rs`. The `error`
/// field holds the message for a person. `code` is the class for a program.
/// The `x-request-id` response header, not the body, identifies the request.
///
/// This code had fallbacks for old shapes (`{error: {message}}`, bare
/// strings). They hid schema drift, so this code removed them. When the
/// body has no string `error`, the function shows the raw JSON. Then the
/// operator sees the unexpected shape.
fn extract_message(body: &serde_json::Value) -> String {
    body.get("error")
        .and_then(|m| m.as_str())
        .map(String::from)
        .unwrap_or_else(|| body.to_string())
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::UserError(msg) => write!(f, "Error: {msg}"),
            CliError::Network(msg) => write!(f, "Error: network — {msg}"),
            CliError::NotFound(msg) => write!(f, "Error: not found — {msg}"),
            CliError::Auth(msg) => write!(f, "Error: authentication — {msg}"),
            CliError::ServerReject { status, body } => {
                write!(
                    f,
                    "Error: server (HTTP {status}) — {}",
                    extract_message(body)
                )
            }
            CliError::Io(e) => write!(f, "Error: io — {e}"),
            CliError::Other(e) => write!(f, "Error: {e:#}"),
        }
    }
}

impl std::error::Error for CliError {}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError::Io(e)
    }
}

impl From<reqwest::Error> for CliError {
    fn from(e: reqwest::Error) -> Self {
        CliError::from_reqwest(e)
    }
}

impl From<anyhow::Error> for CliError {
    fn from(e: anyhow::Error) -> Self {
        CliError::Other(e)
    }
}

/// CLOACINA-T-0646: the HTTP client is in the published `cloacina-client` crate. Map
/// its errors to the ADR-0003 exit codes of this CLI.
impl From<cloacina_client::ClientError> for CliError {
    fn from(e: cloacina_client::ClientError) -> Self {
        use cloacina_client::ClientError as CE;
        match e {
            CE::Transport(msg) => CliError::Network(msg),
            CE::Auth(detail) => CliError::Auth(detail.message),
            CE::NotFound(msg) => CliError::NotFound(msg),
            CE::InvalidRequest(detail) => CliError::UserError(detail.message),
            CE::Server { status, body } => CliError::ServerReject { status, body },
            CE::Config(msg) => CliError::UserError(msg),
            CE::Ws(msg) => CliError::Network(msg),
            e @ CE::ProtocolVersion { .. } => CliError::Network(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_adr() {
        assert_eq!(CliError::UserError("x".into()).exit_code(), 1);
        assert_eq!(CliError::Network("x".into()).exit_code(), 2);
        assert_eq!(CliError::NotFound("k".into()).exit_code(), 3);
        assert_eq!(CliError::Auth("x".into()).exit_code(), 4);
        assert_eq!(
            CliError::ServerReject {
                status: 500,
                body: serde_json::Value::Null,
            }
            .exit_code(),
            5
        );
    }

    #[test]
    fn from_status_maps_correctly() {
        assert!(matches!(
            CliError::from_status(401, serde_json::Value::Null),
            CliError::Auth(_)
        ));
        assert!(matches!(
            CliError::from_status(404, serde_json::Value::Null),
            CliError::NotFound(_)
        ));
        assert!(matches!(
            CliError::from_status(400, serde_json::Value::Null),
            CliError::UserError(_)
        ));
        assert!(matches!(
            CliError::from_status(500, serde_json::Value::Null),
            CliError::ServerReject { .. }
        ));
    }

    /// CLOACINA-T-1509: a 404 shows the message of the server as it is, not
    /// in quotes after the word "resource".
    #[test]
    fn not_found_shows_the_server_message() {
        let body = serde_json::json!({
            "code": "workflow_not_found",
            "error": "no package is named 'smp_probe'; workflow 'smp_probe' is in package 'smp-probe': use the package name",
        });
        assert_eq!(
            CliError::from_status(404, body).to_string(),
            "Error: not found — no package is named 'smp_probe'; workflow 'smp_probe' is in \
             package 'smp-probe': use the package name"
        );
        let from_client: CliError =
            cloacina_client::ClientError::NotFound("workflow 'x' not found".into()).into();
        assert_eq!(
            from_client.to_string(),
            "Error: not found — workflow 'x' not found"
        );
    }

    #[test]
    fn message_extraction_prefers_structured_error() {
        let body = serde_json::json!({"error": {"message": "bad input"}});
        let err = CliError::from_status(400, body);
        assert!(err.to_string().contains("bad input"));
    }
}
