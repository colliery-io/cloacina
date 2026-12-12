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

//! The apply of the tenants file to the database (CLOACINA-T-1515). They
//! need Postgres, like the other tests of this crate.
//!
//! - A first apply makes the tenants and the pools; a second apply of the
//!   same file changes no row.
//! - The apply adopts a tenant that the API made; its audit row names the
//!   fields that changed, not their values.
//! - The apply marks undeclared a tenant that the file no longer lists. Its
//!   schema and pools stay, and the apply calls no removal of the actuator.
//! - A file that is not valid applies nothing; the state keeps its errors.
//! - Two servers on one database apply a file once.
//! - `GET /v1/tenants-file` gives the state and the declarations.

use super::*;

use crate::actuator::{ActuatorError, FleetActuator, ReconcileOutcome};
use crate::tenants_file::reconcile::{Outcome, pass};
use crate::tenants_file::watch::{Watch, digest, read_and_apply};
use cloacina::dal::unified::DeclarationStatus;
use cloacina::dal::unified::audit_events::AuditEventFilter;
use cloacina::database::DatabaseAdmin;

fn dal(state: &AppState) -> cloacina::dal::DAL {
    cloacina::dal::DAL::new(state.database.clone())
}

/// A tenant name of this test, held by `cleanup`.
fn tenant(cleanup: &Cleanup, label: &str) -> String {
    cleanup.tenant(&format!(
        "t1515_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ))
}

/// A tenants file with `tenants` (YAML, indented by two spaces).
fn file(tenants: &str) -> String {
    format!("apiVersion: cloacina.io/v1\nkind: Tenants\nallow_empty: true\ntenants:\n{tenants}")
}

async fn apply(state: &AppState, text: &str) -> Outcome {
    pass(state, text.as_bytes(), &digest(text.as_bytes())).await
}

async fn schema_exists(state: &AppState, tenant: &str) -> bool {
    DatabaseAdmin::new(state.database.clone())
        .list_tenant_schemas()
        .await
        .expect("schemas")
        .iter()
        .any(|s| s == tenant)
}

async fn pool_settings(state: &AppState, tenant: &str, pool: &str) -> Option<serde_json::Value> {
    dal(state)
        .agent_pools()
        .get(tenant, pool)
        .await
        .expect("pool")
        .map(|text| serde_json::from_str(&text).expect("json"))
}

#[derive(diesel::QueryableByName)]
struct Stamp {
    #[diesel(sql_type = diesel::sql_types::Text)]
    t: String,
}

/// The `updated_at` of each pool row and declaration row of `tenant`.
async fn stamps(state: &AppState, tenant: &str) -> Vec<String> {
    let conn = state
        .database
        .get_postgres_connection()
        .await
        .expect("conn");
    let tenant = tenant.to_string();
    conn.interact(move |conn| {
        use diesel::RunQueryDsl;
        diesel::sql_query(
            "SELECT pool || ':' || updated_at::text AS t FROM agent_pools WHERE tenant_id = $1 \
             UNION ALL \
             SELECT 'decl:' || pool || ':' || updated_at::text AS t FROM tenant_declarations \
             WHERE tenant_id = $1 ORDER BY t",
        )
        .bind::<diesel::sql_types::Text, _>(tenant)
        .load::<Stamp>(conn)
    })
    .await
    .expect("interact")
    .expect("query")
    .into_iter()
    .map(|s| s.t)
    .collect()
}

async fn audit_rows(
    state: &AppState,
    tenant: &str,
    action: &str,
) -> Vec<cloacina::dal::unified::audit_events::AuditEvent> {
    dal(state)
        .audit_events()
        .list(AuditEventFilter {
            tenant_id: Some(tenant.to_string()),
            action: Some(action.to_string()),
            ..Default::default()
        })
        .await
        .expect("audit rows")
}

/// Delete `tenant` through the API. The API refuses to delete a declared
/// tenant (CLOACINA-T-1516), so the helper first marks it undeclared, as an
/// apply of a file without it would.
async fn delete_tenant(state: &AppState, token: &str, tenant: &str) {
    dal(state)
        .tenant_declarations()
        .undeclare(tenant, None)
        .await
        .expect("undeclare");
    let request = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{tenant}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), request).await;
    assert_eq!(status, StatusCode::OK, "delete {tenant}: {body:?}");
}

