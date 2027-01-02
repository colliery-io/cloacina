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

//! The unit tests of the crate root. The tests of each subject are in the
//! child modules of this folder.

use super::*;
use axum::body::Body;
use cloacina_service_dal::ServiceDal;
use http_body_util::BodyExt;
use serial_test::serial;
use std::io::Write;
use tower::ServiceExt;

/// CLOACINA-T-1055: the routes that the server registers agree with the
/// authorization table, with and without `/metrics` on the main listener.
/// It needs no database.
#[test]
fn test_every_registered_route_has_a_row() {
    let table = crate::routes::authz::build_authz_table();
    assert_eq!(check_route_coverage(&table), Ok(()));
    for serve_metrics in [true, false] {
        let (top, v1) = registered_routes(serve_metrics);
        let mut registered = top.registered().to_vec();
        registered.extend_from_slice(v1.registered());
        assert_eq!(registered.len(), table.len());
        assert_eq!(
            crate::routes::authz::check_coverage(&registered, &table),
            Ok(())
        );
    }
}

#[test]
fn test_keys_with_unknown_role_are_found() {
    let key = |name: &str, role: &str, revoked: bool| cloacina_service_dal::api_keys::ApiKeyInfo {
        id: uuid::Uuid::new_v4(),
        name: name.to_string(),
        permissions: role.to_string(),
        created_at: chrono::Utc::now(),
        revoked,
        tenant_id: Some("acme".to_string()),
        is_admin: false,
        expires_at: None,
        issued_via: None,
        max_priority: None,
    };
    let keys = vec![
        key("a", "read", false),
        key("b", "write", false),
        key("c", "admin", false),
        key("d", "agent", false),
        key("e", "owner", false),
        key("f", "owner", true),
        key("g", "", false),
    ];
    let found: Vec<(String, String)> = keys_with_unknown_role(&keys)
        .into_iter()
        .map(|(_, name, role)| (name, role))
        .collect();
    assert_eq!(
        found,
        vec![
            ("e".to_string(), "owner".to_string()),
            ("g".to_string(), String::new())
        ]
    );
}

/// A route on the router of the server that has no row fails the check
/// that the server runs before it listens.
#[test]
fn test_a_new_route_with_no_row_stops_the_start() {
    let table = crate::routes::authz::build_authz_table();
    let (top, v1) = registered_routes(true);
    let v1 = v1.post("/tenants/{tenant_id}/forgotten", || async {});
    let mut registered = top.registered().to_vec();
    registered.extend_from_slice(v1.registered());
    let err = crate::routes::authz::check_coverage(&registered, &table).unwrap_err();
    assert_eq!(
        err.routes_without_row,
        vec!["POST /v1/tenants/{tenant_id}/forgotten"]
    );
    // A row taken out of the table fails it the other way.
    let mut short = crate::routes::authz::AuthzTable::default();
    for r in table.rows().iter().skip(1) {
        short.add(r.method.clone(), r.path, r.row);
    }
    let err = check_route_coverage(&short).unwrap_err();
    assert_eq!(err.routes_without_row, vec!["GET /health"]);
}

/// The clean-up of the tenants and roles a test makes (CLOACINA-T-1193).
mod role_cleanup;
use role_cleanup::{Cleanup, build_role, server_role};

/// The helpers that more than one test module uses (CLOACINA-T-1453).
mod support;

/// The ownership checks on the agent routes and the delivery socket
/// (CLOACINA-T-1050, CLOACINA-T-1051, CLOACINA-T-1052).
mod agent_ownership;

/// The tasks route gives the error of each failed attempt (CLOACINA-T-1100).
mod attempt_errors;
/// Router tests of the audit record (CLOACINA-T-1024).
mod audit_routes;
/// The sign-in tabs of the UI connect page (CLOACINA-T-1522).
mod auth_methods_route;
/// Router tests of the authorization model (CLOACINA-T-1055).
mod authz_routes;
/// The writes of the autoscale step on a real database (CLOACINA-T-1444).
mod autoscale_step;
/// Router tests of backfills (CLOACINA-T-1020).
mod backfill_routes;
/// The compiler status counts the packages of each tenant (CLOACINA-T-1612).
mod compiler_status_tenants;
/// The time limits of a tick of the fleet control loop (CLOACINA-T-1701).
mod control_loop_limit;
/// Router tests of the run cancel (CLOACINA-T-1166).
mod execution_cancel_routes;
/// The context values of an execution (CLOACINA-T-1507).
mod execution_context;
/// The executions list filters by id prefix, by start time and by a task
/// that waits. It counts the filter. Each row has its failed task and the
/// task that waits (CLOACINA-T-1575).
mod execution_list;
/// The execution detail names the schedule that started it (CLOACINA-T-1568).
mod execution_trigger;
/// The server replicas share the one-time key pool (CLOACINA-T-1172).
mod fleet_key_pool;
/// A body the server cannot read gets the envelope (CLOACINA-T-1240).
mod json_body_routes;
/// The time limits of the retention loop and of the tenants file
/// (CLOACINA-T-1726).
mod loop_step_limit;
/// The ops metrics snapshot says where tasks run (CLOACINA-T-1566).
mod ops_metrics_mode;
/// The package delete in each build state (CLOACINA-T-1122).
mod package_delete;
/// A package with no version in service, in the list and by name
/// (CLOACINA-T-1636).
mod package_not_in_service;
/// The pool Secret fields through the pool routes (CLOACINA-T-1510).
mod pool_secrets;
/// Who set a priority, and the limit that holds it (CLOACINA-T-1123).
mod priority_publisher;
/// A run with a priority through the router (CLOACINA-T-1123).
mod priority_routes;
/// A run asked for on a replica that has not loaded the package yet
/// (CLOACINA-T-1312).
mod replica_package_load;
/// The tasks route gives the tasks in task name order (CLOACINA-T-1579).
mod task_order;
/// The tasks route gives why a task waits (CLOACINA-T-1148).
mod wait_reason;

/// A tenant that the server cannot read is not idle (CLOACINA-T-1791).
mod unread_tenant;

/// A build that a node or k3s restart lost builds again, and the retries
/// have a limit (CLOACINA-T-1591).
mod build_retry;
/// No maintenance build runs while each due package waits for its next
/// fetch try (CLOACINA-T-1499).
mod maintenance_fetch_wait;
/// The build limits of a package at upload (CLOACINA-T-1485).
mod package_build_limits;
/// The workflow doc in the workflow detail (CLOACINA-T-1531).
mod package_docs_routes;
/// A signed upload end to end, and the signature check at load
/// (CLOACINA-T-1062).
mod package_signing;
/// The source of a package in the routes, and the refusal of a dirty
/// source (CLOACINA-T-1372).
mod package_source;
/// Why a package waits on a server that starts the builds (CLOACINA-T-1623).
mod pending_build_reason;
mod task_output;
/// The declarations of the tenants file and its state (CLOACINA-T-1513).
mod tenant_declarations;
/// The package sources of a tenant (CLOACINA-T-1483).
mod tenant_package_sources;
/// Tenant runners at start, after a publish and at the limit (CLOACINA-T-1031).
mod tenant_runner_start;
/// The apply of the tenants file (CLOACINA-T-1515).
mod tenants_file_apply;
/// The API refuses writes to what the tenants file declares
/// (CLOACINA-T-1516).
mod tenants_file_guard;
/// The members of the tenants file as OIDC rules (CLOACINA-T-1521).
mod tenants_file_members;
/// Each schedule opens by its own id (CLOACINA-T-1570).
mod trigger_by_id;
/// A resume of a schedule wakes the cron loop (CLOACINA-T-1712).
mod trigger_resume_wake;
/// Router tests of the trusted keys of package signing (CLOACINA-T-1061).
mod trusted_key_routes;
/// Workflow secrets of the tenants file (CLOACINA-T-1518).
mod workflow_secrets;

/// Server start migrates each tenant schema (CLOACINA-T-1056).
mod tenant_migrations;

/// Tenant delete reports a failed drop (CLOACINA-T-1068).
mod tenant_removal;

/// Two tenants never share a Kubernetes namespace (CLOACINA-T-1070).
mod tenant_namespace;

/// The tenant create steps, called with no request (CLOACINA-T-1514).
mod tenant_provision;

/// The event clean-up of one tenant leaves the others (CLOACINA-T-1223).
mod tenant_event_cleanup;

/// The build role of a tenant's compiler (CLOACINA-T-1063).
mod build_role;

/// The server role of each tenant pool (CLOACINA-T-1080).
mod server_role;

/// The reactor state of the graphs of a tenant is in its schema (CLOACINA-T-1080).
mod reactor_firings_tenant;

/// The size limits of a reactor in the server process, through the
/// router (CLOACINA-T-1380).
mod reactor_limits_in_process;

/// A full accumulator of a reactor in the server process (CLOACINA-T-1383).
mod accumulator_full;

/// The global tables move to `cloacina_global`; `public`'s own pool
/// (CLOACINA-T-1080).
mod global_split;

/// The steps that wait for the migration lock, run by two servers at
/// once (CLOACINA-T-1299).
mod lock_races;

/// The start check of stored secrets for the bound form (CLOACINA-T-1139).
mod secrets_check_at_start;

/// Key revoke, logout and refresh send the revocation notice (CLOACINA-T-1128).
mod key_revocation_notice;

/// A disabled local account's keys fail on each server (CLOACINA-T-1423).
mod local_account_disable;

/// The local account DAL sets the status and the password of one account
/// of one tenant (CLOACINA-T-1456).
mod local_account_updates;

/// A replica publishes and removes its reactor owner address
/// (CLOACINA-T-1456).
mod owner_address_publication;

/// Platform admin keys: make, refuse, rotate (CLOACINA-T-1065).
mod platform_admin_keys;

/// Key expiry: the optional field, `key_expired`, actuator keys (CLOACINA-T-1083).
mod agent_key_expiry;
/// The renewal of the key of a running agent (CLOACINA-T-1488).
mod agent_key_renewal;

/// OIDC sessions follow the group map and the IdP (CLOACINA-T-1082).
mod oidc_group_changes;

/// The memberships of an OIDC login, and the logout of the whole login
/// (CLOACINA-T-1598).
mod login_memberships;

/// The execute and instance routes refuse an undeclared secret binding
/// (CLOACINA-T-1134).
mod secret_binding_routes;

/// The checks of the execute route before a run starts: a paused
/// workflow, and a workflow that the tenant did not install (CLOACINA-T-1561).
mod execute_gates;

/// The identity that the Docker actuator writes on its containers
/// (CLOACINA-T-1761).
mod deployment_identity;

/// The reactor and accumulator routes read the declared slots from the
/// caller's tenant (CLOACINA-T-1247).
mod surface_tenant;

/// The refresh of a local login key and of a key that no login minted
/// (CLOACINA-T-1559).
mod session_refresh;

/// A tenant admin lists and revokes the keys of its tenant (CLOACINA-T-1199).
mod tenant_key_self_service;

/// The database of these tests. At build time,
/// `CLOACINA_SERVER_TEST_DATABASE_URL` points them at a different database,
/// for example a scratch database for one run.
const TEST_DB_URL: &str = match option_env!("CLOACINA_SERVER_TEST_DATABASE_URL") {
    Some(url) => url,
    None => "postgres://cloacina:cloacina@localhost:15432/cloacina",
};

/// One Prometheus recorder for each test process. Each `test_state()`
/// shares it.
///
/// `install_recorder()` installs the GLOBAL recorder, and it succeeds only
/// once in a process. The metric macros (`metrics::counter!` and others)
/// always write to that global recorder. Thus a test that scrapes a
/// *different* handle sees nothing. Before, each `test_state()` tried to
/// install. After the first, it used a new handle with no connection, so each
/// metrics test that did not run first failed. Now one install gives clones of
/// the same global handle, so the emit and the scrape use one recorder.
fn shared_test_metrics_handle() -> metrics_exporter_prometheus::PrometheusHandle {
    static HANDLE: std::sync::OnceLock<metrics_exporter_prometheus::PrometheusHandle> =
        std::sync::OnceLock::new();
    HANDLE
        .get_or_init(|| {
            metrics_exporter_prometheus::PrometheusBuilder::new()
                .install_recorder()
                .expect("install global test Prometheus recorder")
        })
        .clone()
}

/// One shared `DefaultRunner` and its connection pool for the whole test
/// process. Before, each `test_state()` built its own runner with
/// `with_config`. That opens a connection pool and background services that
/// nothing stops. Thus about 90 serial tests made about 90 pools. They used
/// all of postgres `max_connections` ("too many clients") on hosts with a
/// small limit (about 100 on macOS; the docker postgres sets 500).
///
/// Each test already uses the same `TEST_DB_URL` database with no reset
/// between tests. Thus a shared runner changes only the connection count, not
/// the isolation, and the tests are `#[serial]`. A follow-up of CLOACINA-T-0639.
async fn shared_test_runner() -> Arc<cloacina::runner::DefaultRunner> {
    static RUNNER: tokio::sync::OnceCell<Arc<cloacina::runner::DefaultRunner>> =
        tokio::sync::OnceCell::const_new();
    RUNNER
        .get_or_init(|| async {
            let runner_config = cloacina::runner::DefaultRunnerConfig::builder()
                .registry_storage_backend("database")
                .build()
                .expect("test config must be valid");
            Arc::new(
                cloacina::runner::DefaultRunner::with_config(TEST_DB_URL, runner_config)
                    .await
                    .expect("Failed to connect to test database"),
            )
        })
        .await
        .clone()
}

/// Makes a test AppState with a real Postgres connection.
async fn test_state() -> AppState {
    let runner = shared_test_runner().await;

    // Share the one globally-installed recorder so emitted metrics are
    // visible when this state's `/metrics` handle is scraped.
    let test_metrics_handle = shared_test_metrics_handle();

    // Substrate components for the test AppState. Spawned tasks are
    // intentionally omitted here — test fixtures that exercise delivery
    // construct their own relay if needed; the sink and a wake handle are
    // enough for handler-side code to compile and run.
    let _test_delivery_sink = Arc::new(crate::delivery_sink::WsDeliverySink::new());
    let _test_delivery_relay = cloacina::delivery::DeliveryRelay::new(
        cloacina::dal::unified::DAL::new(runner.database().clone()),
        _test_delivery_sink.clone(),
    );
    let _test_delivery_wake = _test_delivery_relay.wake_handle();
    let database = runner.database().clone();
    AppState {
        database: database.clone(),
        runner,
        key_cache: Arc::new(crate::routes::auth::KeyCache::default_cache()),
        endpoint_registry: EndpointRegistry::requiring_tenants(),
        graph_scheduler: Arc::new(ComputationGraphScheduler::new(
            EndpointRegistry::requiring_tenants(),
        )),
        delivery_sink: _test_delivery_sink,
        delivery_wake: _test_delivery_wake,
        agent_registry: Arc::new(crate::agent_registry::AgentRegistry::new(
            database.clone(),
            std::time::Duration::from_secs(90),
        )),
        fleet_coordinator: Arc::new(crate::fleet_coordinator::FleetCoordinator::new()),
        security_config: SecurityConfig::default(),
        // CLOACINA-T-0916: DB-backed, as in production — cross-replica
        // ticket tests rely on it.
        ws_tickets: Arc::new(crate::routes::auth::WsTicketStore::with_db(
            database,
            std::time::Duration::from_secs(60),
        )),
        metrics_handle: test_metrics_handle,
        tenant_databases: Arc::new(TenantDatabaseCache::new(TEST_DB_URL.to_string())),
        tenant_runners: Arc::new(crate::tenant_runner_cache::TenantRunnerCache::new(
            std::num::NonZeroUsize::new(8).expect("test cap"),
            runner_config_for_tenant_cache(
                None,
                "default",
                false,
                None,
                None,
                Default::default(),
                Default::default(),
            ),
        )),
        tenant_deletion_drain_timeout: std::time::Duration::from_secs(5),
        agent_heartbeat_interval_seconds:
            cloacina_fleet_protocol::DEFAULT_HEARTBEAT_INTERVAL_SECONDS,
        default_max_agents: 4,
        initial_agents: 1,
        authz_table: Arc::new(crate::routes::authz::build_authz_table()),
        oidc: None,
        oidc_policy: Arc::new(crate::oidc::MappingPolicy::default()),
        oidc_login: Arc::new(crate::oidc::LoginFlowStore::new(
            std::time::Duration::from_secs(600),
        )),
        ui_login_methods: None,
        // CLOACINA-T-0923: production defaults. Tests that exercise lockout
        // override this field with a fast-expiring policy.
        login_throttle: crate::routes::local_auth::LoginThrottleConfig::default(),
        // CLOACINA-T-0810: tests don't actuate — a Noop actuator keeps handlers
        // that read `fleet_actuator` constructible without a Docker daemon.
        fleet_actuator: Arc::new(crate::actuator::NoopActuator),
        package_load_mode: cloacina::registry::PackageLoadMode::InProcess,
        tasks_run_in_process: true,
        build_policy: None,
        build_waits: Arc::default(),
    }
}

/// Makes a test AppState with `require_signatures = true` and a known
/// `verification_org_id`. The CLOACINA-T-0570 signature tests use it to send uploads
/// through the verification gate of the upload route.
async fn test_state_with_signature_required(
    verification_org_id: cloacina::UniversalUuid,
) -> AppState {
    let mut state = test_state().await;
    state.security_config = SecurityConfig {
        require_signatures: true,
        verification_org_id: Some(verification_org_id),
        ..SecurityConfig::default()
    };
    state
}

/// Makes a bootstrap API key and gives its plaintext.
async fn create_test_api_key(state: &AppState) -> String {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    let dal = cloacina::dal::DAL::new(state.database.clone());
    dal.api_keys()
        .create_key(&hash, "test-key", None, true, "admin")
        .await
        .expect("Failed to create test API key");
    plaintext
}

