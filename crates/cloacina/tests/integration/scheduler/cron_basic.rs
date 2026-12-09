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

use crate::fixtures::get_or_init_fixture;
use chrono::Utc;
use cloacina::cron_evaluator::CronEvaluator;
use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::models::schedule::{NewSchedule, NewScheduleExecution};
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use serial_test::serial;
use std::time::Duration;
use tokio::time::sleep;

#[tokio::test]
#[serial]
async fn test_cron_evaluator_basic() {
    let evaluator = CronEvaluator::new("*/5 * * * *", "UTC").unwrap(); // Every 5 minutes (no seconds)

    let now = Utc::now();
    let next = evaluator.next_execution(now).unwrap();

    // Should be in the future
    assert!(next > now);

    // Should be within the next 5 minutes
    let diff = next - now;
    assert!(diff <= chrono::Duration::try_minutes(5).unwrap());
}

#[tokio::test]
#[serial]
async fn test_cron_schedule_creation() {
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    // A clean database: one workflow has one anonymous schedule per
    // expression and timezone (CLOACINA-T-1042), so a row left by an
    // earlier run would refuse this create.
    fixture.reset_database().await;
    fixture.initialize().await;
    let dal = fixture.get_dal();

    let schedule = NewSchedule::cron(
        "test-workflow",
        "0 0 * * *",
        cloacina::database::UniversalTimestamp(Utc::now()),
    );

    let created_schedule = dal.schedule().create(schedule).await.unwrap();
    assert!(!created_schedule.id.to_string().is_empty());
}

#[tokio::test]
#[serial]
async fn test_default_runner_cron_integration() {
    // Get test fixture and initialize it
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());

    // Reset the database to ensure a clean state
    fixture.reset_database().await;
    fixture.initialize().await;

    // Use the same database URL as the fixture
    let database_url = fixture.get_database_url();

    // Create a runner with cron enabled
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(true)
        .build()
        .unwrap();
    let runner = DefaultRunner::with_config(&database_url, config)
        .await
        .unwrap();

    // Register a cron workflow that won't be due immediately
    runner
        .register_cron_workflow(
            "test-workflow",
            "0 * * * *", // Run at the start of every hour
            "UTC",
        )
        .await
        .expect("Failed to register cron workflow");

    // Let the cron scheduler initialize
    sleep(Duration::from_millis(100)).await;

    // Test the new cron management methods
    let stats = runner
        .get_cron_execution_stats(Utc::now() - chrono::Duration::try_hours(1).unwrap())
        .await
        .unwrap();
    assert_eq!(stats.total_executions, 0); // No executions yet

    // Ensure proper cleanup by explicitly shutting down
    runner.shutdown().await.unwrap();
}

#[tokio::test]
#[serial]
async fn test_cron_scheduler_startup_shutdown() {
    // Get test fixture to determine database URL
    let fixture = get_or_init_fixture().await;
    let fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    let database_url = fixture.get_database_url();
    drop(fixture);

    // Create and start a runner with cron enabled
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(true)
        .build()
        .unwrap();
    let runner = DefaultRunner::with_config(&database_url, config)
        .await
        .unwrap();

    // Let it run briefly (the runner starts background services automatically)
    sleep(Duration::from_millis(100)).await;

    // Shutdown gracefully
    runner.shutdown().await.unwrap();
}

#[tokio::test]
#[serial]
async fn test_cron_missed_executions_catchup_count() {
    // Verify that executions_between correctly calculates missed executions
    // This tests the catchup logic used by the scheduler
    let evaluator = CronEvaluator::new("*/5 * * * *", "UTC").unwrap(); // Every 5 minutes

    let start = chrono::Utc::now() - chrono::Duration::try_hours(1).unwrap();
    let end = chrono::Utc::now();

    let missed = evaluator.executions_between(start, end, 100).unwrap();
    // 1 hour / 5 minutes = 12 executions (approximately, depending on alignment)
    assert!(
        missed.len() >= 11 && missed.len() <= 13,
        "Expected ~12 missed executions in 1 hour, got {}",
        missed.len()
    );
}

#[tokio::test]
#[serial]
async fn test_cron_catchup_respects_max_limit() {
    let evaluator = CronEvaluator::new("* * * * *", "UTC").unwrap(); // Every minute

    let start = chrono::Utc::now() - chrono::Duration::try_hours(24).unwrap();
    let end = chrono::Utc::now();

    // Should cap at 10 even though there are 1440 missed
    let missed = evaluator.executions_between(start, end, 10).unwrap();
    assert_eq!(missed.len(), 10);
}

