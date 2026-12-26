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

//! CLOACINA-T-1363: a runner that has shut down holds no SQLite connection,
//! so a new runner on the same file starts at once. Before the fix, a start
//! right after a shutdown could fail with "Failed to set WAL mode: database
//! is locked".

#![cfg(feature = "sqlite")]
// The `#[trigger]` output tests the `packaged` feature of the caller.
#![allow(unexpected_cfgs)]

use std::sync::Arc;
use std::time::Duration;

use cloacina::models::schedule::NewSchedule;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, task, trigger, workflow};
use cloacina_workflow::TriggerResult;
use serde_json::{Value, json};

/// Writes its cursor on each poll, so the scheduler writes to the database
/// all the time.
#[trigger(on = "restart_wf", poll_interval = "20ms")]
pub async fn busy_poll(
    cursor: Option<Value>,
) -> Result<(TriggerResult, Option<Value>), cloacina_workflow::TriggerError> {
    let n = cursor.as_ref().and_then(|c| c["n"].as_u64()).unwrap_or(0) + 1;
    Ok((TriggerResult::Skip, Some(json!({ "n": n }))))
}

/// The workflow of the trigger. The scheduler polls a trigger only when
/// the runtime has its workflow (CLOACINA-T-1641).
#[workflow(
    name = "restart_wf",
    description = "The workflow that the trigger names"
)]
pub mod restart_wf {
    use super::*;

    #[task(id = "nothing", dependencies = [])]
    pub async fn nothing(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

async fn start(url: &str) -> DefaultRunner {
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(true)
        .trigger_base_poll_interval(Duration::from_millis(20))
        .enable_registry_reconciler(false)
        .build()
        .expect("runner config");
    DefaultRunner::builder()
        .database_url(url)
        .with_config(config)
        .runtime_arc(Arc::new(cloacina::Runtime::new()))
        .build()
        .await
        .expect("a runner starts right after the last one shut down")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runner_starts_on_the_file_of_a_runner_that_just_shut_down() {
    let dir = tempfile::tempdir().expect("temp dir");
    let url = format!("sqlite://{}", dir.path().join("restart.db").display());

    for round in 0..25 {
        let runner = start(&url).await;
        runner
            .dal()
            .schedule()
            .upsert_trigger(NewSchedule::trigger(
                "busy_poll",
                "restart_wf",
                Duration::from_millis(20),
            ))
            .await
            .expect("trigger schedule");
        // Let the trigger poll and write a few times.
        tokio::time::sleep(Duration::from_millis(100)).await;
        runner.shutdown().await.expect("shutdown");
        assert_eq!(
            runner.database().open_connections(),
            0,
            "round {round}: a connection is still open after the shutdown"
        );
        drop(runner);
        eprintln!("round {round} done");
    }
}