// CLOACINA-T-0862: the fleet secret resolver factory (CLOACINA-T-0861 activation).
// Proves it yields a WORKING, tenant-scoped resolver over a secret written
// the way the CRUD route writes it — and fails closed with no KEK.
#[tokio::test]
#[serial]
async fn secret_factory_resolves_stored_secret_end_to_end() {
    use crate::fleet_executor::FleetSecretResolverFactory;
    use crate::secrets::ServerFleetSecretResolverFactory;
    use base64::Engine;
    use cloacina::security::tenant_org_id;
    use cloacina::security::{KEK_ENV_VAR, SecretStore};

    let state = test_state().await;
    let kek_bytes = [5u8; 32];
    // SAFETY: the tests that read the KEK are `#[serial]`.
    unsafe {
        std::env::set_var(
            KEK_ENV_VAR,
            base64::engine::general_purpose::STANDARD.encode(kek_bytes),
        )
    };

    // Write a secret into the public tenant the way create_secret does.
    let store = SecretStore::new(cloacina::dal::DAL::new(state.database.clone()));
    let name = format!("factory_test_{}", uuid::Uuid::new_v4().simple());
    let mut fields = std::collections::BTreeMap::new();
    fields.insert("password".to_string(), "fleet-e2e-secret".to_string());
    store
        .create_secret(tenant_org_id("public"), &name, &fields, &kek_bytes)
        .await
        .expect("create secret");

    let factory = ServerFleetSecretResolverFactory::new(
        state.database.clone(),
        state.tenant_databases.clone(),
    );

    // The factory yields a resolver that resolves a granted secret
    // (CLOACINA-T-1081: only the names of the task's grant).
    let granted: std::collections::BTreeSet<String> =
        [name.clone(), "does_not_exist".to_string()].into();
    let resolver = factory
        .resolver_for("public", "any_pkg", &granted)
        .await
        .expect("factory yields a resolver when the KEK is configured");
    let resolved = resolver.resolve(&name).await.expect("resolve");
    assert_eq!(resolved.get("password").unwrap(), "fleet-e2e-secret");

    // An absent granted name is NotFound (never a silent empty).
    assert!(matches!(
        resolver.resolve("does_not_exist").await.unwrap_err(),
        cloacina::SecretResolverError::NotFound(_)
    ));

    // A stored secret outside the grant is refused before any decrypt.
    let narrow: std::collections::BTreeSet<String> = ["other".to_string()].into();
    let resolver = factory
        .resolver_for("public", "any_pkg", &narrow)
        .await
        .expect("factory yields a resolver when the KEK is configured");
    assert!(matches!(
        resolver.resolve(&name).await.unwrap_err(),
        cloacina::SecretResolverError::NotGranted(_)
    ));

    // Fail closed: with the KEK unset the factory yields NO resolver, so a
    // secret-referencing dispatch cannot proceed (never a plaintext leak).
    // SAFETY: the tests that read the KEK are `#[serial]`.
    unsafe { std::env::remove_var(KEK_ENV_VAR) };
    assert!(
        factory
            .resolver_for("public", "any_pkg", &granted)
            .await
            .is_none(),
        "factory must fail closed (None) when CLOACINA_SECRET_KEK is unset"
    );

    // Cleanup.
    // SAFETY: the tests that read the KEK are `#[serial]`.
    unsafe {
        std::env::set_var(
            KEK_ENV_VAR,
            base64::engine::general_purpose::STANDARD.encode(kek_bytes),
        )
    };
    store
        .delete_secret(tenant_org_id("public"), &name)
        .await
        .expect("cleanup delete");
    // SAFETY: the tests that read the KEK are `#[serial]`.
    unsafe { std::env::remove_var(KEK_ENV_VAR) };
}

/// Makes an API key of one tenant (not a platform admin) and gives its
/// plaintext. `role` is the permission string of the key ("read", "write" or
/// "admin"). The key belongs to `tenant` and is NOT a platform admin. Thus it
/// can reach only the tenant routes of its own tenant.
async fn create_tenant_api_key(state: &AppState, tenant: &str, role: &str) -> String {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    let dal = cloacina::dal::DAL::new(state.database.clone());
    dal.api_keys()
        .create_key(&hash, "tenant-test-key", Some(tenant), false, role)
        .await
        .expect("Failed to create tenant API key");
    plaintext
}

/// Sends a request to the router, and gives the status and the body as a `serde_json::Value`.
async fn send_request(
    app: Router,
    request: axum::http::Request<Body>,
) -> (StatusCode, serde_json::Value) {
    let response = app.oneshot(request).await.expect("request failed");
    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes).unwrap_or(serde_json::json!({}));
    (status, body)
}

// ── Request ID middleware ─────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_request_id_header_present() {
    let state = test_state().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");

    assert_eq!(response.status(), StatusCode::OK);
    let request_id = response.headers().get("x-request-id");
    assert!(
        request_id.is_some(),
        "Response should include X-Request-Id header"
    );
    let id_str = request_id.unwrap().to_str().unwrap();
    assert!(
        uuid::Uuid::parse_str(id_str).is_ok(),
        "X-Request-Id should be a valid UUID, got: {}",
        id_str
    );
}

// ── Health / Ready / Metrics ──────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_health_returns_200() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/health")
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
}

/// CLOACINA-T-1086: the server gives its release in `/health` (no key),
/// and in the header `x-cloacina-version` of each answer, an error answer too.
#[tokio::test]
#[serial]
async fn test_t1086_the_server_tells_its_release() {
    use tower::ServiceExt;
    let release = cloacina_api_types::version::RELEASE;
    let state = test_state().await;
    let app = build_router(state);

    for uri in ["/health", "/v1/tenants", "/no-such-route"] {
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response
                .headers()
                .get("x-cloacina-version")
                .and_then(|v| v.to_str().ok()),
            Some(release),
            "{uri}"
        );
    }
    let (_, body) = send_request(
        app,
        axum::http::Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(body["version"], release);
}

#[tokio::test]
#[serial]
async fn test_ready_returns_200_with_db() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/ready")
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ready");
}

/// CLOACINA-T-1232: `/ready` checks the database the server runs on. A
/// healthy SQLite database answers ready.
#[cfg(feature = "sqlite")]
#[tokio::test]
#[serial]
async fn ready_returns_200_on_sqlite() {
    cloacina::python_runtime::reset_python_runtime_wedged_for_tests();
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("ready.db").display());
    let database = Database::new(&url, "", 2);
    let app = Router::new()
        .route("/ready", axum::routing::get(ready))
        .with_state(database);

    let req = axum::http::Request::builder()
        .uri("/ready")
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["status"], "ready");
}

/// CLOACINA-T-0919: a wedged embedded Python interpreter is PLATFORM health.
/// This replica cannot load a Python package any more, and only a restart
/// repairs it. Thus `/ready` must fail, with a fixed reason that does not name
/// the package (CLOACINA-T-1025). This does NOT open the #231 hole again. The
/// import thread of this process sets the wedge, so it cannot spread across
/// the fleet as a shared tenant workload can.
#[tokio::test]
#[serial]
async fn ready_reports_503_when_python_runtime_is_wedged() {
    let state = test_state().await;

    // Healthy first — proves the 503 below comes from the wedge.
    cloacina::python_runtime::reset_python_runtime_wedged_for_tests();
    let req = axum::http::Request::builder()
        .uri("/ready")
        .body(Body::empty())
        .unwrap();
    let (status, _) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK);

    cloacina::python_runtime::mark_python_runtime_wedged(
        "python runtime wedged by package hostile-loop import hang",
    );

    let req = axum::http::Request::builder()
        .uri("/ready")
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state), req).await;

    // Restore before any assertion can unwind the test — the flag is
    // process-global and latching in production.
    cloacina::python_runtime::reset_python_runtime_wedged_for_tests();

    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a wedged python runtime must fail readiness (body: {body})"
    );
    assert_eq!(body["status"], "not ready");
    // CLOACINA-T-1025: `/ready` has no auth, so the package name stays in
    // the server log and the body carries a fixed reason.
    assert_eq!(body["reason"], READY_REASON_PYTHON_WEDGED);
    assert!(
        !body.to_string().contains("hostile-loop"),
        "/ready must not name the package (body: {body})"
    );
}

// ── CLOACINA-T-1025: metrics listener, generic /ready reason ──────────

/// A recorder that is not the global one. It can render `/metrics`, and it
/// needs no database.
fn detached_metrics_handle() -> metrics_exporter_prometheus::PrometheusHandle {
    metrics_exporter_prometheus::PrometheusBuilder::new()
        .build_recorder()
        .handle()
}

/// The metrics listener serves `/metrics` in the Prometheus text format.
/// It needs no database.
#[tokio::test]
async fn metrics_listener_serves_metrics() {
    let app = metrics_router(detached_metrics_handle());
    let req = axum::http::Request::builder()
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(req).await.expect("request failed");
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        content_type.starts_with("text/plain"),
        "got content type {content_type}"
    );
}

/// The metrics listener serves only `/metrics`. The API, the probes and the
/// spec all answer 404 there. It needs no database.
#[tokio::test]
async fn metrics_listener_serves_nothing_else() {
    for path in [
        "/",
        "/health",
        "/ready",
        "/openapi.json",
        "/v1/auth/keys",
        "/v1/tenants/acme/workflows",
        "/metrics/extra",
    ] {
        let app = metrics_router(detached_metrics_handle());
        let req = axum::http::Request::builder()
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "path {path}");
        assert_eq!(
            body["error"], "no route matches this request",
            "path {path}"
        );
    }
}

/// `/ready` gives a fixed reason when the Python runtime has a wedge. The
/// package name in the detail is not in the body. It needs no database.
#[test]
fn ready_response_does_not_name_the_package() {
    let (status, Json(body)) = ready_response(
        true,
        Some("python runtime wedged by package hostile-loop import hang"),
    );
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["status"], "not ready");
    assert_eq!(body["reason"], READY_REASON_PYTHON_WEDGED);
    assert!(!body.to_string().contains("hostile-loop"), "body: {body}");
}

/// The other two `/ready` answers do not change. It needs no database.
#[test]
fn ready_response_database_and_ready_cases() {
    let (status, Json(body)) = ready_response(false, None);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["reason"], "database unreachable");

    // The database is checked first, as before.
    let (_, Json(body)) = ready_response(false, Some("detail"));
    assert_eq!(body["reason"], "database unreachable");

    let (status, Json(body)) = ready_response(true, None);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ready");
    assert!(body.get("reason").is_none());
}

/// With the metrics listener on, the main listener answers 404 for
/// `/metrics` and still serves `/health`. Needs Postgres (`test_state`).
#[tokio::test]
#[serial]
async fn main_listener_returns_404_for_metrics_when_metrics_listener_is_on() {
    let state = test_state().await;

    let req = axum::http::Request::builder()
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router_with(state.clone(), false), req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "no route matches this request");

    let req = axum::http::Request::builder()
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let (status, _) = send_request(build_router_with(state.clone(), false), req).await;
    assert_eq!(status, StatusCode::OK);

    // Without the metrics listener the main listener keeps `/metrics`.
    let req = axum::http::Request::builder()
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    let response = build_router_with(state, true)
        .oneshot(req)
        .await
        .expect("request failed");
    assert_eq!(response.status(), StatusCode::OK);
}

// ── CLOACINA-T-0916: multi-replica truthfulness ─────────────────────────
//
// "Two replicas" are simulated as two independent `Database` handles (two
// connection pools) against the one shared Postgres — exactly the state
// two server processes behind a load balancer would be in.

fn second_replica_db() -> cloacina::database::Database {
    cloacina::database::Database::new(TEST_DB_URL, "cloacina", 2)
}

/// CLOACINA-T-1015: a result POST of an agent can arrive at a replica that
/// did not dispatch the task. It must resolve the wait of the replica that
/// did. Thus the task does not run again after the result-wait timeout.
///
/// Replica A holds the wait and runs the inbox loop with its LISTEN
/// connection. The POST goes through the real handler on replica B, with its
/// own coordinator and its own pool. The wait on A must resolve before the
/// 5 s tick of the loop. This shows the NOTIFY path.
#[tokio::test]
#[serial]
async fn fleet_result_posted_to_another_replica_resolves_the_wait_of_the_dispatcher() {
    use crate::fleet_coordinator::{RESULT_INBOX_CHANNEL, run_result_inbox, sweep_result_inbox};
    use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, AgentOutcome, AgentResultRequest};

    let replica_a = test_state().await;
    let mut replica_b = test_state().await;
    replica_b.database = second_replica_db();
    let inbox_a = cloacina::dal::DAL::new(replica_a.database.clone());

    // Leftovers of an earlier run would be taken for this test's reports.
    sweep_result_inbox(&inbox_a, std::time::Duration::ZERO)
        .await
        .expect("clear the inbox");

    let wake = cloacina::delivery::WakeHandle::new();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let inbox_loop = tokio::spawn(run_result_inbox(
        replica_a.fleet_coordinator.clone(),
        inbox_a.clone(),
        wake.clone(),
        shutdown_rx.clone(),
    ));
    let listener = tokio::spawn(cloacina::delivery::run_pg_listener(
        TEST_DB_URL.to_string(),
        RESULT_INBOX_CHANNEL.to_string(),
        wake,
        shutdown_rx,
    ));
    // Let the listener connect and the loop take its first tick.
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;

    let auth = crate::routes::auth::AuthenticatedKey {
        key_id: uuid::Uuid::new_v4(),
        name: "t1015-agent".to_string(),
        permissions: "agent".to_string(),
        // CLOACINA-T-1118: an agent registers with a key of a tenant.
        tenant_id: Some("public".to_string()),
        is_admin: false,
        max_priority: None,
        expires_at: None,
        renewed_from: None,
    };
    // CLOACINA-T-1050: a report is taken only from a registered agent
    // that the caller key holds, so the agent registers first (through
    // replica B, with the key that reports).
    let agent_id = format!("t1015-agent-{}", uuid::Uuid::new_v4());
    replica_b
        .agent_registry
        .register(
            cloacina_service_dal::FleetAgentRegistration {
                agent_id: agent_id.clone(),
                target_triple: "aarch64-apple-darwin".to_string(),
                capabilities: vec![],
                max_concurrency: 1,
                cpu_millis: None,
                memory_bytes: None,
                agent_version: None,
                protocol_version: None,
                plugin_interface_version: None,
            },
            Vec::new(),
            &crate::routes::agent::principal_of(&auth),
        )
        .await
        .expect("registration must persist")
        .expect("a new agent id is free");

    let task_id = cloacina::UniversalUuid::new_v4();
    let rx = replica_a.fleet_coordinator.register_dispatch(
        task_id,
        cloacina::security::ownership::DispatchTarget {
            tenant_id: Some("public".to_string()),
            agent_id: agent_id.clone(),
            dispatch_id: Some("dispatch-1".to_string()),
        },
    );

    let report = AgentResultRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: agent_id.clone(),
        task_execution_id: task_id.0.to_string(),
        attempt: 1,
        dispatch_id: Some("dispatch-1".to_string()),
        duration_ms: 5,
        outcome: AgentOutcome::Success {
            context: serde_json::json!({"k": "v"}),
            removed_keys: Vec::new(),
        },
        output: None,
    };

    let posted = crate::routes::agent::report_result(
        axum::extract::State(replica_b.clone()),
        axum::Extension(auth.clone()),
        crate::routes::json_body::ApiJson(report.clone()),
    )
    .await;
    assert!(
        posted.is_ok(),
        "replica B accepts a report it has no wait for"
    );
    assert_eq!(
        replica_b.fleet_coordinator.pending_count(),
        0,
        "replica B never had the wait"
    );

    let got = tokio::time::timeout(std::time::Duration::from_secs(4), rx)
        .await
        .expect("the NOTIFY wakes replica A before its slow tick")
        .expect("the wait on replica A is resolved");
    assert_eq!(got.dispatch_id.as_deref(), Some("dispatch-1"));
    assert_eq!(got.agent_id, report.agent_id);
    assert_eq!(replica_a.fleet_coordinator.pending_count(), 0);
    assert!(
        inbox_a
            .fleet_result_inbox()
            .list_for(&[task_id])
            .await
            .unwrap()
            .is_empty(),
        "the taken report leaves no row"
    );

    // A second copy of the report (an agent retry whose first POST did
    // arrive) has no wait anywhere: stored, taken by nobody, gone by age.
    let again = crate::routes::agent::report_result(
        axum::extract::State(replica_b.clone()),
        axum::Extension(auth),
        crate::routes::json_body::ApiJson(report),
    )
    .await;
    assert!(again.is_ok());
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        inbox_a
            .fleet_result_inbox()
            .list_for(&[task_id])
            .await
            .unwrap()
            .len(),
        1,
        "a report nobody waits for stays stored and resolves nothing"
    );
    assert_eq!(
        sweep_result_inbox(&inbox_a, std::time::Duration::ZERO)
            .await
            .unwrap(),
        1
    );

    shutdown_tx.send(true).unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), inbox_loop).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), listener).await;
    let _ = replica_b.agent_registry.deregister(&agent_id).await;
}

/// A WS ticket that "replica A" makes must redeem on "replica B", and only
/// once, on either replica.
#[tokio::test]
#[serial]
async fn ws_ticket_minted_on_one_replica_redeems_on_another_once() {
    let state = test_state().await;
    let store_a = crate::routes::auth::WsTicketStore::with_db(
        state.database.clone(),
        std::time::Duration::from_secs(60),
    );
    let store_b = crate::routes::auth::WsTicketStore::with_db(
        second_replica_db(),
        std::time::Duration::from_secs(60),
    );

    let auth = crate::routes::auth::AuthenticatedKey {
        key_id: uuid::Uuid::new_v4(),
        name: "cross-replica-ticket".to_string(),
        permissions: "read".to_string(),
        tenant_id: Some("acme".to_string()),
        is_admin: false,
        max_priority: None,
        expires_at: None,
        renewed_from: None,
    };
    let ticket = store_a.issue(auth).await;

    let redeemed = store_b
        .consume(&ticket)
        .await
        .expect("ticket minted on replica A must redeem on replica B");
    assert_eq!(redeemed.name, "cross-replica-ticket");
    assert_eq!(redeemed.tenant_id.as_deref(), Some("acme"));
    assert!(!redeemed.is_admin);

    // Single-use: replays fail on BOTH replicas.
    assert!(store_a.consume(&ticket).await.is_none());
    assert!(store_b.consume(&ticket).await.is_none());
}

/// Single use must hold when CONCURRENT redeem attempts arrive on both
/// replicas. Exactly one attempt wins the atomic CAS.
#[tokio::test]
#[serial]
async fn ws_ticket_single_use_under_concurrent_cross_replica_redeems() {
    let state = test_state().await;
    let store_a = Arc::new(crate::routes::auth::WsTicketStore::with_db(
        state.database.clone(),
        std::time::Duration::from_secs(60),
    ));
    let store_b = Arc::new(crate::routes::auth::WsTicketStore::with_db(
        second_replica_db(),
        std::time::Duration::from_secs(60),
    ));

    let auth = crate::routes::auth::AuthenticatedKey {
        key_id: uuid::Uuid::new_v4(),
        name: "contended-ticket".to_string(),
        permissions: "read".to_string(),
        tenant_id: None,
        is_admin: false,
        max_priority: None,
        expires_at: None,
        renewed_from: None,
    };
    let ticket = store_a.issue(auth).await;

    let mut handles = Vec::new();
    for i in 0..8u32 {
        let store = if i % 2 == 0 {
            store_a.clone()
        } else {
            store_b.clone()
        };
        let ticket = ticket.clone();
        handles.push(tokio::spawn(async move {
            store.consume(&ticket).await.is_some()
        }));
    }
    let mut successes = 0;
    for h in handles {
        if h.await.expect("redeem task must not panic") {
            successes += 1;
        }
    }
    assert_eq!(
        successes, 1,
        "exactly one concurrent redeemer may win the single-use CAS"
    );
}