#[tokio::test]
#[serial]
async fn test_cron_schedule_with_recovery_config() {
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    fixture.reset_database().await;
    fixture.initialize().await;

    let database_url = fixture.get_database_url();

    // Create runner with cron + recovery enabled
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(true)
        .cron_recovery_interval(Duration::from_secs(60))
        .cron_max_catchup_executions(5)
        .build()
        .unwrap();

    let runner = DefaultRunner::with_config(&database_url, config)
        .await
        .unwrap();

    // Register a cron workflow
    runner
        .register_cron_workflow("recovery-test-wf", "0 * * * *", "UTC")
        .await
        .expect("Failed to register cron workflow");

    sleep(Duration::from_millis(100)).await;

    // Verify schedule was created
    let stats = runner
        .get_cron_execution_stats(chrono::Utc::now() - chrono::Duration::try_hours(1).unwrap())
        .await
        .unwrap();
    assert_eq!(stats.total_executions, 0);

    runner.shutdown().await.unwrap();
}

/// Regression test for CLOACINA-T-0572.
///
/// Before the fix, the cron success path created a `schedule_executions` row
/// with `started_at` populated but never called `.complete()`. The recovery
/// service therefore treated every successfully-completed cron firing as
/// "lost" and rescheduled it on every tick, producing ~37x execution
/// amplification.
///
/// This test pins the DAL contract that the cron path now relies on:
///   - A row whose `completed_at` is NULL is returned by `find_lost_executions`.
///   - After `complete()` populates `completed_at`, the same row is excluded.
#[tokio::test]
#[serial]
async fn test_completed_schedule_executions_excluded_from_lost_recovery() {
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    fixture.reset_database().await;
    fixture.initialize().await;
    let dal = fixture.get_dal();

    // Create a cron schedule that the execution row will reference.
    let schedule = dal
        .schedule()
        .create(NewSchedule::cron(
            "cloaci-t-0572-fixture",
            "*/15 * * * *",
            UniversalTimestamp(Utc::now()),
        ))
        .await
        .expect("create schedule");

    // Mimic what the cron success path does: create a started execution row
    // (started_at is set automatically; completed_at is NULL).
    let execution = dal
        .schedule_execution()
        .create(NewScheduleExecution {
            schedule_id: schedule.id,
            workflow_execution_id: None,
            scheduled_time: Some(UniversalTimestamp(Utc::now())),
            claimed_at: Some(UniversalTimestamp(Utc::now())),
            context_hash: None,
        })
        .await
        .expect("create schedule_execution");

    // Use a negative threshold so the cutoff lies in the future and any row
    // whose started_at < cutoff is returned, regardless of how recently it
    // was created. This isolates the test from wall-clock timing.
    let lost_before_complete = dal
        .schedule_execution()
        .find_lost_executions(-1)
        .await
        .expect("find_lost_executions before complete");
    assert!(
        lost_before_complete.iter().any(|e| e.id == execution.id),
        "row with NULL completed_at should be reported as lost (this is the \
         predicate that drove CLOACI-T-0572's infinite recovery loop)"
    );

    // The fix: cron success / failure paths now call .complete() on the audit
    // row. After this call, recovery must not pick the row up again.
    dal.schedule_execution()
        .complete(execution.id, Utc::now())
        .await
        .expect("complete schedule_execution");

    let after = dal
        .schedule_execution()
        .get_by_id(execution.id)
        .await
        .expect("re-read schedule_execution");
    assert!(
        after.completed_at.is_some(),
        "complete() must populate completed_at"
    );

    let lost_after_complete = dal
        .schedule_execution()
        .find_lost_executions(-1)
        .await
        .expect("find_lost_executions after complete");
    assert!(
        lost_after_complete.iter().all(|e| e.id != execution.id),
        "completed row must be excluded from find_lost_executions, otherwise \
         cron_recovery will reschedule it on every tick"
    );
}

