/*
 *  Copyright 2025-2026 Colliery Software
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

//! Router tests of the run cancel (CLOACINA-T-1166). They need Postgres, like
//! the other router tests of this crate.
//!
//! The runs here hold no task that the scheduler of the test runner can start.
//! Each task waits for a dependency, waits for an hour, or is in a fleet
//! dispatch that the test makes by hand.

use super::*;

use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::models::delivery_outbox::NewDeliveryOutbox;
use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use cloacina_service_dal::ServiceDal;

fn call(method: &str, uri: &str, token: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from("{}"))
        .unwrap()
}

async fn named_key(state: &AppState, role: &str, tenant: Option<&str>) -> (String, String) {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    let name = format!("t1166-{}", uuid::Uuid::new_v4().simple());
    cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .create_key(&hash, &name, tenant, false, role)
        .await
        .expect("create key");
    (plaintext, name)
}

async fn key_of(state: &AppState, role: &str, tenant: Option<&str>) -> String {
    named_key(state, role, tenant).await.0
}

async fn new_run(dal: &cloacina::dal::DAL) -> UniversalUuid {
    dal.workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: format!("t1166_{}", uuid::Uuid::new_v4().simple()),
            workflow_version: "1.0".into(),
            status: "Running".into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id
}

async fn new_task(
    dal: &cloacina::dal::DAL,
    run: UniversalUuid,
    name: &str,
    status: &str,
) -> UniversalUuid {
    dal.task_execution()
        .create(NewTaskExecution {
            workflow_execution_id: run,
            task_name: format!("public::embedded::t1166::{name}"),
            status: status.into(),
            attempt: 1,
            max_attempts: 3,
            trigger_rules: r#"{"type":"Always"}"#.into(),
            task_configuration: "{}".into(),
        })
        .await
        .expect("task execution")
        .id
}

/// A `write` key cancels a run, and its waiting tasks end `Cancelled`. The
/// server ends its wait for the task on an agent, and tells the agent. The
/// audit record holds the cancel. A second cancel changes nothing.
#[tokio::test]
#[serial]
async fn a_write_key_cancels_a_run_and_its_agent_is_told() {
    let state = test_state().await;
    let (writer, writer_name) = named_key(&state, "write", Some("public")).await;
    let admin = create_test_api_key(&state).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let run = new_run(&dal).await;
    let waiting = new_task(&dal, run, "waiting", "NotStarted").await;
    let deferred = new_task(&dal, run, "deferred", "Ready").await;
    let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::hours(1));
    assert!(
        dal.task_execution()
            .defer_dispatch(deferred, later)
            .await
            .unwrap()
    );

    // A task in a fleet dispatch, as the fleet executor leaves it.
    let on_agent = new_task(&dal, run, "on_agent", "Ready").await;
    let agent_id = format!("t1166-agent-{}", uuid::Uuid::new_v4().simple());
    let recipient = format!(
        "{}{agent_id}",
        cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX
    );
    let runner = UniversalUuid::new_v4();
    dal.task_execution()
        .claim_for_runner(on_agent, runner)
        .await
        .unwrap();
    assert!(
        dal.task_execution()
            .place_on_fleet_agent(on_agent, runner, &agent_id, None, None)
            .await
            .unwrap()
    );
    let packet = dal
        .delivery_outbox()
        .enqueue(NewDeliveryOutbox {
            recipient: recipient.clone(),
            kind: cloacina_fleet_protocol::WORK_PACKET_KIND.to_string(),
            tenant_id: Some("public".into()),
            payload: b"{}".to_vec(),
        })
        .await
        .unwrap();
    assert!(
        dal.task_execution()
            .mark_started_in_fleet_dispatch(on_agent, runner, "t1166-dispatch", packet.id)
            .await
            .unwrap()
    );
    let wait = state.fleet_coordinator.register_dispatch(
        on_agent,
        cloacina::security::ownership::DispatchTarget {
            tenant_id: Some("public".into()),
            agent_id: agent_id.clone(),
            dispatch_id: Some("t1166-dispatch".into()),
        },
    );

    let uri = format!("/v1/tenants/public/executions/{}/cancel", run.0);
    let (status, body) =
        send_request(build_router(state.clone()), call("POST", &uri, &writer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "Cancelled", "{body}");
    assert_eq!(body["cancelled"], true);
    assert_eq!(body["tasks_cancelled"], 3);
    assert_eq!(body["agents_told"], 1);
    assert_eq!(body["execution_id"], run.0.to_string().as_str());

    // The server's wait for the agent ended at once.
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), wait)
            .await
            .expect("the wait ended")
            .is_err(),
        "the wait ends with no report"
    );
    // The agent that has the packet is told to stop the dispatch.
    let open = dal
        .delivery_outbox()
        .list_open_for_recipient(&recipient, 10)
        .await
        .unwrap();
    let cancel = open
        .iter()
        .find(|row| row.kind == cloacina_fleet_protocol::CANCEL_PACKET_KIND)
        .expect("a cancel packet");
    let packet: cloacina_fleet_protocol::CancelPacket =
        serde_json::from_slice(&cancel.payload).unwrap();
    assert_eq!(packet.dispatch_id, "t1166-dispatch");
    assert_eq!(packet.task_execution_id, on_agent.0.to_string());

    // The task API shows the run and its tasks cancelled.
    let (status, detail) = send_request(
        build_router(state.clone()),
        call(
            "GET",
            &format!("/v1/tenants/public/executions/{}", run.0),
            &writer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["status"], "Cancelled");
    let (status, tasks) = send_request(
        build_router(state.clone()),
        call(
            "GET",
            &format!("/v1/tenants/public/executions/{}/tasks", run.0),
            &writer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tasks}");
    let rows = tasks["tasks"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(row["status"], "Cancelled", "{row}");
    }
    for task in [waiting, deferred, on_agent] {
        let row = dal.task_execution().get_by_id(task).await.unwrap();
        assert_eq!(row.claimed_by, None);
    }

    // A late report of the agent changes nothing: the result write is fenced.
    assert!(
        !dal.task_execution()
            .mark_completed(on_agent, Some(runner))
            .await
            .unwrap()
    );

    // A second cancel changes nothing and says so.
    let (status, again) =
        send_request(build_router(state.clone()), call("POST", &uri, &writer)).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["cancelled"], false);
    assert_eq!(again["status"], "Cancelled");
    assert_eq!(again["tasks_cancelled"], 0);

    // The audit record has the cancel, with the key that acted.
    let (status, audit) = send_request(
        build_router(state.clone()),
        call("GET", "/v1/tenants/public/audit?limit=200", &admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    let rows: Vec<&serde_json::Value> = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["action"] == "execution.cancel")
        .filter(|row| row["target"] == run.0.to_string().as_str())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let first = rows
        .iter()
        .find(|row| row["detail"]["cancelled"] == true)
        .expect("the cancel that acted");
    assert_eq!(first["outcome"], "ok");
    assert_eq!(first["detail"]["tasks_cancelled"], 3);
    assert_eq!(first["detail"]["agents_told"], 1);
    assert_eq!(first["detail"]["previous_status"], "Running");
    assert_eq!(first["actor_key_name"], writer_name.as_str(), "{first}");
    assert_eq!(first["target_kind"], "execution");
}

/// The server does not change a run that ended. It does not find an unknown
/// run, and it refuses a `read` key. A key of another tenant does not reach
/// the run.
#[tokio::test]
#[serial]
async fn the_cancel_of_an_ended_unknown_or_foreign_run_changes_nothing() {
    let state = test_state().await;
    let writer = key_of(&state, "write", Some("public")).await;
    let reader = key_of(&state, "read", Some("public")).await;
    let dal = cloacina::dal::DAL::new(state.database.clone());

    let ended = new_run(&dal).await;
    dal.workflow_execution()
        .mark_completed(ended)
        .await
        .unwrap();
    let uri = format!("/v1/tenants/public/executions/{}/cancel", ended.0);
    let (status, body) =
        send_request(build_router(state.clone()), call("POST", &uri, &writer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cancelled"], false);
    assert_eq!(body["status"], "Completed");
    assert_eq!(
        dal.workflow_execution()
            .get_by_id(ended)
            .await
            .unwrap()
            .status,
        "Completed"
    );

    let unknown = uuid::Uuid::new_v4();
    let (status, body) = send_request(
        build_router(state.clone()),
        call(
            "POST",
            &format!("/v1/tenants/public/executions/{unknown}/cancel"),
            &writer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "execution_not_found");
    let (status, _) = send_request(
        build_router(state.clone()),
        call(
            "POST",
            "/v1/tenants/public/executions/not-a-uuid/cancel",
            &writer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let open = new_run(&dal).await;
    let waiting = new_task(&dal, open, "waiting", "NotStarted").await;
    let uri = format!("/v1/tenants/public/executions/{}/cancel", open.0);
    let (status, body) =
        send_request(build_router(state.clone()), call("POST", &uri, &reader)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A key of another tenant: refused on this tenant's path, and on its own
    // tenant's path the run is not there.
    let platform = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = cleanup.tenant(&format!("t1166_{}", uuid::Uuid::new_v4().simple()));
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
    let foreign = key_of(&state, "write", Some(&tenant)).await;
    let (status, body) =
        send_request(build_router(state.clone()), call("POST", &uri, &foreign)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = send_request(
        build_router(state.clone()),
        call(
            "POST",
            &format!("/v1/tenants/{tenant}/executions/{}/cancel", open.0),
            &foreign,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "execution_not_found");

    // The run goes on.
    assert_eq!(
        dal.workflow_execution()
            .get_by_id(open)
            .await
            .unwrap()
            .status,
        "Running"
    );
    assert_eq!(
        dal.task_execution()
            .get_by_id(waiting)
            .await
            .unwrap()
            .status,
        "NotStarted"
    );

    // Leave the run ended and the tenant gone.
    dal.workflow_execution().cancel(open).await.unwrap();
    let (status, body) = send_request(
        build_router(state.clone()),
        call("DELETE", &format!("/v1/tenants/{tenant}"), &platform),
    )
    .await;
    assert!(status.is_success(), "tenant delete: {status} {body}");
}
