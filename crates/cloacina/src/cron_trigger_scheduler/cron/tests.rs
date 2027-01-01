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

//! Tests of the cron check.

use super::*;
use crate::cron_trigger_scheduler::SchedulerConfig;
use crate::database::universal_types::{UniversalBool, UniversalTimestamp, current_timestamp};
use tokio::sync::watch;

fn create_test_cron_schedule(cron_expr: &str, timezone: &str) -> Schedule {
    let now = current_timestamp();
    Schedule {
        id: UniversalUuid::new_v4(),
        schedule_type: "cron".to_string(),
        workflow_name: "test_workflow".to_string(),
        enabled: UniversalBool::new(true),
        cron_expression: Some(cron_expr.to_string()),
        timezone: Some(timezone.to_string()),
        catchup_policy: Some("skip".to_string()),
        start_date: None,
        end_date: None,
        trigger_name: None,
        poll_interval_ms: None,
        allow_concurrent: None,
        next_run_at: Some(now),
        last_run_at: None,
        last_poll_at: None,
        created_at: now,
        updated_at: now,
        paused: UniversalBool::new(false),
        paused_at: None,
        params: None,
        instance_name: None,
        max_active_runs: None,
        backfill: None,
        last_poll_error: None,
        trigger_cursor: None,
    }
}

/// CLOACINA-T-1020: a cron run gets the interval it covers, and the
/// scheduler's values replace the ones a bound param set.
#[test]
fn cron_fire_keys_carry_the_interval_and_win_over_params() {
    let schedule = create_test_cron_schedule("30 2 * * *", "America/New_York");
    let mut context = Context::new();
    crate::workflow_instance::merge_instance_params(
        &mut context,
        r#"{"interval_start": "spoofed", "interval_end": "spoofed", "source": "/a"}"#,
    )
    .unwrap();

    // The day after the spring-forward change in New York: the fire of
    // the day before was moved to 03:00 EDT (07:00 UTC).
    let scheduled_time: DateTime<Utc> = "2026-03-09T06:30:00Z".parse().unwrap();
    stamp_cron_fire_keys(&mut context, &schedule, scheduled_time).unwrap();

    let get = |key: &str| context.get(key).cloned().unwrap();
    assert_eq!(get("interval_start"), "2026-03-08T07:00:00+00:00");
    assert_eq!(get("interval_end"), "2026-03-09T06:30:00+00:00");
    assert_eq!(get("scheduled_time"), "2026-03-09T06:30:00+00:00");
    assert_eq!(get("schedule_id"), schedule.id.to_string());
    assert_eq!(get("schedule_timezone"), "America/New_York");
    assert_eq!(get("schedule_expression"), "30 2 * * *");
    assert_eq!(get("source"), "/a");
}

#[test]
fn test_is_cron_schedule_active_no_window() {
    let schedule = create_test_cron_schedule("0 * * * *", "UTC");
    let now = Utc::now();

    // No start/end date — always active
    let config = SchedulerConfig::default();
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    // We can test the method directly by building a minimal Scheduler
    // but since it requires Arc<DAL> and Arc<dyn WorkflowExecutor>,
    // we just verify the schedule model itself
    assert!(schedule.start_date.is_none());
    assert!(schedule.end_date.is_none());
    // No window constraints => active
    let active = schedule.start_date.as_ref().is_none_or(|s| now >= s.0)
        && schedule.end_date.as_ref().is_none_or(|e| now <= e.0);
    assert!(active);

    // Suppress unused variable warnings
    let _ = config;
    let _ = shutdown_rx;
}

#[test]
fn test_is_cron_schedule_active_with_start_date_future() {
    let mut schedule = create_test_cron_schedule("0 * * * *", "UTC");
    // Set start date to the future
    let future = Utc::now() + chrono::Duration::hours(1);
    schedule.start_date = Some(UniversalTimestamp(future));

    let now = Utc::now();
    let active = schedule.start_date.as_ref().is_none_or(|s| now >= s.0)
        && schedule.end_date.as_ref().is_none_or(|e| now <= e.0);
    assert!(!active);
}

#[test]
fn test_is_cron_schedule_active_with_end_date_past() {
    let mut schedule = create_test_cron_schedule("0 * * * *", "UTC");
    // Set end date to the past
    let past = Utc::now() - chrono::Duration::hours(1);
    schedule.end_date = Some(UniversalTimestamp(past));

    let now = Utc::now();
    let active = schedule.start_date.as_ref().is_none_or(|s| now >= s.0)
        && schedule.end_date.as_ref().is_none_or(|e| now <= e.0);
    assert!(!active);
}

#[test]
fn test_catchup_policy_from_schedule() {
    let schedule = create_test_cron_schedule("0 * * * *", "UTC");
    let policy_str = schedule.catchup_policy.as_deref().unwrap_or("skip");
    let policy = CatchupPolicy::from(policy_str.to_string());
    assert_eq!(policy, CatchupPolicy::Skip);
}

#[test]
fn test_catchup_policy_run_all() {
    let mut schedule = create_test_cron_schedule("0 * * * *", "UTC");
    schedule.catchup_policy = Some("run_all".to_string());
    let policy_str = schedule.catchup_policy.as_deref().unwrap_or("skip");
    let policy = CatchupPolicy::from(policy_str.to_string());
    assert_eq!(policy, CatchupPolicy::RunAll);
}

// -----------------------------------------------------------------------
// Cron schedule active window tests (expanded)
// -----------------------------------------------------------------------

#[test]
fn test_is_cron_schedule_active_both_bounds_containing_now() {
    let mut schedule = create_test_cron_schedule("0 * * * *", "UTC");
    let past = Utc::now() - chrono::Duration::hours(1);
    let future = Utc::now() + chrono::Duration::hours(1);
    schedule.start_date = Some(UniversalTimestamp(past));
    schedule.end_date = Some(UniversalTimestamp(future));

    let now = Utc::now();
    let active = schedule.start_date.as_ref().is_none_or(|s| now >= s.0)
        && schedule.end_date.as_ref().is_none_or(|e| now <= e.0);
    assert!(active);
}

#[test]
fn test_is_cron_schedule_active_both_bounds_excluding_now() {
    let mut schedule = create_test_cron_schedule("0 * * * *", "UTC");
    // Both in the future
    let future1 = Utc::now() + chrono::Duration::hours(1);
    let future2 = Utc::now() + chrono::Duration::hours(2);
    schedule.start_date = Some(UniversalTimestamp(future1));
    schedule.end_date = Some(UniversalTimestamp(future2));

    let now = Utc::now();
    let active = schedule.start_date.as_ref().is_none_or(|s| now >= s.0)
        && schedule.end_date.as_ref().is_none_or(|e| now <= e.0);
    assert!(!active);
}

// -----------------------------------------------------------------------
// Catchup policy parsing tests
// -----------------------------------------------------------------------

#[test]
fn test_catchup_policy_unknown_defaults_to_skip() {
    let policy = CatchupPolicy::from("unknown_policy".to_string());
    assert_eq!(policy, CatchupPolicy::Skip);
}

#[test]
fn test_catchup_policy_none_defaults_to_skip() {
    let schedule = create_test_cron_schedule("0 * * * *", "UTC");
    // catchup_policy is Some("skip") by default in our helper
    let policy_str = schedule.catchup_policy.as_deref().unwrap_or("skip");
    assert_eq!(policy_str, "skip");
}

