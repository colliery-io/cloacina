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

//! The context route gives the context values of an execution
//! (CLOACINA-T-1507). Needs Postgres, like the other router tests.

use super::*;

use cloacina::Context;
use cloacina::database::universal_types::UniversalUuid;
use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::task_execution_metadata::NewTaskExecutionMetadata;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use cloacina_service_dal::ServiceDal;

async fn key_of(state: &AppState, role: &str, tenant: Option<&str>) -> String {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    let name = format!("t1507-{}", uuid::Uuid::new_v4().simple());
    cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .create_key(&hash, &name, tenant, false, role)
        .await
        .expect("create key");
    plaintext
}

async fn get(state: &AppState, token: &str, uri: &str) -> (StatusCode, serde_json::Value) {
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    send_request(build_router(state.clone()), request).await
}

async fn stored(dal: &cloacina::dal::DAL, value: serde_json::Value) -> UniversalUuid {
    let mut context = Context::<serde_json::Value>::new();
    for (k, v) in value.as_object().expect("an object") {
        context.insert(k.as_str(), v.clone()).unwrap();
    }
    dal.context()
        .create(&context)
        .await
        .expect("store the context")
        .expect("not empty")
}

/// A new tenant, dropped at the end of the test.
async fn new_tenant(state: &AppState, cleanup: &Cleanup) -> String {
    let platform = create_test_api_key(state).await;
    let tenant = cleanup.tenant(&format!("t1507_{}", uuid::Uuid::new_v4().simple()));
    let (status, body) = send_request(
        build_router(state.clone()),
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tenants")
            .header("Authorization", format!("Bearer {platform}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({"name": tenant, "password": "testpass123"}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    tenant
}

/// A run that starts with `input`.
async fn new_run(dal: &cloacina::dal::DAL, input: Option<serde_json::Value>) -> UniversalUuid {
    let context_id = match input {
        Some(value) => Some(stored(dal, value).await),
        None => None,
    };
    dal.workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: format!("t1507_{}", uuid::Uuid::new_v4().simple()),
            workflow_version: "1.0".into(),
            status: "Running".into(),
            context_id,
        })
        .await
        .expect("workflow execution")
        .id
}

/// A task of `run` that ended and returned `output`.
async fn ended_task(
    dal: &cloacina::dal::DAL,
    run: UniversalUuid,
    name: &str,
    output: Option<serde_json::Value>,
    known_size: bool,
) -> (UniversalUuid, Option<UniversalUuid>) {
    let task_name = format!("public::embedded::t1507::{name}");
    let task = dal
        .task_execution()
        .create(NewTaskExecution {
            workflow_execution_id: run,
            task_name: task_name.clone(),
            status: "Completed".into(),
            attempt: 1,
            max_attempts: 1,
            trigger_rules: r#"{"type":"Always"}"#.into(),
            task_configuration: "{}".into(),
        })
        .await
        .expect("task execution")
        .id;
    let size = output
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap().len() as i64);
    let context_id = match output {
        Some(value) => Some(stored(dal, value).await),
        None => None,
    };
    dal.task_execution_metadata()
        .create(NewTaskExecutionMetadata {
            task_execution_id: task,
            workflow_execution_id: run,
            task_name,
            context_id,
            context_size_bytes: if known_size { size } else { None },
        })
        .await
        .expect("task metadata");
    (task, context_id)
}

