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

//! The workflow doc in the workflow detail (CLOACINA-T-1531). The route reads
//! it from the metadata document of the package. A document from before
//! format 3 has none. These tests need Postgres, like the other router tests
//! of this crate.

use super::*;

async fn make_tenant(cleanup: &Cleanup, state: &AppState) -> String {
    let name = cleanup.tenant(&format!("t1531_docs_{}", uuid::Uuid::new_v4().simple()));
    cloacina::database::DatabaseAdmin::new(state.database.clone())
        .create_tenant(cloacina::database::TenantConfig {
            schema_name: name.clone(),
            username: name.clone(),
            password: "testpass123".to_string(),
        })
        .await
        .expect("create tenant");
    name
}

async fn clean_up(state: &AppState, tenant: &str) {
    let _ = state.tenant_runners.shutdown_all().await;
    state.tenant_databases.evict(tenant).await;
    let _ = cloacina::database::DatabaseAdmin::new(state.database.clone())
        .remove_tenant(tenant, tenant)
        .await;
}

/// Write `document` as the metadata document of the package row.
async fn set_document(tenant: &str, package_id: &str, document: serde_json::Value) {
    let db = cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database");
    let sql = format!(
        "UPDATE workflow_packages SET metadata_document = '{doc}' WHERE id = '{package_id}';",
        doc = document.to_string().replace('\'', "''"),
    );
    db.get_postgres_connection()
        .await
        .expect("connection")
        .interact(move |conn| {
            use diesel::connection::SimpleConnection;
            conn.batch_execute(&sql)
        })
        .await
        .expect("interact")
        .expect("set the metadata document");
}

async fn workflow_detail(
    state: &AppState,
    token: &str,
    tenant: &str,
    package_id: &str,
) -> serde_json::Value {
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/tenants/{tenant}/workflows/{package_id}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    body
}

/// The detail gives the workflow doc of a format 3 document. It gives none
/// for a document from before format 3, or for a package with no document.
#[tokio::test]
#[serial]
async fn the_workflow_detail_gives_the_workflow_doc() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state).await;

    let (boundary, body) = multipart_upload_body(
        &std::fs::read(fixture_path("python-workflow.cloacina")).unwrap(),
        None,
    );
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{tenant}/workflows"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let (status, answer) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {answer:?}");
    let package_id = answer["package_id"].as_str().unwrap().to_string();

    let detail = workflow_detail(&state, &token, &tenant, &package_id).await;
    assert!(detail["workflow_doc"].is_null(), "no document: {detail}");

    let doc = "# Orders\n\n```mermaid\ngraph LR\n  a --> b\n```";
    set_document(
        &tenant,
        &package_id,
        serde_json::json!({
            "format_version": 3,
            "language": "python",
            "described_by": "test",
            "package_name": "test-fixture-python",
            "workflow_doc": doc,
        }),
    )
    .await;
    let detail = workflow_detail(&state, &token, &tenant, &package_id).await;
    assert_eq!(detail["workflow_doc"], doc);

    set_document(
        &tenant,
        &package_id,
        serde_json::json!({
            "format_version": 2,
            "language": "python",
            "described_by": "test",
            "package_name": "test-fixture-python",
        }),
    )
    .await;
    let detail = workflow_detail(&state, &token, &tenant, &package_id).await;
    assert!(detail["workflow_doc"].is_null(), "format 2: {detail}");

    clean_up(&state, &tenant).await;
}

/// Run `sql` in the schema of `tenant`.
async fn run_sql(tenant: &str, sql: String) {
    let db = cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database");
    db.get_postgres_connection()
        .await
        .expect("connection")
        .interact(move |conn| {
            use diesel::connection::SimpleConnection;
            conn.batch_execute(&sql)
        })
        .await
        .expect("interact")
        .expect("run the statement");
}

async fn get(state: &AppState, token: &str, uri: String) -> (StatusCode, serde_json::Value) {
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    send_request(build_router(state.clone()), req).await
}

/// The detail of one version gives its tasks and docs while it is in service,
/// and after another version replaced it. After a delete it is a 404
/// (CLOACINA-T-1576).
#[tokio::test]
#[serial]
async fn the_version_detail_gives_the_docs_of_that_version_in_service_or_not() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state).await;

    let (boundary, body) = multipart_upload_body(
        &std::fs::read(fixture_path("python-workflow.cloacina")).unwrap(),
        None,
    );
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{tenant}/workflows"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let (status, answer) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {answer:?}");
    let package_id = answer["package_id"].as_str().unwrap().to_string();

    let detail = workflow_detail(&state, &token, &tenant, &package_id).await;
    let name = detail["package_name"].as_str().unwrap().to_string();
    let version = detail["version"].as_str().unwrap().to_string();
    let version_uri = format!("/v1/tenants/{tenant}/workflows/{name}/versions/{version}");

    // In service: the row is built and not superseded. A Python package has
    // its tasks once the server loads it; the test writes one, with a doc.
    let tasks = serde_json::json!([{
        "index": 0,
        "local_id": "prepare",
        "namespaced_id_template": "{tenant}::{package}::{workflow}::prepare",
        "dependencies": [],
        "description": "",
        "source_location": "tasks.py",
        "doc_what": "What v1 does.",
    }]);
    run_sql(
        &tenant,
        format!(
            "UPDATE workflow_packages SET build_status = 'success', \
             metadata = jsonb_set(metadata::jsonb, '{{tasks}}', '{tasks}'::jsonb)::text \
             WHERE id = '{package_id}';"
        ),
    )
    .await;
    let (status, in_service) = get(&state, &token, version_uri.clone()).await;
    assert_eq!(status, StatusCode::OK, "body: {in_service:?}");
    assert_eq!(in_service["id"], package_id);
    assert_eq!(in_service["version"], version);
    assert_eq!(in_service["task_graph"][0]["id"], "prepare");
    assert_eq!(in_service["task_graph"][0]["doc_what"], "What v1 does.");
    assert!(in_service.get("priority").is_none(), "{in_service}");
    let (status, by_name) = get(
        &state,
        &token,
        format!("/v1/tenants/{tenant}/workflows/{name}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {by_name:?}");
    assert_eq!(
        by_name["id"], package_id,
        "the version is the one in service"
    );

    // Out of service: another version replaced it. The detail by package id
    // no longer gives it; the detail of the version does.
    run_sql(
        &tenant,
        format!("UPDATE workflow_packages SET superseded = true WHERE id = '{package_id}';"),
    )
    .await;
    let (status, _) = get(
        &state,
        &token,
        format!("/v1/tenants/{tenant}/workflows/{package_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, replaced) = get(&state, &token, version_uri.clone()).await;
    assert_eq!(status, StatusCode::OK, "body: {replaced:?}");
    assert_eq!(replaced["id"], package_id);
    assert_eq!(replaced["task_graph"][0]["doc_what"], "What v1 does.");

    // A version that does not exist, and a deleted one: 404.
    let (status, missing) = get(
        &state,
        &token,
        format!("/v1/tenants/{tenant}/workflows/{name}/versions/0.0.0-none"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["code"], "workflow_version_not_found");
    // The delete route removes a version that is not superseded: the row is
    // in service again first.
    run_sql(
        &tenant,
        format!("UPDATE workflow_packages SET superseded = false WHERE id = '{package_id}';"),
    )
    .await;
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{tenant}/workflows/{name}/{version}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, deleted) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK, "body: {deleted:?}");
    let (status, gone) = get(&state, &token, version_uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {gone:?}");
    assert_eq!(gone["code"], "workflow_version_not_found");

    clean_up(&state, &tenant).await;
}