/// Roster reads (selection, tenant guard, heartbeats) must see an agent
/// that registers and sends heartbeats through a DIFFERENT replica. The sweep
/// of dead agents must also evict across replicas, exactly once.
#[tokio::test]
#[serial]
async fn agent_roster_selection_and_reclaim_see_other_replicas_agents() {
    let state = test_state().await;
    let registry_a = crate::agent_registry::AgentRegistry::new(
        state.database.clone(),
        std::time::Duration::from_secs(60),
    );
    let registry_b = crate::agent_registry::AgentRegistry::new(
        second_replica_db(),
        std::time::Duration::from_secs(60),
    );

    let agent_id = format!("t0916-agent-{}", uuid::Uuid::new_v4().simple());
    let tenant = format!("t0916-tenant-{}", uuid::Uuid::new_v4().simple());
    let owner_key = cloacina::security::ownership::Principal {
        key_id: uuid::Uuid::new_v4(),
        tenant_id: Some(tenant.clone()),
        is_admin: false,
    };
    registry_a
        .register(
            cloacina_service_dal::FleetAgentRegistration {
                agent_id: agent_id.clone(),
                target_triple: "aarch64-apple-darwin".to_string(),
                capabilities: vec![],
                max_concurrency: 4,
                // CLOACINA-T-1027: the agent's totals are on the roster
                // row, so every replica packs against the same size.
                cpu_millis: Some(4000),
                memory_bytes: Some(32 << 30),
                agent_version: None,
                protocol_version: None,
                plugin_interface_version: None,
            },
            Vec::new(),
            &owner_key,
        )
        .await
        .expect("registration must persist")
        .expect("a new agent id is free");

    // Replica B sees the agent as live, with the right tenant.
    let live_b = registry_b.live_agents().await.expect("roster read");
    let seen = live_b
        .iter()
        .find(|a| a.agent_id == agent_id)
        .expect("agent registered via replica A must be live on replica B");
    assert_eq!(seen.tenant_id.as_deref(), Some(tenant.as_str()));
    assert_eq!(seen.cpu_millis, Some(4000));
    assert_eq!(seen.memory_bytes, Some(32 << 30));
    assert_eq!(
        registry_b.agent_owner(&agent_id).await.expect("lookup"),
        Some(cloacina::security::ownership::AgentOwner {
            tenant_id: Some(tenant.clone()),
            owner_key_id: Some(owner_key.key_id),
        }),
        "the ownership guard must resolve the tenant and the owner key on any replica"
    );

    // Same-tenant selection on replica B picks it.
    let chosen = crate::agent_registry::select_fleet_agent(
        &live_b,
        &Some(tenant.clone()),
        &cloacina_server_fleet::package_needs::PackageNeeds::default(),
        &crate::agent_registry::TaskDemand::pool(cloacina_api_types::DEFAULT_AGENT_POOL),
        &crate::agent_registry::FleetLoad::new(),
    )
    .expect("selection must see the other replica's agent");
    assert_eq!(chosen.agent_id, agent_id);

    // A heartbeat landing on replica B does NOT flap ("not registered").
    assert!(
        registry_b
            .record_heartbeat(&agent_id, 2, 2)
            .await
            .expect("heartbeat persist"),
        "heartbeat must succeed on a replica the agent did not register with"
    );

    // Dead-agent sweep: with a min (1s) liveness window on replica B, the
    // agent goes stale after ~1s and the sweep — running on B — evicts the
    // agent registered via A, exactly once.
    let sweeper_b = crate::agent_registry::AgentRegistry::new(
        second_replica_db(),
        std::time::Duration::from_secs(1),
    );
    tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
    let dead = sweeper_b.sweep_dead().await.expect("sweep");
    assert!(
        dead.iter().any(|a| a.agent_id == agent_id),
        "sweep on replica B must evict the stale agent registered via A"
    );
    // Exactly once: a second sweep owns nothing for this agent.
    let dead_again = sweeper_b.sweep_dead().await.expect("sweep");
    assert!(
        !dead_again.iter().any(|a| a.agent_id == agent_id),
        "an evicted agent must not be reclaimable twice"
    );
    // And it is gone from every replica's live view.
    let live_a = registry_a.live_agents().await.expect("roster read");
    assert!(!live_a.iter().any(|a| a.agent_id == agent_id));
}