#[test]
fn test_catchup_policy_missing_defaults_correctly() {
    let mut schedule = create_test_cron_schedule("0 * * * *", "UTC");
    schedule.catchup_policy = None;
    let policy_str = schedule.catchup_policy.as_deref().unwrap_or("skip");
    let policy = CatchupPolicy::from(policy_str.to_string());
    assert_eq!(policy, CatchupPolicy::Skip);
}

// -----------------------------------------------------------------------
// Cron schedule model tests
// -----------------------------------------------------------------------

#[test]
fn test_cron_schedule_helpers() {
    let schedule = create_test_cron_schedule("*/5 * * * *", "America/New_York");
    assert!(schedule.is_cron());
    assert!(!schedule.is_trigger());
    assert!(schedule.is_enabled());
    assert_eq!(schedule.cron_expression.as_deref(), Some("*/5 * * * *"));
    assert_eq!(schedule.timezone.as_deref(), Some("America/New_York"));
}

// --- Timer-driven cron sleep math (CLOACINA-T-0743) ---

#[test]
fn cron_sleep_due_soon_sleeps_until_due_not_backstop() {
    let now = Utc::now();
    let backstop = Duration::from_secs(30);
    // Next fire in 3s, well under the 30s backstop → sleep ~3s.
    let due = now + chrono::Duration::seconds(3);
    let delay = compute_cron_sleep_delay(Some(due), now, backstop);
    assert!(
        delay >= Duration::from_millis(2500) && delay <= Duration::from_secs(3),
        "expected ~3s, got {:?}",
        delay
    );
}

#[test]
fn cron_sleep_due_far_is_capped_at_backstop() {
    let now = Utc::now();
    let backstop = Duration::from_secs(30);
    // Next fire in 1 hour → capped at the 30s backstop (periodic re-check).
    let due = now + chrono::Duration::hours(1);
    assert_eq!(compute_cron_sleep_delay(Some(due), now, backstop), backstop);
}

#[test]
fn cron_sleep_due_in_past_is_zero() {
    let now = Utc::now();
    let backstop = Duration::from_secs(30);
    let due = now - chrono::Duration::seconds(5);
    assert_eq!(
        compute_cron_sleep_delay(Some(due), now, backstop),
        Duration::ZERO
    );
}

// --- Schedule lag (CLOACINA-T-1024) ---

#[test]
fn schedule_lag_is_zero_with_no_schedule_or_none_due() {
    let now = Utc::now();
    assert_eq!(schedule_lag_seconds(None, now), 0.0);
    assert_eq!(schedule_lag_seconds(Some(now), now), 0.0);
    assert_eq!(
        schedule_lag_seconds(Some(now + chrono::Duration::seconds(30)), now),
        0.0
    );
}

#[test]
fn schedule_lag_is_the_age_of_the_oldest_due_time() {
    let now = Utc::now();
    let due = now - chrono::Duration::milliseconds(90_500);
    assert_eq!(schedule_lag_seconds(Some(due), now), 90.5);
}

#[test]
fn cron_sleep_no_schedules_uses_backstop() {
    let now = Utc::now();
    let backstop = Duration::from_secs(45);
    assert_eq!(compute_cron_sleep_delay(None, now, backstop), backstop);
}

/// CLOACINA-T-1020: the cron fire path with a real runner on SQLite.
#[cfg(feature = "sqlite")]
mod cron_backlog {
    use super::super::*;
    use crate::cron_recovery::{CronRecoveryConfig, CronRecoveryService};
    use crate::cron_trigger_scheduler::SchedulerConfig;
    use crate::cron_trigger_scheduler::triggers::TriggerPoll;
    use crate::dal::DAL;
    use crate::database::universal_types::UniversalTimestamp;
    use crate::execution_planner::RunPriority;
    use crate::executor::{
        StatusCallback, WorkflowExecution, WorkflowExecutionResult, WorkflowExecutor,
        WorkflowStatus,
    };
    use crate::models::schedule::NewSchedule;
    use crate::runner::{DefaultRunner, DefaultRunnerConfig};
    use crate::runtime::Runtime;
    use crate::trigger::TriggerResult;
    use crate::{Task, TaskError, TaskNamespace, Workflow};
    use async_trait::async_trait;
    use chrono::Timelike;
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::watch;
    use uuid::Uuid;

