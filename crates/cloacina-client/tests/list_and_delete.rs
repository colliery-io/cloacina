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

//! The paged list methods and the typed delete methods of the client, against
//! a local test server with scripted answers (CLOACINA-T-1456). Each test
//! checks the request that the client sends and how it reads the answer.

use std::sync::{Arc, Mutex};

use cloacina_client::{Client, ClientBuilder, ClientError};
use cloacina_testing::http_server::{Reply, TestServer};
use serde_json::json;

fn client(server: &TestServer) -> Client {
    ClientBuilder::new(server.url(""))
        .api_key("test-key")
        .tenant("acme")
        .build()
        .expect("client builds")
}

/// The method and the path (with the query) of each request.
fn seen(server: &TestServer) -> Vec<(String, String)> {
    server
        .requests()
        .into_iter()
        .map(|r| (r.method, r.path))
        .collect()
}

fn delete(path: &str) -> (String, String) {
    ("DELETE".to_string(), path.to_string())
}

fn get(path: &str) -> (String, String) {
    ("GET".to_string(), path.to_string())
}

fn empty_list() -> serde_json::Value {
    json!({ "tenant_id": "acme", "items": [], "total": 0 })
}

#[tokio::test]
async fn the_paged_lists_add_limit_and_offset_when_given() {
    let server = TestServer::start();
    for path in [
        "/v1/tenants/acme/triggers",
        "/v1/tenants/acme/workflows/wf/instances",
        "/v1/tenants/acme/workflows/wf/backfills",
    ] {
        server.on("GET", path, Reply::json(200, &empty_list()));
    }
    let client = client(&server);
    let pages = [
        (None, None),
        (Some(5), None),
        (None, Some(10)),
        (Some(5), Some(10)),
    ];
    for (limit, offset) in pages {
        client
            .list_triggers(limit, offset, None)
            .await
            .expect("triggers");
        client
            .list_instances("wf", limit, offset, None)
            .await
            .expect("instances");
        client
            .list_backfills("wf", limit, offset, None)
            .await
            .expect("backfills");
    }
    let mut expected = Vec::new();
    for query in ["", "?limit=5", "?offset=10", "?limit=5&offset=10"] {
        expected.push(get(&format!("/v1/tenants/acme/triggers{query}")));
        expected.push(get(&format!(
            "/v1/tenants/acme/workflows/wf/instances{query}"
        )));
        expected.push(get(&format!(
            "/v1/tenants/acme/workflows/wf/backfills{query}"
        )));
    }
    assert_eq!(seen(&server), expected);
}

#[tokio::test]
async fn a_paged_list_names_the_tenant_it_is_given() {
    let server = TestServer::start();
    server.on(
        "GET",
        "/v1/tenants/other/triggers",
        Reply::json(200, &empty_list()),
    );
    client(&server)
        .list_triggers(Some(1), None, Some("other"))
        .await
        .expect("triggers");
    assert_eq!(
        seen(&server),
        vec![get("/v1/tenants/other/triggers?limit=1")]
    );
}