/// CLOACINA-T-0916 acceptance: a crashed computation graph must NOT fail
/// `/ready`. Before, one bad package took each replica out of the load
/// balancer at once. The crash stays visible in `GET /v1/health/graphs`.
#[tokio::test]
#[serial]
async fn ready_stays_200_with_crashed_graph_visible_in_health_routes() {
    use cloacina::accumulator::{
        Accumulator, AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender,
        CheckpointHandle, accumulator_runtime,
    };
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
        ComputationGraphDeclaration, ReactorDeclaration,
    };
    use cloacina::computation_graph::types::GraphResult;
    use cloacina::computation_graph::{InputCache, SourceName};
    use cloacina::reactor::runtime::{CompiledGraphFn, InputStrategy, ReactionMode};
    use tokio::sync::{mpsc, watch};

    /// A passthrough accumulator. It is a copy of the test factory of the scheduler.
    struct PassthroughFactory;
    impl AccumulatorFactory for PassthroughFactory {
        fn spawn(
            &self,
            name: String,
            boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
            shutdown_rx: watch::Receiver<bool>,
            config: AccumulatorSpawnConfig,
        ) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
            let (socket_tx, socket_rx) = mpsc::channel(64);

            struct Passthrough;
            #[async_trait::async_trait]
            impl Accumulator for Passthrough {
                type Output = serde_json::Value;
                fn process(&mut self, event: Vec<u8>) -> Option<serde_json::Value> {
                    serde_json::from_slice(&event).ok()
                }
            }

            let checkpoint = config
                .dal
                .map(|dal| CheckpointHandle::new(dal, config.graph_name.clone(), name.clone()));
            let sender = BoundarySender::with_freshness(
                boundary_tx,
                SourceName::new(&name),
                config.freshness.clone(),
            );
            let ctx = AccumulatorContext {
                output: sender,
                name: name.clone(),
                shutdown: shutdown_rx,
                checkpoint,
                health: config.health_tx,
            };
            let handle = tokio::spawn(accumulator_runtime(
                Passthrough,
                ctx,
                socket_rx,
                AccumulatorRuntimeConfig::default(),
            ));
            (socket_tx, handle)
        }
    }

    // Share ONE endpoint registry between the routes and the scheduler so
    // both the event push and the health API see the same graph.
    let mut state = test_state().await;
    let registry = EndpointRegistry::new();
    state.endpoint_registry = registry.clone();
    state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));

    // A graph whose compiled fn PANICS on fire — the reactor task dies,
    // which is exactly the "crashed CG" condition that used to flip
    // /ready false replica-wide.
    let graph_fn: CompiledGraphFn = Arc::new(|_cache: InputCache| {
        Box::pin(async {
            panic!("t0916: deliberate graph crash");
            #[allow(unreachable_code)]
            GraphResult::completed(vec![])
        })
    });
    let decl = ComputationGraphDeclaration {
        name: "t0916_crash_graph".to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: "t0916_alpha".to_string(),
            factory: Arc::new(PassthroughFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn,
            constructor: None,
        },
        tenant_id: None,
        reactor_name: None,
        topology: None,
    };
    state
        .graph_scheduler
        .load_graph(decl)
        .await
        .expect("graph loads");

    // Fire it: push one event, then wait for the reactor task to die.
    registry
        .send_to_accumulator_waiting(
            "t0916_alpha",
            cloacina::reactor::endpoints::EndpointScope::untenanted(),
            b"{\"v\":1}".to_vec(),
        )
        .await
        .expect("event push");
    let mut crashed = false;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let graphs = state.graph_scheduler.list_graphs().await;
        if graphs
            .iter()
            .any(|g| g.name == "t0916_crash_graph" && !g.running)
        {
            crashed = true;
            break;
        }
    }
    assert!(crashed, "the deliberately-panicking graph must crash");

    let admin_key = create_test_api_key(&state).await;
    let app = build_router(state);

    // /ready stays 200 — platform (DB) health only, not tenant workloads.
    let (status, body) = send_request(
        app.clone(),
        axum::http::Request::builder()
            .uri("/ready")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a crashed CG must not fail /ready (got body: {body})"
    );
    assert_eq!(body["status"], "ready");

    // ... while the crash IS visible via the graph-health route.
    let (status, body) = send_request(
        app,
        axum::http::Request::builder()
            .uri("/v1/health/graphs")
            .header("Authorization", format!("Bearer {admin_key}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().expect("items array");
    assert!(
        items.iter().any(|g| g["name"] == "t0916_crash_graph"),
        "the crashed graph must remain visible via /v1/health/graphs: {body}"
    );
}

/// CLOACINA-T-1053: on a server, a graph of the `public` tenant carries the
/// tenant `public`, and "no tenant" on a key grants nothing.
///
/// - The load refuses a graph with no tenant.
/// - A key of another tenant does not see the `public` graph, and cannot
///   inject into it or fire it. A key with no tenant that is not an admin
///   (an OIDC `_` rule) also cannot.
/// - The key with no tenant still reads `whoami`.
/// - A `public` key and the admin key see the graph.
#[tokio::test]
#[serial]
async fn t1053_public_graph_is_closed_to_other_tenants_and_no_tenant_keys() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
        ComputationGraphDeclaration, ReactorDeclaration,
    };
    use cloacina::computation_graph::types::GraphResult;
    use cloacina::computation_graph::{InputCache, SourceName};
    use cloacina::reactor::runtime::{CompiledGraphFn, InputStrategy, ReactionMode};
    use tokio::sync::{mpsc, watch};

    /// An accumulator that reads its socket and emits nothing.
    struct DrainFactory;
    impl AccumulatorFactory for DrainFactory {
        fn spawn(
            &self,
            _name: String,
            _boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
            mut shutdown_rx: watch::Receiver<bool>,
            _config: AccumulatorSpawnConfig,
        ) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
            let (socket_tx, mut socket_rx) = mpsc::channel::<Vec<u8>>(64);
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

    fn decl(tenant: Option<&str>) -> ComputationGraphDeclaration {
        let graph_fn: CompiledGraphFn =
            Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));
        ComputationGraphDeclaration {
            name: "t1053_public_graph".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "t1053_public_acc".to_string(),
                factory: Arc::new(DrainFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: tenant.map(str::to_string),
            reactor_name: Some("t1053_public_rx".to_string()),
            topology: None,
        }
    }

    // The registry and the scheduler as `run` builds them.
    let mut state = test_state().await;
    let registry = EndpointRegistry::requiring_tenants();
    state.endpoint_registry = registry.clone();
    state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));

    let err = state
        .graph_scheduler
        .load_graph(decl(None))
        .await
        .expect_err("the server refuses a graph with no tenant");
    assert!(err.contains("has no tenant"), "{err}");
    state
        .graph_scheduler
        .load_graph(decl(Some("public")))
        .await
        .expect("the public graph loads");

    let admin_key = create_test_api_key(&state).await;
    let public_key = create_tenant_api_key(&state, "public", "admin").await;
    let acme_key = create_tenant_api_key(&state, "t1053_acme", "admin").await;
    // The key an OIDC `_` rule mints: no tenant, not a platform admin.
    let no_tenant_key = {
        let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
        cloacina::dal::DAL::new(state.database.clone())
            .api_keys()
            .create_key(&hash, "t1053-no-tenant", None, false, "admin")
            .await
            .expect("create the no-tenant key");
        plaintext
    };
    let scheduler = state.graph_scheduler.clone();
    let app = build_router(state);

    let get = |uri: &str, key: &str| {
        axum::http::Request::builder()
            .uri(uri)
            .header("Authorization", format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap()
    };
    let post = |uri: &str, key: &str, body: serde_json::Value| {
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("Authorization", format!("Bearer {key}"))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let names = |body: &serde_json::Value| -> Vec<String> {
        body["items"]
            .as_array()
            .expect("items array")
            .iter()
            .filter_map(|i| i["name"].as_str().map(str::to_string))
            .collect()
    };

    for (who, key) in [("another tenant", &acme_key), ("no tenant", &no_tenant_key)] {
        for uri in [
            "/v1/health/graphs",
            "/v1/health/reactors",
            "/v1/health/accumulators",
        ] {
            let (status, body) = send_request(app.clone(), get(uri, key)).await;
            assert_eq!(status, StatusCode::OK, "{who}: GET {uri}: {body}");
            assert!(
                !names(&body).iter().any(|n| n.starts_with("t1053_public_")),
                "{who}: GET {uri} must not list the public graph: {body}"
            );
        }
        let (status, _) = send_request(
            app.clone(),
            get("/v1/health/graphs/t1053_public_graph", key),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{who}: graph detail");
        let (status, _) = send_request(
            app.clone(),
            get("/v1/health/reactors/t1053_public_rx/fires", key),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{who}: reactor fires");

        let (status, body) = send_request(
            app.clone(),
            post(
                "/v1/health/accumulators/t1053_public_acc/inject",
                key,
                serde_json::json!({ "event": { "v": 1 } }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}: inject: {body}");
        let (status, body) = send_request(
            app.clone(),
            post(
                "/v1/health/reactors/t1053_public_rx/fire",
                key,
                serde_json::json!({ "mode": "force_fire" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}: fire: {body}");
    }

    // What the key with no tenant keeps: its own session routes.
    let (status, body) = send_request(app.clone(), get("/v1/auth/whoami", &no_tenant_key)).await;
    assert_eq!(status, StatusCode::OK, "whoami: {body}");

    // The public tenant's own key and the platform admin see the graph.
    for (who, key) in [("public", &public_key), ("admin", &admin_key)] {
        let (status, body) = send_request(app.clone(), get("/v1/health/graphs", key)).await;
        assert_eq!(status, StatusCode::OK, "{who}: {body}");
        assert!(
            names(&body).contains(&"t1053_public_graph".to_string()),
            "{who} must see the public graph: {body}"
        );
    }
    let (status, body) = send_request(
        app.clone(),
        post(
            "/v1/health/accumulators/t1053_public_acc/inject",
            &public_key,
            serde_json::json!({ "event": { "v": 1 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "public inject: {body}");

    scheduler.shutdown_all().await;
}

/// CLOACINA-T-1195: the reactor and accumulator interface routes check
/// the tenant of the caller, as the fires routes do. A key of another
/// tenant gets 404 for each. The key of the owner tenant and the platform
/// admin get 200.
#[tokio::test]
#[serial]
async fn t1195_interface_routes_refuse_another_tenant() {
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, AccumulatorFactory, AccumulatorSpawnConfig,
        ComputationGraphDeclaration, ReactorDeclaration,
    };
    use cloacina::computation_graph::types::GraphResult;
    use cloacina::computation_graph::{InputCache, SourceName};
    use cloacina::reactor::runtime::{CompiledGraphFn, InputStrategy, ReactionMode};
    use tokio::sync::{mpsc, watch};

    /// An accumulator that reads its socket and emits nothing.
    struct DrainFactory;
    impl AccumulatorFactory for DrainFactory {
        fn spawn(
            &self,
            _name: String,
            _boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
            mut shutdown_rx: watch::Receiver<bool>,
            _config: AccumulatorSpawnConfig,
        ) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
            let (socket_tx, mut socket_rx) = mpsc::channel::<Vec<u8>>(64);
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

    let graph_fn: CompiledGraphFn =
        Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));
    let decl = ComputationGraphDeclaration {
        name: "t1195_graph".to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: "t1195_acc".to_string(),
            factory: Arc::new(DrainFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn,
            constructor: None,
        },
        tenant_id: Some("public".to_string()),
        reactor_name: Some("t1195_rx".to_string()),
        topology: None,
    };

    let mut state = test_state().await;
    let registry = EndpointRegistry::requiring_tenants();
    state.endpoint_registry = registry.clone();
    state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry.clone()));
    state
        .graph_scheduler
        .load_graph(decl)
        .await
        .expect("the public graph loads");

    let admin_key = create_test_api_key(&state).await;
    let public_key = create_tenant_api_key(&state, "public", "read").await;
    let other_key = create_tenant_api_key(&state, "t1195_other", "admin").await;
    let scheduler = state.graph_scheduler.clone();
    let app = build_router(state);

    let get = |uri: &str, key: &str| {
        axum::http::Request::builder()
            .uri(uri)
            .header("Authorization", format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap()
    };
    let routes = [
        (
            "/v1/health/reactors/t1195_rx/interface",
            "reactor_not_found",
        ),
        (
            "/v1/health/accumulators/t1195_acc/interface",
            "accumulator_not_found",
        ),
    ];

    for (uri, code) in routes {
        let (status, body) = send_request(app.clone(), get(uri, &other_key)).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "another tenant: {uri}: {body}"
        );
        assert_eq!(body["code"], code, "another tenant: {uri}: {body}");
        for (who, key) in [("public", &public_key), ("admin", &admin_key)] {
            let (status, body) = send_request(app.clone(), get(uri, key)).await;
            assert_eq!(status, StatusCode::OK, "{who}: {uri}: {body}");
        }
    }

    scheduler.shutdown_all().await;
}

#[tokio::test]
#[serial]
async fn test_metrics_returns_prometheus_format() {
    let state = test_state().await;

    // Record some test metrics so the output isn't empty
    metrics::counter!(
        "cloacina_workflows_total",
        "status" => "completed",
        "reason" => "ok",
    )
    .increment(3);
    metrics::counter!(
        "cloacina_tasks_total",
        "status" => "completed",
        "reason" => "ok",
    )
    .increment(10);
    metrics::counter!(
        "cloacina_tasks_total",
        "status" => "failed",
        "reason" => "task_error",
    )
    .increment(2);

    let app = build_router(state);

    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");

    assert_eq!(response.status(), StatusCode::OK);

    let content_type = response
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        content_type.contains("text/plain"),
        "Content-Type should be text/plain for Prometheus, got: {}",
        content_type
    );

    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    // Verify Prometheus text format: HELP, TYPE, and metric lines
    assert!(
        text.contains("cloacina_workflows_total"),
        "Metrics should contain workflow counters. Got:\n{}",
        text
    );
    assert!(
        text.contains("cloacina_tasks_total"),
        "Metrics should contain task counters. Got:\n{}",
        text
    );
}

#[tokio::test]
#[serial]
async fn test_scheduler_loop_metrics_emit() {
    let state = test_state().await;

    // Emit each new scheduler-loop metric exactly as the production code does.
    // Mirrors:
    //   - executor/thread_task_executor.rs claim_for_runner → {claimed, contended}
    //   - execution_planner/scheduler_loop.rs dispatch_ready_tasks (no work) → empty
    //   - executor/thread_task_executor.rs heartbeat loop on Ok
    //   - execution_planner/stale_claim_sweeper.rs after mark_ready succeeds
    metrics::counter!(
        "cloacina_scheduler_claim_attempts_total",
        "outcome" => "claimed",
    )
    .increment(1);
    metrics::counter!(
        "cloacina_scheduler_claim_attempts_total",
        "outcome" => "contended",
    )
    .increment(1);
    metrics::counter!(
        "cloacina_scheduler_claim_attempts_total",
        "outcome" => "empty",
    )
    .increment(1);
    metrics::counter!("cloacina_scheduler_heartbeat_writes_total").increment(1);
    metrics::counter!("cloacina_scheduler_stale_claims_swept_total").increment(1);

    let app = build_router(state);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");

    assert_eq!(response.status(), StatusCode::OK);
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    // Each new metric registered with describe_counter! and emitted at least once
    // must appear in the exposition output.
    assert!(
        text.contains("cloacina_scheduler_claim_attempts_total"),
        "Missing claim_attempts_total in /metrics output:\n{}",
        text
    );
    // All three outcome label values must be present.
    for outcome in ["claimed", "contended", "empty"] {
        assert!(
            text.contains(&format!(
                "cloacina_scheduler_claim_attempts_total{{outcome=\"{}\"}}",
                outcome
            )),
            "Missing outcome={} label in claim_attempts_total. Got:\n{}",
            outcome,
            text
        );
    }
    assert!(
        text.contains("cloacina_scheduler_heartbeat_writes_total"),
        "Missing heartbeat_writes_total in /metrics output:\n{}",
        text
    );
    assert!(
        text.contains("cloacina_scheduler_stale_claims_swept_total"),
        "Missing stale_claims_swept_total in /metrics output:\n{}",
        text
    );
}

#[tokio::test]
#[serial]
async fn test_supervisor_health_metrics_emit() {
    let state = test_state().await;

    // Emit each new supervisor / health metric exactly as the production
    // code does. Mirrors:
    //   - computation_graph/scheduler.rs check_and_restart_failed →
    //     supervisor_restarts_total at reactor + accumulator restart paths
    //   - computation_graph/scheduler.rs emit_health_metrics →
    //     component_health gauge from supervision tick
    metrics::counter!(
        "cloacina_supervisor_restarts_total",
        "graph" => "test_graph",
        "component" => "reactor",
        "reason" => "panic",
    )
    .increment(1);
    metrics::counter!(
        "cloacina_supervisor_restarts_total",
        "graph" => "test_graph",
        "component" => "acc_a",
        "reason" => "error",
    )
    .increment(1);

    for state_label in ["healthy", "degraded", "starting", "stopped", "crashed"] {
        let value = if state_label == "healthy" { 1.0 } else { 0.0 };
        metrics::gauge!(
            "cloacina_component_health",
            "graph" => "test_graph",
            "component" => "reactor",
            "state" => state_label,
        )
        .set(value);
    }

    let app = build_router(state);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");

    assert_eq!(response.status(), StatusCode::OK);
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    assert!(
        text.contains("cloacina_supervisor_restarts_total"),
        "Missing supervisor_restarts_total in /metrics output:\n{}",
        text
    );
    // Both bounded reasons must round-trip through the exporter.
    for reason in ["panic", "error"] {
        assert!(
            text.contains(&format!("reason=\"{}\"", reason)),
            "Missing reason={} in supervisor restarts. Got:\n{}",
            reason,
            text
        );
    }
    assert!(
        text.contains("cloacina_component_health"),
        "Missing component_health gauge in /metrics output:\n{}",
        text
    );
    // Exactly one state==1 invariant: assert all five state values appear
    // (one as 1, four as 0).
    for state_label in ["healthy", "degraded", "starting", "stopped", "crashed"] {
        assert!(
            text.contains(&format!("state=\"{}\"", state_label)),
            "Missing state={} in component_health. Got:\n{}",
            state_label,
            text
        );
    }
}

#[tokio::test]
#[serial]
async fn test_accumulator_metrics_emit() {
    let state = test_state().await;

    // Emit each accumulator metric exactly as the production runtimes do.
    for kind in ["passthrough", "stream", "polling", "batch"] {
        metrics::counter!(
            "cloacina_accumulator_events_total",
            "graph" => "test_graph",
            "accumulator" => format!("acc_{}", kind),
            "kind" => kind,
        )
        .increment(1);
        metrics::histogram!(
            "cloacina_accumulator_emit_duration_seconds",
            "graph" => "test_graph",
            "accumulator" => format!("acc_{}", kind),
        )
        .record(0.001);
    }
    metrics::gauge!(
        "cloacina_accumulator_buffer_depth",
        "graph" => "test_graph",
        "accumulator" => "acc_batch",
    )
    .set(42.0);
    metrics::counter!(
        "cloacina_accumulator_checkpoint_writes_total",
        "graph" => "test_graph",
        "accumulator" => "acc_passthrough",
    )
    .increment(1);

    let app = build_router(state);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");

    assert_eq!(response.status(), StatusCode::OK);
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    // All four kind label values must round-trip
    for kind in ["passthrough", "stream", "polling", "batch"] {
        assert!(
            text.contains(&format!("kind=\"{}\"", kind)),
            "Missing kind={} in accumulator_events_total. Got:\n{}",
            kind,
            text
        );
    }
    assert!(
        text.contains("cloacina_accumulator_emit_duration_seconds"),
        "Missing emit_duration histogram in /metrics output:\n{}",
        text
    );
    assert!(
        text.contains("cloacina_accumulator_buffer_depth"),
        "Missing buffer_depth gauge in /metrics output:\n{}",
        text
    );
    assert!(
        text.contains("cloacina_accumulator_checkpoint_writes_total"),
        "Missing checkpoint_writes_total in /metrics output:\n{}",
        text
    );
}

#[tokio::test]
#[serial]
async fn test_reactor_metrics_emit() {
    let state = test_state().await;

    for strategy in ["when_any", "when_all", "sequential"] {
        metrics::counter!(
            "cloacina_reactor_fires_total",
            "graph" => "test_graph",
            "reactor" => "test_reactor",
            "strategy" => strategy,
        )
        .increment(1);
    }
    metrics::histogram!(
        "cloacina_reactor_fire_duration_seconds",
        "graph" => "test_graph",
        "reactor" => "test_reactor",
    )
    .record(0.002);
    for source in ["src_a", "src_b"] {
        metrics::gauge!(
            "cloacina_reactor_cache_age_seconds",
            "graph" => "test_graph",
            "reactor" => "test_reactor",
            "source" => source,
        )
        .set(1.5);
    }

    let app = build_router(state);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");
    assert_eq!(response.status(), StatusCode::OK);
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    for strategy in ["when_any", "when_all", "sequential"] {
        assert!(
            text.contains(&format!("strategy=\"{}\"", strategy)),
            "Missing strategy={} in reactor_fires_total. Got:\n{}",
            strategy,
            text
        );
    }
    assert!(
        text.contains("cloacina_reactor_fire_duration_seconds"),
        "Missing fire_duration histogram in /metrics output:\n{}",
        text
    );
    assert!(
        text.contains("cloacina_reactor_cache_age_seconds"),
        "Missing cache_age gauge in /metrics output:\n{}",
        text
    );
}

#[tokio::test]
#[serial]
async fn test_ws_metrics_emit() {
    let state = test_state().await;

    for endpoint in ["accumulator", "reactor"] {
        metrics::gauge!(
            "cloacina_ws_connections_active",
            "endpoint" => endpoint,
        )
        .set(1.0);
        for direction in ["in", "out"] {
            metrics::counter!(
                "cloacina_ws_messages_total",
                "endpoint" => endpoint,
                "direction" => direction,
            )
            .increment(1);
        }
    }
    for reason in [
        "ticket_expired",
        "invalid_key",
        "tenant_mismatch",
        "not_authorized",
    ] {
        metrics::counter!(
            "cloacina_ws_auth_failures_total",
            "reason" => reason,
        )
        .increment(1);
    }

    let app = build_router(state);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");
    assert_eq!(response.status(), StatusCode::OK);
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    for endpoint in ["accumulator", "reactor"] {
        assert!(
            text.contains(&format!("endpoint=\"{}\"", endpoint)),
            "Missing endpoint={} label. Got:\n{}",
            endpoint,
            text
        );
    }
    for direction in ["in", "out"] {
        assert!(
            text.contains(&format!("direction=\"{}\"", direction)),
            "Missing direction={} label in ws_messages_total. Got:\n{}",
            direction,
            text
        );
    }
    for reason in [
        "ticket_expired",
        "invalid_key",
        "tenant_mismatch",
        "not_authorized",
    ] {
        assert!(
            text.contains(&format!("reason=\"{}\"", reason)),
            "Missing reason={} in ws_auth_failures_total. Got:\n{}",
            reason,
            text
        );
    }
}

#[tokio::test]
#[serial]
async fn test_persist_failure_metrics_emit() {
    let state = test_state().await;

    for kind in [
        "cache_serialize",
        "dirty_serialize",
        "seq_serialize",
        "save",
    ] {
        metrics::counter!(
            "cloacina_reactor_persist_failures_total",
            "graph" => "test_graph",
            "reactor" => "test_reactor",
            "kind" => kind,
        )
        .increment(1);
    }
    for kind in ["checkpoint", "boundary", "batch_buffer"] {
        metrics::counter!(
            "cloacina_accumulator_persist_failures_total",
            "graph" => "test_graph",
            "accumulator" => "acc0",
            "kind" => kind,
        )
        .increment(1);
    }

    let app = build_router(state);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");
    assert_eq!(response.status(), StatusCode::OK);
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    for kind in [
        "cache_serialize",
        "dirty_serialize",
        "seq_serialize",
        "save",
    ] {
        assert!(
            text.contains(&format!(
                "cloacina_reactor_persist_failures_total{{graph=\"test_graph\",kind=\"{}\"",
                kind
            )) || text.contains(&format!("kind=\"{}\"", kind)),
            "Missing kind={} in reactor_persist_failures_total. Got:\n{}",
            kind,
            text
        );
    }
    for kind in ["checkpoint", "boundary", "batch_buffer"] {
        assert!(
            text.contains(&format!("kind=\"{}\"", kind)),
            "Missing kind={} in accumulator_persist_failures_total. Got:\n{}",
            kind,
            text
        );
    }
}

/// Labels that the cardinality guard leaves out of a label set
/// (CLOACINA-T-1104):
///
/// - `le` and `quantile`: the series of one histogram or one summary. The
///   exporter writes a histogram with no buckets as a summary, with 7
///   `quantile` lines for each label set. They are a fixed number, not a
///   label that grows.
/// - `tenant`: one value for each tenant (see "Metric reference" in the
///   metrics catalog). The tests share one recorder. Thus a scrape has the
///   tenants of all the tests that ran before. The guard counts the label
///   sets of one tenant.
const CARDINALITY_IGNORED_LABELS: &[&str] = &["le", "quantile", "tenant"];

/// The maximum number of distinct label sets of a metric in the guard,
/// without the labels of [`CARDINALITY_IGNORED_LABELS`].
/// `cloacina_component_health` has five `state` label sets for each graph
/// and component that a test loads. The tests share one recorder. In a full
/// run, the graphs of the CLOACINA-T-1247 test put it over 64, and the graph
/// of the CLOACINA-T-1383 tests puts it over 128.
fn cardinality_ceiling(metric: &str) -> usize {
    match metric {
        "cloacina_api_request_duration_seconds"
        | "cloacina_api_requests_total"
        | "cloacina_component_health" => 256,
        _ => 64,
    }
}

/// One summary line set for a label block, as the exporter writes it.
fn summary_lines(metric: &str, labels: &str) -> String {
    let mut out = String::new();
    for quantile in ["0", "0.5", "0.9", "0.95", "0.99", "0.999", "1"] {
        out.push_str(&format!("{metric}{{{labels},quantile=\"{quantile}\"}} 1\n"));
    }
    out.push_str(&format!("{metric}_sum{{{labels}}} 7\n"));
    out.push_str(&format!("{metric}_count{{{labels}}} 7\n"));
    out
}

/// CLOACINA-T-1104: 40 tenants and the quantile lines of a summary do not
/// trip the guard. This is the scrape that failed: the guard counted the two
/// `kind` values once for each tenant and each quantile.
#[test]
fn the_cardinality_guard_counts_the_label_sets_of_one_tenant() {
    let mut text = String::from("# TYPE cloacina_context_size_bytes summary\n");
    for tenant in 0..40 {
        for kind in ["input", "result"] {
            text.push_str(&summary_lines(
                "cloacina_context_size_bytes",
                &format!("kind=\"{kind}\",tenant=\"tenant_{tenant}\""),
            ));
        }
    }
    // As the guard counted before: every tenant and every quantile.
    assert_eq!(
        distinct_label_sets(&text, &["le"])["cloacina_context_size_bytes"].len(),
        40 * 2 * 8
    );
    let sets = distinct_label_sets(&text, CARDINALITY_IGNORED_LABELS);
    assert_eq!(sets["cloacina_context_size_bytes"].len(), 2);
    assert!(2 <= cardinality_ceiling("cloacina_context_size_bytes"));
}

/// The guard still fails a metric with an unbounded label, alone or next
/// to `tenant`.
#[test]
fn the_cardinality_guard_still_fails_an_unbounded_label() {
    let mut text = String::new();
    for id in 0..100 {
        text.push_str(&format!("cloacina_bad_total{{task_id=\"task-{id}\"}} 1\n"));
        text.push_str(&summary_lines(
            "cloacina_bad_seconds",
            &format!("tenant=\"acme\",task_id=\"task-{id}\""),
        ));
    }
    // A label whose name only starts like an ignored one is counted.
    for id in 0..100 {
        text.push_str(&format!(
            "cloacina_bad_names_total{{tenant_task=\"t{id}\"}} 1\n"
        ));
    }
    let sets = distinct_label_sets(&text, CARDINALITY_IGNORED_LABELS);
    for metric in [
        "cloacina_bad_total",
        "cloacina_bad_seconds",
        "cloacina_bad_names_total",
    ] {
        assert_eq!(sets[metric].len(), 100, "{metric}");
        assert!(sets[metric].len() > cardinality_ceiling(metric), "{metric}");
    }
}

/// The distinct label sets of each `cloacina_*` metric in a Prometheus
/// scrape, with the labels named in `ignored` left out of each set.
fn distinct_label_sets(
    text: &str,
    ignored: &[&str],
) -> std::collections::HashMap<String, std::collections::HashSet<String>> {
    let mut label_sets: std::collections::HashMap<String, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for line in text.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        // Capture metric name up to '{' or whitespace.
        let name_end = line
            .find('{')
            .or_else(|| line.find(' '))
            .unwrap_or(line.len());
        let name = &line[..name_end];
        // Strip the `_bucket`, `_sum` and `_count` suffixes so all series
        // of one histogram or summary count as the same metric.
        let canonical: &str = if let Some(stripped) = name.strip_suffix("_bucket") {
            stripped
        } else if let Some(stripped) = name.strip_suffix("_sum") {
            stripped
        } else if let Some(stripped) = name.strip_suffix("_count") {
            stripped
        } else {
            name
        };
        if !canonical.starts_with("cloacina_") {
            continue;
        }
        let labels = match (line.find('{'), line.rfind('}')) {
            (Some(a), Some(b)) if b > a => &line[a + 1..b],
            _ => "",
        };
        let canonical_labels: Vec<&str> = labels
            .split(',')
            .map(|kv| kv.trim())
            .filter(|kv| {
                !kv.is_empty()
                    && !ignored
                        .iter()
                        .any(|name| kv.strip_prefix(name).is_some_and(|r| r.starts_with('=')))
            })
            .collect();
        label_sets
            .entry(canonical.to_string())
            .or_default()
            .insert(canonical_labels.join(","));
    }
    label_sets
}

/// The COLLIERY-I-0098 cardinality guard. Each `cloacina_*` metric of the initiative
/// must stay under a fixed limit of series.
///
/// The test emits each metric as the production code does and scrapes
/// `/metrics`. It groups the exposition lines by metric name. It checks that
/// the count of distinct label sets of each metric is below the documented
/// limit. This catches the fault "a change added a task ID or an event key as
/// a label". That fault is the reason for the cardinality rules of COLLIERY-I-0098.
/// The guard accepts the `tenant` label (CLOACINA-T-1024) and does not
/// count it: see `CARDINALITY_IGNORED_LABELS`.
#[tokio::test]
#[serial]
async fn test_i0099_cardinality_within_ceiling() {
    use std::collections::HashMap;

    let state = test_state().await;

    // Exercise every COLLIERY-I-0098 metric at least once across the full label
    // domain so /metrics reflects realistic cardinality.
    for outcome in ["claimed", "contended", "error", "empty"] {
        metrics::counter!(
            "cloacina_scheduler_claim_attempts_total",
            "outcome" => outcome,
        )
        .increment(1);
    }
    metrics::counter!("cloacina_scheduler_heartbeat_writes_total").increment(1);
    metrics::counter!("cloacina_scheduler_stale_claims_swept_total").increment(1);

    for reason in ["panic", "error", "shutdown_timeout"] {
        metrics::counter!(
            "cloacina_supervisor_restarts_total",
            "graph" => "g0",
            "component" => "reactor",
            "reason" => reason,
        )
        .increment(1);
    }
    for state_label in ["healthy", "degraded", "starting", "stopped", "crashed"] {
        metrics::gauge!(
            "cloacina_component_health",
            "graph" => "g0",
            "component" => "reactor",
            "state" => state_label,
        )
        .set(if state_label == "healthy" { 1.0 } else { 0.0 });
    }

    for kind in ["passthrough", "stream", "polling", "batch"] {
        metrics::counter!(
            "cloacina_accumulator_events_total",
            "graph" => "g0",
            "accumulator" => "acc0",
            "kind" => kind,
        )
        .increment(1);
    }
    metrics::histogram!(
        "cloacina_accumulator_emit_duration_seconds",
        "graph" => "g0",
        "accumulator" => "acc0",
    )
    .record(0.001);
    metrics::gauge!(
        "cloacina_accumulator_buffer_depth",
        "graph" => "g0",
        "accumulator" => "acc0",
    )
    .set(0.0);
    metrics::counter!(
        "cloacina_accumulator_checkpoint_writes_total",
        "graph" => "g0",
        "accumulator" => "acc0",
    )
    .increment(1);

    for strategy in ["when_any", "when_all", "sequential"] {
        metrics::counter!(
            "cloacina_reactor_fires_total",
            "graph" => "g0",
            "reactor" => "r0",
            "strategy" => strategy,
        )
        .increment(1);
    }
    metrics::histogram!(
        "cloacina_reactor_fire_duration_seconds",
        "graph" => "g0",
        "reactor" => "r0",
    )
    .record(0.001);
    metrics::gauge!(
        "cloacina_reactor_cache_age_seconds",
        "graph" => "g0",
        "reactor" => "r0",
        "source" => "src_a",
    )
    .set(1.0);

    for endpoint in ["accumulator", "reactor"] {
        metrics::gauge!(
            "cloacina_ws_connections_active",
            "endpoint" => endpoint,
        )
        .set(1.0);
        for direction in ["in", "out"] {
            metrics::counter!(
                "cloacina_ws_messages_total",
                "endpoint" => endpoint,
                "direction" => direction,
            )
            .increment(1);
        }
    }
    for reason in [
        "ticket_expired",
        "invalid_key",
        "tenant_mismatch",
        "not_authorized",
    ] {
        metrics::counter!(
            "cloacina_ws_auth_failures_total",
            "reason" => reason,
        )
        .increment(1);
    }

    // COLLIERY-I-0107 persist-failure counters — included so the cardinality
    // guard covers them as well.
    for kind in [
        "cache_serialize",
        "dirty_serialize",
        "seq_serialize",
        "save",
    ] {
        metrics::counter!(
            "cloacina_reactor_persist_failures_total",
            "graph" => "g0",
            "reactor" => "r0",
            "kind" => kind,
        )
        .increment(1);
    }
    for kind in ["checkpoint", "boundary", "batch_buffer"] {
        metrics::counter!(
            "cloacina_accumulator_persist_failures_total",
            "graph" => "g0",
            "accumulator" => "acc0",
            "kind" => kind,
        )
        .increment(1);
    }
    // COLLIERY-I-0109 / COR-11: context-merge failure counter — bounded
    // `kind ∈ parse | merge`. Included in the cardinality guard so
    // future additions don't sneak in an unbounded label.
    for kind in ["parse", "merge"] {
        metrics::counter!(
            "cloacina_context_merge_failures_total",
            "kind" => kind,
        )
        .increment(1);
    }
    // COLLIERY-I-0099 / CLOACINA-T-0599: reactor firings counter — labels are
    // `graph | reactor` (typically the same value, derived from the
    // package's reactor name). Bounded by the loaded reactor set,
    // not by request-time data.
    metrics::counter!(
        "cloacina_reactor_firings_total",
        "graph" => "g0",
        "reactor" => "r0",
    )
    .increment(1);
    // COLLIERY-I-0099 / CLOACINA-T-0601: TTL prune counter — unlabeled.
    metrics::counter!("cloacina_reactor_firings_pruned_total").increment(1);

    // Scrape and parse
    let app = build_router(state);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    // Documented ceilings — per-metric distinct label-set count.
    // Derived from the bounded enum products in COLLIERY-I-0098:
    //   scheduler_claim_attempts_total = 4 outcomes
    //   scheduler_heartbeat_writes_total = 1
    //   scheduler_stale_claims_swept_total = 1
    //   supervisor_restarts_total ≤ 3 reasons × small graph/component fan-out
    //   component_health = 5 states × small graph/component fan-out
    //   accumulator_events_total ≤ 4 kinds × small graph/accumulator fan-out
    //   reactor_fires_total ≤ 3 strategies × small graph/reactor fan-out
    //   ws_connections_active = 2 endpoints
    //   ws_messages_total = 2 endpoints × 2 directions = 4
    //   ws_auth_failures_total = 4 reasons
    //
    // The ceiling below accommodates the per-test cardinality (one
    // graph/reactor/accumulator name) plus a safety margin. Inflated
    // labels (e.g., task ids, event keys) would push any of these
    // metrics far above the ceiling.
    // Count DISTINCT LABEL SETS per canonical metric — not raw series.
    // See `CARDINALITY_IGNORED_LABELS` for the labels left out of a set.
    // Many tests share one process-wide recorder (e.g. the
    // request-duration histogram, which the middleware feeds on every
    // test request), so the count must not depend on which tests ran.
    let label_sets = distinct_label_sets(&text, CARDINALITY_IGNORED_LABELS);
    let series_count: HashMap<&str, usize> = label_sets
        .iter()
        .map(|(k, v)| (k.as_str(), v.len()))
        .collect();

    // Per-metric ceilings. The default stays deliberately tight — most
    // COLLIERY-I-0098 metrics carry a handful of enum-bounded labels and sit far
    // below it, so an unbounded label (task ids, event keys, raw paths)
    // trips the guard loudly. The two API metrics are labelled only by
    // (method, status): both bounded, but their product across the full
    // route surface legitimately exceeds the tight default, so they get a
    // higher (still bounded) ceiling that an unbounded label would blow
    // straight past. COLLIERY-I-0126.
    for (metric, count) in &series_count {
        let ceiling = cardinality_ceiling(metric);
        assert!(
            *count <= ceiling,
            "I-0099 cardinality guard: {} has {} distinct label sets, \
                 exceeds ceiling {}. A new label may be unbounded — check \
                 docs/operations/metrics.md and ensure all labels are \
                 enum-bounded or derived from package metadata.",
            metric,
            count,
            ceiling
        );
    }

    // Sanity: every COLLIERY-I-0098 metric we just emitted should appear in the
    // scrape — if a metric is missing the cardinality assertion was
    // vacuous for it.
    for expected in [
        "cloacina_scheduler_claim_attempts_total",
        "cloacina_scheduler_heartbeat_writes_total",
        "cloacina_scheduler_stale_claims_swept_total",
        "cloacina_supervisor_restarts_total",
        "cloacina_component_health",
        "cloacina_accumulator_events_total",
        "cloacina_accumulator_emit_duration_seconds",
        "cloacina_accumulator_buffer_depth",
        "cloacina_accumulator_checkpoint_writes_total",
        "cloacina_reactor_fires_total",
        "cloacina_reactor_fire_duration_seconds",
        "cloacina_reactor_cache_age_seconds",
        "cloacina_ws_connections_active",
        "cloacina_ws_messages_total",
        "cloacina_ws_auth_failures_total",
        "cloacina_reactor_persist_failures_total",
        "cloacina_accumulator_persist_failures_total",
        "cloacina_context_merge_failures_total",
        "cloacina_reactor_firings_total",
        "cloacina_reactor_firings_pruned_total",
    ] {
        assert!(
            series_count.contains_key(expected),
            "I-0099 metric {} missing from /metrics scrape — \
                 cardinality assertion was vacuous for it. \
                 Series found: {:?}",
            expected,
            series_count.keys().collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
#[serial]
async fn test_api_request_duration_histogram_emitted() {
    let state = test_state().await;
    let app = build_router(state);

    // Fire a request through the middleware stack so the histogram records.
    let _ = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");

    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");

    let body_bytes = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes();
    let text = String::from_utf8_lossy(&body_bytes);

    assert!(
        text.contains("cloacina_api_request_duration_seconds"),
        "Metrics output should include the API request duration histogram. Got:\n{}",
        text
    );
    assert!(
        text.contains("cloacina_api_requests_total"),
        "Metrics output should include the API request counter. Got:\n{}",
        text
    );
}

// ── Routing guard ─────────────────────────────────────────────────

/// Regression test for CLOACINA-T-0557 Bug 1. CLOACINA-T-0449 put each authenticated route
/// under `/v1/`. But for about 7 months, the test suite sent requests to the
/// bare paths, and nobody saw it. The suite failed silently, because it had
/// no Postgres connection. This test asserts that the `/v1/` prefix is
/// mandatory. A request to the path without the prefix must get the 404
/// fallback, and no other route.
#[tokio::test]
#[serial]
async fn test_unprefixed_auth_route_returns_404() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/auth/keys")
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "/auth/keys (without /v1/ prefix) must 404 — production paths are /v1/-prefixed"
    );
}

// ── Auth middleware ───────────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_auth_no_token_returns_401() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/auth/keys")
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body["error"].as_str().unwrap().contains("Authorization"));
}

#[tokio::test]
#[serial]
async fn test_auth_invalid_token_returns_401() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/auth/keys")
        .header("Authorization", "Bearer clk_totally_invalid_key_12345678")
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body["error"].as_str().unwrap().contains("invalid"));
}

#[tokio::test]
#[serial]
async fn test_auth_valid_token_passes() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/auth/keys")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
#[serial]
async fn test_auth_malformed_header_returns_401() {
    let state = test_state().await;
    let app = build_router(state);

    // "Basic" instead of "Bearer"
    let req = axum::http::Request::builder()
        .uri("/v1/auth/keys")
        .header("Authorization", "Basic abc123")
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── Key management ───────────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_create_key_returns_201() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/auth/keys")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{"name": "new-test-key", "role": "read"}"#))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body["key"].as_str().unwrap().starts_with("clk_"));
    assert_eq!(body["name"], "new-test-key");
    assert_eq!(body["permissions"], "read");
    assert_eq!(body["is_admin"], false);
    assert!(body["id"].as_str().is_some());
}

/// CLOACINA-T-1055: both key routes refuse a key request with no role with
/// 400. Before, such a request made an `admin` key. The routes refuse an
/// unknown role the same way. `agent` is a role that a key can have.
#[tokio::test]
#[serial]
async fn test_create_key_with_no_role_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    for (uri, body, want) in [
        (
            "/v1/auth/keys",
            r#"{"name": "no-role"}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "/v1/tenants/public/keys",
            r#"{"name": "no-role"}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "/v1/tenants/public/keys",
            r#"{"name": "bad-role", "role": "owner"}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "/v1/tenants/public/keys",
            r#"{"name": "an-agent", "role": "agent"}"#,
            StatusCode::CREATED,
        ),
    ] {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let (status, answer) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, want, "{uri} {body}: {answer}");
        if want == StatusCode::CREATED {
            assert_eq!(answer["permissions"], "agent");
        } else {
            assert_eq!(answer["code"], "invalid_request");
        }
    }
}

#[tokio::test]
#[serial]
async fn test_create_key_missing_name_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/auth/keys")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{}"#))
        .unwrap();

    let (status, _) = send_request(app, req).await;
    // A body that is not a key request is refused with 400.
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[serial]
async fn test_list_keys_returns_list() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/auth/keys")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["items"].as_array().is_some());
    assert!(!body["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn test_revoke_key_valid() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    // Create a second key to revoke
    let (_, hash2) = cloacina::security::api_keys::generate_api_key();
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let info2 = dal
        .api_keys()
        .create_key(&hash2, "to-revoke", None, false, "admin")
        .await
        .expect("create key");

    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/auth/keys/{}", info2.id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "revoked");
}

#[tokio::test]
#[serial]
async fn test_revoke_key_nonexistent_returns_404() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let fake_id = uuid::Uuid::new_v4();
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/auth/keys/{}", fake_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[serial]
async fn test_revoke_key_invalid_uuid_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri("/v1/auth/keys/not-a-uuid")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ── Tenants ──────────────────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_create_tenant_returns_201() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let name = cleanup.tenant(&format!(
        "test_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    ));
    // CLOACINA-T-0594 / API-01: request body now uses `{name, description?, password?}`.
    let body_json = serde_json::json!({
        "name": name,
        "description": "integration test tenant",
        "password": "testpass123",
    });

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(serde_json::to_string(&body_json).unwrap()))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);
    // Response keys reflect the new shape — `name` (the canonical
    // identifier) replaces `schema_name`.
    assert_eq!(body["name"], name);
}

/// CLOACINA-T-1035: a second create of one name answers 409. The message
/// names the tenant and has no SQL text.
#[tokio::test]
#[serial]
async fn test_create_tenant_twice_returns_409_without_sql_text() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    let name = cleanup.tenant(&format!(
        "test_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    ));
    let body_json = serde_json::json!({ "name": name, "password": "testpass123" });
    let request = || {
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_string(&body_json).unwrap()))
            .unwrap()
    };

    let (status, body) = send_request(build_router(state.clone()), request()).await;
    assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);

    let (status, body) = send_request(build_router(state), request()).await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {:?}", body);
    assert_eq!(body["code"], "tenant_exists");
    let message = body["error"].as_str().unwrap_or_default();
    assert_eq!(message, format!("tenant '{}' already exists", name));
    for sql_word in ["role", "CREATE", "SQL", "Failed to"] {
        assert!(
            !message.contains(sql_word),
            "no SQL text in the answer (body: {body})"
        );
    }
}

