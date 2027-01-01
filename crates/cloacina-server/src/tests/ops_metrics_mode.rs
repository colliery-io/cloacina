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

//! The ops metrics snapshot says where the server runs tasks
//! (CLOACINA-T-1566). Each test gives the state the value that the start
//! takes from the execution mode. Then it gathers one snapshot and reads the
//! JSON that a subscriber gets. These tests need Postgres, like the other
//! tests of this crate.

use super::*;

use crate::execution_mode::ExecutionMode;

/// The `server` object of the snapshot of a server in this mode, as JSON.
async fn server_of_snapshot(single_trust: bool, executor: Option<&str>) -> serde_json::Value {
    let mode = ExecutionMode::resolve(single_trust, executor).expect("a valid mode");
    let mut state = test_state().await;
    state.tasks_run_in_process = mode.tasks_run_in_process();
    let event = crate::ops_metrics::gather(&state, None, None)
        .await
        .expect("a snapshot");
    serde_json::to_value(&event).expect("the snapshot is JSON")["server"].clone()
}

/// The default: no single trust. The server runs no task in its process.
#[tokio::test]
#[serial]
async fn without_single_trust_the_snapshot_says_tasks_do_not_run_in_process() {
    let server = server_of_snapshot(false, None).await;
    assert_eq!(server["tasks_run_in_process"], false, "{server}");
    assert_eq!(server["alive"], true, "{server}");
}

/// Single trust: the in-process executor gets each task.
#[tokio::test]
#[serial]
async fn with_single_trust_the_snapshot_says_tasks_run_in_process() {
    let server = server_of_snapshot(true, None).await;
    assert_eq!(server["tasks_run_in_process"], true, "{server}");
}

/// Single trust with the fleet executor: packages load in process, but each
/// task waits for an agent.
#[tokio::test]
#[serial]
async fn with_single_trust_and_the_fleet_executor_tasks_do_not_run_in_process() {
    let server = server_of_snapshot(true, Some("fleet")).await;
    assert_eq!(server["tasks_run_in_process"], false, "{server}");
}