/// COLLIERY-I-0115: named parameterized instances — full persistence round-trip
/// through the runner API: register (params + name persisted on the schedule
/// row), look up by name, uniqueness enforced, unregister by name. The
/// fire-time delivery of the bound params is covered by the
/// `workflow_instance` merge unit tests + the cron/trigger path wiring.
#[tokio::test]
#[serial]
async fn test_workflow_instance_register_roundtrip() {
    use cloacina::workflow_instance::WorkflowInstance;
    use cloacina_api_types::InputSlot;

    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    fixture.reset_database().await;
    fixture.initialize().await;
    let database_url = fixture.get_database_url();
    drop(fixture);

    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(true)
        .build()
        .unwrap();
    let runner = DefaultRunner::with_config(&database_url, config)
        .await
        .unwrap();

    // Build a validated instance: required param supplied, default snapshotted.
    let declared = vec![
        InputSlot::required("source", serde_json::json!({"type": "string"})),
        InputSlot {
            name: "mode".into(),
            schema: serde_json::json!({"type": "string"}),
            required: false,
            default: Some(serde_json::json!("copy")),
            encrypted: false,
        },
    ];
    let instance = WorkflowInstance::builder("sync-file")
        .param("source", "/prod")
        .unwrap()
        .build(&declared)
        .unwrap();

    // Register under a human name.
    runner
        .register_cron_workflow_instance(&instance, "sync_prod", "0 * * * *", "UTC")
        .await
        .expect("instance registration");

    // Round-trip by name: params + instance_name persisted on the row.
    let row = runner
        .get_workflow_instance("sync-file", "sync_prod")
        .await
        .unwrap()
        .expect("instance row exists");
    assert_eq!(row.instance_name.as_deref(), Some("sync_prod"));
    let params: serde_json::Value = serde_json::from_str(row.params.as_deref().unwrap()).unwrap();
    assert_eq!(params["source"], serde_json::json!("/prod"));
    assert_eq!(params["mode"], serde_json::json!("copy")); // default snapshotted

    // Uniqueness: same (workflow, instance_name) again must fail.
    let dup = runner
        .register_cron_workflow_instance(&instance, "sync_prod", "0 * * * *", "UTC")
        .await;
    assert!(dup.is_err(), "duplicate instance name must be rejected");

    // A second DIFFERENT name is fine (stamp out many copies).
    runner
        .register_cron_workflow_instance(&instance, "sync_staging", "0 3 * * *", "UTC")
        .await
        .expect("second named instance");

    // Unregister by name; lookup then misses.
    assert!(
        runner
            .unregister_workflow_instance("sync-file", "sync_prod")
            .await
            .unwrap()
    );
    assert!(
        runner
            .get_workflow_instance("sync-file", "sync_prod")
            .await
            .unwrap()
            .is_none()
    );

    runner.shutdown().await.unwrap();
}

/// The one task of the workflow of `test_cron_backstop_fires_unnotified_schedule`.
struct BackstopTask;

#[async_trait::async_trait]
impl cloacina::Task for BackstopTask {
    async fn execute(
        &self,
        context: cloacina::Context<serde_json::Value>,
    ) -> Result<cloacina::Context<serde_json::Value>, cloacina::TaskError> {
        Ok(context)
    }

    fn id(&self) -> &str {
        "work"
    }

    fn dependencies(&self) -> &[cloacina::TaskNamespace] {
        &[]
    }
}