#[tokio::test]
#[serial]
async fn test_list_tenants() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    // CLOACINA-T-0594 / API-03: unified `{items, total}` envelope.
    assert!(
        body["items"].as_array().is_some(),
        "list_tenants must return items envelope; got {:?}",
        body
    );
    assert!(body["total"].as_u64().is_some());
}

// ── Agent-capacity limits (CLOACINA-T-0808) ────────────────────────

/// A god POST sets a tenant exception: 200, with the override and the effective value.
#[tokio::test]
#[serial]
async fn test_set_agent_limit_god_returns_200() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/acme/limits")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{"max_agents": 6}"#))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["effective_limit"], 6);
    assert_eq!(body["tenant_override"], 6);
    assert_eq!(body["default_max_agents"], 4);
}

/// A god GET reads the override that the test set: the effective value is the override.
#[tokio::test]
#[serial]
async fn test_get_agent_limit_god_reflects_override() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state.clone());

    // Seed an override.
    let post = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/acme/limits")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{"max_agents": 6}"#))
        .unwrap();
    let (status, _) = send_request(app, post).await;
    assert_eq!(status, StatusCode::OK);

    let app = build_router(state);
    let get = axum::http::Request::builder()
        .uri("/v1/tenants/acme/limits")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(app, get).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["effective_limit"], 6);
}

/// A god GET on a tenant with no override: the effective value is the
/// default, and the override is null.
#[tokio::test]
#[serial]
async fn test_get_agent_limit_no_override_uses_default() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/otherco/limits")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["effective_limit"], 4);
    assert!(body["tenant_override"].is_null());
}

/// A key of a tenant can read the limit of its OWN tenant: 200.
#[tokio::test]
#[serial]
async fn test_get_agent_limit_own_tenant_key_allowed() {
    let state = test_state().await;
    let token = create_tenant_api_key(&state, "acme", "read").await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/acme/limits")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    // Own-tenant read is permitted (200). The exact effective value is not
    // asserted here: server lib tests share one Postgres DB with no
    // per-test reset, so a prior test may have left an `acme` override.
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert!(body["effective_limit"].is_number(), "body: {:?}", body);
}

/// A key of a tenant can NOT read the limit of a different tenant: 403.
#[tokio::test]
#[serial]
async fn test_get_agent_limit_cross_tenant_key_denied() {
    let state = test_state().await;
    let token = create_tenant_api_key(&state, "acme", "read").await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/otherco/limits")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// Only the god key can set an exception. A tenant key gets 403, also on
/// its own tenant.
#[tokio::test]
#[serial]
async fn test_set_agent_limit_tenant_key_denied() {
    let state = test_state().await;
    let token = create_tenant_api_key(&state, "acme", "admin").await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/acme/limits")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{"max_agents": 6}"#))
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A god DELETE clears the exception: 200, and the effective value is the default again.
#[tokio::test]
#[serial]
async fn test_delete_agent_limit_god_reverts_to_default() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    // Seed an override first.
    let app = build_router(state.clone());
    let post = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/acme/limits")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{"max_agents": 6}"#))
        .unwrap();
    let (status, _) = send_request(app, post).await;
    assert_eq!(status, StatusCode::OK);

    let app = build_router(state);
    let del = axum::http::Request::builder()
        .method("DELETE")
        .uri("/v1/tenants/acme/limits")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(app, del).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["effective_limit"], 4);
    assert!(body["tenant_override"].is_null());
}

/// No Authorization header → 401 before authz runs.
#[tokio::test]
#[serial]
async fn test_get_agent_limit_no_auth_returns_401() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/acme/limits")
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── Agent pools (CLOACINA-T-1021) ────────────────────────────────

