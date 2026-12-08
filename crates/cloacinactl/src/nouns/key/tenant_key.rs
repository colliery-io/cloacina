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

//! `key create --tenant <name>`: a key of that tenant, made through
//! `POST /v1/tenants/{tenant_id}/keys` (CLOACINA-T-1140).

use crate::OutputFormat;
use crate::shared::client::CliClient;
use crate::shared::error::CliError;
use crate::shared::render;

/// The route that makes a key of `tenant`.
pub(super) fn tenant_keys_path(tenant: &str) -> String {
    format!("/v1/tenants/{tenant}/keys")
}

/// Make the key `name` with `role` in `tenant`, with the optional expiry
/// (CLOACINA-T-1083), and show it once.
pub(super) async fn create(
    client: &CliClient,
    tenant: &str,
    name: &str,
    role: &str,
    expires_at: Option<&str>,
    max_priority: Option<u8>,
    output: OutputFormat,
) -> Result<(), CliError> {
    let mut body = serde_json::json!({ "name": name, "role": role });
    if let Some(at) = expires_at {
        body["expires_at"] = serde_json::Value::String(at.to_string());
    }
    // CLOACINA-T-1123: the highest priority the key may set.
    if let Some(limit) = max_priority {
        body["max_priority"] = limit.into();
    }
    let resp: serde_json::Value = client.post(&tenant_keys_path(tenant), &body).await?;
    if matches!(output, OutputFormat::Table) {
        let id = resp.get("id").and_then(|v| v.as_str()).unwrap_or("?");
        let plaintext = resp.get("key").and_then(|v| v.as_str()).unwrap_or("<none>");
        let role = resp
            .get("permissions")
            .and_then(|v| v.as_str())
            .unwrap_or(role);
        println!("created key: {plaintext}");
        println!("ID:          {id}");
        println!("tenant:      {tenant}");
        println!("role:        {role}");
        if let Some(at) = resp.get("expires_at").and_then(|v| v.as_str()) {
            println!("expires at:  {at}");
        }
        println!("NOTE: this is the only time the secret will be shown. Save it now.");
        Ok(())
    } else {
        render::object(&resp, output)
    }
}

