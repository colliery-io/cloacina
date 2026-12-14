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

//! The interface, fire and inject routes of reactors and accumulators read the
//! declared slots from the tenant of the caller (CLOACINA-T-1247). Three
//! tenants (`public` and two others) each load a reactor and an accumulator of
//! the same names. Each tenant declares another type for the slot of the
//! accumulator. Each key sees the slot of its own tenant, and the server checks
//! the key against that slot.
//!
//! The tests need Postgres, like the other router tests of this crate. The
//! tests make the tenants and remove them at the end. A [`Cleanup`] drops them
//! also when a test fails.

use super::*;
use diesel::RunQueryDsl;

const REACTOR: &str = "t1247_rx";
const ACCUMULATOR: &str = "t1247_acc";
/// A reactor that only the first tenant loads. A platform admin reaches it
/// with no tenant in the path.
const SOLO_REACTOR: &str = "t1247_solo_rx";
const SOLO_ACCUMULATOR: &str = "t1247_solo_acc";

/// The Python fixture, packed again under a package name that no other run
/// has.
fn fixture_of_this_run() -> (Vec<u8>, String) {
    use cloacina::cloacina_workflow_plugin::{fidius_core, unpack_limit};

    let name = format!("t1247-pkg-{}", uuid::Uuid::new_v4().simple());
    let work = tempfile::tempdir().expect("temp dir");
    let source =
        unpack_limit::unpack_package(&fixture_path("python-workflow.cloacina"), work.path())
            .expect("unpack the fixture");
    let manifest_path = source.join("package.toml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("read package.toml");
    let old_name = "name = \"test-fixture-python\"";
    assert!(manifest.contains(old_name), "manifest: {manifest}");
    std::fs::write(
        &manifest_path,
        manifest.replace(old_name, &format!("name = \"{name}\"")),
    )
    .expect("write package.toml");
    let archive = work.path().join("of-this-run.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).expect("pack the fixture");
    (std::fs::read(&archive).expect("read the archive"), name)
}

/// Makes a tenant schema. `cleanup` drops it at the end of the test, also when
/// the test fails (CLOACINA-T-1300).
async fn make_tenant(cleanup: &Cleanup, state: &AppState, label: &str) -> String {
    let name = cleanup.tenant(&format!(
        "t1247_{}_{}",
        label,
        uuid::Uuid::new_v4().simple()
    ));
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

/// The database of the schema of a tenant. For `public`, it is the database of
/// the server.
fn database_of(state: &AppState, tenant: &str) -> cloacina::Database {
    if tenant == "public" {
        return state.database.clone();
    }
    cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database")
}

/// Runs one SQL statement. The text holds only values that this file made:
/// schema names `t1247_<label>_<hex>`, UUIDs and fixed JSON.
async fn sql(state: &AppState, statement: String) {
    let conn = state
        .database
        .get_postgres_connection()
        .await
        .expect("connection");
    conn.interact(move |conn| diesel::sql_query(statement).execute(conn))
        .await
        .expect("interact")
        .expect("statement");
}

/// The surfaces that the package of a tenant declares: the reactor `REACTOR`,
/// whose slot `ACCUMULATOR` has the JSON type `slot_type`. For the first
/// tenant, also `SOLO_REACTOR`.
fn surfaces(slot_type: &str, with_solo: bool) -> serde_json::Value {
    let mut list = vec![serde_json::json!({
        "kind": "reactor",
        "name": REACTOR,
        "slots": [{ "name": ACCUMULATOR, "schema": { "type": slot_type }, "required": true }],
    })];
    if with_solo {
        list.push(serde_json::json!({
            "kind": "reactor",
            "name": SOLO_REACTOR,
            "slots": [{ "name": SOLO_ACCUMULATOR, "schema": { "type": slot_type }, "required": true }],
        }));
    }
    serde_json::json!({ "declared_surfaces": list })
}

/// Registers the package in the registry of the tenant, built, with the
/// declared surfaces.
async fn publish(state: &AppState, tenant: &str, bytes: &[u8], declared: serde_json::Value) {
    let database = database_of(state, tenant);
    let mut registry = cloacina::dal::DAL::new(database.clone())
        .workflow_registry(cloacina::dal::UnifiedRegistryStorage::new(database));
    let package_id = registry
        .register_workflow_package(bytes.to_vec())
        .await
        .expect("register");
    sql(
        state,
        format!(
            "UPDATE \"{tenant}\".workflow_packages SET build_status = 'success', \
             metadata = (metadata::jsonb || '{declared}'::jsonb)::text \
             WHERE id = '{package_id}'"
        ),
    )
    .await;
}

/// An accumulator that reads its socket and emits nothing.
struct DrainFactory;
impl cloacina::computation_graph::scheduler::AccumulatorFactory for DrainFactory {
    fn spawn(
        &self,
        _name: String,
        _boundary_tx: tokio::sync::mpsc::Sender<(cloacina::computation_graph::SourceName, Vec<u8>)>,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
        _config: cloacina::computation_graph::scheduler::AccumulatorSpawnConfig,
    ) -> (
        tokio::sync::mpsc::Sender<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let (socket_tx, mut socket_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    event = socket_rx.recv() => {
                        if event.is_none() {
                            break;
                        }
                    }
                }
            }
        });
        (socket_tx, handle)
    }
}