#[tokio::test]
#[serial]
async fn test_cron_backstop_fires_unnotified_schedule() {
    // CLOACINA-T-0928: a cron row written directly to the DB — no `cron_change`
    // notification, as when another replica wrote it — must still fire via the
    // `cron_poll_interval` backstop. Before the fix the backstop sleep was
    // rebuilt from zero on every loop iteration, so the 1s trigger tick always
    // won the select and the backstop could never elapse: this row would sit
    // due forever, silently.
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    fixture.reset_database().await;
    fixture.initialize().await;
    let dal = fixture.get_dal();

    // Short backstop; trigger tick stays at its 1s default so the pre-fix
    // starvation shape (tick interval < backstop) is exactly reproduced.
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(true)
        .cron_poll_interval(Duration::from_secs(2))
        .build()
        .unwrap();
    // The runner needs its OWN pool aimed at the fixture's schema. Sharing
    // `fixture.get_database()` would let `runner.shutdown()` close the
    // fixture's pool and poison every later test in this binary ("Pool has
    // been closed"); a plain URL-constructed runner would watch `public` on
    // postgres and never see the fixture-schema row.
    let runner_db = cloacina::database::Database::new_with_schema(
        &fixture.get_database_url(),
        "cloacina",
        4,
        Some(&fixture.get_schema()),
    );
    // The scheduler takes a fire only for a workflow that the runner knows
    // (CLOACINA-T-1041), so the workflow of the row is in the runtime.
    let runtime = std::sync::Arc::new(cloacina::Runtime::empty());
    let task: std::sync::Arc<dyn cloacina::Task> = std::sync::Arc::new(BackstopTask);
    let workflow = cloacina::Workflow::builder("backstop-wf")
        .add_task(task.clone())
        .expect("add task")
        .build()
        .expect("build workflow");
    runtime.register_task(
        cloacina::TaskNamespace::new(
            workflow.tenant(),
            workflow.package(),
            workflow.name(),
            "work",
        ),
        move || task.clone(),
    );
    runtime.register_workflow("backstop-wf".to_string(), move || workflow.clone());
    let runner = DefaultRunner::with_database(runner_db, config, Some(runtime))
        .await
        .unwrap();

    // Let the scheduler arm its backstop with zero cron schedules present.
    sleep(Duration::from_millis(300)).await;

    // Write the row through the DAL directly — deliberately NOT via
    // register_cron_workflow, which would notify and mask the backstop.
    let due = UniversalTimestamp(Utc::now());
    let created = dal
        .schedule()
        .create(NewSchedule::cron("backstop-wf", "0 0 * * *", due))
        .await
        .unwrap();
    let original_next_run = created.next_run_at;

    // The claim advances next_run_at, so an advanced next_run_at IS the proof
    // the cron branch ran. Backstop is 2s; allow 10s for slow CI.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut fired = false;
    while std::time::Instant::now() < deadline {
        let row = dal.schedule().get_by_id(created.id).await.unwrap();
        if row.next_run_at != original_next_run {
            fired = true;
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }
    assert!(
        fired,
        "backstop never fired: unnotified due cron row still holds its \
         original next_run_at after 10s (backstop = 2s)"
    );

    runner.shutdown().await.unwrap();
}

/// Fires of `WakeTask`, the one task of the workflows of the cron wake-up
/// tests (CLOACINA-T-1479).
static WAKE_TASK_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The one task of the workflow of the cron wake-up tests (CLOACINA-T-1479).
struct WakeTask;

#[async_trait::async_trait]
impl cloacina::Task for WakeTask {
    async fn execute(
        &self,
        context: cloacina::Context<serde_json::Value>,
    ) -> Result<cloacina::Context<serde_json::Value>, cloacina::TaskError> {
        WAKE_TASK_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(context)
    }

    fn id(&self) -> &str {
        "work"
    }

    fn dependencies(&self) -> &[cloacina::TaskNamespace] {
        &[]
    }
}

/// A runner on the fixture's schema whose cron backstop is one hour, so a
/// schedule fires within seconds only when a cron API wakes the scheduler
/// (CLOACINA-T-1479). The workflow `wake-wf` is in its runtime.
async fn runner_with_long_backstop() -> (DefaultRunner, cloacina::dal::DAL) {
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    fixture.reset_database().await;
    fixture.initialize().await;
    let dal = fixture.get_dal();

    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(true)
        .cron_poll_interval(Duration::from_secs(3600))
        .build()
        .unwrap();
    // Its own pool on the fixture's schema: see
    // `test_cron_backstop_fires_unnotified_schedule`.
    let runner_db = cloacina::database::Database::new_with_schema(
        &fixture.get_database_url(),
        "cloacina",
        4,
        Some(&fixture.get_schema()),
    );
    let runtime = std::sync::Arc::new(cloacina::Runtime::empty());
    let task: std::sync::Arc<dyn cloacina::Task> = std::sync::Arc::new(WakeTask);
    let workflow = cloacina::Workflow::builder("wake-wf")
        .add_task(task.clone())
        .expect("add task")
        .build()
        .expect("build workflow");
    runtime.register_task(
        cloacina::TaskNamespace::new(
            workflow.tenant(),
            workflow.package(),
            workflow.name(),
            "work",
        ),
        move || task.clone(),
    );
    runtime.register_workflow("wake-wf".to_string(), move || workflow.clone());
    let runner = DefaultRunner::with_database(runner_db, config, Some(runtime))
        .await
        .unwrap();

    // Let the scheduler arm its one-hour sleep with no cron schedule present.
    sleep(Duration::from_millis(300)).await;
    (runner, dal)
}

/// Waits up to `limit` for the schedule's `next_run_at` to move from
/// `original`: the claim of a fire advances it.
async fn fired_within(
    dal: &cloacina::dal::DAL,
    id: cloacina::UniversalUuid,
    original: Option<UniversalTimestamp>,
    limit: Duration,
) -> bool {
    let deadline = std::time::Instant::now() + limit;
    while std::time::Instant::now() < deadline {
        let row = dal.schedule().get_by_id(id).await.unwrap();
        if row.next_run_at != original {
            return true;
        }
        sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
#[serial]
async fn test_register_cron_workflow_instance_wakes_scheduler() {
    // CLOACINA-T-1479: a named instance due within a second fires on time
    // while the scheduler sleeps on its one-hour backstop.
    let (runner, dal) = runner_with_long_backstop().await;

    let instance = cloacina::workflow_instance::WorkflowInstance::builder("wake-wf")
        .build(&[])
        .unwrap();
    let id = runner
        .register_cron_workflow_instance(&instance, "every_second", "* * * * * *", "UTC")
        .await
        .expect("instance registration");
    let original = dal.schedule().get_by_id(id).await.unwrap().next_run_at;

    assert!(
        fired_within(&dal, id, original, Duration::from_secs(5)).await,
        "a newly registered instance did not fire within 5 s: the scheduler \
         was not woken and still sleeps on its one-hour backstop"
    );

    runner.shutdown().await.unwrap();
}

#[tokio::test]
#[serial]
async fn test_update_cron_schedule_wakes_scheduler() {
    // CLOACINA-T-1479: a schedule moved from once a year to every second
    // fires on time; the scheduler had armed its sleep on the yearly time.
    let (runner, dal) = runner_with_long_backstop().await;

    let id = runner
        .register_cron_workflow("wake-wf", "0 0 1 1 *", "UTC")
        .await
        .expect("register yearly schedule");
    // Let the scheduler re-arm on the yearly row (capped by the backstop).
    sleep(Duration::from_millis(300)).await;

    runner
        .update_cron_schedule(id, Some("* * * * * *"), None)
        .await
        .expect("update schedule");
    let original = dal.schedule().get_by_id(id).await.unwrap().next_run_at;

    assert!(
        fired_within(&dal, id, original, Duration::from_secs(5)).await,
        "an updated schedule did not fire within 5 s: the scheduler was not \
         woken and still sleeps on its one-hour backstop"
    );

    runner.shutdown().await.unwrap();
}

#[tokio::test]
#[serial]
async fn test_unregistered_cron_workflow_instance_does_not_fire() {
    // CLOACINA-T-1479: an instance unregistered before its first fire never
    // runs its workflow.
    let (runner, _dal) = runner_with_long_backstop().await;

    // Start just after a 5-second boundary, so the first fire of
    // `*/5 * * * * *` is about 5 s away and the unregister comes well before it.
    loop {
        let now = Utc::now();
        if chrono::Timelike::second(&now).is_multiple_of(5)
            && chrono::Timelike::nanosecond(&now) < 200_000_000
        {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let before = WAKE_TASK_RUNS.load(std::sync::atomic::Ordering::SeqCst);

    let instance = cloacina::workflow_instance::WorkflowInstance::builder("wake-wf")
        .build(&[])
        .unwrap();
    runner
        .register_cron_workflow_instance(&instance, "every_five", "*/5 * * * * *", "UTC")
        .await
        .expect("instance registration");
    assert!(
        runner
            .unregister_workflow_instance("wake-wf", "every_five")
            .await
            .unwrap()
    );

    // Past the first fire time, with margin.
    sleep(Duration::from_secs(8)).await;
    assert_eq!(
        WAKE_TASK_RUNS.load(std::sync::atomic::Ordering::SeqCst),
        before,
        "an unregistered instance ran its workflow"
    );

    // Control: an instance left registered does run the task, so the count
    // above is a real check.
    runner
        .register_cron_workflow_instance(&instance, "kept", "* * * * * *", "UTC")
        .await
        .expect("control instance registration");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while WAKE_TASK_RUNS.load(std::sync::atomic::Ordering::SeqCst) == before
        && std::time::Instant::now() < deadline
    {
        sleep(Duration::from_millis(100)).await;
    }
    assert!(
        WAKE_TASK_RUNS.load(std::sync::atomic::Ordering::SeqCst) > before,
        "the control instance never ran its workflow"
    );

    runner.shutdown().await.unwrap();
}