/// One call of a pool route with the god key. Gives the status and the JSON body.
async fn pool_call(
    state: &AppState,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("Authorization", format!("Bearer {}", token));
    let body = match body {
        Some(json) => {
            req = req.header("Content-Type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    send_request(build_router(state.clone()), req.body(body).unwrap()).await
}

/// Every tenant has the pool `default`, with no settings stored.
#[tokio::test]
#[serial]
async fn test_pools_list_always_has_default() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
    let (status, body) = pool_call(
        &state,
        &token,
        "GET",
        &format!("/v1/tenants/{tenant}/pools"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["pool"], "default");
    assert_eq!(body["items"][0]["settings"], serde_json::json!({}));
}

/// PUT stores the settings of a pool. GET and the list show them. A second
/// PUT replaces them as a whole. DELETE removes the pool when it has 0 agents.
#[tokio::test]
#[serial]
async fn test_pool_put_get_replace_delete() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
    let path = format!("/v1/tenants/{tenant}/pools/big");

    let (status, body) = pool_call(
        &state,
        &token,
        "PUT",
        &path,
        Some(
            r#"{"memory_limit":"32Gi","memory_request":"16Gi","max_concurrency":1,
                    "warm_worker_idle_seconds":600,
                    "service_account_name":"team-data",
                    "service_account_annotations":{"example.com/role":"team-data"},
                    "extra_egress":[{"cidr":"198.51.100.0/24","ports":[{"port":443}]}],
                    "max_agents":2}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["pool"], "big");
    assert_eq!(body["desired_agents"], 2);
    assert_eq!(body["settings"]["memory_limit"], "32Gi");

    let (status, body) = pool_call(&state, &token, "GET", &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["settings"]["extra_egress"][0]["cidr"],
        "198.51.100.0/24"
    );
    assert_eq!(body["settings"]["warm_worker_idle_seconds"], 600);

    let (_, list) = pool_call(
        &state,
        &token,
        "GET",
        &format!("/v1/tenants/{tenant}/pools"),
        None,
    )
    .await;
    assert_eq!(list["total"], 2);
    assert_eq!(list["items"][0]["pool"], "default");
    assert_eq!(list["items"][1]["pool"], "big");

    // Still set to 2 agents: the removal is refused.
    let (status, body) = pool_call(&state, &token, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {:?}", body);
    assert_eq!(body["code"], "pool_has_agents");

    // A second PUT replaces the settings as a whole.
    let (status, body) = pool_call(&state, &token, "PUT", &path, Some(r#"{"max_agents":0}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["settings"], serde_json::json!({"max_agents": 0}));

    let (status, _) = pool_call(&state, &token, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = pool_call(&state, &token, "GET", &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A value that Kubernetes refuses gets a 400 at the API, and the API stores nothing.
#[tokio::test]
#[serial]
async fn test_pool_put_rejects_invalid_settings_with_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
    for (pool, body) in [
        ("big", r#"{"memory_limit":"32GB","max_agents":1}"#),
        ("big", r#"{"memory_request":"8Gi","max_agents":1}"#),
        (
            "big",
            r#"{"extra_egress":[{"cidr":"198.51.100.1/24"}],"max_agents":1}"#,
        ),
        ("big", r#"{"memory_limit":"32Gi"}"#),
        (
            "big",
            r#"{"pod_labels":{"cloacina.tenant":"other"},"max_agents":1}"#,
        ),
        ("default", r#"{"max_agents":3}"#),
        ("default", r#"{"warm_worker_idle_seconds":0}"#),
        ("Big_Pool", r#"{"max_agents":1}"#),
    ] {
        let (status, resp) = pool_call(
            &state,
            &token,
            "PUT",
            &format!("/v1/tenants/{tenant}/pools/{pool}"),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{pool} {body}: {:?}", resp);
        assert_eq!(resp["code"], "invalid_pool_settings");
    }
    let (_, list) = pool_call(
        &state,
        &token,
        "GET",
        &format!("/v1/tenants/{tenant}/pools"),
        None,
    )
    .await;
    assert_eq!(list["total"], 1, "nothing was stored");
}

/// The pool `default` takes settings; DELETE clears them and the pool stays.
#[tokio::test]
#[serial]
async fn test_default_pool_settings_set_and_clear() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
    let path = format!("/v1/tenants/{tenant}/pools/default");

    let (status, body) = pool_call(
        &state,
        &token,
        "PUT",
        &path,
        Some(r#"{"max_concurrency":2}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["settings"]["max_concurrency"], 2);

    let (status, _) = pool_call(&state, &token, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = pool_call(&state, &token, "GET", &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["settings"], serde_json::json!({}));
}

/// A tenant key reads the pools of its own tenant. It cannot change them,
/// and it cannot read the pools of a different tenant.
#[tokio::test]
#[serial]
async fn test_pools_tenant_key_reads_own_and_cannot_write() {
    let state = test_state().await;
    let tenant = format!("pools_{}", uuid::Uuid::new_v4().simple());
    let token = create_tenant_api_key(&state, &tenant, "admin").await;

    let (status, _) = pool_call(
        &state,
        &token,
        "GET",
        &format!("/v1/tenants/{tenant}/pools"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = pool_call(
        &state,
        &token,
        "PUT",
        &format!("/v1/tenants/{tenant}/pools/big"),
        Some(r#"{"max_agents":1}"#),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = pool_call(
        &state,
        &token,
        "DELETE",
        &format!("/v1/tenants/{tenant}/pools/default"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = pool_call(
        &state,
        &token,
        "GET",
        "/v1/tenants/some_other_tenant/pools",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// ── Fleet scaling (desired-count provisioning, CLOACINA-T-0809) ─────
//
// The server lib tests share one Postgres DB with no per-test reset, so each
// test below uses a UNIQUE tenant name (fresh desired_count == 0) and seeds
// its own effective limit via `agent_limits().set_tenant_limit`.

/// A tenant-admin key provisions its OWN tenant: 200, and desired_count goes up by 1.
#[tokio::test]
#[serial]
async fn test_fleet_provision_tenant_admin_increments() {
    let state = test_state().await;
    let tenant = "fleet-self-0809";
    // Seed a generous limit so provisioning is under capacity.
    cloacina::dal::DAL::new(state.database.clone())
        .agent_limits()
        .set_tenant_limit(tenant, 5)
        .await
        .expect("seed limit");
    // Start from a known baseline.
    cloacina::dal::DAL::new(state.database.clone())
        .agent_desired()
        .set_desired(tenant, 0)
        .await
        .expect("seed desired");
    let token = create_tenant_api_key(&state, tenant, "admin").await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["desired_count"], 1);
    assert_eq!(body["effective_limit"], 5);
    assert_eq!(body["actual_count"], 0);
    assert_eq!(body["default_max_agents"], 4);
}

/// A provision past the effective limit gets 409 "at capacity".
#[tokio::test]
#[serial]
async fn test_fleet_provision_at_capacity_returns_409() {
    let state = test_state().await;
    let tenant = "fleet-cap-0809";
    // Low limit of 1 so a single provision saturates capacity.
    cloacina::dal::DAL::new(state.database.clone())
        .agent_limits()
        .set_tenant_limit(tenant, 1)
        .await
        .expect("seed limit");
    cloacina::dal::DAL::new(state.database.clone())
        .agent_desired()
        .set_desired(tenant, 0)
        .await
        .expect("seed desired");
    let token = create_test_api_key(&state).await; // god
    let app = build_router(state.clone());

    // First provision: 0 → 1 (200, now at limit).
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["desired_count"], 1);

    // Second provision: at the limit → 409.
    let app = build_router(state);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// A deprovision decreases the count, and the count stays at 0 or more.
#[tokio::test]
#[serial]
async fn test_fleet_deprovision_decrements_and_floors() {
    let state = test_state().await;
    let tenant = "fleet-deprov-0809";
    cloacina::dal::DAL::new(state.database.clone())
        .agent_limits()
        .set_tenant_limit(tenant, 5)
        .await
        .expect("seed limit");
    // Start at 1 so the first deprovision lands on 0.
    cloacina::dal::DAL::new(state.database.clone())
        .agent_desired()
        .set_desired(tenant, 1)
        .await
        .expect("seed desired");
    let token = create_test_api_key(&state).await; // god
    let app = build_router(state.clone());

    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{}/fleet/deprovision", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["desired_count"], 0);

    // Deprovision again: already 0, floors at 0 (still 200).
    let app = build_router(state);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{}/fleet/deprovision", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["desired_count"], 0);
}

/// GET fleet gives the full scale view: 200 with all fields.
#[tokio::test]
#[serial]
async fn test_fleet_get_returns_fields() {
    let state = test_state().await;
    let tenant = "fleet-get-0809";
    cloacina::dal::DAL::new(state.database.clone())
        .agent_desired()
        .set_desired(tenant, 2)
        .await
        .expect("seed desired");
    let token = create_tenant_api_key(&state, tenant, "read").await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri(format!("/v1/tenants/{}/fleet", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["tenant_id"], tenant);
    assert_eq!(body["desired_count"], 2);
    assert_eq!(body["effective_limit"], 4); // no override → default
    assert!(body["actual_count"].is_number());
    assert_eq!(body["default_max_agents"], 4);
}

/// A tenant-admin key can NOT provision the fleet of a different tenant: 403.
#[tokio::test]
#[serial]
async fn test_fleet_provision_cross_tenant_denied() {
    let state = test_state().await;
    let token = create_tenant_api_key(&state, "acme", "admin").await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/otherco/fleet/provision")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A god key can provision the fleet of each tenant: 200.
#[tokio::test]
#[serial]
async fn test_fleet_provision_god_any_tenant() {
    let state = test_state().await;
    let tenant = "fleet-god-0809";
    cloacina::dal::DAL::new(state.database.clone())
        .agent_limits()
        .set_tenant_limit(tenant, 5)
        .await
        .expect("seed limit");
    cloacina::dal::DAL::new(state.database.clone())
        .agent_desired()
        .set_desired(tenant, 0)
        .await
        .expect("seed desired");
    let token = create_test_api_key(&state).await; // god
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/tenants/{}/fleet/provision", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    assert_eq!(body["desired_count"], 1);
}

/// No Authorization header → 401 before authz runs.
#[tokio::test]
#[serial]
async fn test_fleet_no_auth_returns_401() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/acme/fleet/provision")
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── Auto-provision on tenant create (CLOACINA-T-0812) ───────────────

/// The clamp, and the `0` that turns it off: the effective initial count is
/// `min(initial_agents, default_max_agents)`.
#[test]
fn test_initial_desired_count_clamp() {
    use crate::routes::tenants::initial_desired_count;
    // initial under the limit → initial.
    assert_eq!(initial_desired_count(1, 4), 1);
    assert_eq!(initial_desired_count(3, 4), 3);
    // initial over the limit → clamped to the limit.
    assert_eq!(initial_desired_count(10, 4), 4);
    // 0 initial → 0 (auto-provision disabled).
    assert_eq!(initial_desired_count(0, 4), 0);
    // 0 limit → 0 even with a positive initial.
    assert_eq!(initial_desired_count(2, 0), 0);
}

/// A tenant create provisions its initial `desired_count`. After
/// `POST /v1/tenants`, `GET /v1/tenants/{t}/fleet` shows
/// `desired_count == min(initial_agents, default_max_agents)`. With the
/// defaults of the test state (initial_agents=1, default_max_agents=4), it is
/// 1. It needs Postgres, because it makes a real tenant schema. It uses a
/// unique name and a DELETE at the end: the lib tests share one database with
/// no reset between tests.
#[tokio::test]
#[serial]
async fn test_create_tenant_auto_provisions_initial_desired() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let token = create_test_api_key(&state).await; // god

    let tenant = cleanup.tenant(&format!(
        "test_0812_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    ));

    // Create the tenant.
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants")
        .header("Authorization", format!("Bearer {}", token))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "name": tenant,
                "password": "testpass123",
            })
            .to_string(),
        ))
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED, "create tenant: {:?}", body);

    // GET fleet → desired_count auto-provisioned to the clamped initial (1).
    let req = axum::http::Request::builder()
        .uri(format!("/v1/tenants/{}/fleet", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK, "get fleet: {:?}", body);
    assert_eq!(
        body["desired_count"],
        crate::routes::tenants::initial_desired_count(
            state.initial_agents,
            state.default_max_agents
        ),
        "fleet view: {:?}",
        body
    );

    // Cleanup: drop schema + user.
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{}", tenant))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let _ = send_request(build_router(state.clone()), req).await;
}

/// CLOACINA-T-1031: the size of the cache is a warning limit. With a
/// limit of 2, a third tenant gets its runner, and no runner stops. It needs
/// Postgres, because it makes real tenant schemas and runners.
#[tokio::test]
#[serial]
async fn test_tenant_runner_cache_keeps_every_runner_above_the_limit() {
    let cleanup = Cleanup::new();
    let mut state = test_state().await;
    let token = create_test_api_key(&state).await;

    // Override the cache with a small cap for this test.
    state.tenant_runners = Arc::new(crate::tenant_runner_cache::TenantRunnerCache::new(
        std::num::NonZeroUsize::new(2).expect("cap=2"),
        runner_config_for_tenant_cache(
            None,
            "default",
            false,
            None,
            None,
            Default::default(),
            Default::default(),
        ),
    ));

    let schema_a = format!(
        "test_lru_a_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    );
    let schema_b = format!(
        "test_lru_b_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    );
    let schema_c = format!(
        "test_lru_c_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    );
    for s in [&schema_a, &schema_b, &schema_c] {
        cleanup.tenant(s);
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "name": s,
                    "password": "testpass123",
                })
                .to_string(),
            ))
            .unwrap();
        let (status, _) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::CREATED, "create tenant {}", s);
    }

    // Acquire A, then B → cache full (cap=2).
    let db_a = state
        .tenant_databases
        .resolve(&schema_a, &state.database)
        .await
        .expect("resolve A");
    let _ = state
        .tenant_runners
        .get_or_create(&schema_a, db_a)
        .await
        .expect("A");
    let db_b = state
        .tenant_databases
        .resolve(&schema_b, &state.database)
        .await
        .expect("resolve B");
    let _ = state
        .tenant_runners
        .get_or_create(&schema_b, db_b)
        .await
        .expect("B");

    // Acquire C: above the limit, and A and B keep their runners.
    let db_c = state
        .tenant_databases
        .resolve(&schema_c, &state.database)
        .await
        .expect("resolve C");
    let _ = state
        .tenant_runners
        .get_or_create(&schema_c, db_c)
        .await
        .expect("C");
    assert_eq!(
        state.tenant_runners.len().await,
        3,
        "no runner is stopped to stay under the limit"
    );
    assert!(state.tenant_runners.contains(&schema_a).await);

    // Cleanup.
    for s in [&schema_a, &schema_b, &schema_c] {
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/{}", s))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let _ = send_request(build_router(state.clone()), req).await;
    }
}

// ── CLOACINA-T-1016: agent fetch routes read the caller's tenant ────

/// One seeded package for the agent fetch tests: its digest and the bytes
/// each route must return for it.
struct SeededFetchPackage {
    digest: String,
    package_name: String,
    registry_id: uuid::Uuid,
    artifact: Vec<u8>,
    source: Vec<u8>,
    provider: Vec<u8>,
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Writes a built package with a source archive, a compiled artifact and
/// one provider in the package. It writes into the schema of `db`. The rows
/// have the shape of a tenant schema (`tenant_id` NULL). It marks the package
/// row superseded, so that no reconciler tries to load the placeholder bytes.
/// The lookups by digest do not filter on this mark.
async fn seed_fetch_package(db: &cloacina::database::Database, label: &str) -> SeededFetchPackage {
    let seeded = SeededFetchPackage {
        digest: format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ),
        package_name: format!("t1016_{}_{}", label, uuid::Uuid::new_v4().simple()),
        registry_id: uuid::Uuid::new_v4(),
        artifact: format!("artifact-of-{}", label).into_bytes(),
        source: format!("source-of-{}", label).into_bytes(),
        provider: format!("provider-of-{}", label).into_bytes(),
    };

    let sql = format!(
        "INSERT INTO workflow_registry (id, data) \
                 VALUES ('{rid}', decode('{source}', 'hex')); \
             INSERT INTO workflow_packages \
                 (id, registry_id, package_name, version, metadata, storage_type, \
                  content_hash, superseded, compiled_data, build_status, compiled_at) \
                 VALUES (gen_random_uuid(), '{rid}', '{name}', '1.0.0', '{{}}', 'database', \
                         '{digest}', true, decode('{artifact}', 'hex'), 'success', \
                         CURRENT_TIMESTAMP);",
        rid = seeded.registry_id,
        source = to_hex(&seeded.source),
        name = seeded.package_name,
        digest = seeded.digest,
        artifact = to_hex(&seeded.artifact),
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
        .expect("seed package rows");

    cloacina::dal::DAL::new(db.clone())
        .workflow_packages()
        .upsert_provider(
            &seeded.package_name,
            "1.0.0",
            None,
            "t1016_provider",
            "1.0.0",
            &seeded.digest,
            seeded.provider.clone(),
            "wasm",
            None,
        )
        .await
        .expect("seed provider row");

    seeded
}

/// Removes what [`seed_fetch_package`] wrote. Only the public schema needs
/// this: the rows of a tenant go with its schema.
async fn remove_fetch_package(db: &cloacina::database::Database, seeded: &SeededFetchPackage) {
    let sql = format!(
        "DELETE FROM package_providers WHERE package_name = '{name}'; \
             DELETE FROM workflow_registry WHERE id = '{rid}';",
        name = seeded.package_name,
        rid = seeded.registry_id,
    );
    if let Ok(conn) = db.get_postgres_connection().await {
        let _ = conn
            .interact(move |conn| {
                use diesel::connection::SimpleConnection;
                conn.batch_execute(&sql)
            })
            .await;
    }
}

/// Sends GET `uri` with `token`, and gives the status and the raw body.
async fn agent_get(state: &AppState, token: &str, uri: &str) -> (StatusCode, Vec<u8>) {
    let response = build_router(state.clone())
        .oneshot(
            axum::http::Request::builder()
                .uri(uri)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("failed to read body")
        .to_bytes()
        .to_vec();
    (status, body)
}

/// Two tenants and the public schema, each with one package, and an `agent`
/// key of each tenant and of `public`.
struct FetchTenants {
    state: AppState,
    admin_token: String,
    schema_a: String,
    schema_b: String,
    key_a: String,
    key_b: String,
    key_public: String,
    pkg_a: SeededFetchPackage,
    pkg_b: SeededFetchPackage,
    pkg_public: SeededFetchPackage,
    /// Last: it drops the two tenants after the state's connections.
    _cleanup: Cleanup,
}

async fn setup_fetch_tenants() -> FetchTenants {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let admin_token = create_test_api_key(&state).await;

    let schema_a = cleanup.tenant(&format!("test_t1016_a_{}", uuid::Uuid::new_v4().simple()));
    let schema_b = cleanup.tenant(&format!("test_t1016_b_{}", uuid::Uuid::new_v4().simple()));
    for s in [&schema_a, &schema_b] {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", admin_token))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({ "name": s, "password": "testpass123" }).to_string(),
            ))
            .unwrap();
        let (status, _) = send_request(build_router(state.clone()), req).await;
        assert_eq!(status, StatusCode::CREATED, "create tenant {}", s);
    }

    let db_a = state
        .tenant_databases
        .resolve(&schema_a, &state.database)
        .await
        .expect("resolve tenant A");
    let db_b = state
        .tenant_databases
        .resolve(&schema_b, &state.database)
        .await
        .expect("resolve tenant B");
    let pkg_a = seed_fetch_package(&db_a, "a").await;
    let pkg_b = seed_fetch_package(&db_b, "b").await;
    let pkg_public = seed_fetch_package(&state.database, "public").await;

    // The fetch routes ask `agent.act`: only a key of role `agent` holds
    // it (CLOACINA-T-1055).
    let key_a = create_tenant_api_key(&state, &schema_a, "agent").await;
    let key_b = create_tenant_api_key(&state, &schema_b, "agent").await;
    let key_public = create_tenant_api_key(&state, "public", "agent").await;

    FetchTenants {
        state,
        admin_token,
        schema_a,
        schema_b,
        key_a,
        key_b,
        key_public,
        pkg_a,
        pkg_b,
        pkg_public,
        _cleanup: cleanup,
    }
}

async fn teardown_fetch_tenants(t: FetchTenants) {
    remove_fetch_package(&t.state.database, &t.pkg_public).await;
    for s in [&t.schema_a, &t.schema_b] {
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/{}", s))
            .header("Authorization", format!("Bearer {}", t.admin_token))
            .body(Body::empty())
            .unwrap();
        let _ = send_request(build_router(t.state.clone()), req).await;
    }
}

const AGENT_FETCH_ROUTES: [&str; 3] = ["artifact", "source", "providers"];

/// CLOACINA-T-1016: a key of tenant A gets 404 for a digest of tenant B and
/// for a digest of public. This holds on the artifact, source and providers
/// routes.
#[tokio::test]
#[serial]
async fn agent_fetch_routes_hide_other_tenants_digests() {
    let t = setup_fetch_tenants().await;

    for route in AGENT_FETCH_ROUTES {
        for (owner, digest) in [
            ("tenant B", &t.pkg_b.digest),
            ("public", &t.pkg_public.digest),
        ] {
            let (status, body) = agent_get(
                &t.state,
                &t.key_a,
                &format!("/v1/agent/{}/{}", route, digest),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{} route: a key of tenant A must not see a digest of {}: {}",
                route,
                owner,
                String::from_utf8_lossy(&body)
            );
        }
        // The other direction: tenant B cannot see tenant A.
        let (status, _) = agent_get(
            &t.state,
            &t.key_b,
            &format!("/v1/agent/{}/{}", route, t.pkg_a.digest),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{} route: a key of tenant B must not see a digest of tenant A",
            route
        );
    }

    teardown_fetch_tenants(t).await;
}

/// CLOACINA-T-1016: a key of a named tenant gets its own package on all
/// three routes. Before the fix, the source and providers routes read the
/// admin schema. Thus an agent could not fetch the Python package of a named
/// tenant. An agent key of the `public` tenant reads the public schema. The
/// platform admin key is not an agent (CLOACINA-T-1055): 403.
#[tokio::test]
#[serial]
async fn agent_fetch_routes_serve_the_callers_own_tenant() {
    use base64::Engine as _;
    let t = setup_fetch_tenants().await;

    for (who, key, pkg) in [
        ("tenant A", &t.key_a, &t.pkg_a),
        ("tenant B", &t.key_b, &t.pkg_b),
        ("public", &t.key_public, &t.pkg_public),
    ] {
        let (status, body) =
            agent_get(&t.state, key, &format!("/v1/agent/artifact/{}", pkg.digest)).await;
        assert_eq!(status, StatusCode::OK, "{}: artifact", who);
        assert_eq!(body, pkg.artifact, "{}: artifact bytes", who);

        let (status, body) =
            agent_get(&t.state, key, &format!("/v1/agent/source/{}", pkg.digest)).await;
        assert_eq!(status, StatusCode::OK, "{}: source", who);
        assert_eq!(body, pkg.source, "{}: source bytes", who);

        let (status, body) = agent_get(
            &t.state,
            key,
            &format!("/v1/agent/providers/{}", pkg.digest),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}: providers", who);
        let json: serde_json::Value = serde_json::from_slice(&body).expect("providers json");
        let providers = json["providers"].as_array().expect("providers array");
        assert_eq!(providers.len(), 1, "{}: one provider", who);
        assert_eq!(providers[0]["name"], "t1016_provider");
        assert_eq!(
            providers[0]["data"],
            base64::engine::general_purpose::STANDARD.encode(&pkg.provider),
            "{}: provider bytes",
            who
        );
    }

    // A key of the `public` tenant reads the admin schema only: a
    // tenant's digest is not there.
    let (status, _) = agent_get(
        &t.state,
        &t.key_public,
        &format!("/v1/agent/source/{}", t.pkg_a.digest),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The platform admin flag does not grant `agent.act`, and neither
    // does a tenant's `read` key: no fetch, on any of the three routes.
    let reader = create_tenant_api_key(&t.state, &t.schema_a, "read").await;
    for route in AGENT_FETCH_ROUTES {
        for (who, key, digest) in [
            ("platform admin", &t.admin_token, &t.pkg_public.digest),
            ("read key of tenant A", &reader, &t.pkg_a.digest),
        ] {
            let (status, _) =
                agent_get(&t.state, key, &format!("/v1/agent/{}/{}", route, digest)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{}: {}", who, route);
        }
    }

    teardown_fetch_tenants(t).await;
}

/// The `x-build-target-triple` header of an artifact fetch, and its status.
async fn artifact_target_header(
    state: &AppState,
    token: &str,
    digest: &str,
) -> (StatusCode, Option<String>) {
    let response = build_router(state.clone())
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/v1/agent/artifact/{}", digest))
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request failed");
    let target = response
        .headers()
        .get("x-build-target-triple")
        .map(|v| v.to_str().expect("ascii header").to_string());
    (response.status(), target)
}

/// CLOACINA-T-1254: the `x-build-target-triple` header of
/// `GET /v1/agent/artifact/{digest}` names the target of the build that the
/// route serves. For the primary build, it is the target in the metadata
/// document of the build (CLOACINA-T-1201). For a per-target build, it is the
/// target of that build. Both targets are not the target of the server.
#[tokio::test]
#[serial]
async fn agent_artifact_header_names_the_builds_target() {
    let t = setup_fetch_tenants().await;
    let host = cloacina_fleet_protocol::host_target_triple();
    let (primary_target, other_target) = if host == "riscv64-linux" {
        ("s390x-linux", "powerpc64-linux")
    } else {
        ("riscv64-linux", "s390x-linux")
    };
    let db_a = t
        .state
        .tenant_databases
        .resolve(&t.schema_a, &t.state.database)
        .await
        .expect("resolve tenant A");

    // A build written before CLOACINA-T-1201 records no target: the server's.
    let (status, target) = artifact_target_header(&t.state, &t.key_a, &t.pkg_a.digest).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(target.as_deref(), Some(host.as_str()));

    // The primary build of another target.
    let document = serde_json::json!({ "target_triple": primary_target }).to_string();
    let sql = format!(
        "UPDATE workflow_packages SET metadata_document = '{doc}' \
             WHERE content_hash = '{digest}';",
        doc = document,
        digest = t.pkg_a.digest,
    );
    db_a.get_postgres_connection()
        .await
        .expect("connection")
        .interact(move |conn| {
            use diesel::connection::SimpleConnection;
            conn.batch_execute(&sql)
        })
        .await
        .expect("interact")
        .expect("set the metadata document");
    let (status, target) = artifact_target_header(&t.state, &t.key_a, &t.pkg_a.digest).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        target.as_deref(),
        Some(primary_target),
        "the header names the primary build's target, not the server's"
    );

    // A per-target build of a third target.
    let per_target_digest = format!("{}-{}", t.pkg_a.digest, other_target);
    cloacina::dal::DAL::new(db_a.clone())
        .workflow_packages()
        .upsert_artifact(
            &t.pkg_a.package_name,
            "1.0.0",
            None,
            other_target,
            &per_target_digest,
            b"per-target-library".to_vec(),
        )
        .await
        .expect("seed per-target artifact");
    let (status, target) = artifact_target_header(&t.state, &t.key_a, &per_target_digest).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        target.as_deref(),
        Some(other_target),
        "the header names the per-target build's target"
    );

    teardown_fetch_tenants(t).await;
}

/// CLOACINA-T-0581: a second `remove_tenant` on the same tenant is safe. The
/// first call drops the schema. The second call finds no runner or database
/// to evict, and `DROP SCHEMA IF EXISTS` does nothing. Both calls succeed.
#[tokio::test]
#[serial]
async fn test_remove_tenant_idempotent_retry() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    let schema = cleanup.tenant(&format!(
        "test_idem_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    ));

    // Create.
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants")
        .header("Authorization", format!("Bearer {}", token))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "name": schema,
                "password": "testpass123",
            })
            .to_string(),
        ))
        .unwrap();
    let (status, _) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED);

    // First delete.
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{}", schema))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status_1, body_1) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status_1, StatusCode::OK);
    assert_eq!(body_1["status"], "removed");

    // Second delete (idempotent).
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{}", schema))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status_2, body_2) = send_request(build_router(state.clone()), req).await;
    assert_eq!(
        status_2,
        StatusCode::OK,
        "idempotent retry must succeed: {body_2:?}"
    );
    assert_eq!(body_2["status"], "removed");
    // Step counts: no runner, no cached DB.
    assert_eq!(body_2["runner_evicted"], false);
    assert_eq!(body_2["db_cache_evicted"], false);
}

/// CLOACINA-T-0580: two tenant runners from the `TenantRunnerCache` share
/// the same `Arc<Runtime>` allocation. Thus each tenant does not get a copy
/// of the inventory. It needs a live Postgres, with the admin schema and the
/// tenant schemas that `create_tenant` makes.
#[tokio::test]
#[serial]
async fn test_tenant_runners_share_inventory_arc() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    // Create two distinct tenant schemas.
    let schema_a = cleanup.tenant(&format!(
        "test_arc_a_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    ));
    let schema_b = cleanup.tenant(&format!(
        "test_arc_b_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    ));
    for s in [&schema_a, &schema_b] {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {}", token))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "name": s,
                    "password": "testpass123",
                })
                .to_string(),
            ))
            .unwrap();
        let (status, _body) = send_request(build_router(state.clone()), req).await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "create tenant {} should succeed",
            s
        );
    }

    // Construct runners for both tenants via the cache.
    let db_a = state
        .tenant_databases
        .resolve(&schema_a, &state.database)
        .await
        .expect("resolve A");
    let db_b = state
        .tenant_databases
        .resolve(&schema_b, &state.database)
        .await
        .expect("resolve B");
    let runner_a = state
        .tenant_runners
        .get_or_create(&schema_a, db_a)
        .await
        .expect("runner A");
    let runner_b = state
        .tenant_runners
        .get_or_create(&schema_b, db_b)
        .await
        .expect("runner B");

    // Each runner's `Runtime` handle must be a VIEW over the cache's
    // shared registries — same allocation underneath, so inventory is not
    // duplicated per tenant. CLOACINA-T-0924: it is no longer the same
    // `Arc<Runtime>`, because each runner binds the handle to its own
    // tenant; `shares_registries_with` is the honest identity check.
    let cache_rt = state.tenant_runners.shared_runtime();
    assert!(
        cache_rt.shares_registries_with(&runner_a.runtime()),
        "runner A's Runtime must share the cache's shared_runtime registries"
    );
    assert!(
        cache_rt.shares_registries_with(&runner_b.runtime()),
        "runner B's Runtime must share the cache's shared_runtime registries"
    );
    // Transitively, both runners share one registry allocation…
    assert!(
        runner_a
            .runtime()
            .shares_registries_with(&runner_b.runtime()),
        "two tenant runners must share the same Runtime registries (inventory not duplicated)"
    );
    // …but are scoped to DIFFERENT tenants, which is what stops two
    // tenants' same-named workflows/graphs/reactors colliding in-process
    // (CLOACINA-T-0924).
    assert_eq!(runner_a.runtime().tenant_id(), Some(schema_a.as_str()));
    assert_eq!(runner_b.runtime().tenant_id(), Some(schema_b.as_str()));
    assert_ne!(
        runner_a.runtime().tenant_id(),
        runner_b.runtime().tenant_id()
    );

    // Clean up: drop both tenants.
    for s in [&schema_a, &schema_b] {
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!("/v1/tenants/{}", s))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let _ = send_request(build_router(state.clone()), req).await;
    }
}

#[tokio::test]
#[serial]
async fn test_remove_tenant_nonexistent_succeeds() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri("/v1/tenants/nonexistent_schema_xyz")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    // DROP SCHEMA IF EXISTS is idempotent — succeeds even if schema doesn't exist
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "removed");
}

#[tokio::test]
#[serial]
async fn test_create_then_delete_tenant() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    let schema = cleanup.tenant(&format!(
        "test_{}",
        uuid::Uuid::new_v4().to_string().replace('-', "_")
    ));
    let body_json = serde_json::json!({
        "name": schema,
        "password": "testpass123",
    });

    // Create
    let app = build_router(state.clone());
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(serde_json::to_string(&body_json).unwrap()))
        .unwrap();
    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::CREATED);

    // Delete
    let app = build_router(state);
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/{}", schema))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "removed");
}

#[tokio::test]
#[serial]
async fn test_create_tenant_missing_fields_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    // Missing required name: 400 in the envelope (CLOACINA-T-1240).
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{}"#))
        .unwrap();
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "invalid_request");
}

// ── Workflows ────────────────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_list_workflows_returns_list() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["items"].as_array().is_some());
}

#[tokio::test]
#[serial]
async fn test_get_workflow_nonexistent_returns_404() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/public/workflows/nonexistent_workflow")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[serial]
async fn test_upload_workflow_empty_file_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    // Build a multipart body with an empty file
    let boundary = "----testboundary";
    let multipart_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.cloacina\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n--{boundary}--\r\n"
    );

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(multipart_body))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {:?}", body);
}

#[tokio::test]
#[serial]
async fn test_upload_workflow_no_file_field_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    // Multipart body with wrong field name
    let boundary = "----testboundary";
    let multipart_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"data\"; filename=\"test.txt\"\r\nContent-Type: application/octet-stream\r\n\r\nsome data\r\n--{boundary}--\r\n"
    );

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(multipart_body))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {:?}", body);
}