#[tokio::test]
async fn each_typed_delete_sends_a_delete_and_reads_the_answer() {
    let server = TestServer::start();
    let revoked = json!({ "status": "revoked", "id": "k1" });
    let deleted = json!({ "status": "deleted", "name": "n1" });
    server.on("DELETE", "/v1/auth/keys/k1", Reply::json(200, &revoked));
    server.on(
        "DELETE",
        "/v1/tenants/acme/keys/k1",
        Reply::json(200, &revoked),
    );
    server.on(
        "DELETE",
        "/v1/tenants/acme/accounts/a1",
        Reply::json(200, &json!({ "id": "a1", "status": "disabled" })),
    );
    server.on(
        "DELETE",
        "/v1/tenants/t1",
        Reply::json(
            200,
            &json!({
                "status": "removed",
                "schema_name": "t1",
                "revoked_keys": 2,
                "runner_evicted": true,
                "db_cache_evicted": false,
            }),
        ),
    );
    server.on(
        "DELETE",
        "/v1/tenants/acme/secrets/n1",
        Reply::json(200, &deleted),
    );
    server.on(
        "DELETE",
        "/v1/tenants/acme/trusted-keys/k1",
        Reply::json(200, &revoked),
    );
    server.on(
        "DELETE",
        "/v1/tenants/acme/workflows/wf/1.0.0",
        Reply::json(
            200,
            &json!({ "status": "deleted", "package_name": "wf", "version": "1.0.0" }),
        ),
    );
    server.on(
        "DELETE",
        "/v1/tenants/acme/limits",
        Reply::json(
            200,
            &json!({
                "tenant_id": "acme",
                "default_max_agents": 4,
                "tenant_override": null,
                "effective_limit": 4,
            }),
        ),
    );
    server.on(
        "DELETE",
        "/v1/tenants/acme/package-sources/n1",
        Reply::json(200, &deleted),
    );
    let client = client(&server);

    assert_eq!(client.revoke_key("k1").await.expect("revoke_key").id, "k1");
    assert_eq!(
        client
            .revoke_tenant_key("k1", None)
            .await
            .expect("revoke_tenant_key")
            .status,
        "revoked"
    );
    assert_eq!(
        client
            .disable_account("a1", None)
            .await
            .expect("disable_account")["status"],
        "disabled"
    );
    let removed = client.remove_tenant("t1").await.expect("remove_tenant");
    assert_eq!(
        (removed.schema_name.as_str(), removed.revoked_keys),
        ("t1", 2)
    );
    assert_eq!(
        client
            .delete_secret("n1", None)
            .await
            .expect("delete_secret")
            .name,
        "n1"
    );
    assert_eq!(
        client
            .revoke_trusted_key("k1", None)
            .await
            .expect("revoke_trusted_key")
            .id,
        "k1"
    );
    assert_eq!(
        client
            .delete_workflow("wf", "1.0.0", None)
            .await
            .expect("delete_workflow")
            .version,
        "1.0.0"
    );
    assert_eq!(
        client
            .clear_tenant_limit(None)
            .await
            .expect("clear_tenant_limit")
            .effective_limit,
        4
    );
    assert_eq!(
        client
            .delete_package_source("n1", None)
            .await
            .expect("delete_package_source")
            .status,
        "deleted"
    );

    assert_eq!(
        seen(&server),
        vec![
            delete("/v1/auth/keys/k1"),
            delete("/v1/tenants/acme/keys/k1"),
            delete("/v1/tenants/acme/accounts/a1"),
            delete("/v1/tenants/t1"),
            delete("/v1/tenants/acme/secrets/n1"),
            delete("/v1/tenants/acme/trusted-keys/k1"),
            delete("/v1/tenants/acme/workflows/wf/1.0.0"),
            delete("/v1/tenants/acme/limits"),
            delete("/v1/tenants/acme/package-sources/n1"),
        ]
    );
    for request in server.requests() {
        assert_eq!(request.header("authorization"), Some("Bearer test-key"));
    }
}

#[tokio::test]
async fn a_typed_delete_maps_an_error_status() {
    let server = TestServer::start();
    server.on(
        "DELETE",
        "/v1/tenants/acme/secrets/gone",
        Reply::json(404, &json!({ "error": "secret not found" })),
    );
    server.on(
        "DELETE",
        "/v1/tenants/acme/workflows/wf/1.0.0",
        Reply::json(409, &json!({ "error": "busy", "code": "in_use" })),
    );
    let client = client(&server);

    match client.delete_secret("gone", None).await {
        Err(ClientError::NotFound(message)) => assert!(message.contains("secret not found")),
        other => panic!("expected NotFound, got {other:?}"),
    }
    match client.delete_workflow("wf", "1.0.0", None).await {
        Err(error @ ClientError::Server { status: 409, .. }) => {
            assert_eq!(error.code(), Some("in_use"));
        }
        other => panic!("expected Server 409, got {other:?}"),
    }
}

#[tokio::test]
async fn a_typed_delete_gives_the_server_release_to_the_hook() {
    let server = TestServer::start();
    server.on(
        "DELETE",
        "/v1/auth/keys/k1",
        Reply::json(200, &json!({ "status": "revoked", "id": "k1" }))
            .header("x-cloacina-version", "9.9.9"),
    );
    let heard = Arc::new(Mutex::new(Vec::new()));
    let hook_heard = heard.clone();
    let client = ClientBuilder::new(server.url(""))
        .api_key("test-key")
        .on_server_version(Arc::new(move |v: &str| {
            hook_heard.lock().unwrap().push(v.to_string())
        }))
        .build()
        .expect("client builds");

    client.revoke_key("k1").await.expect("revoke_key");
    assert_eq!(client.server_version(), Some("9.9.9"));
    assert_eq!(*heard.lock().unwrap(), vec!["9.9.9".to_string()]);
}
