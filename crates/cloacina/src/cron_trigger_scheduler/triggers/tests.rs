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

//! Tests of the trigger check.

use super::*;
use crate::database::universal_types::{UniversalBool, current_timestamp};

fn create_test_trigger_schedule(trigger_name: &str) -> Schedule {
    let now = current_timestamp();
    Schedule {
        id: UniversalUuid::new_v4(),
        schedule_type: "trigger".to_string(),
        workflow_name: "test_workflow".to_string(),
        enabled: UniversalBool::new(true),
        cron_expression: None,
        timezone: None,
        catchup_policy: None,
        start_date: None,
        end_date: None,
        trigger_name: Some(trigger_name.to_string()),
        poll_interval_ms: Some(5000),
        allow_concurrent: Some(UniversalBool::new(false)),
        next_run_at: None,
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

#[test]
fn test_trigger_schedule_helpers() {
    let schedule = create_test_trigger_schedule("file_watcher");
    assert!(schedule.is_trigger());
    assert!(!schedule.is_cron());
    assert!(schedule.is_enabled());
    assert_eq!(schedule.poll_interval(), Some(Duration::from_secs(5)));
    assert!(!schedule.allows_concurrent());
}

#[test]
fn test_trigger_schedule_trigger_name_fallback() {
    let mut schedule = create_test_trigger_schedule("file_watcher");
    // Verify the as_deref().unwrap_or("unknown") pattern
    assert_eq!(
        schedule.trigger_name.as_deref().unwrap_or("unknown"),
        "file_watcher"
    );
    schedule.trigger_name = None;
    assert_eq!(
        schedule.trigger_name.as_deref().unwrap_or("unknown"),
        "unknown"
    );
}

#[test]
fn test_trigger_schedule_no_poll_interval() {
    let mut schedule = create_test_trigger_schedule("webhook");
    schedule.poll_interval_ms = None;
    // With no poll_interval_ms, poll_interval() should return None
    assert_eq!(schedule.poll_interval(), None);
}

#[test]
fn test_trigger_schedule_allows_concurrent() {
    let mut schedule = create_test_trigger_schedule("queue_trigger");
    schedule.allow_concurrent = Some(UniversalBool::new(true));
    assert!(schedule.allows_concurrent());
}

#[test]
fn test_trigger_schedule_no_concurrent_flag_defaults_false() {
    let mut schedule = create_test_trigger_schedule("queue_trigger");
    schedule.allow_concurrent = None;
    assert!(!schedule.allows_concurrent());
}

// ─────────────────────────────────────────────────────────────────
// CLOACINA-T-0602 — CEL predicate evaluation
// ─────────────────────────────────────────────────────────────────

// -----------------------------------------------------------------------
// CLOACINA-T-1019 — a long run fired by a poll trigger must not hold the loop
// -----------------------------------------------------------------------

#[cfg(feature = "sqlite")]
mod trigger_handoff {
    use super::super::*;
    use crate::database::universal_types::UniversalTimestamp;
    use crate::runner::{DefaultRunner, DefaultRunnerConfig};
    use crate::runtime::Runtime;
    use crate::trigger::TriggerResult;
    use crate::{Task, TaskError, TaskNamespace, Workflow};
    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    /// A task that counts its starts and then holds for `hold`, or until
    /// the test releases it.
    struct HoldTask {
        hold: Duration,
        started: Arc<AtomicUsize>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl Task for HoldTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            self.started.fetch_add(1, Ordering::SeqCst);
            if !self.hold.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(self.hold) => {}
                    _ = self.release.notified() => {}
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

    /// A poll trigger that fires on every poll with the same context.
    #[derive(Debug)]
    struct AlwaysFire {
        name: String,
        polls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Trigger for AlwaysFire {
        fn name(&self) -> &str {
            &self.name
        }

        fn poll_interval(&self) -> Duration {
            Duration::from_millis(100)
        }

        fn allow_concurrent(&self) -> bool {
            false
        }

        async fn poll(&self) -> Result<TriggerResult, cloacina_workflow::TriggerError> {
            self.polls.fetch_add(1, Ordering::SeqCst);
            let mut context = Context::new();
            context
                .insert("source", serde_json::json!(self.name))
                .expect("context insert");
            Ok(TriggerResult::Fire(Some(context)))
        }
    }

    /// Registers a one-task workflow and returns the start counter and the
    /// release handle of its task.
    fn register_workflow(
        runtime: &Runtime,
        name: &str,
        hold: Duration,
    ) -> (Arc<AtomicUsize>, Arc<Notify>) {
        let started = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Notify::new());
        let task: Arc<dyn Task> = Arc::new(HoldTask {
            hold,
            started: started.clone(),
            release: release.clone(),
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
        (started, release)
    }

    fn register_trigger(runtime: &Runtime, name: &str) -> Arc<AtomicUsize> {
        let polls = Arc::new(AtomicUsize::new(0));
        let trigger: Arc<dyn Trigger> = Arc::new(AlwaysFire {
            name: name.to_string(),
            polls: polls.clone(),
        });
        runtime.register_trigger(name.to_string(), move || trigger.clone());
        polls
    }

    /// Polls `check` every 50 ms until it is true or `timeout` passes.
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
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A poll trigger fires a workflow that runs for 2 minutes. While that
    /// run is in flight, a second trigger and a cron schedule must still fire
    /// (hand their workflow off) within seconds. The slow trigger must not fire
    /// a second run for the same context. And the handoff must link each
    /// schedule execution row, and the end of its run must mark it complete.
    ///
    /// "Fire" here is the handoff, read from the schedule execution rows.
    /// The runs of the other workflows cannot start while the slow task
    /// holds: on SQLite the runner dispatches tasks one at a time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn slow_trigger_run_does_not_hold_other_triggers_or_cron() {
        let runtime = Arc::new(Runtime::empty());
        let (slow_started, slow_release) =
            register_workflow(&runtime, "slow_workflow", Duration::from_secs(120));
        let (fast_started, _) = register_workflow(&runtime, "fast_workflow", Duration::ZERO);
        register_workflow(&runtime, "cron_workflow", Duration::ZERO);
        let slow_polls = register_trigger(&runtime, "slow_trigger");
        let fast_polls = register_trigger(&runtime, "fast_trigger");

        let dir = tempfile::tempdir().expect("temp dir");
        let url = format!("sqlite://{}", dir.path().join("scheduler.db").display());
        let config = DefaultRunnerConfig::builder()
            .enable_cron_scheduling(true)
            .cron_poll_interval(Duration::from_millis(200))
            .cron_enable_recovery(false)
            .enable_trigger_scheduling(true)
            .trigger_base_poll_interval(Duration::from_millis(100))
            .enable_registry_reconciler(false)
            .build()
            .expect("runner config");
        let runner = DefaultRunner::builder()
            .database_url(&url)
            .with_config(config)
            .runtime_arc(runtime.clone())
            .build()
            .await
            .expect("runner");
        let dal = runner.dal();

        // The slow trigger fires first. Wait until its run is in flight.
        let slow_schedule = dal
            .schedule()
            .upsert_trigger(NewSchedule::trigger(
                "slow_trigger",
                "slow_workflow",
                Duration::from_millis(100),
            ))
            .await
            .expect("slow trigger schedule");
        assert!(
            wait_until(Duration::from_secs(15), || async {
                slow_started.load(Ordering::SeqCst) >= 1
            })
            .await,
            "the slow workflow did not start"
        );

        // Now add a second trigger and a cron schedule due in one second.
        let fast_schedule = dal
            .schedule()
            .upsert_trigger(NewSchedule::trigger(
                "fast_trigger",
                "fast_workflow",
                Duration::from_millis(100),
            ))
            .await
            .expect("fast trigger schedule");
        let cron_due = Utc::now() + chrono::Duration::seconds(1);
        let cron_schedule = dal
            .schedule()
            .create(NewSchedule::cron(
                "cron_workflow",
                "* * * * *",
                UniversalTimestamp(cron_due),
            ))
            .await
            .expect("cron schedule");

        let added = Instant::now();
        let linked_rows = |schedule_id: UniversalUuid| {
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
        let fired_in_time = wait_until(Duration::from_secs(6), || async {
            linked_rows(fast_schedule.id).await >= 1 && linked_rows(cron_schedule.id).await >= 1
        })
        .await;
        assert!(
            fired_in_time,
            "while the slow run was in flight, after {:?}: fast trigger polls = {}, fires = {}; \
             cron fires = {} (each must be at least 1)",
            added.elapsed(),
            fast_polls.load(Ordering::SeqCst),
            linked_rows(fast_schedule.id).await,
            linked_rows(cron_schedule.id).await,
        );

        // The slow run is still in flight: one run, one open, linked row,
        // although the trigger kept firing the same context.
        assert!(slow_polls.load(Ordering::SeqCst) >= 2, "slow trigger polls");
        assert_eq!(slow_started.load(Ordering::SeqCst), 1);
        let slow_rows = dal
            .schedule_execution()
            .list_by_schedule(slow_schedule.id, 10, 0)
            .await
            .expect("slow rows");
        assert_eq!(slow_rows.len(), 1, "dedup by context hash must hold");
        assert!(slow_rows[0].completed_at.is_none());
        let slow_execution_id = slow_rows[0]
            .workflow_execution_id
            .expect("the row is linked at handoff");
        let slow_execution = dal
            .workflow_execution()
            .get_by_id(slow_execution_id)
            .await
            .expect("slow workflow execution");
        assert!(
            !matches!(slow_execution.status.as_str(), "Completed" | "Failed"),
            "the slow run must still be in flight, got {}",
            slow_execution.status
        );

        // Let the slow run end: its row is marked complete.
        slow_release.notify_one();
        assert!(
            wait_until(Duration::from_secs(15), || async {
                dal.schedule_execution()
                    .get_by_id(slow_rows[0].id)
                    .await
                    .map(|r| r.completed_at.is_some())
                    .unwrap_or(false)
            })
            .await,
            "the slow run's row must be marked complete when the run ends"
        );

        // The fast runs can start now. A fast run ends, its row is marked
        // complete, and the same context fires again.
        assert!(
            wait_until(Duration::from_secs(15), || async {
                let rows = dal
                    .schedule_execution()
                    .list_by_schedule(fast_schedule.id, 50, 0)
                    .await
                    .unwrap_or_default();
                rows.len() >= 2 && rows.iter().any(|r| r.completed_at.is_some())
            })
            .await,
            "a finished fast run must complete its row and let the trigger fire again \
             (fast runs started = {})",
            fast_started.load(Ordering::SeqCst)
        );

        let _ = dal.schedule().delete(slow_schedule.id).await;
        let _ = dal.schedule().delete(fast_schedule.id).await;
        let _ = dal.schedule().delete(cron_schedule.id).await;
        runner.shutdown().await.expect("shutdown");
    }

    // -------------------------------------------------------------------
    // CLOACINA-T-1077 — a poll whose code runs on an agent
    // -------------------------------------------------------------------

    use crate::trigger::{DispatchedTrigger, PollDispatcher, PollRequest};

    /// A task that records the context of each run.
    struct RecordTask {
        contexts: Arc<parking_lot::Mutex<Vec<serde_json::Value>>>,
    }

    #[async_trait]
    impl Task for RecordTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            let data: serde_json::Map<String, serde_json::Value> = context
                .data()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            self.contexts.lock().push(serde_json::Value::Object(data));
            Ok(context)
        }

        fn id(&self) -> &str {
            "work"
        }

        fn dependencies(&self) -> &[TaskNamespace] {
            &[]
        }
    }

    /// What the stand-in for the agent answers.
    #[derive(Clone, Copy)]
    enum Answer {
        /// Fire with `{"file": "a.csv"}` on the first poll, skip after.
        FireOnce,
        Skip,
        /// No agent: the poll gives no answer.
        NoAgent,
        /// Hold until released, then skip.
        Hold,
    }

    /// A dispatcher that stands in for the agent fleet: it answers from
    /// `answer` and never runs trigger code.
    struct StandIn {
        answer: Answer,
        polls: AtomicUsize,
        release: Notify,
        requests: parking_lot::Mutex<Vec<PollRequest>>,
    }

    impl StandIn {
        fn new(answer: Answer) -> Arc<Self> {
            Arc::new(Self {
                answer,
                polls: AtomicUsize::new(0),
                release: Notify::new(),
                requests: parking_lot::Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl PollDispatcher for StandIn {
        async fn poll(
            &self,
            request: &PollRequest,
        ) -> Result<TriggerResult, cloacina_workflow::TriggerError> {
            let n = self.polls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().push(request.clone());
            match self.answer {
                Answer::FireOnce if n == 0 => {
                    let mut context = Context::new();
                    context
                        .insert("file", serde_json::json!("a.csv"))
                        .expect("context insert");
                    Ok(TriggerResult::Fire(Some(context)))
                }
                Answer::FireOnce | Answer::Skip => Ok(TriggerResult::Skip),
                Answer::NoAgent => Err(cloacina_workflow::TriggerError::PollError {
                    message: "no live agent of tenant \"public\" can run poll triggers".to_string(),
                }),
                Answer::Hold => {
                    self.release.notified().await;
                    Ok(TriggerResult::Skip)
                }
            }
        }

        fn wait(&self) -> Duration {
            Duration::from_secs(60)
        }
    }

    /// A runner on the SQLite file `db` with `runtime`.
    async fn runner_on(db: &std::path::Path, runtime: Arc<Runtime>) -> DefaultRunner {
        try_runner_on(db, runtime).await.expect("runner")
    }

    /// A runner on the SQLite file `db` again, after another runner on it
    /// stopped: its last connections can hold the file for a moment.
    async fn runner_on_again(db: &std::path::Path, runtime: Arc<Runtime>) -> DefaultRunner {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match try_runner_on(db, runtime.clone()).await {
                Ok(runner) => return runner,
                Err(e) if Instant::now() < deadline => {
                    debug!("runner on the same file not ready yet: {e:?}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(e) => panic!("runner: {e:?}"),
            }
        }
    }

    async fn try_runner_on(
        db: &std::path::Path,
        runtime: Arc<Runtime>,
    ) -> Result<DefaultRunner, crate::executor::WorkflowExecutionError> {
        let url = format!("sqlite://{}", db.display());
        let config = DefaultRunnerConfig::builder()
            .enable_cron_scheduling(false)
            .enable_trigger_scheduling(true)
            .trigger_base_poll_interval(Duration::from_millis(100))
            .enable_registry_reconciler(false)
            .build()
            .expect("runner config");
        DefaultRunner::builder()
            .database_url(&url)
            .with_config(config)
            .runtime_arc(runtime)
            .build()
            .await
    }

    /// A runtime with the workflow `poll_wf`, whose task records its
    /// context, and the dispatched trigger `watch_inbox` that fires it.
    fn poll_runtime(
        interval: Duration,
    ) -> (
        Arc<Runtime>,
        Arc<parking_lot::Mutex<Vec<serde_json::Value>>>,
        crate::trigger::PollDispatcherSlot,
    ) {
        let runtime = Arc::new(Runtime::empty());
        let contexts = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let task: Arc<dyn Task> = Arc::new(RecordTask {
            contexts: contexts.clone(),
        });
        let workflow = Workflow::builder("poll_wf")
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
        runtime.register_workflow("poll_wf".to_string(), move || workflow.clone());

        let slot = crate::trigger::empty_poll_dispatcher_slot();
        let trigger: Arc<dyn Trigger> = Arc::new(DispatchedTrigger::new(
            PollRequest {
                tenant_id: "public".to_string(),
                package_name: "inbox-pkg".to_string(),
                package_version: "1.0.0".to_string(),
                trigger_name: "watch_inbox".to_string(),
                workflow_name: "poll_wf".to_string(),
                poll_timeout: None,
            },
            interval,
            false,
            slot.clone(),
        ));
        runtime.register_trigger("watch_inbox".to_string(), move || trigger.clone());
        (runtime, contexts, slot)
    }

    async fn poll_schedule(runner: &DefaultRunner, interval: Duration) -> Schedule {
        runner
            .dal()
            .schedule()
            .upsert_trigger(NewSchedule::trigger("watch_inbox", "poll_wf", interval))
            .await
            .expect("poll trigger schedule")
    }

    /// A poll that the agent answers with fire starts the workflow once,
    /// with the trigger's context; the polls after it answer skip and
    /// start nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dispatched_poll_that_fires_starts_the_workflow_with_its_context() {
        let (runtime, contexts, slot) = poll_runtime(Duration::from_millis(100));
        let stand_in = StandIn::new(Answer::FireOnce);
        *slot.write().unwrap() = Some(stand_in.clone());
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = runner_on(&dir.path().join("poll.db"), runtime).await;
        let schedule = poll_schedule(&runner, Duration::from_millis(100)).await;

        assert!(
            wait_until(Duration::from_secs(15), || async {
                !contexts.lock().is_empty()
            })
            .await,
            "the workflow did not start (polls = {})",
            stand_in.polls.load(Ordering::SeqCst)
        );
        assert!(
            wait_until(Duration::from_secs(5), || async {
                stand_in.polls.load(Ordering::SeqCst) >= 4
            })
            .await
        );
        let runs = contexts.lock().clone();
        assert_eq!(runs.len(), 1, "one fire, one run: {runs:?}");
        assert_eq!(runs[0]["file"], serde_json::json!("a.csv"));
        let request = stand_in.requests.lock()[0].clone();
        assert_eq!(request.trigger_name, "watch_inbox");
        assert_eq!(request.package_name, "inbox-pkg");
        let row = runner
            .dal()
            .schedule()
            .get_by_id(schedule.id)
            .await
            .unwrap();
        assert!(row.last_poll_error.is_none());
        runner.shutdown().await.expect("shutdown");
    }

    /// A poll that answers skip starts nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dispatched_poll_that_skips_starts_nothing() {
        let (runtime, contexts, slot) = poll_runtime(Duration::from_millis(100));
        let stand_in = StandIn::new(Answer::Skip);
        *slot.write().unwrap() = Some(stand_in.clone());
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = runner_on(&dir.path().join("poll.db"), runtime).await;
        let schedule = poll_schedule(&runner, Duration::from_millis(100)).await;

        assert!(
            wait_until(Duration::from_secs(15), || async {
                stand_in.polls.load(Ordering::SeqCst) >= 3
            })
            .await
        );
        assert!(contexts.lock().is_empty());
        let rows = runner
            .dal()
            .schedule_execution()
            .list_by_schedule(schedule.id, 10, 0)
            .await
            .unwrap();
        assert!(rows.is_empty(), "a skip writes no execution row");
        runner.shutdown().await.expect("shutdown");
    }

    /// With no agent the poll does not run and nothing fires; the reason
    /// is on the schedule row. With no dispatcher at all the reason says
    /// the poll runs only on agents.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_poll_with_no_agent_starts_nothing_and_says_why() {
        let (runtime, contexts, slot) = poll_runtime(Duration::from_millis(100));
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = runner_on(&dir.path().join("poll.db"), runtime).await;
        let schedule = poll_schedule(&runner, Duration::from_millis(100)).await;
        let dal = runner.dal();
        let error_of = |id| {
            let dal = dal.clone();
            async move {
                dal.schedule()
                    .get_by_id(id)
                    .await
                    .ok()
                    .and_then(|s| s.last_poll_error)
            }
        };

        // No dispatcher set.
        assert!(
            wait_until(Duration::from_secs(15), || async {
                error_of(schedule.id).await.is_some()
            })
            .await
        );
        let reason = error_of(schedule.id).await.unwrap();
        assert!(
            reason.contains("runs only on the tenant's agents"),
            "{reason}"
        );

        // A fleet with no agent.
        let stand_in = StandIn::new(Answer::NoAgent);
        *slot.write().unwrap() = Some(stand_in.clone());
        assert!(
            wait_until(Duration::from_secs(15), || async {
                error_of(schedule.id)
                    .await
                    .is_some_and(|e| e.contains("no live agent"))
            })
            .await
        );
        assert!(contexts.lock().is_empty());
        let rows = dal
            .schedule_execution()
            .list_by_schedule(schedule.id, 10, 0)
            .await
            .unwrap();
        assert!(rows.is_empty());

        // An agent answers: the reason is cleared.
        *slot.write().unwrap() = Some(StandIn::new(Answer::Skip));
        assert!(
            wait_until(Duration::from_secs(15), || async {
                error_of(schedule.id).await.is_none()
            })
            .await
        );
        runner.shutdown().await.expect("shutdown");
    }

    /// The scheduler does not send a poll again while it is still in flight at its next interval.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_poll_in_flight_is_not_dispatched_again() {
        let (runtime, _contexts, slot) = poll_runtime(Duration::from_millis(100));
        let stand_in = StandIn::new(Answer::Hold);
        *slot.write().unwrap() = Some(stand_in.clone());
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = runner_on(&dir.path().join("poll.db"), runtime).await;
        poll_schedule(&runner, Duration::from_millis(100)).await;

        assert!(
            wait_until(Duration::from_secs(15), || async {
                stand_in.polls.load(Ordering::SeqCst) >= 1
            })
            .await
        );
        // Ten intervals pass with the poll held.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(stand_in.polls.load(Ordering::SeqCst), 1);
        stand_in.release.notify_one();
        assert!(
            wait_until(Duration::from_secs(15), || async {
                stand_in.polls.load(Ordering::SeqCst) >= 2
            })
            .await,
            "after the answer the next interval polls again"
        );
        stand_in.release.notify_waiters();
        runner.shutdown().await.expect("shutdown");
    }

    /// Two schedulers on one database (two server replicas) send one
    /// poll per interval, not one each.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_schedulers_on_one_database_dispatch_one_poll() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = dir.path().join("poll.db");
        let interval = Duration::from_secs(30);
        let stand_in = StandIn::new(Answer::Skip);
        let (runtime_a, _, slot_a) = poll_runtime(interval);
        *slot_a.write().unwrap() = Some(stand_in.clone());
        let (runtime_b, _, slot_b) = poll_runtime(interval);
        *slot_b.write().unwrap() = Some(stand_in.clone());

        let runner_a = runner_on(&db, runtime_a).await;
        let runner_b = runner_on(&db, runtime_b).await;
        poll_schedule(&runner_a, interval).await;

        assert!(
            wait_until(Duration::from_secs(15), || async {
                stand_in.polls.load(Ordering::SeqCst) >= 1
            })
            .await
        );
        // Both loops tick ten times a second; the interval is 30 s.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(stand_in.polls.load(Ordering::SeqCst), 1);
        runner_a.shutdown().await.expect("shutdown a");
        runner_b.shutdown().await.expect("shutdown b");
    }

    // -------------------------------------------------------------------
    // CLOACINA-T-1309 — the cursor rides the poll packet
    // -------------------------------------------------------------------

    /// The table the agent's trigger reads: row ids, in insert order.
    type Rows = Arc<parking_lot::Mutex<Vec<u64>>>;

    /// The trigger as it runs on the agent. It fires on the rows after the last
    /// id in its cursor, with their ids, and keeps no memory of its own.
    #[derive(Debug)]
    struct NewRows {
        rows: Rows,
    }

    #[async_trait]
    impl Trigger for NewRows {
        fn name(&self) -> &str {
            "watch_inbox"
        }
        fn poll_interval(&self) -> Duration {
            Duration::from_millis(100)
        }
        fn allow_concurrent(&self) -> bool {
            false
        }
        async fn poll(&self) -> Result<TriggerResult, cloacina_workflow::TriggerError> {
            Ok(self.poll_with_cursor(None).await?.0)
        }
        async fn poll_with_cursor(
            &self,
            cursor: Option<serde_json::Value>,
        ) -> Result<(TriggerResult, Option<serde_json::Value>), cloacina_workflow::TriggerError>
        {
            let last = cursor
                .as_ref()
                .and_then(|c| c["last_id"].as_u64())
                .unwrap_or(0);
            let new: Vec<u64> = self
                .rows
                .lock()
                .iter()
                .copied()
                .filter(|id| *id > last)
                .collect();
            let Some(max) = new.iter().max().copied() else {
                return Ok((TriggerResult::Skip, cursor));
            };
            let mut context = Context::new();
            context
                .insert("rows", serde_json::json!(new))
                .expect("context insert");
            Ok((
                TriggerResult::Fire(Some(context)),
                Some(serde_json::json!({ "last_id": max })),
            ))
        }
    }

    /// Stands in for the fleet hop. The packet and the agent's answer cross as
    /// the JSON that the server and the agent send. The agent's side runs
    /// [`NewRows`] with the packet's cursor, as the agent does.
    struct WireAgent {
        rows: Rows,
        polls: AtomicUsize,
        cursors_sent: parking_lot::Mutex<Vec<Option<serde_json::Value>>>,
    }

    impl WireAgent {
        fn new(rows: Rows) -> Arc<Self> {
            Arc::new(Self {
                rows,
                polls: AtomicUsize::new(0),
                cursors_sent: parking_lot::Mutex::new(Vec::new()),
            })
        }
    }

    fn wire_packet(
        request: &PollRequest,
        cursor: Option<serde_json::Value>,
    ) -> crate::fleet::PollWorkPacket {
        crate::fleet::PollWorkPacket {
            protocol_version: cloacina_fleet_protocol::AGENT_PROTOCOL_VERSION,
            poll_id: uuid::Uuid::new_v4().to_string(),
            trigger_name: request.trigger_name.clone(),
            workflow_name: request.workflow_name.clone(),
            package_name: request.package_name.clone(),
            artifact: cloacina_fleet_protocol::ArtifactRef {
                digest: "d".into(),
                fetch_url: "/v1/agent/artifact/d".into(),
                build_target_triple: cloacina_fleet_protocol::host_target_triple(),
            },
            timeout_seconds: 30,
            tenant_id: Some(request.tenant_id.clone()),
            language: Some("rust".into()),
            not_after_unix_ms: None,
            cursor,
        }
    }

    #[async_trait]
    impl PollDispatcher for WireAgent {
        async fn poll(
            &self,
            request: &PollRequest,
        ) -> Result<TriggerResult, cloacina_workflow::TriggerError> {
            Ok(self.poll_with_cursor(request, None).await?.0)
        }

        async fn poll_with_cursor(
            &self,
            request: &PollRequest,
            cursor: Option<serde_json::Value>,
        ) -> Result<(TriggerResult, Option<serde_json::Value>), cloacina_workflow::TriggerError>
        {
            self.polls.fetch_add(1, Ordering::SeqCst);
            self.cursors_sent.lock().push(cursor.clone());
            // Server → agent.
            let wire = serde_json::to_vec(&wire_packet(request, cursor.clone())).unwrap();
            let packet: crate::fleet::PollWorkPacket = serde_json::from_slice(&wire).unwrap();
            // On the agent.
            let trigger = NewRows {
                rows: self.rows.clone(),
            };
            let outcome = crate::fleet::poll_outcome_with_cursor(
                trigger.poll_with_cursor(packet.cursor.clone()).await,
            );
            // Agent → server.
            let wire = serde_json::to_vec(&outcome).unwrap();
            let report: cloacina_fleet_protocol::AgentOutcome =
                serde_json::from_slice(&wire).unwrap();
            crate::fleet::poll_answer_from_outcome(report, cursor).map_err(|failure| {
                cloacina_workflow::TriggerError::PollError {
                    message: failure.to_string(),
                }
            })
        }

        fn wait(&self) -> Duration {
            Duration::from_secs(60)
        }
    }

    /// For each run, the rows that it fired for, in order.
    fn fired_rows(contexts: &parking_lot::Mutex<Vec<serde_json::Value>>) -> Vec<Vec<u64>> {
        contexts
            .lock()
            .iter()
            .map(|c| serde_json::from_value(c["rows"].clone()).expect("rows"))
            .collect()
    }

    /// COLLIERY-I-0700 exit criterion. A trigger whose code runs on the agent
    /// fires once per new row. Then the server restarts. The next new row fires
    /// once, and no old row fires again. The cursor is the trigger's only
    /// memory. It goes in each packet and comes back in each answer, and the
    /// schedule row keeps it across the restart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_trigger_fires_once_per_new_row_across_a_server_restart() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = dir.path().join("restart.db");
        let interval = Duration::from_millis(100);
        let rows: Rows = Arc::default();

        // The first server.
        let (runtime, contexts, slot) = poll_runtime(interval);
        let agent = WireAgent::new(rows.clone());
        *slot.write().unwrap() = Some(agent.clone());
        let runner = runner_on(&db, runtime).await;
        poll_schedule(&runner, interval).await;

        assert!(
            wait_until(Duration::from_secs(15), || async {
                agent.polls.load(Ordering::SeqCst) >= 3
            })
            .await
        );
        assert!(contexts.lock().is_empty(), "no row, no fire");
        for id in [1, 2] {
            rows.lock().push(id);
            let want = id as usize;
            assert!(
                wait_until(Duration::from_secs(15), || async {
                    contexts.lock().len() >= want
                })
                .await,
                "row {id} did not fire"
            );
        }
        let polled = agent.polls.load(Ordering::SeqCst);
        assert!(
            wait_until(Duration::from_secs(15), || async {
                agent.polls.load(Ordering::SeqCst) >= polled + 3
            })
            .await
        );
        runner.shutdown().await.expect("shutdown the first server");
        drop(runner);
        assert_eq!(fired_rows(&contexts), vec![vec![1], vec![2]]);

        // The server restarts: a new runtime and runner on the same
        // database, and the trigger is registered again, as a server's
        // reconciler does at start.
        let (runtime, contexts, slot) = poll_runtime(interval);
        let agent = WireAgent::new(rows.clone());
        *slot.write().unwrap() = Some(agent.clone());
        let runner = runner_on_again(&db, runtime).await;
        let schedule = poll_schedule(&runner, interval).await;

        assert!(
            wait_until(Duration::from_secs(15), || async {
                agent.polls.load(Ordering::SeqCst) >= 3
            })
            .await
        );
        assert!(contexts.lock().is_empty(), "an old row fired again");
        assert_eq!(
            agent.cursors_sent.lock()[0],
            Some(serde_json::json!({"last_id": 2})),
            "the first packet after the restart carries the saved cursor"
        );
        rows.lock().push(3);
        assert!(
            wait_until(Duration::from_secs(15), || async {
                !contexts.lock().is_empty()
            })
            .await,
            "row 3 did not fire"
        );
        let polled = agent.polls.load(Ordering::SeqCst);
        assert!(
            wait_until(Duration::from_secs(15), || async {
                agent.polls.load(Ordering::SeqCst) >= polled + 3
            })
            .await
        );
        assert_eq!(fired_rows(&contexts), vec![vec![3]]);
        let row = runner
            .dal()
            .schedule()
            .get_by_id(schedule.id)
            .await
            .unwrap();
        assert_eq!(
            row.trigger_cursor_value().unwrap(),
            Some(serde_json::json!({"last_id": 3}))
        );
        runner.shutdown().await.expect("shutdown the second server");
    }

    /// The fleet's wait for an answer, as the coordinator keeps it. The agent's
    /// answer reaches a receiver. Or, with the receiver gone (the server gave
    /// up), it is an orphan and changes nothing (CLOACINA-A-0017 rule 4).
    struct LateAgent {
        orphans: Arc<AtomicUsize>,
        answer_after: Duration,
    }

    #[async_trait]
    impl PollDispatcher for LateAgent {
        async fn poll(
            &self,
            _request: &PollRequest,
        ) -> Result<TriggerResult, cloacina_workflow::TriggerError> {
            unreachable!("the scheduler polls with the cursor")
        }

        async fn poll_with_cursor(
            &self,
            _request: &PollRequest,
            _cursor: Option<serde_json::Value>,
        ) -> Result<(TriggerResult, Option<serde_json::Value>), cloacina_workflow::TriggerError>
        {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let orphans = self.orphans.clone();
            let after = self.answer_after;
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let outcome = crate::fleet::poll_outcome_with_cursor(Ok((
                    TriggerResult::Skip,
                    Some(serde_json::json!({"last_id": 99})),
                )));
                if tx.send(outcome).is_err() {
                    orphans.fetch_add(1, Ordering::SeqCst);
                }
            });
            let outcome = rx
                .await
                .map_err(|_| cloacina_workflow::TriggerError::PollError {
                    message: "the wait ended".into(),
                })?;
            crate::fleet::poll_answer_from_outcome(outcome, None).map_err(|f| {
                cloacina_workflow::TriggerError::PollError {
                    message: f.to_string(),
                }
            })
        }

        fn wait(&self) -> Duration {
            Duration::from_millis(200)
        }
    }

    /// An answer that comes after the server gave up on the poll saves no
    /// cursor. The stored one stays, and the scheduler records the poll as failed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_answer_after_the_server_gave_up_saves_no_cursor() {
        let interval = Duration::from_millis(100);
        let (runtime, contexts, slot) = poll_runtime(interval);
        let orphans = Arc::new(AtomicUsize::new(0));
        *slot.write().unwrap() = Some(Arc::new(LateAgent {
            orphans: orphans.clone(),
            answer_after: Duration::from_millis(600),
        }));
        let dir = tempfile::tempdir().expect("temp dir");
        let runner = runner_on(&dir.path().join("late.db"), runtime).await;
        let schedule = poll_schedule(&runner, interval).await;
        let dal = runner.dal();
        dal.schedule()
            .set_trigger_cursor(schedule.id, Some(r#"{"last_id":1}"#.to_string()))
            .await
            .expect("first cursor");

        assert!(
            wait_until(Duration::from_secs(15), || async {
                orphans.load(Ordering::SeqCst) >= 2
            })
            .await,
            "the agent's late answers did not come"
        );
        let row = dal.schedule().get_by_id(schedule.id).await.unwrap();
        assert_eq!(
            row.trigger_cursor_value().unwrap(),
            Some(serde_json::json!({"last_id": 1}))
        );
        assert!(
            row.last_poll_error
                .as_deref()
                .is_some_and(|e| e.contains("timed out")),
            "{:?}",
            row.last_poll_error
        );
        assert!(contexts.lock().is_empty());
        runner.shutdown().await.expect("shutdown");
    }
}

// -----------------------------------------------------------------------
// CLOACINA-T-1307 — the trigger cursor on the schedule row
// -----------------------------------------------------------------------

#[cfg(feature = "sqlite")]
mod trigger_cursor {
    use super::super::*;
    use crate::runner::{DefaultRunner, DefaultRunnerConfig};
    use crate::runtime::Runtime;
    use crate::trigger::TRIGGER_CURSOR_MAX_BYTES;
    use crate::{Task, TaskError, TaskNamespace, Workflow};
    use async_trait::async_trait;
    use diesel::RunQueryDsl;
    use std::sync::Arc;
    use tokio::sync::watch;

    struct Noop;

    #[async_trait]
    impl Task for Noop {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            Ok(context)
        }

        fn id(&self) -> &str {
            "work"
        }

        fn dependencies(&self) -> &[TaskNamespace] {
            &[]
        }
    }

    /// A runner on its own SQLite file, with the workflow `cursor_wf` and no
    /// loop of its own that polls triggers. Also a scheduler that hands off to
    /// it, and the trigger row `watch_rows`, whose stored cursor is `{"n": 1}`.
    struct Harness {
        _dir: tempfile::TempDir,
        runner: DefaultRunner,
        runtime: Arc<Runtime>,
        workflow: Workflow,
        scheduler: Scheduler,
        schedule: Schedule,
        _stop: watch::Sender<bool>,
    }

    impl Harness {
        async fn new() -> Self {
            let runtime = Arc::new(Runtime::empty());
            let task: Arc<dyn Task> = Arc::new(Noop);
            let workflow = Workflow::builder("cursor_wf")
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
            let registered = workflow.clone();
            runtime.register_workflow("cursor_wf".to_string(), move || registered.clone());

            let dir = tempfile::tempdir().expect("temp dir");
            let url = format!("sqlite://{}", dir.path().join("cursor.db").display());
            let config = DefaultRunnerConfig::builder()
                .enable_cron_scheduling(false)
                .enable_trigger_scheduling(false)
                .enable_registry_reconciler(false)
                .build()
                .expect("runner config");
            let runner = DefaultRunner::builder()
                .database_url(&url)
                .with_config(config)
                .runtime_arc(runtime.clone())
                .build()
                .await
                .expect("runner");

            let dal = runner.dal();
            let schedule = dal
                .schedule()
                .upsert_trigger(NewSchedule::trigger(
                    "watch_rows",
                    "cursor_wf",
                    Duration::from_secs(60),
                ))
                .await
                .expect("trigger schedule");
            dal.schedule()
                .set_trigger_cursor(schedule.id, Some(r#"{"n":1}"#.to_string()))
                .await
                .expect("first cursor");
            let schedule = dal.schedule().get_by_id(schedule.id).await.unwrap();

            let (stop, stopped) = watch::channel(false);
            let scheduler = Scheduler::with_defaults(
                Arc::new(dal),
                Arc::new(runner.clone()),
                stopped,
                runtime.clone(),
            );
            Self {
                _dir: dir,
                runner,
                runtime,
                workflow,
                scheduler,
                schedule,
                _stop: stop,
            }
        }

        async fn row(&self) -> Schedule {
            self.runner
                .dal()
                .schedule()
                .get_by_id(self.schedule.id)
                .await
                .unwrap()
        }

        async fn cursor(&self) -> Option<serde_json::Value> {
            self.row().await.trigger_cursor_value().unwrap()
        }

        async fn runs(&self) -> usize {
            self.runner
                .dal()
                .workflow_execution()
                .list_recent(100)
                .await
                .unwrap()
                .len()
        }

        async fn apply(
            &self,
            result: TriggerResult,
            cursor: Option<serde_json::Value>,
        ) -> Result<(), TriggerError> {
            self.scheduler
                .apply_poll(&self.schedule, Ok(TriggerPoll { result, cursor }))
                .await
        }

        /// Takes the workflow out of service, as the unload of its package.
        fn unload(&self) {
            self.runtime.unregister_workflow("cursor_wf");
        }

        /// Puts the workflow in service again, as the load of a new version.
        fn load(&self) {
            let workflow = self.workflow.clone();
            self.runtime
                .register_workflow("cursor_wf".to_string(), move || workflow.clone());
        }

        /// Fires with no cursor, while the runtime has no workflow. Gives the
        /// task of the poll, after some checks of the kept fire.
        async fn fire_unloaded(&self) -> tokio::task::JoinHandle<Result<(), TriggerError>> {
            self.unload();
            let (scheduler, schedule) = (self.scheduler.clone(), self.schedule.clone());
            let poll = tokio::spawn(async move {
                let answer = TriggerPoll {
                    result: fire(),
                    cursor: None,
                };
                scheduler.apply_poll(&schedule, Ok(answer)).await
            });
            tokio::time::sleep(KEPT_FIRE_CHECK_INTERVAL * 3).await;
            assert!(!poll.is_finished(), "the fire waits for its workflow");
            assert_eq!(self.runs().await, 0);
            poll
        }

        async fn stop(self) {
            self.runner.shutdown().await.expect("shutdown");
        }
    }

    fn fire() -> TriggerResult {
        let mut context = Context::new();
        context
            .insert("rows", serde_json::json!([7, 8]))
            .expect("context insert");
        TriggerResult::Fire(Some(context))
    }

    /// CLOACINA-T-1308: the scheduler does not write again a cursor that a
    /// trigger gives back unchanged. It saves a new one, and "no cursor" clears
    /// the stored one.
    #[test]
    fn the_returned_cursor_is_saved_only_when_it_changed() {
        let a = Some(serde_json::json!({"n": 1}));
        let b = Some(serde_json::json!({"n": 2}));
        assert_eq!(cursor_change(a.clone(), a.clone()), None);
        assert_eq!(cursor_change(None, None), None);
        assert_eq!(cursor_change(a.clone(), b.clone()), b);
        assert_eq!(cursor_change(None, a.clone()), a);
        assert_eq!(cursor_change(a, None), Some(serde_json::Value::Null));
    }

    /// A fire saves the new cursor and creates the run. It also writes the
    /// time of the last run on the schedule (CLOACINA-T-1612).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fire_saves_the_cursor_with_its_run() {
        let h = Harness::new().await;
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 1})));
        assert_eq!(h.row().await.last_run_at, None);

        h.apply(fire(), Some(serde_json::json!({"n": 2})))
            .await
            .expect("fire");

        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 2})));
        assert_eq!(h.runs().await, 1);
        assert!(h.row().await.last_run_at.is_some());
        h.stop().await;
    }

    /// A skip saves the new cursor and starts nothing. A skip with no
    /// cursor keeps the stored one; JSON null clears it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_skip_saves_the_cursor() {
        let h = Harness::new().await;

        h.apply(TriggerResult::Skip, Some(serde_json::json!({"n": 3})))
            .await
            .expect("skip");
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 3})));

        h.apply(TriggerResult::Skip, None).await.expect("skip");
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 3})));

        h.apply(TriggerResult::Skip, Some(serde_json::Value::Null))
            .await
            .expect("skip");
        assert_eq!(h.cursor().await, None);
        assert_eq!(h.runs().await, 0);
        assert_eq!(h.row().await.last_run_at, None);
        h.stop().await;
    }

    /// A failed poll keeps the old cursor and says why.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_poll_keeps_the_cursor() {
        let h = Harness::new().await;
        let failed = Err(TriggerError::PollError {
            message: "the source is down".to_string(),
        });
        assert!(h.scheduler.apply_poll(&h.schedule, failed).await.is_err());

        let row = h.row().await;
        assert_eq!(
            row.trigger_cursor_value().unwrap(),
            Some(serde_json::json!({"n": 1}))
        );
        assert!(
            row.last_poll_error
                .as_deref()
                .is_some_and(|e| e.contains("the source is down"))
        );
        assert_eq!(h.runs().await, 0);
        h.stop().await;
    }

    /// A fire whose run the runner fails to create keeps the old cursor. The
    /// run insert fails inside the transaction, after the cursor update, and the
    /// rollback undoes the update too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fire_that_fails_keeps_the_cursor() {
        let h = Harness::new().await;
        let conn = h
            .runner
            .dal()
            .database()
            .get_sqlite_connection()
            .await
            .expect("connection");
        conn.interact(|conn| {
            diesel::sql_query(
                "CREATE TRIGGER refuse_task_rows BEFORE INSERT ON task_executions \
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
            )
            .execute(conn)
        })
        .await
        .expect("interact")
        .expect("create trigger");
        drop(conn);

        let err = h
            .apply(fire(), Some(serde_json::json!({"n": 2})))
            .await
            .expect_err("the fire fails");
        assert!(
            matches!(err, TriggerError::WorkflowSchedulingFailed { .. }),
            "{err:?}"
        );
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 1})));
        assert_eq!(h.runs().await, 0, "the run insert was rolled back too");
        h.stop().await;
    }

    /// CLOACINA-T-1713. A new version of the package unloads the workflow
    /// between the answer of the poll and the start of the run. The fire waits
    /// for the load and starts one run, with the context of the trigger.
    /// Before the fix, the fire started no run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fire_with_no_cursor_waits_for_an_unloaded_workflow() {
        let h = Harness::new().await;
        let poll = h.fire_unloaded().await;

        h.load();
        poll.await.expect("the poll task").expect("fire");
        let dal = h.runner.dal();
        let runs = dal.workflow_execution().list_recent(100).await.unwrap();
        assert_eq!(runs.len(), 1, "one run for one fire");
        let context = dal
            .context()
            .read::<serde_json::Value>(runs[0].context_id.expect("context"))
            .await
            .expect("the context of the run");
        assert_eq!(context.get("rows"), Some(&serde_json::json!([7, 8])));
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 1})));
        h.stop().await;
    }

    /// CLOACINA-T-1713. The new version does not have the trigger, so its
    /// schedule goes, and the kept fire goes with it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_kept_fire_ends_with_its_trigger() {
        let h = Harness::new().await;
        let poll = h.fire_unloaded().await;

        let dal = h.runner.dal();
        dal.schedule().delete(h.schedule.id).await.expect("delete");
        h.load();
        let err = poll.await.expect("the poll task").expect_err("no run");
        assert!(
            matches!(err, TriggerError::WorkflowSchedulingFailed { .. }),
            "{err:?}"
        );
        assert_eq!(h.runs().await, 0);
        h.stop().await;
    }

    /// CLOACINA-T-1713. A pause of the trigger holds a kept fire until the
    /// resume, also when the runtime has the workflow.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pause_holds_a_kept_fire() {
        let h = Harness::new().await;
        let poll = h.fire_unloaded().await;

        let dal = h.runner.dal();
        dal.schedule().pause(h.schedule.id).await.expect("pause");
        h.load();
        tokio::time::sleep(KEPT_FIRE_CHECK_INTERVAL * 3).await;
        assert_eq!(h.runs().await, 0, "no run in the pause");
        dal.schedule().resume(h.schedule.id).await.expect("resume");
        poll.await.expect("the poll task").expect("fire");
        assert_eq!(h.runs().await, 1);
        h.stop().await;
    }

    /// CLOACINA-T-1764. A pause comes between the two reads of a check of a kept
    /// fire. The runtime makes the workflow at its read, and the pause comes
    /// then. The check sees the pause, because it reads the pauses last. Before
    /// the fix it read them first, and the fire started its run in the pause.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pause_between_the_reads_of_a_check_holds_the_kept_fire() {
        let h = Harness::new().await;
        h.unload();
        let (dal, id, workflow) = (h.runner.dal(), h.schedule.id, h.workflow.clone());
        let handle = tokio::runtime::Handle::current();
        h.runtime
            .register_workflow("cursor_wf".to_string(), move || {
                tokio::task::block_in_place(|| {
                    handle.block_on(dal.schedule().pause(id)).expect("pause");
                });
                workflow.clone()
            });

        let state = h.scheduler.kept_fire(id, "watch_rows").await.expect("read");
        assert!(h.row().await.paused.is_true(), "the pause came");
        assert!(matches!(state, KeptFire::Wait));

        h.runner.dal().schedule().resume(id).await.expect("resume");
        h.load();
        let state = h.scheduler.kept_fire(id, "watch_rows").await.expect("read");
        assert!(matches!(state, KeptFire::Start(_)));
        h.stop().await;
    }

    /// CLOACINA-T-1713. A fire with a new cursor does not wait: it keeps the
    /// old cursor, so the next poll sees the same rows. Both would run them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fire_with_a_cursor_does_not_wait_for_an_unloaded_workflow() {
        let h = Harness::new().await;
        h.unload();
        h.apply(fire(), Some(serde_json::json!({"n": 2})))
            .await
            .expect_err("no workflow");
        h.load();
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 1})));

        h.apply(fire(), Some(serde_json::json!({"n": 2})))
            .await
            .expect("the next poll");
        assert_eq!(h.runs().await, 1);
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 2})));
        h.stop().await;
    }

    /// A package in service on the database of the harness: its workflow
    /// `name` subscribes to `watch_rows`. The runtime does not have the workflow.
    async fn subscriber(h: &Harness, name: &str) -> uuid::Uuid {
        use crate::registry::loader::package_loader::PackageMetadata;
        let dal = h.runner.dal();
        let metadata: PackageMetadata = serde_json::from_value(serde_json::json!({
            "package_name": name,
            "workflow_name": name,
            "version": "1",
            "description": null,
            "author": null,
            "tasks": [],
            "graph_data": null,
            "architecture": "any",
            "symbols": [],
            "workflow_triggers": ["watch_rows"],
        }))
        .expect("metadata");
        let id = dal
            .workflow_packages()
            .store_package_metadata(
                &uuid::Uuid::new_v4().to_string(),
                &metadata,
                crate::models::workflow_packages::StorageType::Database,
                None,
            )
            .await
            .expect("package row");
        let registry = registry(h);
        registry.claim_next_build().await.expect("claim");
        registry
            .mark_build_success(id, Vec::new())
            .await
            .expect("built");
        id
    }

    fn registry(
        h: &Harness,
    ) -> crate::registry::workflow_registry::WorkflowRegistryImpl<crate::dal::UnifiedRegistryStorage>
    {
        let database = h.runner.dal().database().clone();
        crate::registry::workflow_registry::WorkflowRegistryImpl::new(
            crate::dal::UnifiedRegistryStorage::new(database.clone()),
            database,
        )
        .expect("registry")
    }

    /// Puts a workflow `name` with one task into the runtime.
    fn load_subscriber(h: &Harness, name: &str) {
        let task: Arc<dyn Task> = Arc::new(Noop);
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
        h.runtime.register_task(namespace, move || task.clone());
        h.runtime
            .register_workflow(name.to_string(), move || workflow.clone());
    }

    /// The `rows` of each run of the workflow `name`, oldest first.
    async fn rows_of(h: &Harness, name: &str) -> Vec<serde_json::Value> {
        let dal = h.runner.dal();
        let mut runs = dal.workflow_execution().list_recent(100).await.unwrap();
        runs.retain(|run| run.workflow_name == name);
        runs.sort_by_key(|run| run.created_at.0);
        let mut rows = Vec::new();
        for run in runs {
            let context = dal
                .context()
                .read::<serde_json::Value>(run.context_id.expect("context"))
                .await
                .expect("the context of the run");
            rows.push(context.get("rows").cloned().expect("rows"));
        }
        rows
    }

    fn fire_with(rows: serde_json::Value) -> TriggerResult {
        let mut context = Context::new();
        context.insert("rows", rows).expect("context insert");
        TriggerResult::Fire(Some(context))
    }

    /// Waits up to 20 s for the runs of the workflow `name`.
    async fn wait_for_rows(h: &Harness, name: &str, expected: &[serde_json::Value]) {
        let end = Instant::now() + Duration::from_secs(20);
        while rows_of(h, name).await != expected {
            assert!(
                Instant::now() < end,
                "the runs of {name}: {:?}",
                rows_of(h, name).await
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits up to 20 s until no fire waits for a subscriber.
    async fn wait_for_no_kept_fire(h: &Harness) {
        let end = Instant::now() + Duration::from_secs(20);
        while h.scheduler.kept_fires.lock().len() > 0 {
            assert!(Instant::now() < end, "a fire still waits");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// CLOACINA-T-1729. The trigger fires two times, with a new cursor each
    /// time, while the runtime does not have a subscriber of another package.
    /// Its fires wait for the load, then start one run each, in order. The
    /// workflow of the trigger and the other subscriber start at once, and only
    /// one time.
    /// Before the fix, the unloaded subscriber got no run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_fires_for_an_unloaded_subscriber_wait_for_its_load() {
        let h = Harness::new().await;
        subscriber(&h, "loaded_wf").await;
        subscriber(&h, "unloaded_wf").await;
        load_subscriber(&h, "loaded_wf");

        let rows = [serde_json::json!([1]), serde_json::json!([2])];
        for (n, row) in rows.iter().enumerate() {
            h.apply(
                fire_with(row.clone()),
                Some(serde_json::json!({"n": n + 2})),
            )
            .await
            .expect("fire");
        }
        assert_eq!(rows_of(&h, "cursor_wf").await, rows);
        assert_eq!(rows_of(&h, "loaded_wf").await, rows);
        assert!(rows_of(&h, "unloaded_wf").await.is_empty());

        load_subscriber(&h, "unloaded_wf");
        wait_for_rows(&h, "unloaded_wf", &rows).await;
        wait_for_no_kept_fire(&h).await;
        assert_eq!(h.runs().await, 6, "one run of each workflow for each fire");
        assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 3})));

        // The next fire starts at once.
        h.apply(fire_with(serde_json::json!([3])), None)
            .await
            .expect("fire");
        assert_eq!(rows_of(&h, "unloaded_wf").await.len(), 3);
        h.stop().await;
    }

    /// CLOACINA-T-1729. A delete of the subscriber or of the trigger comes
    /// while the fire waits. The fire ends with no run, also when the runtime gets the
    /// workflow again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fire_for_a_subscriber_ends_with_its_subscription() {
        for trigger_goes in [false, true] {
            let h = Harness::new().await;
            let package = subscriber(&h, "gone_wf").await;
            h.apply(fire(), None).await.expect("fire");
            assert_eq!(h.scheduler.kept_fires.lock().len(), 1);

            let dal = h.runner.dal();
            if trigger_goes {
                dal.schedule().delete(h.schedule.id).await.expect("delete");
            } else {
                dal.workflow_packages()
                    .delete_package_metadata_by_id(package)
                    .await
                    .expect("delete");
            }
            load_subscriber(&h, "gone_wf");
            wait_for_no_kept_fire(&h).await;
            assert!(rows_of(&h, "gone_wf").await.is_empty());
            assert_eq!(h.runs().await, 1);
            h.stop().await;
        }
    }

    /// CLOACINA-T-1729. A pause of the subscriber holds its fire until the
    /// resume, also when the runtime has the workflow. So does a pause of the
    /// trigger that comes while the fire waits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pause_holds_the_fire_for_a_subscriber() {
        for trigger_paused in [false, true] {
            let h = Harness::new().await;
            let package = subscriber(&h, "paused_wf").await;
            let dal = h.runner.dal();
            if trigger_paused {
                h.apply(fire(), None).await.expect("fire");
                dal.schedule().pause(h.schedule.id).await.expect("pause");
                load_subscriber(&h, "paused_wf");
            } else {
                registry(&h)
                    .set_package_paused(package, true)
                    .await
                    .expect("pause");
                load_subscriber(&h, "paused_wf");
                h.apply(fire(), None).await.expect("fire");
            }
            tokio::time::sleep(KEPT_FIRE_CHECK_INTERVAL * 3).await;
            assert!(rows_of(&h, "paused_wf").await.is_empty(), "in the pause");

            if trigger_paused {
                dal.schedule().resume(h.schedule.id).await.expect("resume");
            } else {
                registry(&h)
                    .set_package_paused(package, false)
                    .await
                    .expect("resume");
            }
            wait_for_rows(&h, "paused_wf", &[serde_json::json!([7, 8])]).await;
            assert_eq!(h.runs().await, 2);
            h.stop().await;
        }
    }

    /// Puts `workflow` into the runtime. `pause` runs when the runtime makes the
    /// workflow for the first time. The start of a run does this after the
    /// scheduler read the pauses.
    fn load_with_a_pause<F>(
        h: &Harness,
        mut workflow: Workflow,
        package: &str,
        pause: impl Fn() -> F + Send + Sync + 'static,
    ) where
        F: std::future::Future<Output = ()>,
    {
        workflow.set_package(package);
        let first = std::sync::atomic::AtomicBool::new(true);
        let handle = tokio::runtime::Handle::current();
        h.runtime
            .register_workflow(workflow.name().to_string(), move || {
                if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    tokio::task::block_in_place(|| handle.block_on(pause()));
                }
                workflow.clone()
            });
    }

    /// CLOACINA-T-1772. A pause of a poll trigger comes just before the start of
    /// its run. A fire with no cursor waits for the resume, and then starts its
    /// run. A fire with a cursor ends and keeps the old cursor, so the next poll
    /// sees the same rows. Before the fix each run started in the pause.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pause_before_the_start_holds_the_fire_of_a_trigger() {
        for cursor in [None, Some(serde_json::json!({"n": 2}))] {
            let h = Harness::new().await;
            let (dal, id) = (h.runner.dal(), h.schedule.id);
            load_with_a_pause(&h, h.workflow.clone(), "embedded", move || {
                let dal = dal.clone();
                async move { dal.schedule().pause(id).await.expect("pause") }
            });
            let (scheduler, schedule) = (h.scheduler.clone(), h.schedule.clone());
            let answer = TriggerPoll {
                result: fire(),
                cursor: cursor.clone(),
            };
            let poll =
                tokio::spawn(async move { scheduler.apply_poll(&schedule, Ok(answer)).await });
            tokio::time::sleep(KEPT_FIRE_CHECK_INTERVAL * 3).await;
            assert!(h.row().await.paused.is_true(), "the pause came");
            assert_eq!(h.runs().await, 0, "no run in the pause");
            assert_eq!(h.cursor().await, Some(serde_json::json!({"n": 1})));

            let schedules = h.runner.dal();
            schedules.schedule().resume(id).await.expect("resume");
            if cursor.is_some() {
                poll.await.expect("the poll task").expect_err("held");
                h.apply(fire(), cursor.clone()).await.expect("next poll");
                assert_eq!(h.cursor().await, cursor);
            } else {
                poll.await.expect("the poll task").expect("fire");
            }
            assert_eq!(h.runs().await, 1);
            h.stop().await;
        }
    }

    /// CLOACINA-T-1772. A pause of a workflow comes just before the start of the
    /// run that a trigger of another package or a reactor starts. The run starts
    /// after the resume. Before the fix it started in the pause.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pause_before_the_start_holds_the_run_of_a_subscriber() {
        for reactor in [false, true] {
            let h = Harness::new().await;
            let package = subscriber(&h, "held_wf").await;
            load_subscriber(&h, "held_wf");
            let workflow = h.runtime.get_workflow("held_wf").expect("workflow");
            let database = h.runner.dal().database().clone();
            load_with_a_pause(&h, workflow, "held_wf", move || {
                let database = database.clone();
                async move {
                    crate::registry::workflow_registry::WorkflowRegistryImpl::new(
                        crate::dal::UnifiedRegistryStorage::new(database.clone()),
                        database,
                    )
                    .expect("registry")
                    .set_package_paused(package, true)
                    .await
                    .map(|paused| assert!(paused))
                    .expect("pause")
                }
            });
            if reactor {
                let dal = h.runner.dal();
                let subscriptions = dal.reactor_subscriptions();
                subscriptions
                    .subscribe("rows_ready", "held_wf", "public", None)
                    .await
                    .expect("subscription");
                subscriptions
                    .insert_firing(
                        "rows_ready",
                        "public",
                        None,
                        crate::database::UniversalTimestamp::now(),
                    )
                    .await
                    .expect("firing");
                let pass = h.scheduler.poll_reactor_subscriptions_once().await;
                pass.expect("pass");
            } else {
                h.apply(fire(), None).await.expect("fire");
            }
            tokio::time::sleep(KEPT_FIRE_CHECK_INTERVAL * 3).await;
            let runs = async || {
                let dal = h.runner.dal();
                let runs = dal.workflow_execution().list_recent(100).await.unwrap();
                runs.iter()
                    .filter(|run| run.workflow_name == "held_wf")
                    .count()
            };
            assert_eq!(runs().await, 0, "no run in the pause (reactor: {reactor})");

            registry(&h)
                .set_package_paused(package, false)
                .await
                .expect("resume");
            if reactor {
                let pass = h.scheduler.poll_reactor_subscriptions_once().await;
                pass.expect("pass");
            } else {
                wait_for_no_kept_fire(&h).await;
            }
            assert_eq!(runs().await, 1, "reactor: {reactor}");
            h.stop().await;
        }
    }

    /// Runs statements on the database of the harness.
    async fn sql(h: &Harness, statements: String) {
        use diesel::connection::SimpleConnection as _;
        let database = h.runner.dal().database().clone();
        let conn = database.get_sqlite_connection().await.expect("connection");
        conn.interact(move |conn| conn.batch_execute(&statements))
            .await
            .expect("interact")
            .expect("statements");
    }

    /// The database refuses each new run of the workflow `name` until
    /// [`allow_runs`].
    async fn refuse_runs(h: &Harness, name: &str) {
        sql(
            h,
            format!(
                "CREATE TRIGGER refuse_{name} BEFORE INSERT ON workflow_executions \
                 WHEN NEW.workflow_name = '{name}' \
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END"
            ),
        )
        .await;
    }

    async fn allow_runs(h: &Harness, name: &str) {
        sql(h, format!("DROP TRIGGER refuse_{name}")).await;
    }

    /// CLOACINA-T-1747. The database refuses the read of the subscribers while
    /// the trigger fires two times. Each subscriber gets one run for each
    /// fire, in order. Before the fix, the subscribers got no run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_read_of_the_subscribers_keeps_the_fires() {
        let h = Harness::new().await;
        for name in ["first_wf", "second_wf"] {
            subscriber(&h, name).await;
            load_subscriber(&h, name);
        }
        sql(
            &h,
            "ALTER TABLE workflow_packages RENAME COLUMN metadata TO away".into(),
        )
        .await;
        let rows = [serde_json::json!([1]), serde_json::json!([2])];
        for (n, row) in rows.iter().enumerate() {
            h.apply(
                fire_with(row.clone()),
                Some(serde_json::json!({"n": n + 2})),
            )
            .await
            .expect("fire");
        }
        assert_eq!(rows_of(&h, "cursor_wf").await, rows);
        assert!(rows_of(&h, "first_wf").await.is_empty());

        sql(
            &h,
            "ALTER TABLE workflow_packages RENAME COLUMN away TO metadata".into(),
        )
        .await;
        for name in ["first_wf", "second_wf"] {
            wait_for_rows(&h, name, &rows).await;
        }
        wait_for_no_kept_fire(&h).await;
        assert_eq!(h.runs().await, 6, "one run of each workflow for each fire");
        h.stop().await;
    }

    /// CLOACINA-T-1747. The database refuses the runs of one subscriber while
    /// the trigger fires two times. That subscriber then gets one run for each
    /// fire, in order, and the others get no second one. Before the fix, it
    /// got no run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_start_of_a_subscriber_keeps_its_fires() {
        let h = Harness::new().await;
        for name in ["good_wf", "refused_wf"] {
            subscriber(&h, name).await;
            load_subscriber(&h, name);
        }
        refuse_runs(&h, "refused_wf").await;
        let rows = [serde_json::json!([1]), serde_json::json!([2])];
        for row in &rows {
            h.apply(fire_with(row.clone()), None).await.expect("fire");
        }
        assert_eq!(rows_of(&h, "good_wf").await, rows);
        assert!(rows_of(&h, "refused_wf").await.is_empty());

        allow_runs(&h, "refused_wf").await;
        wait_for_rows(&h, "refused_wf", &rows).await;
        wait_for_no_kept_fire(&h).await;
        assert_eq!(h.runs().await, 6, "one run of each workflow for each fire");
        h.stop().await;
    }

    /// CLOACINA-T-1747. The database refuses the first write of a fire with no
    /// cursor. That is the run of the workflow of the trigger, or the record of
    /// the fire. In one case it also refuses to close that record.
    ///
    /// The fire waits. Its workflow and the subscriber get one run each. Before the fix,
    /// the two got no run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_start_of_the_own_workflow_keeps_a_fire_with_no_cursor() {
        let refuse = |table: &str, write: &str| {
            format!(
                "CREATE TRIGGER refuse_{table} BEFORE {write} ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;"
            )
        };
        let allow = |table: &str| format!("DROP TRIGGER IF EXISTS refuse_{table};");
        for refused in [
            refuse("workflow_executions", "INSERT"),
            refuse("schedule_executions", "INSERT"),
            refuse("workflow_executions", "INSERT") + &refuse("schedule_executions", "UPDATE"),
        ] {
            let h = Harness::new().await;
            subscriber(&h, "other_wf").await;
            load_subscriber(&h, "other_wf");
            sql(&h, refused).await;
            let (scheduler, schedule) = (h.scheduler.clone(), h.schedule.clone());
            let poll = tokio::spawn(async move {
                let answer = TriggerPoll {
                    result: fire(),
                    cursor: None,
                };
                scheduler.apply_poll(&schedule, Ok(answer)).await
            });
            tokio::time::sleep(KEPT_FIRE_CHECK_INTERVAL * 3).await;
            assert!(!poll.is_finished(), "the fire waits for the database");
            assert_eq!(h.runs().await, 0);

            sql(
                &h,
                allow("workflow_executions") + &allow("schedule_executions"),
            )
            .await;
            poll.await.expect("the poll task").expect("fire");
            for name in ["cursor_wf", "other_wf"] {
                assert_eq!(rows_of(&h, name).await, [serde_json::json!([7, 8])]);
            }
            h.stop().await;
        }
    }

    /// CLOACINA-T-1747. The start of a subscriber can not work: the workflow
    /// in the runtime is not valid. The log has one error with the names, and
    /// the next fire starts at once when the workflow is valid again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_that_can_not_work_ends_with_an_error() {
        let h = Harness::new().await;
        subscriber(&h, "empty_wf").await;
        h.runtime
            .register_workflow("empty_wf".to_string(), || Workflow::new("empty_wf"));

        let capture = crate::task_logs::test_support::LogCapture::default();
        {
            let _log = tracing::subscriber::set_default(capture.subscriber(tracing::Level::ERROR));
            h.apply(fire_with(serde_json::json!([1])), None)
                .await
                .expect("fire");
        }
        let text = capture.text();
        assert!(text.contains("'watch_rows'"), "{text}");
        assert!(text.contains("'empty_wf'"), "{text}");

        load_subscriber(&h, "empty_wf");
        h.apply(fire_with(serde_json::json!([2])), None)
            .await
            .expect("fire");
        assert_eq!(rows_of(&h, "empty_wf").await, [serde_json::json!([2])]);
        h.stop().await;
    }

    /// CLOACINA-T-1747. The database refuses each start of a fire. After the
    /// limit, the fire ends: the one of the trigger with an error, the one of
    /// the subscriber out of the queue. The next fire starts its runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fire_that_the_database_refuses_for_long_ends() {
        let mut h = Harness::new().await;
        h.scheduler.failed_start_limit = Duration::ZERO;
        subscriber(&h, "refused_wf").await;
        load_subscriber(&h, "refused_wf");

        refuse_runs(&h, "cursor_wf").await;
        let err = h.apply(fire(), None).await.expect_err("no run");
        assert!(
            matches!(err, TriggerError::WorkflowSchedulingFailed { .. }),
            "{err:?}"
        );
        allow_runs(&h, "cursor_wf").await;

        refuse_runs(&h, "refused_wf").await;
        for row in [1, 2] {
            h.apply(fire_with(serde_json::json!([row])), None)
                .await
                .expect("fire");
        }
        wait_for_no_kept_fire(&h).await;
        allow_runs(&h, "refused_wf").await;
        h.apply(fire_with(serde_json::json!([3])), None)
            .await
            .expect("fire");
        assert_eq!(rows_of(&h, "refused_wf").await, [serde_json::json!([3])]);
        assert_eq!(rows_of(&h, "cursor_wf").await.len(), 3);
        h.stop().await;
    }

    /// CLOACINA-T-1747. A start can fail after the database has its run. The
    /// next try of the same fire starts no second run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_try_of_a_fire_starts_no_second_run() {
        use crate::executor::WorkflowExecutor as _;
        let h = Harness::new().await;
        let run_id = uuid::Uuid::new_v4();
        for _ in 0..2 {
            let mut context = Context::new();
            context.insert("rows", serde_json::json!([7, 8])).unwrap();
            let run = h
                .runner
                .execute_async_as(run_id, "cursor_wf", context, Default::default(), None)
                .await
                .expect("start");
            assert_eq!(run.execution_id, run_id);
        }
        assert_eq!(h.runs().await, 1);
        h.stop().await;
    }

    /// A cursor over 64 KiB fails the poll: nothing fires, the old
    /// cursor stays, and the error gives the size and the limit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cursor_over_the_limit_fails_the_poll() {
        let h = Harness::new().await;
        let big = serde_json::Value::String("x".repeat(TRIGGER_CURSOR_MAX_BYTES));
        let size = TRIGGER_CURSOR_MAX_BYTES + 2;

        for result in [fire(), TriggerResult::Skip] {
            let err = h
                .apply(result, Some(big.clone()))
                .await
                .expect_err("the poll fails");
            assert!(
                matches!(err, TriggerError::CursorTooLarge { size: s, limit }
                    if s == size && limit == TRIGGER_CURSOR_MAX_BYTES),
                "{err:?}"
            );
            let row = h.row().await;
            assert_eq!(
                row.trigger_cursor_value().unwrap(),
                Some(serde_json::json!({"n": 1}))
            );
            let reason = row.last_poll_error.expect("the reason is stored");
            assert!(reason.contains(&size.to_string()), "{reason}");
            assert!(
                reason.contains(&TRIGGER_CURSOR_MAX_BYTES.to_string()),
                "{reason}"
            );
        }
        assert_eq!(h.runs().await, 0);
        h.stop().await;
    }
}