async fn send(
    state: &AppState,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    let body = match body {
        Some(b) => {
            request = request.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    send_request(build_router(state.clone()), request.body(body).unwrap()).await
}

/// A first apply makes each tenant (schema, desired count, runner), its
/// limit, its setting and its pools, and declares them. A second apply of
/// the same file changes no row; a second pass does nothing at all.
#[tokio::test]
#[serial]
async fn a_first_apply_makes_tenants_and_pools_and_a_second_changes_nothing() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "first_a");
    let b = tenant(&cleanup, "first_b");
    let text = file(&format!(
        "  - name: {a}\n    max_agents: 3\n    refuse_dirty_packages: true\n    pools:\n      \
         default:\n        max_concurrency: 2\n        cpu_limit: 2\n      etl:\n        \
         max_agents: 1\n        memory_limit: 2Gi\n  - name: {b}\n"
    ));

    let first = apply(&state, &text).await;
    let Outcome::Applied(report) = &first else {
        panic!("{first:?}");
    };
    assert_eq!(report.created, vec![a.clone(), b.clone()]);
    assert!(report.failed.is_empty(), "{report:?}");

    assert!(schema_exists(&state, &a).await);
    assert!(schema_exists(&state, &b).await);
    assert!(state.tenant_runners.contains(&a).await);
    let d = dal(&state);
    assert_eq!(
        d.agent_limits().get_tenant_limit(&a).await.unwrap(),
        Some(3)
    );
    assert_eq!(d.agent_limits().get_tenant_limit(&b).await.unwrap(), None);
    assert!(
        d.tenant_settings()
            .get(&a)
            .await
            .unwrap()
            .refuse_dirty_packages
    );
    assert_eq!(
        pool_settings(&state, &a, "default").await,
        Some(serde_json::json!({ "max_concurrency": 2, "cpu_limit": "2" }))
    );
    assert_eq!(
        pool_settings(&state, &a, "etl").await,
        Some(serde_json::json!({ "max_agents": 1, "memory_limit": "2Gi" }))
    );
    let decl = d.tenant_declarations();
    for pool in [None, Some("default"), Some("etl")] {
        let row = decl.get(&a, pool).await.unwrap().expect("declared");
        assert_eq!(row.status, DeclarationStatus::Declared);
    }
    let created = audit_rows(&state, &a, "tenant.create").await;
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].actor_key_id, "server");
    assert_eq!(created[0].detail["source"], "tenants_file");

    let before = stamps(&state, &a).await;
    assert!(!before.is_empty());
    // The apply itself, with the same digest: no row changes.
    let again = crate::tenants_file::reconcile::apply(
        &state,
        &crate::tenants_file::parse_and_validate(&text, &Default::default()).unwrap(),
        &digest(text.as_bytes()),
    )
    .await;
    assert!(
        again.created.is_empty() && again.updated.is_empty(),
        "{again:?}"
    );
    assert!(
        again.adopted.is_empty() && again.failed.is_empty(),
        "{again:?}"
    );
    assert_eq!(stamps(&state, &a).await, before);
    // The pass sees the digest applied, and does nothing.
    assert_eq!(apply(&state, &text).await, Outcome::Unchanged);
    assert_eq!(audit_rows(&state, &a, "tenant.create").await.len(), 1);
    assert!(audit_rows(&state, &a, "tenant.update").await.is_empty());

    delete_tenant(&state, &token, &a).await;
    delete_tenant(&state, &token, &b).await;
}