/// The path of a test fixture, in the `test-fixtures` folder of this crate.
fn fixture_path(name: &str) -> std::path::PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    std::path::PathBuf::from(manifest_dir)
        .join("test-fixtures")
        .join(name)
}

/// Builds a multipart request body with a file field.
fn multipart_file_body(data: &[u8]) -> (String, Vec<u8>) {
    multipart_upload_body(data, None)
}

/// Builds a multipart request body with a file field. When the caller gives
/// a signature, it also adds the `signature` field of a signed upload
/// (CLOACINA-T-1062).
fn multipart_upload_body(data: &[u8], signature: Option<&str>) -> (String, Vec<u8>) {
    let boundary = "----TestBoundary9876543210";
    let mut body = Vec::new();
    write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"pkg.cloacina\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .unwrap();
    body.extend_from_slice(data);
    if let Some(signature) = signature {
        write!(
                body,
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"signature\"\r\n\r\n{signature}"
            )
            .unwrap();
    }
    write!(body, "\r\n--{boundary}--\r\n").unwrap();
    (boundary.to_string(), body)
}

/// Deletes a workflow by name and version, if it exists. Tests use it to
/// clean up, so that they can run again.
async fn delete_workflow_if_exists(state: &AppState, token: &str, name: &str, version: &str) {
    let app = build_router(state.clone());
    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/v1/tenants/public/workflows/{}/{}", name, version))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();
    // Ignore result — may 404 on first run
    let _ = app.oneshot(req).await;
}

#[tokio::test]
#[serial]
async fn test_upload_valid_python_workflow_returns_201() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    // Clean up from any prior run
    delete_workflow_if_exists(&state, &token, "test-fixture-python", "1.0.0").await;

    let app = build_router(state);
    let package_data =
        std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture file not found");
    let (boundary, body_bytes) = multipart_file_body(&package_data);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(body_bytes))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);
    assert!(body["package_id"].as_str().is_some());
}

#[tokio::test]
#[serial]
async fn test_upload_valid_rust_workflow_returns_201() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;

    // Clean up from any prior run
    delete_workflow_if_exists(&state, &token, "test-fixture-rust", "1.0.0").await;

    let app = build_router(state);
    let package_data =
        std::fs::read(fixture_path("rust-workflow.cloacina")).expect("fixture file not found");
    let (boundary, body_bytes) = multipart_file_body(&package_data);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(body_bytes))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);
    assert!(body["package_id"].as_str().is_some());
}

/// CLOACINA-T-1018: the versions list and the activation route. No
/// compiler runs in this lane, so nothing builds the uploaded version. The
/// list shows it, and the activation refuses a version with no build.
#[tokio::test]
#[serial]
async fn test_workflow_versions_list_and_activate() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let call = |method: &'static str, uri: String| {
        let (state, token) = (state.clone(), token.clone());
        async move {
            let req = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap();
            send_request(build_router(state), req).await
        }
    };

    let package_data =
        std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture file not found");
    let (boundary, body_bytes) = multipart_file_body(&package_data);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(body_bytes))
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::CREATED, "body: {:?}", body);

    let base = "/v1/tenants/public/workflows/test-fixture-python/versions";
    let (status, body) = call("GET", base.to_string()).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);
    let items = body["items"].as_array().expect("items");
    let row = items
        .iter()
        .find(|v| v["version"] == "1.0.0")
        .expect("the uploaded version is listed");
    assert_eq!(row["package_name"], "test-fixture-python");
    let active = items.iter().filter(|v| v["active"] == true).count();
    assert!(active <= 1, "at most one active version: {:?}", items);

    // A version with no successful build cannot be made active.
    if row["build_status"] != "success" {
        let (status, body) = call("POST", format!("{base}/1.0.0/activate")).await;
        assert_eq!(status, StatusCode::CONFLICT, "body: {:?}", body);
    }
    let (status, _) = call("POST", format!("{base}/9.9.9/activate")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        "GET",
        "/v1/tenants/public/workflows/no-such-package/versions".to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// CLOACINA-T-1509: the versions list by a name that is not a package
/// name. A workflow name gets an error that names the package that holds
/// the workflow. An unknown name gets an error that says no package or
/// workflow has that name. A package name works as before.
#[tokio::test]
#[serial]
async fn test_workflow_versions_by_workflow_name_names_the_package() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let call = |uri: String| {
        let (state, token) = (state.clone(), token.clone());
        async move {
            let req = axum::http::Request::builder()
                .method("GET")
                .uri(uri)
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap();
            send_request(build_router(state), req).await
        }
    };

    // Package `test-fixture-python` holds workflow `test_fixture_python`.
    let package_data =
        std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture file not found");
    let (boundary, body_bytes) = multipart_file_body(&package_data);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(body_bytes))
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::CONFLICT,
        "status {status}, body: {body:?}"
    );

    // The package name works as before.
    let (status, body) =
        call("/v1/tenants/public/workflows/test-fixture-python/versions".to_string()).await;
    assert_eq!(status, StatusCode::OK, "body: {:?}", body);

    // The workflow name: the error names the package.
    let (status, body) =
        call("/v1/tenants/public/workflows/test_fixture_python/versions".to_string()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {:?}", body);
    assert_eq!(body["code"], "workflow_not_found", "body: {:?}", body);
    let message = body["error"].as_str().expect("error message");
    assert!(
        message.contains("'test-fixture-python'") && message.contains("test_fixture_python"),
        "the error names the package of the workflow: {message}"
    );

    // An unknown name: neither a package nor a workflow.
    let (status, body) =
        call("/v1/tenants/public/workflows/no-such-name-1509/versions".to_string()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {:?}", body);
    assert_eq!(body["code"], "workflow_not_found", "body: {:?}", body);
    let message = body["error"].as_str().expect("error message");
    assert!(
        message.contains("no package or workflow named 'no-such-name-1509'"),
        "the error says no package or workflow has the name: {message}"
    );
}

#[tokio::test]
#[serial]
async fn test_upload_corrupt_package_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let (boundary, body_bytes) = multipart_file_body(b"this is not a valid bzip2 archive");

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(body_bytes))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {:?}", body);
}

// ── Executions ───────────────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_list_executions_returns_list() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/public/executions")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["items"].as_array().is_some());
}

#[tokio::test]
#[serial]
async fn test_get_execution_invalid_uuid_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/public/executions/not-a-uuid")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[serial]
async fn test_get_execution_nonexistent_returns_404() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let fake_id = uuid::Uuid::new_v4();
    let req = axum::http::Request::builder()
        .uri(format!("/v1/tenants/public/executions/{}", fake_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[serial]
async fn test_get_execution_events_invalid_uuid_returns_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/public/executions/not-a-uuid/events")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[serial]
async fn test_execute_nonexistent_workflow_returns_error() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows/nonexistent_wf/execute")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(Body::from(r#"{"context": {}}"#))
        .unwrap();

    // CLOACINA-T-1312: a name that is neither loaded nor registered is a
    // 404, after the load the request asks for finds nothing.
    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "workflow_not_found", "{body}");
}

#[tokio::test]
#[serial]
async fn test_get_execution_events_valid_uuid_no_events() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    // Valid UUID format but no matching execution — should return
    // an empty events list (the DAL returns Ok([]) for missing executions)
    let fake_id = uuid::Uuid::new_v4();
    let req = axum::http::Request::builder()
        .uri(format!("/v1/tenants/public/executions/{}/events", fake_id))
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["events"].as_array().is_some());
    assert!(body["events"].as_array().unwrap().is_empty());
}

// ── Instances ────────────────────────────────────────────────────

/// CLOACINA-T-1020: the test makes an instance with a catch-up policy and
/// a limit on active executions. Both come back in the summary. A wrong value,
/// or an option with no cron, gets a 400.
#[tokio::test]
#[serial]
async fn test_create_instance_with_schedule_options() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let workflow = format!("t1020_wf_{}", uuid::Uuid::new_v4().simple());
    let post = |body: serde_json::Value| {
        axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/tenants/public/workflows/{workflow}/instances"))
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    let (status, body) = send_request(
        build_router(state.clone()),
        post(serde_json::json!({
            "instance_name": "history",
            "cron": "0 * * * *",
            "catchup_policy": "run_all",
            "max_active_runs": 4,
            "enabled": false,
        })),
    )
    .await;
    assert!(status.is_success(), "create failed: {status} {body}");
    assert_eq!(body["catchup_policy"], "run_all");
    assert_eq!(body["max_active_runs"], 4);

    let (status, body) = send_request(
        build_router(state.clone()),
        post(serde_json::json!({
            "instance_name": "plain",
            "cron": "0 * * * *",
            "enabled": false,
        })),
    )
    .await;
    assert!(status.is_success(), "create failed: {status} {body}");
    assert_eq!(body["catchup_policy"], "skip");
    assert!(body.get("max_active_runs").is_none());

    for bad in [
        serde_json::json!({"instance_name": "a", "cron": "0 * * * *", "catchup_policy": "all"}),
        serde_json::json!({"instance_name": "b", "cron": "0 * * * *", "max_active_runs": 0}),
        serde_json::json!({"instance_name": "c", "catchup_policy": "run_all"}),
        serde_json::json!({"instance_name": "d", "max_active_runs": 2}),
    ] {
        let (status, body) = send_request(build_router(state.clone()), post(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], "invalid_schedule_options", "{body}");
    }

    // Leave no schedule behind in the shared test database.
    for instance in ["history", "plain"] {
        let req = axum::http::Request::builder()
            .method("DELETE")
            .uri(format!(
                "/v1/tenants/public/workflows/{workflow}/instances/{instance}"
            ))
            .header("Authorization", format!("Bearer {}", token))
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_request(build_router(state.clone()), req).await;
        assert!(status.is_success(), "delete failed: {status} {body}");
    }
}

// ── Triggers ─────────────────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_list_triggers_returns_list() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/public/triggers")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["items"].as_array().is_some());
}

#[tokio::test]
#[serial]
async fn test_get_trigger_nonexistent_returns_404() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/v1/tenants/public/triggers/nonexistent_trigger")
        .header("Authorization", format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let (status, _) = send_request(app, req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── Fallback / 404 ──────────────────────────────────────────────

#[tokio::test]
#[serial]
async fn test_unknown_route_returns_404() {
    let state = test_state().await;
    let app = build_router(state);

    let req = axum::http::Request::builder()
        .uri("/nonexistent/route")
        .body(Body::empty())
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "no route matches this request");
}

// ── Signature contract tests (COLLIERY-I-0102 / CLOACINA-T-0570) ─────────────────
//
// These exercise the full upload-route verification gate end-to-end:
// a signed payload must pass the gate; an unsigned payload must be
// rejected with `signature_required`. The signature is the `signature`
// field of the upload (CLOACINA-T-1062). They depend on TEST_DB_URL
// being reachable (same constraint as the rest of this test module)
// and use random per-test org_ids to stay isolated.

#[tokio::test]
#[serial]
async fn test_upload_unsigned_with_require_signatures_returns_403() {
    let org_id = cloacina::UniversalUuid::new_v4();
    let state = test_state_with_signature_required(org_id).await;
    let token = create_test_api_key(&state).await;
    let app = build_router(state);

    let pkg_bytes = b"unsigned bogus package bytes";
    let (boundary, body) = multipart_file_body(pkg_bytes);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(body))
        .unwrap();

    let (status, body) = send_request(app, req).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "expected 403 from verification gate; body: {:?}",
        body
    );
    let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(
        code, "signature_required",
        "expected signature_required code; got: {} body: {:?}",
        code, body
    );
}

