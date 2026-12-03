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

// Fixture for packaged tasks that run through fidius async calls
// (CLOACINA-T-1310). The test `crates/cloacina/tests/integration/
// packaged_async_tasks.rs` builds it, loads it through the task registrar and
// runs its tasks.
//
// - `nap` waits `ms` milliseconds (an await), writes a `tracing` line after
//   the wait, and, when the context names a `marker` file, writes it.
// - `slow_limited` waits 30 s under its own time limit of 1 s.
// - `block` holds its thread for `ms` milliseconds with no await.
// - `wait_then_work` defers with `handle.defer_until`, then resumes.

use std::time::Duration;

use cloacina_workflow::{Context, TaskError, task, workflow};

cloacina_workflow_plugin::package!();

fn millis(context: &Context<serde_json::Value>, default: u64) -> u64 {
    context
        .get("ms")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(default)
}

#[workflow(
    name = "async_tasks_workflow",
    description = "packaged async task fixture",
    author = "async-tasks"
)]
pub mod async_tasks_workflow {
    use super::*;

    /// Waits, then writes a line and, when asked, a marker file.
    #[task(id = "nap", retry_attempts = 0)]
    pub async fn nap(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let ms = millis(context, 400);
        tokio::time::sleep(Duration::from_millis(ms)).await;
        tracing::info!(target: "async_tasks::nap", ms, "nap line after the wait");
        if let Some(marker) = context.get("marker").and_then(|v| v.as_str()) {
            std::fs::write(marker, "the nap ended").map_err(|e| TaskError::ExecutionFailed {
                message: format!("write the marker: {e}"),
                task_id: "nap".to_string(),
                timestamp: cloacina_workflow::__private::chrono::Utc::now(),
            })?;
        }
        context.insert("napped", serde_json::json!(ms))?;
        Ok(())
    }

    /// Waits 30 s; its own time limit is 1 s.
    #[task(id = "slow_limited", retry_attempts = 0, timeout_seconds = 1)]
    pub async fn slow_limited(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        tokio::time::sleep(Duration::from_secs(30)).await;
        context.insert("slow_ended", serde_json::json!(true))?;
        Ok(())
    }

    /// Holds its thread with no await: a cancel cannot stop it.
    #[task(id = "block", retry_attempts = 0)]
    pub async fn block(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        std::thread::sleep(Duration::from_millis(millis(context, 1500)));
        context.insert("blocked", serde_json::json!(true))?;
        Ok(())
    }

    /// Releases its slot while it waits, then resumes.
    #[task(id = "wait_then_work", retry_attempts = 0)]
    pub async fn wait_then_work(
        context: &mut Context<serde_json::Value>,
        handle: &mut cloacina_workflow_plugin::TaskHandle,
    ) -> Result<(), TaskError> {
        context.insert(
            "observed_task_execution_id",
            serde_json::json!(handle.task_execution_id()),
        )?;
        let deadline = std::time::Instant::now() + Duration::from_millis(600);
        handle
            .defer_until(
                || async move { std::time::Instant::now() >= deadline },
                Duration::from_millis(100),
            )
            .await?;
        context.insert("deferred_and_resumed", serde_json::json!(true))?;
        Ok(())
    }
}