/// The apply adopts a tenant that the API made. The file's values replace
/// the stored ones, and the audit row names the fields, never a value. A
/// pool of the tenant that the file does not list stays, and the status
/// reports it.
#[tokio::test]
#[serial]
async fn an_api_tenant_is_adopted_and_its_audit_row_names_the_fields() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "adopt");

    let (status, body) = send(
        &state,
        &token,
        "POST",
        "/v1/tenants",
        Some(serde_json::json!({ "name": a })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    for (pool, settings) in [
        ("default", serde_json::json!({ "max_concurrency": 7 })),
        ("gpu", serde_json::json!({ "max_agents": 1 })),
    ] {
        let (status, body) = send(
            &state,
            &token,
            "PUT",
            &format!("/v1/tenants/{a}/pools/{pool}"),
            Some(settings),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
    }

    let text = file(&format!(
        "  - name: {a}\n    max_agents: 5\n    pools:\n      default:\n        max_concurrency: 3\n"
    ));
    let outcome = apply(&state, &text).await;
    let Outcome::Applied(report) = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(report.adopted, vec![a.clone()]);

    assert_eq!(
        pool_settings(&state, &a, "default").await,
        Some(serde_json::json!({ "max_concurrency": 3 }))
    );
    // The pool the file does not list stays as it is.
    assert_eq!(
        pool_settings(&state, &a, "gpu").await,
        Some(serde_json::json!({ "max_agents": 1 }))
    );
    let rows = audit_rows(&state, &a, "tenant.adopt").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor_key_id, "server");
    assert_eq!(
        rows[0].detail,
        serde_json::json!({ "fields": ["max_agents", "pools.default.max_concurrency"] })
    );

    // The status lists the tenant, its declared pool, and `gpu` undeclared.
    let (status, body) = send(&state, &token, "GET", "/v1/tenants-file", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["applied_digest"], digest(text.as_bytes()));
    assert_eq!(body["outcome"], "applied");
    let mine: Vec<(Option<String>, String)> = body["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["tenant_id"] == a.as_str())
        .map(|d| {
            (
                d["pool"].as_str().map(str::to_string),
                d["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        mine,
        vec![
            (None, "declared".to_string()),
            (Some("default".to_string()), "declared".to_string()),
            (Some("gpu".to_string()), "undeclared".to_string()),
        ]
    );

    delete_tenant(&state, &token, &a).await;
}

/// An actuator whose every removal fails the test.
struct RemovalFails;

#[async_trait::async_trait]
impl FleetActuator for RemovalFails {
    async fn reconcile(
        &self,
        _tenant_id: &str,
        _desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError> {
        Ok(ReconcileOutcome::default())
    }

    async fn remove_pool(&self, tenant_id: &str, pool: &str) -> Result<(), ActuatorError> {
        panic!("remove_pool({tenant_id}, {pool}) called by the tenants file apply");
    }

    async fn remove_agents(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        panic!("remove_agents({tenant_id}) called by the tenants file apply");
    }

    async fn remove_old_compilers(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        panic!("remove_old_compilers({tenant_id}) called by the tenants file apply");
    }

    async fn remove_compiler(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        panic!("remove_compiler({tenant_id}) called by the tenants file apply");
    }

    fn kind(&self) -> &'static str {
        "test"
    }
}

/// The apply marks undeclared a tenant and a pool that the file no longer
/// lists. The schema, the pools and the limit stay; the apply calls no
/// removal of the actuator.
#[tokio::test]
#[serial]
async fn removal_from_the_file_undeclares_and_removes_nothing() {
    let mut state = test_state().await;
    state.fleet_actuator = Arc::new(RemovalFails);
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "keep");
    let b = tenant(&cleanup, "gone");

    let both = file(&format!(
        "  - name: {a}\n    pools:\n      default: {{}}\n      etl:\n        max_agents: 1\n  \
         - name: {b}\n    max_agents: 2\n    pools:\n      etl:\n        max_agents: 1\n"
    ));
    assert!(matches!(apply(&state, &both).await, Outcome::Applied(_)));

    let only_a = file(&format!("  - name: {a}\n    pools:\n      default: {{}}\n"));
    let outcome = apply(&state, &only_a).await;
    let Outcome::Applied(report) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(report.undeclared_tenants.contains(&b), "{report:?}");
    assert!(
        report
            .undeclared_pools
            .contains(&(a.clone(), "etl".to_string())),
        "{report:?}"
    );
    assert!(
        report
            .undeclared_pools
            .contains(&(b.clone(), "etl".to_string())),
        "{report:?}"
    );

    // Nothing is removed.
    assert!(schema_exists(&state, &b).await);
    assert!(pool_settings(&state, &b, "etl").await.is_some());
    assert!(pool_settings(&state, &a, "etl").await.is_some());
    assert_eq!(
        dal(&state)
            .agent_limits()
            .get_tenant_limit(&b)
            .await
            .unwrap(),
        Some(2)
    );
    let decl = dal(&state);
    let decl = decl.tenant_declarations();
    assert_eq!(
        decl.get(&b, None).await.unwrap().unwrap().status,
        DeclarationStatus::Undeclared
    );
    assert_eq!(
        decl.get(&a, Some("etl")).await.unwrap().unwrap().status,
        DeclarationStatus::Undeclared
    );
    assert_eq!(
        decl.get(&a, None).await.unwrap().unwrap().status,
        DeclarationStatus::Declared
    );
    assert_eq!(audit_rows(&state, &b, "tenant.undeclare").await.len(), 2);
    assert_eq!(audit_rows(&state, &a, "tenant.undeclare").await.len(), 1);

    // The delete goes through the API, with an actuator that removes.
    state.fleet_actuator = Arc::new(crate::actuator::NoopActuator);
    delete_tenant(&state, &token, &a).await;
    delete_tenant(&state, &token, &b).await;
}

/// A file that is not valid applies nothing. The state keeps its errors,
/// and the last applied file stays in force. A tenant of the file that would
/// share the namespace of a tenant of the database is an error too.
#[tokio::test]
#[serial]
async fn an_invalid_file_applies_nothing_and_records_its_errors() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "valid");
    let b = tenant(&cleanup, "never");

    let good = file(&format!("  - name: {a}\n"));
    assert!(matches!(apply(&state, &good).await, Outcome::Applied(_)));

    let bad = file(&format!(
        "  - name: {a}\n    max_agents: 9\n  - name: {b}\n    pools:\n      default:\n        \
         cpu_limt: 1\n"
    ));
    let outcome = apply(&state, &bad).await;
    let Outcome::Refused(errors) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(errors.iter().any(|e| e.contains("cpu_limt")), "{errors:?}");
    assert!(!schema_exists(&state, &b).await);
    assert_eq!(
        dal(&state)
            .agent_limits()
            .get_tenant_limit(&a)
            .await
            .unwrap(),
        None
    );
    let file_state = dal(&state)
        .tenant_declarations()
        .file_state()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        file_state.applied_digest.as_deref(),
        Some(digest(good.as_bytes()).as_str())
    );
    assert_eq!(
        file_state.errors_digest.as_deref(),
        Some(digest(bad.as_bytes()).as_str())
    );
    let (_, body) = send(&state, &token, "GET", "/v1/tenants-file", None).await;
    assert_eq!(body["outcome"], "refused");
    assert!(
        body["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e.as_str().unwrap().contains("cpu_limt")),
        "{body:?}"
    );

    // `<a>_` has the namespace of `<a>`, which the database has.
    let clash = file(&format!("  - name: {a}_\n"));
    let outcome = apply(&state, &clash).await;
    let Outcome::Refused(errors) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(errors.iter().any(|e| e.contains("namespace")), "{errors:?}");
    cleanup.tenant(&format!("{a}_"));
    assert!(!schema_exists(&state, &format!("{a}_")).await);

    delete_tenant(&state, &token, &a).await;
}

/// Two servers on one database read the same new file at once. One applies
/// it; the other skips it under the lock or finds it applied.
#[tokio::test]
#[serial]
async fn two_servers_on_one_database_apply_a_file_once() {
    let one = test_state().await;
    let two = test_state().await;
    let token = create_test_api_key(&one).await;
    let cleanup = Cleanup::new();
    let a = tenant(&cleanup, "twice");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tenants.yaml");
    std::fs::write(&path, file(&format!("  - name: {a}\n"))).unwrap();

    let (mut w1, mut w2) = (Watch::default(), Watch::default());
    let (r1, r2) = tokio::join!(
        read_and_apply(&one, &path, &mut w1),
        read_and_apply(&two, &path, &mut w2),
    );
    let (r1, r2) = (r1.unwrap(), r2.unwrap());
    let applied = [&r1, &r2]
        .iter()
        .filter(|o| matches!(o, Some(Outcome::Applied(_))))
        .count();
    assert_eq!(applied, 1, "{r1:?} {r2:?}");
    // The one that skipped finds the file applied at its next read.
    let (r1, r2) = (
        read_and_apply(&one, &path, &mut w1).await.unwrap(),
        read_and_apply(&two, &path, &mut w2).await.unwrap(),
    );
    assert!(
        [&r1, &r2]
            .iter()
            .all(|o| matches!(o, None | Some(Outcome::Unchanged))),
        "{r1:?} {r2:?}"
    );
    assert_eq!(audit_rows(&one, &a, "tenant.create").await.len(), 1);

    delete_tenant(&one, &token, &a).await;
}
