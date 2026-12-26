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

//! CLOACINA-T-1308: on the embedded runner, a `#[trigger]` function gets its
//! last cursor and returns a new one. A trigger that counts its polls in the
//! cursor sees 1, 2, 3; the count is on the schedule row.

#![cfg(feature = "sqlite")]
// The `#[trigger]` output tests the `packaged` feature of the caller.
#![allow(unexpected_cfgs)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cloacina::models::schedule::NewSchedule;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, task, trigger, workflow};
use cloacina_workflow::TriggerResult;
use serde_json::{Value, json};

/// The counts the trigger made, in order.
static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Counts its polls in the cursor and never fires.
#[trigger(on = "cursor_count_wf", poll_interval = "100ms")]
pub async fn count_polls(
    cursor: Option<Value>,
) -> Result<(TriggerResult, Option<Value>), cloacina_workflow::TriggerError> {
    let n = cursor
        .as_ref()
        .and_then(|c| c["polls"].as_u64())
        .unwrap_or(0)
        + 1;
    SEEN.lock().unwrap().push(n);
    Ok((TriggerResult::Skip, Some(json!({ "polls": n }))))
}

/// The workflow of the trigger. The scheduler polls a trigger only when
/// the runtime has its workflow (CLOACINA-T-1641).
#[workflow(
    name = "cursor_count_wf",
    description = "The workflow that the trigger names"
)]
pub mod cursor_count_wf {
    use super::*;

    #[task(id = "nothing", dependencies = [])]
    pub async fn nothing(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_trigger_that_counts_its_polls_in_the_cursor_sees_1_2_3() {
    // The macro registers the trigger; `Runtime::new` reads the registrations.
    let runtime = Arc::new(cloacina::Runtime::new());
    assert!(runtime.get_trigger("count_polls").is_some());
    assert!(runtime.get_workflow("cursor_count_wf").is_some());

    let dir = tempfile::tempdir().expect("temp dir");
    let url = format!("sqlite://{}", dir.path().join("cursor.db").display());
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(true)
        .trigger_base_poll_interval(Duration::from_millis(100))
        .enable_registry_reconciler(false)
        .build()
        .expect("runner config");
    let runner = DefaultRunner::builder()
        .database_url(&url)
        .with_config(config)
        .runtime_arc(runtime)
        .build()
        .await
        .expect("runner");

    let schedule = runner
        .dal()
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            "count_polls",
            "cursor_count_wf",
            Duration::from_millis(100),
        ))
        .await
        .expect("trigger schedule");

    // Wait for three polls and for the third count on the schedule row.
    let stored = |row: cloacina::models::schedule::Schedule| {
        row.trigger_cursor_value()
            .expect("cursor")
            .and_then(|c| c["polls"].as_u64())
            .unwrap_or(0)
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last_stored = 0;
    while Instant::now() < deadline {
        let row = runner
            .dal()
            .schedule()
            .get_by_id(schedule.id)
            .await
            .expect("schedule row");
        last_stored = stored(row);
        if last_stored >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    runner.shutdown().await.expect("shutdown");

    let seen = SEEN.lock().unwrap().clone();
    assert!(seen.len() >= 3, "the trigger polled {} times", seen.len());
    assert_eq!(&seen[..3], &[1, 2, 3]);
    assert!(
        last_stored >= 3 && seen.contains(&last_stored),
        "stored {last_stored}, seen {seen:?}"
    );
}