#[tokio::test]
#[serial]
async fn test_upload_signed_with_require_signatures_passes_verification() {
    use cloacina::dal::DAL;
    use cloacina::security::{DbKeyManager, DbPackageSigner, KeyManager, PackageSigner};
    use std::io::Write as _;
    use tempfile::NamedTempFile;

    let org_id = cloacina::UniversalUuid::new_v4();
    let state = test_state_with_signature_required(org_id).await;
    let token = create_test_api_key(&state).await;

    // Provision a signing key for the test org and self-trust it so the
    // verifier accepts signatures from this key.
    let dal = DAL::new(state.database.clone());
    let km = DbKeyManager::new(dal.clone());
    let signer = DbPackageSigner::new(dal);
    let master_key = [0u8; 32];

    let key_info = km
        .create_signing_key(org_id, "contract-test-key", &master_key)
        .await
        .expect("create_signing_key");
    km.trust_public_key(org_id, &key_info.public_key, Some("self"))
        .await
        .expect("trust_public_key");

    // Sign the bytes with the org's key. The payload is unique per test
    // run. The signature goes to the server as the `signature` field of
    // the upload (CLOACINA-T-1062); no row is stored before the upload.
    let pkg_bytes = format!(
        "signed contract-test payload {}",
        cloacina::UniversalUuid::new_v4()
    )
    .into_bytes();
    let pkg_bytes = pkg_bytes.as_slice();
    let tf = NamedTempFile::new().unwrap();
    tf.as_file()
        .write_all(pkg_bytes)
        .expect("write tempfile bytes");
    let signature = signer
        .sign_package_with_db_key(
            tf.path(),
            org_id,
            key_info.id,
            &master_key,
            /* store_signature= */ false,
        )
        .await
        .expect("sign_package_with_db_key");
    let signature = cloacina::security::DetachedSignature::from_signature_info(&signature)
        .to_json()
        .expect("signature json");

    // Upload the same bytes through the HTTP handler.
    let app = build_router(state);
    let (boundary, body) = multipart_upload_body(pkg_bytes, Some(&signature));
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/tenants/public/workflows")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(Body::from(body))
        .unwrap();

    let (status, body) = send_request(app, req).await;

    // Contract: a valid signature must pass the verification gate.
    // The bytes aren't a real .cloacina archive, so the registration
    // step after the gate refuses them with 400 `upload_failed`: that
    // answer is past the gate.
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body:?}");
    assert_eq!(body["code"], "upload_failed", "body: {body:?}");
}

// ── Signature config of the tenant runners ────────────────────────────

/// CLOACINA-T-1037: the config of the tenant runners carries the signature
/// requirement of the server, as the config of the admin runner does.
#[test]
fn tenant_runner_config_carries_the_signature_requirement() {
    let org = uuid::Uuid::new_v4();
    let on = runner_config_for_tenant_cache(
        None,
        "default",
        true,
        Some(org),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(on.require_signatures());
    assert_eq!(
        on.verification_org_id(),
        Some(cloacina::UniversalUuid::from(org))
    );
    // CLOACINA-T-1062: the reconciler of a tenant's runner asks the
    // tenant's org first, then the server org.
    let mut for_tenant = on.clone();
    for_tenant.set_tenant_id("acme");
    let reconciler = for_tenant.reconciler_config();
    assert!(reconciler.require_signatures);
    assert_eq!(
        reconciler.signature_org_ids(),
        vec![
            cloacina::security::tenant_org_id("acme"),
            cloacina::UniversalUuid::from(org)
        ]
    );
    assert!(reconciler.signature_trust_database.is_none());

    let off = runner_config_for_tenant_cache(
        None,
        "default",
        false,
        None,
        None,
        Default::default(),
        Default::default(),
    );
    assert!(!off.require_signatures());
    assert_eq!(off.verification_org_id(), None);
}

/// CLOACINA-T-0811: leader election with a Postgres advisory lock.
///
/// This is a `#[serial]` server lib test on the real Postgres `Database` of
/// `test_state()`. It is not in `crates/cloacina/tests/integration/`.
/// The unit under test, `with_fleet_leadership`, is in `cloacina-server`. It
/// needs a live `Database` with a pool of more than one connection.
///
/// The pool of the shared test runner (size 10) gives the 2 or more sessions
/// that the test needs. The "leader" closure holds the lock on one pooled
/// connection. Meanwhile, a concurrent attempt gets a *different* connection.
/// It must see that another session holds the lock.
#[tokio::test]
#[serial]
async fn fleet_leadership_is_mutually_exclusive() {
    use crate::autoscaler::leader::with_fleet_leadership;

    let db = test_state().await.database;

    // Defensively release the key in case a prior aborted run left it held on
    // a pooled session this process might reuse.
    if let Ok(conn) = db.get_postgres_connection().await {
        let _ = conn
            .interact(|conn| {
                use diesel::RunQueryDsl;
                diesel::sql_query("SELECT pg_advisory_unlock_all()").execute(conn)
            })
            .await;
    }

    // Gate: the leader closure signals once it holds the lock, then blocks
    // until we release it — keeping leadership open while a second caller
    // tries to acquire it.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

    let leader_db = db.clone();
    let leader = tokio::spawn(async move {
        with_fleet_leadership(&leader_db, || async move {
            entered_tx.send(()).expect("signal leadership entered");
            release_rx.await.expect("await release");
            42u32
        })
        .await
    });

    // Wait until the leader is holding the lock.
    entered_rx.await.expect("leader should enter");

    // A second attempt, while the leader holds the lock, must NOT acquire it.
    let blocked = with_fleet_leadership(&db, || async { 99u32 }).await;
    assert_eq!(
        blocked, None,
        "second caller must not win leadership while the lock is held"
    );

    // Release the leader; it runs `work` and unlocks.
    release_tx.send(()).expect("release leader");
    let leader_out = leader.await.expect("leader task joins");
    assert_eq!(
        leader_out,
        Some(42),
        "leader should have run work and returned its output"
    );

    // After unlock, leadership is acquirable again.
    let after = with_fleet_leadership(&db, || async { 7u32 }).await;
    assert_eq!(
        after,
        Some(7),
        "leadership must be re-acquirable once the lock is released"
    );
}

// ── Auth lifecycle: OIDC refresh + login throttle (CLOACINA-T-0923) ──────

use crate::identity::{ResolvedPrincipal, mint_for_principal};
use crate::routes::local_auth::LoginThrottleConfig;
use cloacina_service_dal::login_throttle::ThrottlePolicy;

const TEST_ISSUER: &str = "https://idp.test/realms/cloacina";

/// Makes a key as an OIDC callback does, and opens its login session.
/// Gives `(plaintext_key, key_id)`.
async fn mint_oidc_session(
    state: &AppState,
    tenant: Option<&str>,
    role: &str,
    key_ttl: std::time::Duration,
    session_deadline: chrono::DateTime<chrono::Utc>,
) -> (String, uuid::Uuid) {
    let principal = ResolvedPrincipal {
        tenant: tenant.map(str::to_string),
        role: role.to_string(),
        provenance: format!("oidc:{TEST_ISSUER}:sub-{}", uuid::Uuid::new_v4()),
        max_priority: None,
    };
    let (plaintext, info) = mint_for_principal(state, &principal, key_ttl)
        .await
        .expect("mint minted-login key");
    cloacina::dal::DAL::new(state.database.clone())
        .oidc_sessions()
        .create_session(info.id, TEST_ISSUER, session_deadline)
        .await
        .expect("open oidc session");
    (plaintext, info.id)
}

fn refresh_request(token: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method("POST")
        .uri("/v1/auth/refresh")
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

/// UC2 happy path: an OIDC login refreshes without a second trip through
/// the IdP. It keeps EXACTLY its tenant and role, and never gets god mode. The
/// refresh rotates out the old key.
#[tokio::test]
#[serial]
async fn oidc_refresh_preserves_scope_and_rotates_the_old_key() {
    let state = test_state().await;
    let (token, old_key_id) = mint_oidc_session(
        &state,
        Some("public"),
        "write",
        std::time::Duration::from_secs(900),
        chrono::Utc::now() + chrono::Duration::hours(8),
    )
    .await;

    let (status, body) = send_request(build_router(state.clone()), refresh_request(&token)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "OIDC refresh must no longer be 501: {body}"
    );

    // Scope is preserved verbatim — refresh is not a re-authorization.
    assert_eq!(body["tenant_id"], "public");
    assert_eq!(body["role"], "write");
    let new_token = body["key"]
        .as_str()
        .expect("refresh returns a key")
        .to_string();
    assert_ne!(new_token, token, "refresh must issue a NEW key");

    // The new key is real, still scoped, and is NOT admin. `whoami` reads
    // straight off the authenticated key, so this asserts the persisted
    // grant rather than the response body echoing itself.
    let (status, who) = send_request(
        build_router(state.clone()),
        axum::http::Request::builder()
            .uri("/v1/auth/whoami")
            .header("Authorization", format!("Bearer {new_token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "refreshed key must authenticate");
    assert_eq!(who["tenant_id"], "public");
    assert_eq!(who["role"], "write");
    assert_eq!(
        who["is_admin"], false,
        "a refreshed key must never acquire god mode"
    );

    // The old key is revoked, so a stolen pre-refresh key is dead.
    state.key_cache.clear().await;
    let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the pre-refresh key must be revoked"
    );

    // ...and the session row followed the new key rather than being orphaned.
    let dal = cloacina::dal::DAL::new(state.database.clone());
    assert!(
        dal.oidc_sessions()
            .get_session(old_key_id)
            .await
            .expect("session lookup")
            .is_none(),
        "the session must not still point at the rotated-out key"
    );
}

/// A refresh can extend the key, but never the session. After the absolute
/// deadline, the user must do the full OIDC flow again. The server revokes
/// the key of the user, and does not keep it alive for its TTL.
#[tokio::test]
#[serial]
async fn oidc_refresh_stops_at_the_absolute_session_deadline() {
    let state = test_state().await;
    let (token, _) = mint_oidc_session(
        &state,
        Some("public"),
        "read",
        std::time::Duration::from_secs(900),
        chrono::Utc::now() - chrono::Duration::minutes(1),
    )
    .await;

    let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a session past its deadline must not refresh"
    );

    state.key_cache.clear().await;
    let (status, _) = send_request(
        build_router(state.clone()),
        axum::http::Request::builder()
            .uri("/v1/auth/whoami")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the key must be revoked when its session ends, not left to lapse"
    );
}

/// A key whose 15-minute TTL is over cannot refresh. The `guard` middleware
/// refuses it before the handler runs. This is correct. It is the documented
/// reason that the SPA refreshes on a timer, not on demand after an idle time.
#[tokio::test]
#[serial]
async fn refresh_after_the_key_expired_is_rejected_not_resurrected() {
    let state = test_state().await;
    // TTL of zero → `expires_at == now`, which `validate_hash` treats as
    // expired (it requires `expires_at > now`).
    let (token, _) = mint_oidc_session(
        &state,
        Some("public"),
        "read",
        std::time::Duration::from_secs(0),
        chrono::Utc::now() + chrono::Duration::hours(8),
    )
    .await;

    let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "an expired key must not be refreshable even inside a live session"
    );
}

/// A key with no session row (never opened, or logged out) cannot refresh.
/// A logout must be final.
#[tokio::test]
#[serial]
async fn oidc_refresh_denied_without_a_session_row() {
    let state = test_state().await;
    let principal = ResolvedPrincipal {
        tenant: Some("public".into()),
        role: "read".into(),
        provenance: format!("oidc:{TEST_ISSUER}:sub-{}", uuid::Uuid::new_v4()),
        max_priority: None,
    };
    let (token, _) = mint_for_principal(&state, &principal, std::time::Duration::from_secs(900))
        .await
        .expect("mint");

    let (status, _) = send_request(build_router(state.clone()), refresh_request(&token)).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "no session row ⇒ no refresh"
    );
}

// ── Login throttle (COLLIERY-I-0117 OQ-13) ─────────────────────────────────────

/// A state whose throttle locks fast and forgets fast, with the IP scope
/// off. Each test request has the same `unknown` peer, so an IP counter
/// would leak between tests.
fn with_fast_throttle(state: &mut AppState, threshold: i32, lock: chrono::Duration) {
    state.login_throttle = LoginThrottleConfig {
        username: ThrottlePolicy {
            threshold,
            base_lock: lock,
            max_lock: lock,
            decay: chrono::Duration::minutes(15),
        },
        ip: None,
        trust_proxy_headers: false,
    };
}

/// Makes a local account with a unique username, because the test database
/// stays between runs. Gives the username.
async fn create_local_account(state: &AppState, password: &str) -> String {
    let username = format!("t0923-{}", uuid::Uuid::new_v4().simple());
    cloacina::dal::DAL::new(state.database.clone())
        .local_accounts()
        .create(&username, password, Some("public"), "read")
        .await
        .expect("create local account");
    username
}

fn login_request(username: &str, password: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method("POST")
        .uri("/v1/auth/local/login")
        .header("Content-Type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "username": username,
                "password": password,
                "tenant": "public",
            })
            .to_string(),
        ))
        .unwrap()
}

/// The core OQ-13 contract. Failures in sequence lock the *login* of the
/// account. While the lock holds, it refuses even the CORRECT password. The
/// lock ends by itself, without an operator.
#[tokio::test]
#[serial]
async fn login_lockout_triggers_blocks_the_right_password_then_expires() {
    let mut state = test_state().await;
    with_fast_throttle(&mut state, 3, chrono::Duration::milliseconds(600));
    let password = "correct-horse-battery-staple";
    let username = create_local_account(&state, password).await;

    // Up to the threshold: ordinary 401s.
    for i in 0..3 {
        let (status, _) = send_request(
            build_router(state.clone()),
            login_request(&username, "wrong"),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "attempt {i} should be 401"
        );
    }

    // The crossing attempt locks the key.
    let response = build_router(state.clone())
        .oneshot(login_request(&username, "wrong"))
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        response
            .headers()
            .contains_key(axum::http::header::RETRY_AFTER),
        "a throttled response must tell the client when to come back"
    );

    // The whole point: while locked, even the right password is refused.
    // Without this the lock would only slow an attacker down, not stop one
    // who guesses correctly on the next try.
    let (status, _) = send_request(
        build_router(state.clone()),
        login_request(&username, password),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "a live lock must gate the password check, not follow it"
    );

    // ...and it lifts by itself.
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let (status, body) = send_request(
        build_router(state.clone()),
        login_request(&username, password),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the lock must expire without an admin unlocking anything: {body}"
    );
}

/// A real user who at last gives the correct password must not stay one
/// failure from a lockout.
#[tokio::test]
#[serial]
async fn successful_login_clears_the_failure_counter() {
    let mut state = test_state().await;
    with_fast_throttle(&mut state, 3, chrono::Duration::seconds(60));
    let password = "right-password-eventually";
    let username = create_local_account(&state, password).await;

    for _ in 0..3 {
        send_request(
            build_router(state.clone()),
            login_request(&username, "nope"),
        )
        .await;
    }
    let (status, _) = send_request(
        build_router(state.clone()),
        login_request(&username, password),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "3 failures is at, not over, the threshold"
    );

    // If the counter had carried over, the very next failure would lock.
    for i in 0..3 {
        let (status, _) = send_request(
            build_router(state.clone()),
            login_request(&username, "nope"),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "post-success failure {i} must be counted from zero"
        );
    }
}

/// Correct across replicas (the CLOACINA-T-0916 lesson). Two separate server states
/// on the same database must share the throttle state. The second state
/// enforces a lockout from the first. A clear on one state releases the
/// other.
#[tokio::test]
#[serial]
async fn throttle_state_is_shared_across_two_server_handles() {
    let mut state_a = test_state().await;
    with_fast_throttle(&mut state_a, 3, chrono::Duration::seconds(60));
    let mut state_b = test_state().await;
    with_fast_throttle(&mut state_b, 3, chrono::Duration::seconds(60));

    let password = "shared-state-password";
    let username = create_local_account(&state_a, password).await;

    // Replica A absorbs two failures, replica B the next two.
    for _ in 0..2 {
        send_request(build_router(state_a.clone()), login_request(&username, "x")).await;
    }
    let (status, _) =
        send_request(build_router(state_b.clone()), login_request(&username, "x")).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "B must continue A's count, not start its own"
    );
    let (status, _) =
        send_request(build_router(state_b.clone()), login_request(&username, "x")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "4th failure locks");

    // The lock decided on B is enforced on A — the whole reason this state
    // is a DB row and not a per-replica map.
    let (status, _) = send_request(
        build_router(state_a.clone()),
        login_request(&username, password),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "a lockout must not be escapable by hitting a different replica"
    );
}

/// An unknown username gets the same throttle as a real one. Thus the 429
/// does not tell which usernames exist.
#[tokio::test]
#[serial]
async fn unknown_usernames_throttle_identically_to_real_ones() {
    let mut state = test_state().await;
    with_fast_throttle(&mut state, 2, chrono::Duration::seconds(60));
    let ghost = format!("t0923-ghost-{}", uuid::Uuid::new_v4().simple());

    for _ in 0..2 {
        let (status, _) =
            send_request(build_router(state.clone()), login_request(&ghost, "x")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = send_request(build_router(state.clone()), login_request(&ghost, "x")).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "a nonexistent account must reach the same 429 a real one does"
    );
}

/// The source-IP scope catches one host that tries many DIFFERENT
/// usernames. No one username alone goes over the username threshold.
#[tokio::test]
#[serial]
async fn ip_scope_catches_a_username_spray() {
    let mut state = test_state().await;
    // Trust XFF so the test can present a distinct client address; without
    // it every test request shares one peer and the counters would bleed.
    state.login_throttle = LoginThrottleConfig {
        username: ThrottlePolicy {
            threshold: 100,
            base_lock: chrono::Duration::seconds(60),
            max_lock: chrono::Duration::seconds(60),
            decay: chrono::Duration::minutes(15),
        },
        ip: Some(ThrottlePolicy {
            threshold: 3,
            base_lock: chrono::Duration::seconds(60),
            max_lock: chrono::Duration::seconds(60),
            decay: chrono::Duration::minutes(15),
        }),
        trust_proxy_headers: true,
    };
    let attacker_ip = format!("198.51.100.{}", (uuid::Uuid::new_v4().as_u128() % 250) + 1);

    let spray = |user: String| {
        let mut req = login_request(&user, "x");
        req.headers_mut().insert(
            "x-forwarded-for",
            axum::http::HeaderValue::from_str(&attacker_ip).unwrap(),
        );
        req
    };

    for _ in 0..3 {
        let user = format!("t0923-spray-{}", uuid::Uuid::new_v4().simple());
        let (status, _) = send_request(build_router(state.clone()), spray(user)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "no single username is anywhere near its own threshold"
        );
    }
    let user = format!("t0923-spray-{}", uuid::Uuid::new_v4().simple());
    let (status, _) = send_request(build_router(state.clone()), spray(user)).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "the source-IP counter must catch what the username counter cannot"
    );
}