#[cfg(test)]
mod tests {
    use super::super::KeyCmd;
    use crate::GlobalOpts;
    use clap::Parser;
    use std::io::{BufRead, BufReader, Read, Write};

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        key: KeyCmd,
    }

    /// A server that answers one request with a created key and gives back
    /// the request line and body.
    fn one_request_server() -> (String, std::thread::JoinHandle<(String, String)>) {
        one_request_server_answering(
            "201 Created",
            r#"{"id":"00000000-0000-0000-0000-000000000001","key":"clk_test","name":"acme-ci","permissions":"write"}"#,
        )
    }

    /// A server that answers one request with `status` and the JSON
    /// `answer`, and gives back the request line and body.
    fn one_request_server_answering(
        status: &'static str,
        answer: &'static str,
    ) -> (String, std::thread::JoinHandle<(String, String)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut length = 0usize;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" || header.is_empty() {
                    break;
                }
                if let Some((key, value)) = header.split_once(':')
                    && key.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                answer.len(),
                answer
            )
            .unwrap();
            (
                request_line.trim_end().to_string(),
                String::from_utf8(body).unwrap(),
            )
        });
        (url, handle)
    }

    fn globals(server: &str, tenant: Option<&str>) -> GlobalOpts {
        GlobalOpts {
            verbose: false,
            home: std::path::PathBuf::from("/nonexistent-cloacinactl-home"),
            profile: None,
            server: Some(server.to_string()),
            api_key: Some("clk_admin".to_string()),
            tenant: tenant.map(str::to_string),
            json: true,
            output: None,
            no_color: false,
        }
    }

    async fn request_of(args: &[&str], tenant: Option<&str>) -> (String, serde_json::Value) {
        let (url, server) = one_request_server();
        let cli = Cli::try_parse_from(args).unwrap();
        cli.key.run(&globals(&url, tenant)).await.unwrap();
        let (line, body) = server.join().unwrap();
        (line, serde_json::from_str(&body).unwrap())
    }

    /// CLOACINA-T-1140: the command of step 3 of the multi-tenant how-to makes
    /// a key of the tenant that it names, through the route of the tenant.
    #[tokio::test]
    async fn key_create_with_tenant_uses_the_tenant_route() {
        let (line, body) = request_of(
            &["key", "create", "acme-ci", "--role", "write"],
            Some("acme"),
        )
        .await;
        assert_eq!(line, "POST /v1/tenants/acme/keys HTTP/1.1");
        assert_eq!(
            body,
            serde_json::json!({ "name": "acme-ci", "role": "write" })
        );
    }

    /// `--expires-at` goes to the tenant route too (CLOACINA-T-1083).
    #[tokio::test]
    async fn key_create_with_tenant_sends_the_expiry() {
        let (line, body) = request_of(
            &[
                "key",
                "create",
                "acme-ci",
                "--role",
                "write",
                "--expires-at",
                "2027-01-31T00:00:00Z",
            ],
            Some("acme"),
        )
        .await;
        assert_eq!(line, "POST /v1/tenants/acme/keys HTTP/1.1");
        assert_eq!(
            body,
            serde_json::json!({
                "name": "acme-ci",
                "role": "write",
                "expires_at": "2027-01-31T00:00:00Z"
            })
        );
    }

    /// CLOACINA-T-1123: `--max-priority` goes to the tenant route.
    #[tokio::test]
    async fn key_create_with_tenant_sends_the_priority_limit() {
        let (line, body) = request_of(
            &[
                "key",
                "create",
                "acme-ops",
                "--role",
                "write",
                "--max-priority",
                "2",
            ],
            Some("acme"),
        )
        .await;
        assert_eq!(line, "POST /v1/tenants/acme/keys HTTP/1.1");
        assert_eq!(
            body,
            serde_json::json!({ "name": "acme-ops", "role": "write", "max_priority": 2 })
        );
    }

    /// CLOACINA-T-1123: `key set-priority` patches the key in the tenant.
    /// `--clear` sends null. Clap refuses a value outside 0 to 10.
    #[tokio::test]
    async fn key_set_priority_patches_the_key() {
        let (line, body) = request_of(
            &["key", "set-priority", "k1", "--max-priority", "0"],
            Some("acme"),
        )
        .await;
        assert_eq!(line, "PATCH /v1/tenants/acme/keys/k1 HTTP/1.1");
        assert_eq!(body, serde_json::json!({ "max_priority": 0 }));
        let (_, body) = request_of(&["key", "set-priority", "k1", "--clear"], Some("acme")).await;
        assert_eq!(body, serde_json::json!({ "max_priority": null }));
        assert!(
            Cli::try_parse_from(["key", "set-priority", "k1", "--max-priority", "11"]).is_err()
        );
        assert!(Cli::try_parse_from(["key", "set-priority", "k1"]).is_err());
    }

    /// CLOACINA-T-1065, CLOACINA-T-1140: a platform admin key has no tenant.
    /// So the command refuses `--platform-admin` with `--tenant`, before it sends
    /// a request.
    #[tokio::test]
    async fn platform_admin_with_tenant_is_refused() {
        let cli = Cli::try_parse_from(["key", "create", "ops", "--platform-admin"]).unwrap();
        // No server listens there: the refusal comes before a request.
        let err = cli
            .key
            .run(&globals("http://127.0.0.1:9", Some("acme")))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, crate::shared::error::CliError::UserError(m)
                if m.contains("--platform-admin") && m.contains("--tenant")),
            "{err:?}"
        );
    }

    /// Without `--tenant` the command is as before.
    #[tokio::test]
    async fn key_create_without_tenant_uses_the_global_route() {
        let (line, body) = request_of(&["key", "create", "ci-bot"], None).await;
        assert_eq!(line, "POST /v1/auth/keys HTTP/1.1");
        assert_eq!(
            body,
            serde_json::json!({ "name": "ci-bot", "role": "read" })
        );
    }

    /// The request line of `args`, run against a server that answers `status`
    /// and `answer`.
    async fn request_line_of(
        args: &[&str],
        tenant: Option<&str>,
        status: &'static str,
        answer: &'static str,
    ) -> String {
        let (url, server) = one_request_server_answering(status, answer);
        let cli = Cli::try_parse_from(args).unwrap();
        cli.key.run(&globals(&url, tenant)).await.unwrap();
        server.join().unwrap().0
    }

    const EMPTY_LIST: &str = r#"{"items":[],"total":0}"#;
    const REVOKED: &str = r#"{"status":"revoked"}"#;

    /// CLOACINA-T-1199: with `--tenant`, `key list` and `key revoke` use the
    /// key routes of the tenant, which a tenant admin can call.
    #[tokio::test]
    async fn key_list_and_revoke_with_tenant_use_the_tenant_routes() {
        let line = request_line_of(&["key", "list"], Some("acme"), "200 OK", EMPTY_LIST).await;
        assert_eq!(line, "GET /v1/tenants/acme/keys HTTP/1.1");
        let line = request_line_of(
            &["key", "revoke", "k1", "--force"],
            Some("acme"),
            "200 OK",
            REVOKED,
        )
        .await;
        assert_eq!(line, "DELETE /v1/tenants/acme/keys/k1 HTTP/1.1");
    }

    /// Without `--tenant`, `key list` and `key revoke` are as before.
    #[tokio::test]
    async fn key_list_and_revoke_without_tenant_use_the_global_routes() {
        let line = request_line_of(&["key", "list"], None, "200 OK", EMPTY_LIST).await;
        assert_eq!(line, "GET /v1/auth/keys HTTP/1.1");
        let line =
            request_line_of(&["key", "revoke", "k1", "--force"], None, "200 OK", REVOKED).await;
        assert_eq!(line, "DELETE /v1/auth/keys/k1 HTTP/1.1");
    }
}
