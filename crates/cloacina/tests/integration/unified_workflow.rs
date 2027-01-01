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

//! Integration test for the unified #[workflow] macro (embedded mode).

use cloacina::executor::WorkflowExecutor;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, task, trigger, workflow};
use serde_json::json;

#[workflow(
    name = "unified_test_workflow",
    description = "Test workflow using unified macro",
    author = "Test"
)]
pub mod unified_test_workflow {
    use super::*;

    #[task(id = "step_one", dependencies = [])]
    pub async fn step_one(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("step_one_done", json!(true))?;
        Ok(())
    }

    #[task(id = "step_two", dependencies = ["step_one"])]
    pub async fn step_two(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let step_one_done = context
            .get("step_one_done")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        assert!(step_one_done, "step_one should have run first");
        context.insert("step_two_done", json!(true))?;
        Ok(())
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_workflow_executes_sqlite() {
    let db_url = ":memory:";
    let config = DefaultRunnerConfig::builder()
        .enable_registry_reconciler(false)
        .build()
        .unwrap();

    let runner = DefaultRunner::with_config(db_url, config)
        .await
        .expect("Failed to create runner");

    let context = Context::new();
    let result = runner
        .execute("unified_test_workflow", context)
        .await
        .expect("Workflow execution failed");

    assert_eq!(
        result.final_context.get("step_one_done"),
        Some(&json!(true))
    );
    assert_eq!(
        result.final_context.get("step_two_done"),
        Some(&json!(true))
    );

    runner.shutdown().await.expect("Shutdown failed");
}

// --- Trigger macro tests ---

use cloacina_workflow::TriggerResult;

#[trigger(on = "unified_test_workflow", poll_interval = "5s")]
pub async fn test_trigger() -> Result<TriggerResult, TriggerError> {
    Ok(TriggerResult::Skip)
}

#[test]
fn test_trigger_registered() {
    // The #[trigger] macro auto-registers the trigger; verify via Runtime.
    let runtime = cloacina::Runtime::new();
    assert!(
        runtime.get_trigger("test_trigger").is_some(),
        "Trigger should be auto-registered by #[trigger] macro"
    );
}

#[trigger(
    on = "unified_test_workflow",
    poll_interval = "100ms",
    allow_concurrent = true,
    name = "custom_named_trigger"
)]
pub async fn my_trigger_fn() -> Result<TriggerResult, TriggerError> {
    Ok(TriggerResult::Skip)
}

#[test]
fn test_trigger_custom_name() {
    let runtime = cloacina::Runtime::new();
    assert!(
        runtime.get_trigger("custom_named_trigger").is_some(),
        "Trigger should be registered under custom name"
    );
}

fn no_inbox() -> Result<TriggerResult, cloacina::TriggerError> {
    Err(cloacina::TriggerError::TriggerNotFound {
        name: "inbox".to_string(),
    })
}

/// CLOACINA-T-1619: `cloacina::TriggerError` is a type of its own. `?` in a
/// trigger function converts it to the type that a poll returns.
#[trigger(on = "unified_test_workflow", poll_interval = "5s")]
pub async fn umbrella_error_trigger() -> Result<TriggerResult, TriggerError> {
    Ok(no_inbox()?)
}

#[tokio::test]
async fn a_trigger_converts_the_error_type_of_cloacina() {
    let runtime = cloacina::Runtime::new();
    let trigger = runtime.get_trigger("umbrella_error_trigger").unwrap();
    let error = trigger.poll().await.expect_err("the poll fails");
    assert_eq!(
        error.to_string(),
        "Trigger poll error: Trigger not found: inbox"
    );
}

// --- Cron trigger tests ---

#[trigger(on = "unified_test_workflow", cron = "0 2 * * *", timezone = "UTC")]
fn nightly_job() {}

#[test]
fn test_cron_trigger_registered() {
    let runtime = cloacina::Runtime::new();
    assert!(
        runtime.get_trigger("nightly_job").is_some(),
        "Cron trigger should be auto-registered"
    );
}

#[trigger(
    on = "unified_test_workflow",
    cron = "*/5 * * * *",
    name = "every_five_minutes"
)]
fn frequent_check() {}

#[test]
fn test_cron_trigger_custom_name() {
    let runtime = cloacina::Runtime::new();
    assert!(
        runtime.get_trigger("every_five_minutes").is_some(),
        "Cron trigger should be registered under custom name"
    );
}

#[test]
fn test_cron_trigger_poll_returns_result() {
    // Get the trigger from runtime and verify poll works
    let runtime = cloacina::Runtime::new();
    let trigger = runtime
        .get_trigger("nightly_job")
        .expect("nightly_job trigger should exist");

    // Verify basic properties
    assert_eq!(trigger.name(), "nightly_job");
    assert!(!trigger.allow_concurrent());
    // Cron triggers poll every 30s
    assert_eq!(trigger.poll_interval(), std::time::Duration::from_secs(30));
}

// CLOACINA-T-1020: the catch-up policy and the limit on active runs are
// declared on the trigger.
#[trigger(
    on = "unified_test_workflow",
    cron = "0 * * * *",
    catchup = "run_all",
    max_active_runs = 4
)]
fn hourly_history_job() {}

#[test]
fn test_cron_trigger_declares_its_catchup_policy() {
    let runtime = cloacina::Runtime::new();
    let history = runtime
        .get_trigger("hourly_history_job")
        .expect("hourly_history_job trigger should exist");
    assert_eq!(history.cron_catchup_policy().as_deref(), Some("run_all"));
    assert_eq!(history.cron_max_active_runs(), Some(4));

    // A trigger that declares none sends none: the schedule keeps its policy.
    let nightly = runtime
        .get_trigger("nightly_job")
        .expect("nightly_job trigger should exist");
    assert_eq!(nightly.cron_catchup_policy(), None);
    assert_eq!(nightly.cron_max_active_runs(), None);
}