    /// What one run saw: its fire time and its interval.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct SeenRun {
        scheduled_time: String,
        interval_start: String,
        interval_end: String,
    }

    /// A task that records the interval of its run, and then waits until
    /// the gate is open.
    struct IntervalTask {
        seen: Arc<parking_lot::Mutex<Vec<SeenRun>>>,
        gate: watch::Receiver<bool>,
    }

    #[async_trait]
    impl Task for IntervalTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            let text = |key: &str| {
                context
                    .get(key)
                    .and_then(|value| value.as_str())
                    .unwrap_or("missing")
                    .to_string()
            };
            self.seen.lock().push(SeenRun {
                scheduled_time: text("scheduled_time"),
                interval_start: text("interval_start"),
                interval_end: text("interval_end"),
            });
            let mut gate = self.gate.clone();
            while !*gate.borrow() {
                if gate.changed().await.is_err() {
                    break;
                }
            }
            Ok(context)
        }

        fn id(&self) -> &str {
            "work"
        }

        fn dependencies(&self) -> &[TaskNamespace] {
            &[]
        }
    }

    /// Registers a one-task workflow. Returns what its runs saw and the
    /// gate: send `true` to let each run, now and later, end.
    fn register_workflow(
        runtime: &Runtime,
        name: &str,
        gate_open: bool,
    ) -> (Arc<parking_lot::Mutex<Vec<SeenRun>>>, watch::Sender<bool>) {
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let (gate_tx, gate_rx) = watch::channel(gate_open);
        let task: Arc<dyn Task> = Arc::new(IntervalTask {
            seen: seen.clone(),
            gate: gate_rx,
        });
        let workflow = Workflow::builder(name)
            .add_task(task.clone())
            .expect("add task")
            .build()
            .expect("build workflow");
        let namespace = TaskNamespace::new(
            workflow.tenant(),
            workflow.package(),
            workflow.name(),
            "work",
        );
        runtime.register_task(namespace, move || task.clone());
        runtime.register_workflow(name.to_string(), move || workflow.clone());
        (seen, gate_tx)
    }

    async fn start_runner(
        runtime: &Arc<Runtime>,
        dir: &tempfile::TempDir,
        max_catchup: usize,
    ) -> DefaultRunner {
        let url = format!("sqlite://{}", dir.path().join("scheduler.db").display());
        let config = DefaultRunnerConfig::builder()
            .enable_cron_scheduling(true)
            .cron_poll_interval(Duration::from_millis(200))
            .cron_max_catchup_executions(max_catchup)
            .cron_enable_recovery(false)
            .enable_trigger_scheduling(false)
            .enable_registry_reconciler(false)
            .build()
            .expect("runner config");
        DefaultRunner::builder()
            .database_url(&url)
            .with_config(config)
            .runtime_arc(runtime.clone())
            .build()
            .await
            .expect("runner")
    }

    /// A `run_all` backlog of `missed` fire times, one a day, of a
    /// schedule whose next fire is far from any test.
    struct Backlog {
        schedule: Schedule,
        /// The cron expression of the schedule: a time of day.
        expression: String,
        /// The fire before the backlog. Fire `n` (1 to `missed`) is `n`
        /// days after it.
        last_fire: DateTime<Utc>,
    }

    impl Backlog {
        /// Fire `n` of the backlog: `n` days after `last_fire`.
        fn fire(&self, n: i64) -> DateTime<Utc> {
            self.last_fire + chrono::Duration::days(n)
        }
    }

    /// A daily `run_all` schedule that missed `missed` fires. The scheduler
    /// reads the real clock, so the test places the backlog against it. The
    /// schedule fires at a time of day 12 hours from now. Its last missed fire
    /// was 12 hours ago, and its next fire is 12 hours ahead. So no fire becomes
    /// due while a test runs, at any time of day. (CLOACINA-T-1315: an
    /// every-minute backlog that ended at the current minute got one fire more
    /// when a test crossed a minute.)
    async fn schedule_with_missed_fires(
        dal: &DAL,
        workflow: &str,
        missed: i64,
        max_active_runs: Option<i32>,
    ) -> Backlog {
        let anchor = DateTime::<Utc>::from_timestamp(
            (Utc::now() - chrono::Duration::hours(12)).timestamp() / 60 * 60,
            0,
        )
        .expect("minute");
        let expression = format!("{} {} * * *", anchor.minute(), anchor.hour());
        let last_fire = anchor - chrono::Duration::days(missed);
        // Created not due, so the scheduler leaves it until the row has
        // its backlog.
        let mut new = NewSchedule::cron(
            workflow,
            &expression,
            UniversalTimestamp(Utc::now() + chrono::Duration::hours(1)),
        );
        new.catchup_policy = Some("run_all".to_string());
        new.max_active_runs = max_active_runs;
        let created = dal.schedule().create(new).await.expect("schedule");
        dal.schedule()
            .update_schedule_times(created.id, last_fire, last_fire + chrono::Duration::days(1))
            .await
            .expect("backlog");
        Backlog {
            schedule: created,
            expression,
            last_fire,
        }
    }

    async fn wait_until<F, Fut>(timeout: Duration, mut check: F) -> bool
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = Instant::now() + timeout;
        loop {
            if check().await {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// A `run_all` schedule missed 8 fire times and one claim takes at
    /// most 3. Each of the 8 runs, oldest first, one at a time, and each
    /// run gets the interval of its fire time. Before CLOACINA-T-1020
    /// the first claim took 3 and dropped the other 5.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn run_all_backlog_beyond_the_batch_is_kept_and_runs_in_order() {
        let runtime = Arc::new(Runtime::empty());
        let (seen, _gate) = register_workflow(&runtime, "history_workflow", true);
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = start_runner(&runtime, &dir, 3).await;
        let dal = runner.dal();

        let backlog = schedule_with_missed_fires(&dal, "history_workflow", 8, None).await;
        let schedule = backlog.schedule.clone();
        runner.notify_cron_change();

        // Wait for 8 finished runs. On each look, count the active runs:
        // the open rows with no workflow execution yet, or with one that
        // has not ended. The limit of a `run_all` schedule is one. (A row
        // can stay open a moment after its run ended; it is not active.)
        let most_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let drained = wait_until(Duration::from_secs(60), || {
            let dal = dal.clone();
            let most_active = most_active.clone();
            async move {
                let rows = dal
                    .schedule_execution()
                    .list_by_schedule(schedule.id, 100, 0)
                    .await
                    .unwrap_or_default();
                let mut active = 0;
                for row in rows.iter().filter(|r| r.completed_at.is_none()) {
                    let ended = match row.workflow_execution_id {
                        None => false,
                        Some(id) => dal
                            .workflow_execution()
                            .get_by_id(id)
                            .await
                            .map(|run| {
                                matches!(run.status.as_str(), "Completed" | "Failed" | "Cancelled")
                            })
                            .unwrap_or(false),
                    };
                    if !ended {
                        active += 1;
                    }
                }
                most_active.fetch_max(active, std::sync::atomic::Ordering::SeqCst);
                rows.iter().filter(|r| r.completed_at.is_some()).count() >= 8
            }
        })
        .await;
        dal.schedule().disable(schedule.id).await.expect("disable");
        assert!(
            drained,
            "8 missed fires must all run; runs seen: {:?}",
            seen.lock()
        );
        assert_eq!(
            most_active.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one active run at a time"
        );

        // The 8 runs, in the order they ran, are the 8 missed fire times
        // in order, each with its own interval.
        let fire = |n: i64| backlog.fire(n).to_rfc3339();
        let expected: Vec<SeenRun> = (1..=8)
            .map(|n| SeenRun {
                scheduled_time: fire(n),
                interval_start: fire(n - 1),
                interval_end: fire(n),
            })
            .collect();
        let seen_runs = seen.lock().clone();
        assert_eq!(seen_runs, expected);

        // The row moved to the last fire taken, and waits for the next
        // one; nothing points back.
        let after = dal.schedule().get_by_id(schedule.id).await.expect("row");
        assert_eq!(after.last_run_at.map(|t| t.0), Some(backlog.fire(8)));
        assert_eq!(after.next_run_at.map(|t| t.0), Some(backlog.fire(9)));
        let taken = 8;

        let mut scheduled: Vec<DateTime<Utc>> = dal
            .schedule_execution()
            .list_by_schedule(schedule.id, 100, 0)
            .await
            .expect("rows")
            .into_iter()
            .filter_map(|row| row.scheduled_time.map(|t| t.0))
            .collect();
        scheduled.sort();
        scheduled.dedup();
        assert_eq!(scheduled.len() as i64, taken, "each fire time ran once");

        runner.shutdown().await.expect("shutdown");
    }

    /// A `run_all` schedule whose run does not end is at its limit of one
    /// active run. It does not fire again and stays due, with the times of the
    /// fire it took. Another schedule still fires on time, and the scheduler
    /// loop keeps sleeping between its checks. When the run ends, the scheduler
    /// takes the next fire at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn schedule_at_its_limit_stays_due_and_other_schedules_fire() {
        let runtime = Arc::new(Runtime::empty());
        let (held_seen, gate) = register_workflow(&runtime, "held_workflow", false);
        register_workflow(&runtime, "other_workflow", true);
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = start_runner(&runtime, &dir, 100).await;
        let dal = runner.dal();

        let backlog = schedule_with_missed_fires(&dal, "held_workflow", 5, None).await;
        let held = backlog.schedule.clone();
        runner.notify_cron_change();
        assert!(
            wait_until(Duration::from_secs(15), || async {
                held_seen.lock().len() == 1
            })
            .await,
            "the first missed fire did not start"
        );

        // A second schedule, due in one second, while the first is held.
        let other_due = Utc::now() + chrono::Duration::seconds(1);
        let other = dal
            .schedule()
            .create(NewSchedule::cron(
                "other_workflow",
                "* * * * *",
                UniversalTimestamp(other_due),
            ))
            .await
            .expect("other schedule");
        runner.notify_cron_change();
        let handed_off = |schedule_id: UniversalUuid| {
            let dal = dal.clone();
            async move {
                dal.schedule_execution()
                    .list_by_schedule(schedule_id, 50, 0)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|row| row.workflow_execution_id.is_some())
                    .count()
            }
        };
        assert!(
            wait_until(Duration::from_secs(5), || async {
                handed_off(other.id).await >= 1
            })
            .await,
            "a schedule at its limit must not keep another schedule from firing"
        );
        let other_row = dal
            .schedule_execution()
            .list_by_schedule(other.id, 10, 0)
            .await
            .expect("other rows")
            .remove(0);
        let late = other_row.created_at.0 - other_due;
        assert!(
            late < chrono::Duration::milliseconds(900),
            "the other schedule fired {late} after its due time"
        );

        // Three seconds on, the held schedule still has one run and its
        // row has not moved: four missed fires wait, none is lost.
        let passes_before = CRON_CHECK_PASSES.load(std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(3)).await;
        // The held schedule is due the whole time, and the loop must
        // still sleep between its checks. This runner checks 5 times a
        // second at most (its backstop is 200 ms); the count is shared
        // with the other tests of this process, so the bound is loose. A
        // loop that does not sleep makes thousands of passes.
        let passes = CRON_CHECK_PASSES.load(std::sync::atomic::Ordering::Relaxed) - passes_before;
        println!("cron checks in 3 s with a held schedule: {passes}");
        assert!(
            passes < 300,
            "{passes} cron checks in 3 seconds: the loop spins on the held schedule"
        );
        let rows = dal
            .schedule_execution()
            .list_by_schedule(held.id, 50, 0)
            .await
            .expect("held rows");
        assert_eq!(rows.len(), 1, "no second run while the first is active");
        assert_eq!(held_seen.lock().len(), 1);
        let row = dal.schedule().get_by_id(held.id).await.expect("held row");
        assert_eq!(row.last_run_at.map(|t| t.0), Some(backlog.fire(1)));
        assert_eq!(
            row.next_run_at.map(|t| t.0),
            Some(backlog.fire(2)),
            "the schedule stays due at its next missed fire"
        );

        // The run ends: the next fire is taken without waiting for a
        // poll. The gate stays open, so the rest of the backlog runs too.
        let released = Instant::now();
        gate.send(true).expect("open the gate");
        assert!(
            wait_until(Duration::from_secs(10), || async {
                handed_off(held.id).await >= 2
            })
            .await,
            "the next missed fire must be taken when the run ends"
        );
        let waited = released.elapsed();
        assert!(
            wait_until(Duration::from_secs(30), || async {
                held_seen.lock().len() >= 5
            })
            .await,
            "the rest of the backlog must run; runs seen: {:?}",
            held_seen.lock()
        );
        let seen_runs = held_seen.lock().clone();
        let seen_times: Vec<String> = seen_runs
            .iter()
            .map(|run| run.scheduled_time.clone())
            .collect();
        assert_eq!(
            seen_times,
            (1..=5)
                .map(|n| backlog.fire(n).to_rfc3339())
                .collect::<Vec<_>>()
        );
        println!("next fire taken {waited:?} after the run was released");

        let _ = dal.schedule().delete(held.id).await;
        let _ = dal.schedule().delete(other.id).await;
        runner.shutdown().await.expect("shutdown");
    }

    /// A `run_all` schedule declares `max_active_runs = 3` and missed 7 fire
    /// times. While its runs are active, it starts 3 runs and no more: the
    /// oldest 3, with the row at the third. When runs end, the rest follow.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn declared_max_active_runs_sets_how_fast_a_backlog_drains() {
        let runtime = Arc::new(Runtime::empty());
        let (seen, gate) = register_workflow(&runtime, "wide_workflow", false);
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = start_runner(&runtime, &dir, 100).await;
        let dal = runner.dal();

        let backlog = schedule_with_missed_fires(&dal, "wide_workflow", 7, Some(3)).await;
        let schedule = backlog.schedule.clone();
        runner.notify_cron_change();

        let rows = || {
            let dal = dal.clone();
            async move {
                dal.schedule_execution()
                    .list_by_schedule(schedule.id, 100, 0)
                    .await
                    .unwrap_or_default()
            }
        };
        assert!(
            wait_until(Duration::from_secs(15), || async {
                rows()
                    .await
                    .iter()
                    .filter(|row| row.workflow_execution_id.is_some())
                    .count()
                    >= 3
            })
            .await,
            "3 runs must be handed off"
        );

        // Two seconds on: still 3 runs, the 3 oldest fire times.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut taken: Vec<DateTime<Utc>> = rows()
            .await
            .into_iter()
            .filter_map(|row| row.scheduled_time.map(|t| t.0))
            .collect();
        taken.sort();
        let fire = |n: i64| backlog.fire(n);
        assert_eq!(taken, vec![fire(1), fire(2), fire(3)]);
        let row = dal.schedule().get_by_id(schedule.id).await.expect("row");
        assert_eq!(row.last_run_at.map(|t| t.0), Some(fire(3)));
        assert_eq!(row.next_run_at.map(|t| t.0), Some(fire(4)));

        // Runs end: the rest of the backlog runs.
        gate.send(true).expect("open the gate");
        assert!(
            wait_until(Duration::from_secs(30), || async { seen.lock().len() >= 7 }).await,
            "the 7 missed fires must all run; runs seen: {:?}",
            seen.lock()
        );
        let mut seen_times: Vec<String> = seen
            .lock()
            .iter()
            .map(|run| run.scheduled_time.clone())
            .collect();
        seen_times.sort();
        assert_eq!(
            seen_times,
            (1..=7).map(|n| fire(n).to_rfc3339()).collect::<Vec<_>>()
        );

        let _ = dal.schedule().delete(schedule.id).await;
        runner.shutdown().await.expect("shutdown");
    }

    /// A `skip` schedule that fires each second and declares
    /// `max_active_runs = 1` does not start a second run while the first
    /// is active. Without the limit it would hand off one run a second.
    /// When the run ends, the schedule fires again, once, for the time that
    /// the scheduler held it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn skip_schedule_with_a_limit_does_not_overlap_its_runs() {
        let runtime = Arc::new(Runtime::empty());
        let (seen, gate) = register_workflow(&runtime, "no_overlap_workflow", false);
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = start_runner(&runtime, &dir, 100).await;
        let dal = runner.dal();

        let mut new = NewSchedule::cron(
            "no_overlap_workflow",
            "* * * * * *",
            UniversalTimestamp(Utc::now()),
        );
        new.max_active_runs = Some(1);
        let schedule = dal.schedule().create(new).await.expect("schedule");
        runner.notify_cron_change();

        let row_count = || {
            let dal = dal.clone();
            async move {
                dal.schedule_execution()
                    .list_by_schedule(schedule.id, 100, 0)
                    .await
                    .unwrap_or_default()
                    .len()
            }
        };
        assert!(
            wait_until(Duration::from_secs(15), || async { seen.lock().len() == 1 }).await,
            "the first run did not start"
        );

        // Three fire times pass. One run, one row.
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(row_count().await, 1, "no run while the first is active");
        let held = dal.schedule().get_by_id(schedule.id).await.expect("row");
        assert!(
            held.next_run_at.map(|t| t.0) < Some(Utc::now()),
            "the schedule stays due while it is held"
        );

        // The run ends, the gate closes again: one more run starts, and
        // again only one.
        gate.send(true).expect("open the gate");
        assert!(
            wait_until(Duration::from_secs(10), || async { row_count().await >= 2 }).await,
            "the schedule must fire again when its run ends"
        );
        gate.send(false).expect("close the gate");
        let rows_after_release = row_count().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(
            row_count().await <= rows_after_release + 1,
            "with the gate closed again, at most one more run may start"
        );

        dal.schedule().disable(schedule.id).await.expect("disable");
        gate.send(true).expect("open the gate");
        runner.shutdown().await.expect("shutdown");
    }

    /// The database of a server that stopped: migrated, with no runner.
    /// Call [`stop`] before a runner opens the same file.
    async fn stopped_database(dir: &tempfile::TempDir) -> DAL {
        let url = format!("sqlite://{}", dir.path().join("scheduler.db").display());
        let database = crate::database::Database::new(&url, "", 1);
        database.run_migrations().await.expect("migrations");
        DAL::new(database)
    }

    /// Closes the connections of [`stopped_database`].
    async fn stop(dal: DAL) {
        dal.database().close();
        drop(dal);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    /// What a package load does for its cron trigger and its workflow, in the
    /// order of the reconciler. First it registers the schedule again (with the
    /// next fire after now, as `DalCronRegistrar` computes it). Then it puts the
    /// workflow in the runtime.
    async fn load_package(
        dal: &DAL,
        runtime: &Runtime,
        workflow: &str,
        expression: &str,
    ) -> (Arc<parking_lot::Mutex<Vec<SeenRun>>>, watch::Sender<bool>) {
        let next = CronEvaluator::new(expression, "UTC")
            .expect("evaluator")
            .next_execution(Utc::now())
            .expect("next fire");
        dal.schedule()
            .upsert_cron(NewSchedule::cron(
                workflow,
                expression,
                UniversalTimestamp(next),
            ))
            .await
            .expect("register the schedule again");
        register_workflow(runtime, workflow, true)
    }

    /// CLOACINA-T-1041. A packaged `skip` schedule missed fires while the
    /// server was down. The runner starts before the package loads. While the
    /// runner does not know the workflow, it takes no fire, and the schedule
    /// stays due. Then the package loads: the schedule registers again, the
    /// runtime knows the workflow, and one run follows for the fire time that
    /// was due. Before the fix the scheduler took the fire at start, the run
    /// could not start, and nothing ran after the load.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fire_due_at_runner_start_waits_for_the_package_and_runs_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let this_hour =
            DateTime::<Utc>::from_timestamp(Utc::now().timestamp() / 3600 * 3600, 0).expect("hour");
        let due = this_hour - chrono::Duration::hours(2);
        let last_run = this_hour - chrono::Duration::hours(3);

        // Before the restart: the schedule row of a loaded package.
        let schedule = {
            let dal = stopped_database(&dir).await;
            let created = dal
                .schedule()
                .upsert_cron(NewSchedule::cron(
                    "packaged_workflow",
                    "0 * * * *",
                    UniversalTimestamp(due),
                ))
                .await
                .expect("schedule");
            dal.schedule()
                .update_schedule_times(created.id, last_run, due)
                .await
                .expect("times");
            stop(dal).await;
            created
        };

        // The runner starts. The package is not loaded yet.
        let runtime = Arc::new(Runtime::empty());
        let runner = start_runner(&runtime, &dir, 100).await;
        let dal = runner.dal();
        tokio::time::sleep(Duration::from_millis(1500)).await;

        let rows = dal
            .schedule_execution()
            .list_by_schedule(schedule.id, 100, 0)
            .await
            .expect("rows");
        let row = dal.schedule().get_by_id(schedule.id).await.expect("row");
        assert_eq!(
            (rows.len(), row.next_run_at.map(|t| t.0)),
            (0, Some(due)),
            "no fire is taken for a workflow that is not loaded; the schedule stays due"
        );

        // The package loads.
        let (seen, _gate) = load_package(&dal, &runtime, "packaged_workflow", "0 * * * *").await;
        runner.notify_cron_change();

        assert!(
            wait_until(Duration::from_secs(15), || async {
                !seen.lock().is_empty()
            })
            .await,
            "the missed fire must run after the load"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
        let seen_runs = seen.lock().clone();
        assert_eq!(seen_runs.len(), 1, "`skip`: one run for the missed fires");
        assert_eq!(seen_runs[0].scheduled_time, due.to_rfc3339());

        let rows = dal
            .schedule_execution()
            .list_by_schedule(schedule.id, 100, 0)
            .await
            .expect("rows");
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].workflow_execution_id.is_some(),
            "the fire is linked to its run"
        );
        let row = dal.schedule().get_by_id(schedule.id).await.expect("row");
        assert!(
            row.next_run_at.map(|t| t.0) > Some(Utc::now()),
            "after the run the schedule waits for its next fire"
        );

        runner.shutdown().await.expect("shutdown");
    }

    /// CLOACINA-T-1697. The unload of a package comes between the claim of a
    /// fire and the start of its run. So the scheduler knows the workflow, and
    /// the executor does not know it any more. The schedule is due again for the
    /// same fires, and they run in order when the workflow is there. Before the
    /// fix, the claim closed the fires with no run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fires_whose_workflow_is_unloaded_before_the_start_stay_due() {
        let dir = tempfile::tempdir().expect("temp dir");
        let url = format!("sqlite://{}", dir.path().join("scheduler.db").display());
        let unloaded = Arc::new(Runtime::empty());
        let config = DefaultRunnerConfig::builder()
            .enable_cron_scheduling(false)
            .enable_trigger_scheduling(false)
            .enable_registry_reconciler(false)
            .build()
            .expect("runner config");
        let runner = DefaultRunner::builder()
            .database_url(&url)
            .with_config(config)
            .runtime_arc(unloaded.clone())
            .build()
            .await
            .expect("runner");
        let dal = runner.dal();
        let loaded = Arc::new(Runtime::empty());
        register_workflow(&loaded, "packaged_workflow", true);
        let (_stop, stopped) = watch::channel(false);
        let scheduler = Scheduler::with_defaults(
            Arc::new(dal.clone()),
            Arc::new(runner.clone()),
            stopped,
            loaded,
        );
        let backlog = schedule_with_missed_fires(&dal, "packaged_workflow", 3, Some(5)).await;
        let id = backlog.schedule.id;
        let before = dal.schedule().get_by_id(id).await.expect("row");

        scheduler
            .process_cron_schedule(&before, Utc::now())
            .await
            .expect("process");
        let after = dal.schedule().get_by_id(id).await.expect("row");
        assert_eq!(after.next_run_at.map(|t| t.0), Some(backlog.fire(1)));
        assert_eq!(after.last_run_at.map(|t| t.0), Some(backlog.last_fire));
        let rows = dal.schedule_execution().list_by_schedule(id, 10, 0).await;
        assert_eq!(rows.expect("rows").len(), 0, "no claim stays");
        assert!(scheduler.cron_held.lock().contains(&id), "looked at later");

        let (seen, _gate) = register_workflow(&unloaded, "packaged_workflow", true);
        scheduler
            .process_cron_schedule(&after, Utc::now())
            .await
            .expect("process");
        assert!(
            wait_until(Duration::from_secs(15), || async { seen.lock().len() == 3 }).await,
            "each fire has its run"
        );
        let mut fires: Vec<String> = seen
            .lock()
            .iter()
            .map(|run| run.scheduled_time.clone())
            .collect();
        fires.sort();
        let expected: Vec<String> = (1..=3).map(|n| backlog.fire(n).to_rfc3339()).collect();
        assert_eq!(fires, expected);
        runner.shutdown().await.expect("shutdown");
    }

    /// What goes wrong between the claim of a fire and the link to its run.
    enum Fault {
        /// The process stops before the start of the run.
        StopBeforeStart,
        /// The process stops after the start of the run, before the link.
        StopAfterStart,
        /// The server unloads the package, and the scheduler of another
        /// replica takes the fires that are due then.
        Unloaded {
            schedule: UniversalUuid,
            other: Box<Scheduler>,
        },
        /// The database gives no connection.
        Refused,
        /// A pause of the schedule comes just before the start of the run.
        Paused(UniversalUuid),
    }

    /// The executor of a scheduler that has a [`Fault`]. Each other call goes to the
    /// runner.
    struct FaultyExecutor {
        runner: DefaultRunner,
        fault: Fault,
        /// The scheduler got to the fault.
        reached: tokio::sync::Notify,
    }

    impl FaultyExecutor {
        fn new(runner: &DefaultRunner, fault: Fault) -> Arc<Self> {
            Arc::new(Self {
                runner: runner.clone(),
                fault,
                reached: tokio::sync::Notify::new(),
            })
        }

        async fn stop(&self) -> ! {
            self.reached.notify_one();
            std::future::pending().await
        }
    }

    #[async_trait]
    impl WorkflowExecutor for FaultyExecutor {
        async fn execute_async_as(
            &self,
            run_id: Uuid,
            workflow_name: &str,
            context: Context<serde_json::Value>,
            priority: RunPriority,
            cursor: Option<crate::trigger::CursorSave>,
        ) -> Result<WorkflowExecution, WorkflowExecutionError> {
            match &self.fault {
                Fault::StopBeforeStart => self.stop().await,
                Fault::StopAfterStart => {
                    self.runner
                        .execute_async_as(run_id, workflow_name, context, priority, cursor)
                        .await?;
                    self.stop().await
                }
                Fault::Unloaded { schedule, other } => {
                    let row = other.dal.schedule().get_by_id(*schedule).await;
                    other
                        .process_cron_schedule(&row.expect("row"), Utc::now())
                        .await
                        .expect("pass of the other replica");
                    Err(WorkflowExecutionError::WorkflowNotFound {
                        workflow_name: workflow_name.to_string(),
                    })
                }
                Fault::Refused => Err(WorkflowExecutionError::Validation(
                    crate::error::ValidationError::ConnectionPool("no slot".to_string()),
                )),
                Fault::Paused(schedule) => {
                    let paused = self.runner.dal().schedule().pause(*schedule).await;
                    paused.expect("pause");
                    self.runner
                        .execute_async_as(run_id, workflow_name, context, priority, cursor)
                        .await
                }
            }
        }

        async fn execute_as(
            &self,
            run_id: Uuid,
            workflow_name: &str,
            context: Context<serde_json::Value>,
            priority: RunPriority,
        ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
            self.execute_async_as(run_id, workflow_name, context, priority, None)
                .await?;
            self.runner.get_execution_result(run_id).await
        }

        async fn execute(
            &self,
            workflow_name: &str,
            context: Context<serde_json::Value>,
        ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
            self.runner.execute(workflow_name, context).await
        }

        async fn execute_async(
            &self,
            workflow_name: &str,
            context: Context<serde_json::Value>,
        ) -> Result<WorkflowExecution, WorkflowExecutionError> {
            self.runner.execute_async(workflow_name, context).await
        }

        async fn get_execution_status(
            &self,
            id: Uuid,
        ) -> Result<WorkflowStatus, WorkflowExecutionError> {
            self.runner.get_execution_status(id).await
        }

        async fn get_execution_result(
            &self,
            id: Uuid,
        ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
            self.runner.get_execution_result(id).await
        }

        async fn cancel_execution(&self, id: Uuid) -> Result<(), WorkflowExecutionError> {
            self.runner.cancel_execution(id).await
        }

        async fn pause_execution(
            &self,
            id: Uuid,
            reason: Option<&str>,
        ) -> Result<(), WorkflowExecutionError> {
            self.runner.pause_execution(id, reason).await
        }

        async fn resume_execution(&self, id: Uuid) -> Result<(), WorkflowExecutionError> {
            self.runner.resume_execution(id).await
        }

        async fn execute_with_callback(
            &self,
            workflow_name: &str,
            context: Context<serde_json::Value>,
            callback: Box<dyn StatusCallback>,
        ) -> Result<WorkflowExecutionResult, WorkflowExecutionError> {
            self.runner
                .execute_with_callback(workflow_name, context, callback)
                .await
        }

        async fn list_executions(
            &self,
        ) -> Result<Vec<WorkflowExecutionResult>, WorkflowExecutionError> {
            self.runner.list_executions().await
        }

        async fn shutdown(&self) -> Result<(), WorkflowExecutionError> {
            self.runner.shutdown().await
        }
    }

    /// A runner whose own scheduler is off: the test drives the passes.
    async fn runner_with_no_scheduler(
        runtime: &Arc<Runtime>,
        dir: &tempfile::TempDir,
    ) -> DefaultRunner {
        let url = format!("sqlite://{}", dir.path().join("scheduler.db").display());
        let config = DefaultRunnerConfig::builder()
            .enable_cron_scheduling(false)
            .enable_trigger_scheduling(false)
            .enable_registry_reconciler(false)
            .build()
            .expect("runner config");
        DefaultRunner::builder()
            .database_url(&url)
            .with_config(config)
            .runtime_arc(runtime.clone())
            .build()
            .await
            .expect("runner")
    }

    /// Writes the bound params of a schedule.
    async fn set_params(dal: &DAL, id: UniversalUuid, params: &str) {
        use crate::database::schema::unified::schedules;
        use diesel::prelude::*;
        let params = params.to_string();
        let conn = dal
            .database
            .get_sqlite_connection()
            .await
            .expect("connection");
        conn.interact(move |conn| {
            diesel::update(schedules::table.find(id))
                .set(schedules::params.eq(Some(params)))
                .execute(conn)
                .expect("params");
        })
        .await
        .expect("write");
    }

    /// One pass of the cron recovery, for which each open row is old enough.
    async fn recovery_pass(dal: DAL, executor: Arc<dyn WorkflowExecutor>) {
        let (_stop, stopped) = watch::channel(false);
        CronRecoveryService::new(
            Arc::new(dal),
            executor,
            CronRecoveryConfig {
                lost_threshold_minutes: -1,
                ..CronRecoveryConfig::default()
            },
            stopped,
        )
        .check_and_recover_lost_executions()
        .await
        .expect("recovery pass");
    }

    /// Makes a fire of the poll trigger `watch` that stops at `fault`. Gives the
    /// schedule.
    async fn stopped_trigger_fire(
        runner: &DefaultRunner,
        runtime: &Arc<Runtime>,
        fault: Fault,
        result: TriggerResult,
        cursor: Option<&str>,
    ) -> Schedule {
        let dal = runner.dal();
        let row = NewSchedule::trigger("watch", "history_workflow", Duration::from_secs(60));
        let id = dal.schedule().upsert_trigger(row).await.expect("row").id;
        dal.schedule()
            .set_trigger_cursor(id, cursor.map(String::from))
            .await
            .expect("cursor");
        let schedule = dal.schedule().get_by_id(id).await.expect("row");
        let executor = FaultyExecutor::new(runner, fault);
        let (_stop, stopped) = watch::channel(false);
        let scheduler =
            Scheduler::with_defaults(Arc::new(dal), executor.clone(), stopped, runtime.clone());
        let fired = schedule.clone();
        let poll = TriggerPoll {
            result,
            cursor: None,
        };
        let fire = tokio::spawn(async move { scheduler.apply_poll(&fired, Ok(poll)).await });
        executor.reached.notified().await;
        fire.abort();
        let _ = fire.await;
        schedule
    }

    /// CLOACINA-T-1771. The process stops during the start of a run of a poll
    /// trigger. The recovery links the run that started. It does not have the
    /// context of a run that did not start. So it starts that run only for a
    /// trigger that gave no context and has no cursor. Before the fix it
    /// started a run with the context of a cron fire in each case.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_poll_fire_whose_process_stops_gets_no_run_with_a_wrong_context() {
        let rows = || {
            let mut context = Context::new();
            context
                .insert("rows", serde_json::json!([7]))
                .expect("insert");
            TriggerResult::Fire(Some(context))
        };
        let none = || TriggerResult::Fire(None);
        for (fault, result, cursor, runs) in [
            (Fault::StopAfterStart, rows(), None, 1),
            (Fault::StopAfterStart, none(), None, 1),
            (Fault::StopBeforeStart, rows(), None, 0),
            (Fault::StopBeforeStart, none(), Some("1"), 0),
            (Fault::StopBeforeStart, none(), None, 1),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let runtime = Arc::new(Runtime::empty());
            let (_seen, _gate) = register_workflow(&runtime, "history_workflow", true);
            let runner = runner_with_no_scheduler(&runtime, &dir).await;
            let dal = runner.dal();
            let schedule = stopped_trigger_fire(&runner, &runtime, fault, result, cursor).await;

            for _ in 0..3 {
                recovery_pass(dal.clone(), Arc::new(runner.clone())).await;
                assert!(
                    wait_until(Duration::from_secs(15), || async {
                        runner
                            .list_executions()
                            .await
                            .is_ok_and(|all| all.iter().all(|run| run.status.is_terminal()))
                    })
                    .await
                );
            }
            let started = runner.list_executions().await.expect("runs");
            assert_eq!(started.len(), runs);
            let fires = dal
                .schedule_execution()
                .list_by_schedule(schedule.id, 10, 0)
                .await
                .expect("rows");
            assert_eq!(fires.len(), 1);
            assert!(fires[0].completed_at.is_some(), "the fire is closed");
            assert_eq!(
                fires[0].workflow_execution_id.map(|run| run.0),
                started.first().map(|run| run.execution_id)
            );
            if let Some(run) = started.first() {
                let context = run.final_context.data();
                assert_eq!(
                    context.get("trigger_name"),
                    Some(&serde_json::json!("watch"))
                );
                assert_eq!(context.get("scheduled_time"), None);
            }
            runner.shutdown().await.expect("shutdown");
        }
    }

    /// CLOACINA-T-1765. The process stops between the claim of a fire and the
    /// link to its run. The recovery gives the fire one run: it links the run
    /// that started, or starts one when there is none. Before the fix it
    /// started a second run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_fire_whose_process_stops_before_the_link_has_one_run() {
        for fault in [Fault::StopBeforeStart, Fault::StopAfterStart] {
            let dir = tempfile::tempdir().expect("temp dir");
            let runtime = Arc::new(Runtime::empty());
            let (seen, _gate) = register_workflow(&runtime, "history_workflow", true);
            let runner = runner_with_no_scheduler(&runtime, &dir).await;
            let dal = runner.dal();
            let executor = FaultyExecutor::new(&runner, fault);
            let (_stop, stopped) = watch::channel(false);
            let scheduler = Scheduler::with_defaults(
                Arc::new(dal.clone()),
                executor.clone(),
                stopped,
                runtime.clone(),
            );
            let backlog = schedule_with_missed_fires(&dal, "history_workflow", 1, None).await;
            let id = backlog.schedule.id;
            let due = dal.schedule().get_by_id(id).await.expect("row");
            let pass =
                tokio::spawn(
                    async move { scheduler.process_cron_schedule(&due, Utc::now()).await },
                );
            executor.reached.notified().await;
            pass.abort();
            let _ = pass.await;

            // The second and the third pass find nothing left to start.
            for _ in 0..3 {
                recovery_pass(dal.clone(), Arc::new(runner.clone())).await;
                assert!(
                    wait_until(Duration::from_secs(15), || async {
                        runner
                            .list_executions()
                            .await
                            .is_ok_and(|all| all.iter().all(|run| run.status.is_terminal()))
                    })
                    .await
                );
            }
            let runs = runner.list_executions().await.expect("runs");
            assert_eq!(runs.len(), 1, "one run for the fire");
            let fires: Vec<String> = seen
                .lock()
                .iter()
                .map(|r| r.scheduled_time.clone())
                .collect();
            assert_eq!(fires, [backlog.fire(1).to_rfc3339()]);
            let rows = dal.schedule_execution().list_by_schedule(id, 10, 0).await;
            let rows = rows.expect("rows");
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0].workflow_execution_id.map(|run| run.0),
                Some(runs[0].execution_id)
            );
            assert!(rows[0].completed_at.is_some(), "the slot is free");
            runner.shutdown().await.expect("shutdown");
        }
    }

    /// CLOACINA-T-1764. The runs of a batch do not start. In one case the
    /// server unloads the package, and another replica took a later fire. In
    /// the other case the database gives no connection.
    ///
    /// The cron recovery gives each fire its one run, with the params of the
    /// schedule. It uses up no attempt before the load of the package. Before
    /// the fix the scheduler closed the fires with no run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fires_that_do_not_start_run_in_the_recovery() {
        for refused in [false, true] {
            let dir = tempfile::tempdir().expect("temp dir");
            let runtime = Arc::new(Runtime::empty());
            let (seen, _gate) = register_workflow(&runtime, "history_workflow", true);
            let runner = runner_with_no_scheduler(&runtime, &dir).await;
            let dal = runner.dal();
            let backlog = schedule_with_missed_fires(&dal, "history_workflow", 3, Some(5)).await;
            let id = backlog.schedule.id;
            set_params(&dal, id, r#"{"source": "/a", "is_recovery": "param"}"#).await;
            let (_stop, stopped) = watch::channel(false);
            let scheduler = |executor: Arc<dyn WorkflowExecutor>| {
                Scheduler::new(
                    Arc::new(dal.clone()),
                    executor,
                    SchedulerConfig {
                        max_catchup_executions: 2,
                        ..SchedulerConfig::default()
                    },
                    stopped.clone(),
                    runtime.clone(),
                    Arc::new(tokio::sync::Notify::new()),
                )
                .with_cron_recovery(true)
            };
            let other = scheduler(Arc::new(runner.clone()));
            let fault = match refused {
                true => Fault::Refused,
                false => Fault::Unloaded {
                    schedule: id,
                    other: Box::new(other.clone()),
                },
            };
            let faulty = FaultyExecutor::new(&runner, fault);
            let due = dal.schedule().get_by_id(id).await.expect("row");
            scheduler(faulty.clone())
                .process_cron_schedule(&due, Utc::now())
                .await
                .expect("pass");
            if refused {
                let due = dal.schedule().get_by_id(id).await.expect("row");
                let third = other.process_cron_schedule(&due, Utc::now()).await;
                third.expect("pass of the other replica");
            } else {
                // More passes than the recovery has attempts.
                for _ in 0..5 {
                    recovery_pass(dal.clone(), faulty.clone()).await;
                }
            }

            for _ in 0..2 {
                recovery_pass(dal.clone(), Arc::new(runner.clone())).await;
            }
            let done = wait_until(Duration::from_secs(15), || async {
                let rows = dal.schedule_execution().list_by_schedule(id, 10, 0).await;
                rows.is_ok_and(|rows| rows.iter().all(|row| row.completed_at.is_some()))
            });
            assert!(done.await, "each slot is free");
            let mut fires: Vec<String> = seen
                .lock()
                .iter()
                .map(|r| r.scheduled_time.clone())
                .collect();
            fires.sort();
            let expected: Vec<String> = (1..=3).map(|n| backlog.fire(n).to_rfc3339()).collect();
            assert_eq!(fires, expected, "refused: {refused}");

            let rows = dal.schedule_execution().list_by_schedule(id, 10, 0).await;
            let first = rows
                .expect("rows")
                .into_iter()
                .find(|row| row.scheduled_time.map(|t| t.0) == Some(backlog.fire(1)))
                .and_then(|row| row.workflow_execution_id)
                .expect("the run of the first fire");
            let result = runner.get_execution_result(first.0).await.expect("result");
            let context = result.final_context;
            assert_eq!(context.get("source"), Some(&serde_json::json!("/a")));
            assert_eq!(context.get("is_recovery"), Some(&serde_json::json!(true)));
            runner.shutdown().await.expect("shutdown");
        }
    }

    /// CLOACINA-T-1772. A pause comes after the scheduler took the fires, just
    /// before the start of the first run. No run starts in the pause, and the
    /// fires stay due. After the resume, each fire has one run. Before the fix
    /// the first run started in the pause.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pause_before_the_start_holds_the_fires_of_a_schedule() {
        use crate::models::backfill::NewBackfill;
        for backfill in [false, true] {
            let dir = tempfile::tempdir().expect("temp dir");
            let runtime = Arc::new(Runtime::empty());
            let (seen, _gate) = register_workflow(&runtime, "history_workflow", true);
            let runner = runner_with_no_scheduler(&runtime, &dir).await;
            let dal = runner.dal();
            let id = if backfill {
                let start = DateTime::<Utc>::from_timestamp(1_704_067_200, 0).expect("time");
                let end = start + chrono::Duration::hours(2);
                let range = NewBackfill::for_range(
                    "history_workflow",
                    "0 * * * *",
                    "UTC",
                    start,
                    end,
                    Some(5),
                    None,
                );
                let row = dal.schedule().create_backfill(range.expect("range")).await;
                row.expect("backfill").id
            } else {
                let backlog =
                    schedule_with_missed_fires(&dal, "history_workflow", 3, Some(5)).await;
                backlog.schedule.id
            };
            let before = dal.schedule().get_by_id(id).await.expect("row");
            let (_stop, stopped) = watch::channel(false);
            let scheduler = |executor: Arc<dyn WorkflowExecutor>| {
                Scheduler::with_defaults(
                    Arc::new(dal.clone()),
                    executor,
                    stopped.clone(),
                    runtime.clone(),
                )
            };
            scheduler(FaultyExecutor::new(&runner, Fault::Paused(id)))
                .check_and_execute_cron_schedules()
                .await
                .expect("pass");
            let given_back = wait_until(Duration::from_secs(15), || async {
                let row = dal.schedule().get_by_id(id).await.expect("row");
                row.paused.is_true() && row.next_run_at == before.next_run_at
            });
            assert!(
                given_back.await,
                "the fires stay due (backfill: {backfill})"
            );
            assert_eq!(runner.list_executions().await.expect("runs").len(), 0);
            let rows = dal.schedule_execution().list_by_schedule(id, 10, 0).await;
            assert_eq!(rows.expect("rows").len(), 0, "no claim stays");

            dal.schedule().resume(id).await.expect("resume");
            scheduler(Arc::new(runner.clone()))
                .check_and_execute_cron_schedules()
                .await
                .expect("pass");
            assert!(
                wait_until(Duration::from_secs(15), || async { seen.lock().len() == 3 }).await,
                "each fire has its run (backfill: {backfill})"
            );
            assert_eq!(runner.list_executions().await.expect("runs").len(), 3);
            runner.shutdown().await.expect("shutdown");
        }
    }

    /// CLOACINA-T-1772. A pause comes just before the start of a run of the cron
    /// recovery. The recovery starts none in the pause, and the fire uses up no
    /// attempt. After the resume, the fire has its run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pause_before_the_start_holds_a_recovery() {
        let dir = tempfile::tempdir().expect("temp dir");
        let runtime = Arc::new(Runtime::empty());
        register_workflow(&runtime, "history_workflow", true);
        let runner = runner_with_no_scheduler(&runtime, &dir).await;
        let dal = runner.dal();
        let stop = Fault::StopBeforeStart;
        let none = TriggerResult::Fire(None);
        let id = stopped_trigger_fire(&runner, &runtime, stop, none, None)
            .await
            .id;
        let paused = FaultyExecutor::new(&runner, Fault::Paused(id));
        recovery_pass(dal.clone(), paused).await;
        assert_eq!(runner.list_executions().await.expect("runs").len(), 0);
        let rows = dal.schedule_execution().list_by_schedule(id, 10, 0).await;
        let rows = rows.expect("rows");
        assert!(rows[0].completed_at.is_none(), "the fire waits");
        assert_eq!(rows[0].recovery_attempts, 0);

        dal.schedule().resume(id).await.expect("resume");
        recovery_pass(dal.clone(), Arc::new(runner.clone())).await;
        assert_eq!(runner.list_executions().await.expect("runs").len(), 1);
        runner.shutdown().await.expect("shutdown");
    }

    /// With no cron recovery, nothing frees the slot of an open fire. So the
    /// scheduler closes a fire that did not start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_fire_that_does_not_start_is_closed_with_no_recovery() {
        let dir = tempfile::tempdir().expect("temp dir");
        let runtime = Arc::new(Runtime::empty());
        register_workflow(&runtime, "history_workflow", true);
        let runner = runner_with_no_scheduler(&runtime, &dir).await;
        let dal = runner.dal();
        let backlog = schedule_with_missed_fires(&dal, "history_workflow", 1, None).await;
        let id = backlog.schedule.id;
        let (_stop, stopped) = watch::channel(false);
        let due = dal.schedule().get_by_id(id).await.expect("row");
        Scheduler::with_defaults(
            Arc::new(dal.clone()),
            FaultyExecutor::new(&runner, Fault::Refused),
            stopped,
            runtime,
        )
        .process_cron_schedule(&due, Utc::now())
        .await
        .expect("pass");
        let rows = dal.schedule_execution().list_by_schedule(id, 10, 0).await;
        let rows = rows.expect("rows");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].completed_at.is_some());
        runner.shutdown().await.expect("shutdown");
    }

    /// CLOACINA-T-1041. The same restart with a `run_all` schedule that
    /// missed 4 fires: each of them runs after the load, oldest first,
    /// one at a time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn run_all_fires_missed_over_a_restart_run_after_the_package_loads() {
        let dir = tempfile::tempdir().expect("temp dir");
        let backlog = {
            let dal = stopped_database(&dir).await;
            let made = schedule_with_missed_fires(&dal, "packaged_history", 4, None).await;
            stop(dal).await;
            made
        };
        let schedule = backlog.schedule.clone();

        let runtime = Arc::new(Runtime::empty());
        let runner = start_runner(&runtime, &dir, 100).await;
        let dal = runner.dal();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let rows = dal
            .schedule_execution()
            .list_by_schedule(schedule.id, 100, 0)
            .await
            .expect("rows");
        assert!(rows.is_empty(), "no fire is taken before the load");

        let (seen, _gate) =
            load_package(&dal, &runtime, "packaged_history", &backlog.expression).await;
        runner.notify_cron_change();

        assert!(
            wait_until(Duration::from_secs(30), || async { seen.lock().len() >= 4 }).await,
            "each missed fire must run; runs seen: {:?}",
            seen.lock()
        );
        dal.schedule().disable(schedule.id).await.expect("disable");

        let expected: Vec<String> = (1..=4).map(|n| backlog.fire(n).to_rfc3339()).collect();
        let seen_times: Vec<String> = seen
            .lock()
            .iter()
            .map(|run| run.scheduled_time.clone())
            .collect();
        assert_eq!(seen_times, expected);

        runner.shutdown().await.expect("shutdown");
    }
}
