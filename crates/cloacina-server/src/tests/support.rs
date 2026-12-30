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

//! The helpers that more than one test module uses (CLOACINA-T-1453).

use axum::body::Body;
use axum::http::StatusCode;
use cloacina::database::{DatabaseAdmin, POSTGRES_MIGRATIONS, TenantConfig};
use diesel::RunQueryDsl;
use diesel::migration::{Migration, MigrationSource};
use diesel::pg::Pg;

use super::role_cleanup::Cleanup;
use super::{TEST_DB_URL, send_request};
use crate::{AppState, build_router};

/// Makes the tenant `name` through `admin`, with no password. `cleanup`
/// drops it at the end of the test. Returns the name.
pub(crate) async fn make_tenant(cleanup: &Cleanup, admin: &DatabaseAdmin, name: &str) -> String {
    let name = cleanup.tenant(name);
    admin
        .create_tenant(TenantConfig {
            schema_name: name.clone(),
            username: name.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");
    name
}

/// Makes a tenant through the database of `state`, with the password
/// `testpass123`. Its name is `{prefix}_{label}_` and a new UUID. `cleanup`
/// drops it at the end of the test. Returns the name.
pub(crate) async fn make_state_tenant(
    cleanup: &Cleanup,
    state: &AppState,
    prefix: &str,
    label: &str,
) -> String {
    let name = cleanup.tenant(&format!(
        "{}_{}_{}",
        prefix,
        label,
        uuid::Uuid::new_v4().simple()
    ));
    DatabaseAdmin::new(state.database.clone())
        .create_tenant(TenantConfig {
            schema_name: name.clone(),
            username: name.clone(),
            password: "testpass123".to_string(),
        })
        .await
        .expect("create tenant");
    name
}

/// A database on `TEST_DB_URL`, with a pool of 2 connections and no tenant
/// schema.
pub(crate) fn admin_database() -> cloacina::Database {
    cloacina::Database::new(TEST_DB_URL, "cloacina", 2)
}

/// A database of the schema of the tenant that no server state owns.
pub(crate) fn tenant_database(tenant: &str) -> cloacina::Database {
    cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(tenant))
        .expect("tenant database")
}

/// Each migration of this version, oldest first.
pub(crate) fn all_migrations() -> Vec<Box<dyn Migration<Pg>>> {
    let mut migrations =
        MigrationSource::<Pg>::migrations(&POSTGRES_MIGRATIONS).expect("migrations");
    migrations.sort_by(|a, b| a.name().version().cmp(&b.name().version()));
    migrations
}

/// The DAL on the database of `state`.
pub(crate) fn dal(state: &AppState) -> cloacina::dal::DAL {
    cloacina::dal::DAL::new(state.database.clone())
}

/// Runs one SQL statement on the database of `state`. The text holds only
/// values that the test made.
pub(crate) async fn sql(state: &AppState, statement: String) {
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

/// A tenants file with `tenants` (YAML, indented by two spaces).
pub(crate) fn file(tenants: &str) -> String {
    format!("apiVersion: cloacina.io/v1\nkind: Tenants\nallow_empty: true\ntenants:\n{tenants}")
}

/// Sends one request with the key `token` to the router of `state`. A `body`
/// goes as JSON. Returns the status and the JSON body of the answer.
pub(crate) async fn send(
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

/// A task in a fleet dispatch, as the fleet executor leaves it.
pub(super) struct TaskOnAgent {
    pub task: cloacina::UniversalUuid,
    pub runner: cloacina::UniversalUuid,
    pub dispatch_id: String,
    /// The outbox recipient of the agent.
    pub recipient: String,
    /// The wait of the server for the result of the agent.
    pub wait: tokio::sync::oneshot::Receiver<cloacina_fleet_protocol::AgentResultRequest>,
}

/// Puts a new task of `run` on an agent. `dal` is the one of the tenant.
pub(super) async fn task_on_agent(
    state: &AppState,
    dal: &cloacina::dal::DAL,
    tenant: &str,
    run: cloacina::UniversalUuid,
) -> TaskOnAgent {
    let task = dal
        .task_execution()
        .create(cloacina::models::task_execution::NewTaskExecution {
            workflow_execution_id: run,
            task_name: format!("{tenant}::pkg::on_agent::on_agent"),
            status: "Ready".into(),
            attempt: 1,
            max_attempts: 3,
            trigger_rules: r#"{"type":"Always"}"#.into(),
            task_configuration: "{}".into(),
        })
        .await
        .expect("task execution")
        .id;
    let agent_id = format!("agent-{}", uuid::Uuid::new_v4().simple());
    let dispatch_id = format!("dispatch-{}", uuid::Uuid::new_v4().simple());
    let recipient = format!(
        "{}{agent_id}",
        cloacina_fleet_protocol::AGENT_RECIPIENT_PREFIX
    );
    let runner = cloacina::UniversalUuid::new_v4();
    dal.task_execution()
        .claim_for_runner(task, runner)
        .await
        .unwrap();
    assert!(
        dal.task_execution()
            .place_on_fleet_agent(task, runner, &agent_id, None, None)
            .await
            .unwrap()
    );
    let packet = cloacina::dal::DAL::new(state.database.clone())
        .delivery_outbox()
        .enqueue(cloacina::models::delivery_outbox::NewDeliveryOutbox {
            recipient: recipient.clone(),
            kind: cloacina_fleet_protocol::WORK_PACKET_KIND.to_string(),
            tenant_id: Some(tenant.to_string()),
            payload: b"{}".to_vec(),
        })
        .await
        .unwrap();
    assert!(
        dal.task_execution()
            .mark_started_in_fleet_dispatch(task, runner, &dispatch_id, packet.id)
            .await
            .unwrap()
    );
    let wait = state.fleet_coordinator.register_dispatch(
        task,
        cloacina::security::ownership::DispatchTarget {
            tenant_id: Some(tenant.to_string()),
            agent_id,
            dispatch_id: Some(dispatch_id.clone()),
        },
    );
    TaskOnAgent {
        task,
        runner,
        dispatch_id,
        recipient,
        wait,
    }
}

/// The cancel packets that wait for the agent.
pub(super) async fn cancel_packets(
    state: &AppState,
    recipient: &str,
) -> Vec<cloacina_fleet_protocol::CancelPacket> {
    cloacina::dal::DAL::new(state.database.clone())
        .delivery_outbox()
        .list_open_for_recipient(recipient, 10)
        .await
        .unwrap()
        .iter()
        .filter(|row| row.kind == cloacina_fleet_protocol::CANCEL_PACKET_KIND)
        .map(|row| serde_json::from_slice(&row.payload).unwrap())
        .collect()
}