/// A graph of the tenant with the reactor `reactor` and the accumulator
/// `accumulator`.
fn graph(
    tenant: &str,
    reactor: &str,
    accumulator: &str,
) -> cloacina::computation_graph::scheduler::ComputationGraphDeclaration {
    use cloacina::computation_graph::reactor::{CompiledGraphFn, InputStrategy, ReactionCriteria};
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphDeclaration, ReactorDeclaration,
    };
    use cloacina::computation_graph::types::GraphResult;

    let graph_fn: CompiledGraphFn = Arc::new(|_cache: cloacina::computation_graph::InputCache| {
        Box::pin(async { GraphResult::completed(vec![]) })
    });
    ComputationGraphDeclaration {
        name: format!("{reactor}_graph"),
        accumulators: vec![AccumulatorDeclaration {
            name: accumulator.to_string(),
            factory: Arc::new(DrainFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionCriteria::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn,
            constructor: None,
        },
        tenant_id: Some(tenant.to_string()),
        reactor_name: Some(reactor.to_string()),
        topology: None,
    }
}

fn get(uri: &str, key: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .uri(uri)
        .header("Authorization", format!("Bearer {key}"))
        .body(Body::empty())
        .unwrap()
}

fn post(uri: &str, key: &str, body: serde_json::Value) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method("POST")
        .uri(uri)
        .header("Authorization", format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The JSON type of the one slot of a `DeclaredSurface` answer.
fn slot_type(body: &serde_json::Value) -> serde_json::Value {
    body["slots"][0]["schema"]["type"].clone()
}

/// CLOACINA-T-1247: three tenants load a reactor and an accumulator of the
/// same names, and each declares another type for the slot. On the interface
/// routes, each key sees the slot of its own tenant. On the fire and inject
/// routes, a value of its own type passes, and the server refuses a value of
/// another type. A platform admin sees the slot of the one tenant that loads a
/// reactor.
#[tokio::test]
#[serial]
async fn t1247_slot_lookups_read_the_tenant_of_the_caller() {
    let cleanup = Cleanup::new();
    let mut state = test_state().await;
    let registry = EndpointRegistry::requiring_tenants();
    state.endpoint_registry = registry.clone();
    state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));

    let first = make_tenant(&cleanup, &state, "a").await;
    let second = make_tenant(&cleanup, &state, "b").await;
    let (bytes, package_name) = fixture_of_this_run();

    // (tenant, slot type, a value of that type, a value of another type)
    let cases: Vec<(String, &str, serde_json::Value, serde_json::Value)> = vec![
        (
            first.clone(),
            "integer",
            serde_json::json!(7),
            serde_json::json!("seven"),
        ),
        (
            second.clone(),
            "string",
            serde_json::json!("seven"),
            serde_json::json!(7),
        ),
        (
            "public".to_string(),
            "boolean",
            serde_json::json!(true),
            serde_json::json!(7),
        ),
    ];
    for (tenant, ty, _, _) in &cases {
        publish(&state, tenant, &bytes, surfaces(ty, *tenant == first)).await;
        state
            .graph_scheduler
            .load_graph(graph(tenant, REACTOR, ACCUMULATOR))
            .await
            .expect("the graph loads");
    }
    state
        .graph_scheduler
        .load_graph(graph(&first, SOLO_REACTOR, SOLO_ACCUMULATOR))
        .await
        .expect("the solo graph loads");

    let admin_key = create_test_api_key(&state).await;
    let mut keys = Vec::new();
    for (tenant, _, _, _) in &cases {
        keys.push(create_tenant_api_key(&state, tenant, "admin").await);
    }
    let scheduler = state.graph_scheduler.clone();
    let app = build_router(state.clone());

    let reactor_interface = format!("/v1/health/reactors/{REACTOR}/interface");
    let accumulator_interface = format!("/v1/health/accumulators/{ACCUMULATOR}/interface");
    let fire = format!("/v1/health/reactors/{REACTOR}/fire");
    let inject = format!("/v1/health/accumulators/{ACCUMULATOR}/inject");

    for ((tenant, ty, good, bad), key) in cases.iter().zip(&keys) {
        for uri in [&reactor_interface, &accumulator_interface] {
            let (status, body) = send_request(app.clone(), get(uri, key)).await;
            assert_eq!(status, StatusCode::OK, "{tenant}: {uri}: {body}");
            assert_eq!(slot_type(&body), *ty, "{tenant}: {uri}: {body}");
        }

        let fire_with = |value: &serde_json::Value| serde_json::json!({ "mode": "fire_with", "inputs": { ACCUMULATOR: value } });
        let (status, body) = send_request(app.clone(), post(&fire, key, fire_with(good))).await;
        assert_eq!(status, StatusCode::OK, "{tenant}: fire {good}: {body}");
        let (status, body) = send_request(app.clone(), post(&fire, key, fire_with(bad))).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{tenant}: fire {bad}: {body}"
        );
        assert_eq!(body["code"], "reactor_input_invalid", "{body}");

        let event = |value: &serde_json::Value| serde_json::json!({ "event": value });
        let (status, body) = send_request(app.clone(), post(&inject, key, event(good))).await;
        assert_eq!(status, StatusCode::OK, "{tenant}: inject {good}: {body}");
        let (status, body) = send_request(app.clone(), post(&inject, key, event(bad))).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{tenant}: inject {bad}: {body}"
        );
        assert_eq!(body["code"], "accumulator_input_invalid", "{body}");
    }

    // The platform admin: the solo reactor is in the first tenant only.
    let (status, body) = send_request(
        app.clone(),
        get(
            &format!("/v1/health/reactors/{SOLO_REACTOR}/interface"),
            &admin_key,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin: {body}");
    assert_eq!(slot_type(&body), "integer", "admin: {body}");
    let (status, body) = send_request(
        app.clone(),
        get(
            &format!("/v1/health/accumulators/{SOLO_ACCUMULATOR}/interface"),
            &admin_key,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin: {body}");
    assert_eq!(slot_type(&body), "integer", "admin: {body}");

    scheduler.shutdown_all().await;
    sql(
        &state,
        format!(
            "WITH gone AS (DELETE FROM public.workflow_packages WHERE package_name = '{package_name}' \
             RETURNING registry_id) \
             DELETE FROM public.workflow_registry WHERE id IN (SELECT registry_id FROM gone)"
        ),
    )
    .await;
    let _ = state.tenant_runners.shutdown_all().await;
    let admin = cloacina::database::DatabaseAdmin::new(state.database.clone());
    for tenant in [&first, &second] {
        state.tenant_databases.evict(tenant).await;
        let _ = admin.remove_tenant(tenant, tenant).await;
    }
}