/// A `read` key of the tenant reads the context of the run and the context
/// each task returned, in task name order. The route does not find an
/// unknown run.
#[tokio::test]
#[serial]
async fn the_context_route_gives_the_run_and_task_contexts() {
    let state = test_state().await;
    // Other tests leave stored secrets in `public`: the route reads them.
    let _kek = TestKek::set();
    let reader = key_of(&state, "read", Some("public")).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let run = new_run(&dal, Some(serde_json::json!({"order": "o-1"}))).await;
    let uri = format!("/v1/tenants/public/executions/{}/context", run.0);

    // While the run goes on, its context is the one it started with.
    let (status, body) = get(&state, &reader, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["context"]["value"],
        serde_json::json!({"order": "o-1"})
    );
    assert_eq!(body["context"]["truncated"], false);
    assert_eq!(body["tasks"], serde_json::json!([]));
    assert_eq!(body["max_context_bytes"], 1024 * 1024);
    assert_eq!(body["max_total_bytes"], 4 * 1024 * 1024);

    let (load, load_context) = ended_task(
        &dal,
        run,
        "load",
        Some(serde_json::json!({"order": "o-1", "total": 3})),
        true,
    )
    .await;
    let (check, _) = ended_task(&dal, run, "check", None, false).await;
    dal.workflow_execution()
        .update_final_context(run, load_context.unwrap())
        .await
        .unwrap();

    let (status, body) = get(&state, &reader, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tenant_id"], "public");
    assert_eq!(body["execution_id"], run.0.to_string());
    let total = serde_json::json!({"order": "o-1", "total": 3});
    assert_eq!(body["context"]["value"], total);
    let tasks = body["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 2, "{body}");
    assert_eq!(tasks[0]["task_id"], check.0.to_string());
    assert_eq!(tasks[0]["task_name"], "public::embedded::t1507::check");
    assert!(tasks[0]["context"].is_null(), "{body}");
    assert_eq!(tasks[1]["task_id"], load.0.to_string());
    assert_eq!(tasks[1]["context"]["value"], total);
    assert_eq!(
        tasks[1]["context"]["size_bytes"],
        serde_json::to_string(&total).unwrap().len()
    );
    assert_eq!(tasks[1]["context"]["redacted"], serde_json::json!([]));

    let unknown = uuid::Uuid::new_v4();
    let (status, body) = get(
        &state,
        &reader,
        &format!("/v1/tenants/public/executions/{unknown}/context"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "execution_not_found");
    let (status, body) = get(
        &state,
        &reader,
        "/v1/tenants/public/executions/not-a-uuid/context",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "invalid_request");
}

/// The route refuses a key of another tenant on this tenant's path. On the
/// path of the key's own tenant, the run is not there. The other execution
/// routes do the same.
#[tokio::test]
#[serial]
async fn a_key_of_another_tenant_does_not_read_the_context() {
    let state = test_state().await;
    // Other tests leave stored secrets in `public`: the route reads them.
    let _kek = TestKek::set();
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let run = new_run(&dal, Some(serde_json::json!({"order": "o-2"}))).await;

    let cleanup = Cleanup::new();
    let tenant = new_tenant(&state, &cleanup).await;
    let foreign = key_of(&state, "admin", Some(&tenant)).await;

    let (status, body) = get(
        &state,
        &foreign,
        &format!("/v1/tenants/public/executions/{}/context", run.0),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "tenant_access_denied");
    assert!(!body.to_string().contains("o-2"), "{body}");

    let (status, body) = get(
        &state,
        &foreign,
        &format!("/v1/tenants/{tenant}/executions/{}/context", run.0),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "execution_not_found");
}

/// The test KEK for the process, removed again on drop. The tests are serial.
struct TestKek(Vec<u8>);

impl TestKek {
    fn set() -> Self {
        use base64::Engine;
        let kek = vec![7u8; 32];
        // SAFETY: the tests that read the KEK are `#[serial]`.
        unsafe {
            std::env::set_var(
                cloacina::security::KEK_ENV_VAR,
                base64::engine::general_purpose::STANDARD.encode(&kek),
            )
        };
        Self(kek)
    }
}

impl Drop for TestKek {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe { std::env::remove_var(cloacina::security::KEK_ENV_VAR) };
    }
}

/// A value of a stored secret of the tenant is never in the answer. The
/// route puts a `$redacted` marker in place of a string that holds it, and
/// names it in `redacted`. Without the KEK the server cannot check, and
/// refuses.
#[tokio::test]
#[serial]
async fn a_secret_value_in_a_context_is_redacted() {
    let state = test_state().await;
    // A tenant of its own: the data key of its secrets is made here, under
    // the test KEK.
    let cleanup = Cleanup::new();
    let tenant = new_tenant(&state, &cleanup).await;
    let tenant_db = state
        .tenant_databases
        .resolve(&tenant, &state.database)
        .await
        .expect("tenant database");
    let reader = key_of(&state, "read", Some(&tenant)).await;
    let dal = cloacina::dal::DAL::new(tenant_db.clone());
    let kek = TestKek::set();
    let org = cloacina::security::tenant_org_id(&tenant);
    let store = cloacina::security::SecretStore::new(cloacina::dal::DAL::new(tenant_db));
    let secret_name = format!("t1507_db_{}", uuid::Uuid::new_v4().simple());
    let password = format!("pw-{}", uuid::Uuid::new_v4().simple());
    store
        .create_secret(
            org,
            &secret_name,
            &[
                ("password".to_string(), password.clone()),
                ("empty".to_string(), String::new()),
            ]
            .into_iter()
            .collect(),
            &kek.0,
        )
        .await
        .expect("create the secret");

    let run = new_run(
        &dal,
        Some(serde_json::json!({
            "__cloacina_secret_refs__": {"db": secret_name},
        })),
    )
    .await;
    ended_task(
        &dal,
        run,
        "leak",
        Some(serde_json::json!({
            "plain": "ok",
            "pw": password,
            "dsn": format!("postgres://app:{password}@db/app"),
            "list": ["x", password],
            "nested": {"a/b": password, "n": 1},
            "__cloacina_secret_refs__": {"db": secret_name},
        })),
        true,
    )
    .await;
    let uri = format!("/v1/tenants/{tenant}/executions/{}/context", run.0);

    let (status, body) = get(&state, &reader, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.to_string().contains(&password), "{body}");
    let marker = serde_json::json!({"$redacted": "secret"});
    let value = &body["tasks"][0]["context"]["value"];
    assert_eq!(value["plain"], "ok");
    assert_eq!(value["pw"], marker);
    assert_eq!(value["dsn"], marker);
    assert_eq!(value["list"], serde_json::json!(["x", marker]));
    assert_eq!(value["nested"]["a/b"], marker);
    assert_eq!(value["nested"]["n"], 1);
    // The binding names no value: it stays.
    assert_eq!(value["__cloacina_secret_refs__"]["db"], secret_name);
    let mut redacted: Vec<String> =
        serde_json::from_value(body["tasks"][0]["context"]["redacted"].clone()).unwrap();
    redacted.sort();
    assert_eq!(redacted, ["/dsn", "/list/1", "/nested/a~1b", "/pw"]);
    // The run's own context names the secret, and holds no value.
    assert_eq!(body["context"]["redacted"], serde_json::json!([]));

    // Without the KEK the server cannot read the secrets to check: it
    // refuses rather than give a value it did not check.
    drop(kek);
    let (status, body) = get(&state, &reader, &uri).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(!body.to_string().contains(&password), "{body}");

    store
        .delete_secret(org, &secret_name)
        .await
        .expect("delete the secret");
}

/// A context over 1 MiB comes with its size and `truncated`, and no
/// values; the smaller contexts of the same run come with theirs.
#[tokio::test]
#[serial]
async fn a_context_over_the_cap_comes_without_values() {
    let state = test_state().await;
    // Other tests leave stored secrets in `public`: the route reads them.
    let _kek = TestKek::set();
    let reader = key_of(&state, "read", Some("public")).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let run = new_run(&dal, None).await;
    let big = "x".repeat(1024 * 1024 + 1);
    ended_task(
        &dal,
        run,
        "a_big_known",
        Some(serde_json::json!({"blob": big})),
        true,
    )
    .await;
    ended_task(
        &dal,
        run,
        "b_big_unknown",
        Some(serde_json::json!({"blob": big})),
        false,
    )
    .await;
    ended_task(
        &dal,
        run,
        "c_small",
        Some(serde_json::json!({"n": 1})),
        true,
    )
    .await;

    let (status, body) = get(
        &state,
        &reader,
        &format!("/v1/tenants/public/executions/{}/context", run.0),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["context"].is_null());
    let tasks = body["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 3);
    for big_task in &tasks[..2] {
        assert_eq!(big_task["context"]["truncated"], true);
        assert!(big_task["context"]["value"].is_null());
        assert!(big_task["context"]["size_bytes"].as_i64().unwrap() > 1024 * 1024);
    }
    assert_eq!(tasks[2]["context"]["truncated"], false);
    assert_eq!(tasks[2]["context"]["value"], serde_json::json!({"n": 1}));
}
