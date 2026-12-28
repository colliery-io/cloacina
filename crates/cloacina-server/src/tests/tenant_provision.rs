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

//! The tenant create steps, called with no request (CLOACINA-T-1514). They
//! need Postgres, like the other router tests.

use super::*;

use crate::tenant_provision::{ProvisionError, provision_tenant};
use cloacina::dal::unified::audit_events::AuditEventFilter;
use cloacina::database::{AdminError, DatabaseAdmin, build_role_name, server_role_name};
use cloacina_service_dal::ServiceDal;
use diesel::connection::SimpleConnection;
use diesel::prelude::*;

#[derive(diesel::QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

fn role_count(role: &str) -> i64 {
    let mut conn = diesel::PgConnection::establish(TEST_DB_URL).expect("connect");
    diesel::sql_query("SELECT COUNT(*) AS n FROM pg_roles WHERE rolname = $1")
        .bind::<diesel::sql_types::Text, _>(role)
        .get_result::<Count>(&mut conn)
        .expect("pg_roles")
        .n
}

/// What a tenant create leaves behind.
#[derive(Debug, PartialEq)]
struct SideEffects {
    schema_listed: bool,
    user_role: i64,
    build_role: i64,
    server_role: i64,
    desired_count: u32,
    runner_started: bool,
    create_audit_rows: usize,
}

async fn side_effects(state: &AppState, tenant: &str) -> SideEffects {
    let admin = DatabaseAdmin::new(state.database.clone());
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let audit = dal
        .audit_events()
        .list(AuditEventFilter {
            tenant_id: Some(tenant.to_string()),
            action: Some("tenant.create".to_string()),
            ..Default::default()
        })
        .await
        .expect("audit rows");
    SideEffects {
        schema_listed: admin
            .list_tenant_schemas()
            .await
            .expect("schemas")
            .iter()
            .any(|s| s == tenant),
        user_role: role_count(tenant),
        build_role: role_count(&build_role_name(tenant)),
        server_role: role_count(&server_role_name(tenant)),
        desired_count: dal
            .agent_desired()
            .get_desired(tenant)
            .await
            .expect("desired"),
        runner_started: state.tenant_runners.contains(tenant).await,
        create_audit_rows: audit.len(),
    }
}

async fn delete(state: &AppState, token: &str, tenant: &str) -> StatusCode {
    let request = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{tenant}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    send_request(build_router(state.clone()), request).await.0
}

/// A direct call makes the same tenant as the route. Each has the schema, the
/// user, the two roles, the initial desired count and the runner.
/// The route writes one `tenant.create` audit row; the direct call writes
/// none, so a caller with no request writes its own.
#[tokio::test]
#[serial]
async fn a_direct_call_makes_the_tenant_the_route_makes() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let direct = cleanup.tenant(&format!("t1514_direct_{id}"));
    let routed = cleanup.tenant(&format!("t1514_route_{id}"));

    let made = provision_tenant(
        &state,
        &direct,
        Some("testpass123".to_string()),
        Some("made with no request"),
    )
    .await;

    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants")
        .header("Authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({ "name": routed, "password": "testpass123" }).to_string(),
        ))
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;

    let direct_effects = side_effects(&state, &direct).await;
    let routed_effects = side_effects(&state, &routed).await;

    assert_eq!(delete(&state, &token, &direct).await, StatusCode::OK);
    assert_eq!(delete(&state, &token, &routed).await, StatusCode::OK);

    let credentials = made.expect("provision");
    assert_eq!(credentials.schema_name, direct);
    assert_eq!(credentials.username, direct);
    assert_eq!(credentials.password, "testpass123");
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");

    let expected = SideEffects {
        schema_listed: true,
        user_role: 1,
        build_role: 1,
        server_role: 1,
        desired_count: crate::routes::tenants::initial_desired_count(
            state.initial_agents,
            state.default_max_agents,
        ),
        runner_started: true,
        create_audit_rows: 0,
    };
    assert_eq!(direct_effects, expected);
    assert_eq!(
        routed_effects,
        SideEffects {
            create_audit_rows: 1,
            ..expected
        }
    );
}

/// The refusals come back as values. A second create of a name gives
/// `Create(TenantExists)`. A name whose namespace another tenant has gives
/// `NamespaceTaken` with that tenant. Neither makes a tenant.
#[tokio::test]
#[serial]
async fn a_direct_call_refuses_a_taken_name_and_a_taken_namespace() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let first = cleanup.tenant(&format!("t1514_{}", uuid::Uuid::new_v4().simple()));
    let second = cleanup.tenant(&format!("{first}_"));

    let made = provision_tenant(&state, &first, None, None).await;
    let again = provision_tenant(&state, &first, None, None).await.err();
    let shared = provision_tenant(&state, &second, None, None).await.err();
    let second_role = role_count(&second);

    assert_eq!(delete(&state, &token, &first).await, StatusCode::OK);

    let credentials = made.expect("first create");
    assert_eq!(
        credentials.password.len(),
        32,
        "no password given: the server generates one"
    );
    assert!(
        matches!(again, Some(ProvisionError::Create(AdminError::TenantExists { ref name })) if *name == first),
        "{again:?}"
    );
    assert!(
        matches!(shared, Some(ProvisionError::NamespaceTaken { ref other }) if *other == first),
        "{shared:?}"
    );
    assert_eq!(second_role, 0, "a refused name makes no tenant");
}

/// CLOACINA-T-1663: a dropped database leaves the roles of its tenants on
/// the PostgreSQL server. The server refuses to create such a tenant, and
/// names the cause and the fix. The fix works: a delete of the tenant drops
/// the roles, and the next create makes the tenant.
#[tokio::test]
#[serial]
async fn the_roles_of_a_dropped_database_are_named_and_a_delete_removes_them() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let name = cleanup.tenant(&format!("t1663_{}", uuid::Uuid::new_v4().simple()));
    diesel::PgConnection::establish(TEST_DB_URL)
        .expect("connect")
        .batch_execute(&format!(
            "CREATE ROLE {name} LOGIN; CREATE ROLE \"{}\" LOGIN NOINHERIT; \
             CREATE ROLE \"{}\" NOLOGIN NOINHERIT",
            build_role_name(&name),
            server_role_name(&name)
        ))
        .expect("the roles that a dropped database leaves");
    let create = || {
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::json!({ "name": name }).to_string()))
            .unwrap()
    };

    let (refused, body) = send_request(build_router(state.clone()), create()).await;
    let removed = delete(&state, &token, &name).await;
    let (made, made_body) = send_request(build_router(state.clone()), create()).await;
    delete(&state, &token, &name).await;

    assert_eq!(refused, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body["code"], "tenant_creation_failed");
    let message = body["error"].as_str().unwrap_or_default();
    assert!(
        message.contains(&format!("remove the tenant '{name}' to drop its roles")),
        "{message}"
    );
    assert_eq!(removed, StatusCode::OK);
    assert_eq!(made, StatusCode::CREATED, "body: {made_body}");
}
