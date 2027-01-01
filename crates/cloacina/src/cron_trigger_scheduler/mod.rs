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

//! Unified scheduler for cron-based and trigger-based workflow execution.
//!
//! This module gives one `Scheduler` that replaces the separate
//! `CronScheduler` and `TriggerScheduler`. One run loop drives both cron and
//! trigger schedules, on the unified `schedules` and `schedule_executions`
//! tables.
//!
//! # Key Features
//!
//! - **Single Run Loop**: One loop drives the cron, trigger and reactor checks
//! - **Atomic Claiming**: Prevents duplicate cron executions across instances
//! - **Per-trigger Poll Intervals**: Each trigger keeps its own poll frequency
//! - **Context-based Deduplication**: Prevents duplicate trigger executions
//! - **Catchup Policies**: Configurable handling of missed cron executions
//! - **Audit Trail**: Records every handoff in `schedule_executions`
//! - **Saga Pattern**: Clean separation between schedules and execution
//!
//! # Architecture
//!
//! ```text
//! ┌───────────────┐    claim / fire   ┌──────────────────┐    execute    ┌─────────────┐
//! │   Scheduler   │   & hand off      │ WorkflowExecutor │  workflows   │   Tasks     │
//! │               │ ─────────────────▶│                  │ ────────────▶│             │
//! │ • Poll cron   │                   │ • Execute        │              │ • Business  │
//! │ • Poll trigs  │                   │ • Retry          │              │   Logic     │
//! │ • Deduplicate │                   │ • Recovery       │              │ • Context   │
//! │ • Audit log   │                   │                  │              │             │
//! └───────────────┘                   └──────────────────┘              └─────────────┘
//! ```
//!
//! # Modules
//!
//! The run loop and the shared state are in this module. Each check of the
//! loop has its own module:
//!
//! - `cron`: the cron check. It claims the due cron schedules and hands off
//!   their runs.
//! - `backfill`: the backfill pass of the cron check.
//! - `triggers`: the trigger check. It polls the due triggers and hands off
//!   their runs.
//! - `fan_out`: the runs of the other workflows of a trigger that fired.
//! - `reactor_subscriptions`: the reactor check. It drains the firings of
//!   each reactor subscription and hands off their runs.

mod backfill;
mod cron;
mod fan_out;
mod reactor_subscriptions;
mod triggers;

pub(crate) use cron::stamp_cron_fire_keys;
pub(crate) use fan_out::StartFailure;
#[cfg(feature = "test-support")]
pub use reactor_subscriptions::MAX_CONSECUTIVE_PREDICATE_ERRORS;

use crate::dal::DAL;
use crate::database::universal_types::UniversalUuid;
use crate::executor::{WorkflowExecutionError, WorkflowExecutor};
use crate::runtime::Runtime;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};
use tracing::{debug, error, info};

/// Configuration for the unified scheduler.
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Backstop for the timer-driven cron loop (CLOACINA-T-0743). The scheduler
    /// sleeps until the exact instant of the next due schedule. This interval
    /// caps that sleep, so the loop checks the DB again at least this often, even
    /// with no change notification. It is a safety net for missed notifies and
    /// for many instances (an in-process notify only wakes the local replica).
    /// It is NOT a fixed poll. When the next fire is sooner than this, the loop
    /// wakes exactly at the fire time, not on this interval.
    pub cron_poll_interval: Duration,
    /// The most missed fire times that one claim of a `run_all` schedule
    /// takes. The scheduler does not lose the fires beyond it: the schedule stays
    /// due, and the next pass takes the next batch (CLOACINA-T-1020).
    pub max_catchup_executions: usize,
    /// How often the cron loop looks again at a schedule that it holds at
    /// its limit on active runs (CLOACINA-T-1020). When a run of the schedule
    /// ends in this process, it wakes the loop at once. This interval covers a
    /// run that another scheduler started, and a missed wake.
    pub cron_held_poll_interval: Duration,
    /// Base poll interval — the tick rate of the run loop.
    pub trigger_base_poll_interval: Duration,
    /// Maximum time to wait for a single trigger poll, when the trigger gives no
    /// wait of its own (`Trigger::poll_wait`).
    pub trigger_poll_timeout: Duration,
    /// How often to poll reactor subscriptions for new firings
    /// (COLLIERY-I-0099 / CLOACINA-T-0599). Defaults to the base tick interval.
    pub reactor_poll_interval: Duration,
    /// Maximum number of unconsumed firings to drain per subscription
    /// per tick. Caps unbounded backlog work on a single tick.
    pub reactor_poll_batch_limit: i64,
    /// How often to prune old `reactor_firings` rows
    /// (COLLIERY-I-0099 / CLOACINA-T-0601). Defaults to 1 hour.
    pub reactor_firings_prune_interval: Duration,
    /// Retention window for `reactor_firings` rows. Each prune sweep deletes
    /// the rows with `fired_at < now - retention`. Defaults to 7 days. A
    /// subscription whose watermark predates the retention window misses
    /// firings; this is a documented gotcha.
    pub reactor_firings_retention: Duration,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            cron_poll_interval: Duration::from_secs(30),
            max_catchup_executions: 100,
            cron_held_poll_interval: Duration::from_secs(1),
            trigger_base_poll_interval: Duration::from_secs(1),
            trigger_poll_timeout: Duration::from_secs(30),
            reactor_poll_interval: Duration::from_secs(1),
            reactor_poll_batch_limit: 100,
            reactor_firings_prune_interval: Duration::from_secs(60 * 60),
            reactor_firings_retention: Duration::from_secs(7 * 24 * 60 * 60),
        }
    }
}

/// Unified scheduler for cron-based and trigger-based workflow execution.
///
/// The scheduler runs one loop that:
/// 1. Ticks at `trigger_base_poll_interval` (default 1 s), and on each tick
///    checks the enabled triggers, with the poll interval of each trigger. It
///    polls a trigger only when the runtime has its workflow
/// 2. Also on the tick, polls reactor subscriptions and prunes old reactor
///    firings, each at its own interval
/// 3. Wakes at the next due cron fire time (at most `cron_poll_interval`
///    later), and processes the due cron schedules and backfills
/// 4. Records an audit trail for every handoff in `schedule_executions`
///
/// # Responsibilities
///
/// **What Scheduler Does:**
/// - Poll the database for due cron schedules and enabled triggers
/// - Atomically claim cron schedules
/// - Calculate missed execution times (catch-up)
/// - Poll trigger functions and deduplicate
/// - Hand off workflow executions to the workflow executor
/// - Record the execution audit trail
/// - Move on immediately (a separate Tokio task waits for the end of a run
///   and closes its audit row)
///
/// **What Scheduler Does NOT Do:**
/// - Execute workflows directly
/// - Handle task retries or failures
/// - Hold its loop until a workflow completes
/// - Manage workflow state or recovery
#[derive(Clone)]
pub struct Scheduler {
    dal: Arc<DAL>,
    executor: Arc<dyn WorkflowExecutor>,
    config: SchedulerConfig,
    shutdown: watch::Receiver<bool>,
    /// Scoped runtime that the scheduler uses to look up trigger constructors and workflows.
    runtime: Arc<Runtime>,
    /// The time of the last poll of each trigger (by trigger name).
    last_poll_times: HashMap<String, Instant>,
    /// The triggers that are due and wait for their workflow
    /// (CLOACINA-T-1641), by schedule id. Only the loop reads it.
    triggers_waiting: HashMap<UniversalUuid, triggers::WaitingTrigger>,
    /// Wakes the timer-driven cron loop when schedules change (register,
    /// enable/disable, delete). So a new schedule fires on time, and does not
    /// wait for the backstop (CLOACINA-T-0743). The cron registrar and the runner
    /// cron API share it; they call `notify_one` after they change schedules.
    cron_change: Arc<Notify>,
    /// The cron schedules that are due but held (CLOACINA-T-1020): at their
    /// limit on active runs, or with their workflow not loaded (CLOACINA-T-1041).
    /// They stay due in the database. So the loop leaves them out when it
    /// computes how long to sleep. It looks at them again each
    /// `cron_held_poll_interval`, and when one of their runs ends. The clones of
    /// the scheduler that process schedules share this set.
    cron_held: CronHeldSet,
    /// The backfills that are due but held (CLOACINA-T-1020, see the `backfill`
    /// module). The pass holds a backfill when it cannot take a fire now:
    /// - at its limit on active runs
    /// - with its workflow not loaded
    /// - with no fire to take yet
    /// - after a failed pass
    /// - with every interval taken and a run still active
    ///
    /// Separate from `cron_held`, which the cron pass prunes against the due
    /// cron schedules.
    backfill_held: CronHeldSet,
    /// The time of the last poll of the reactor subscriptions
    /// (COLLIERY-I-0099 / CLOACINA-T-0599).
    last_reactor_poll: Option<Instant>,
    /// Tracks when the `reactor_firings` TTL prune last ran
    /// (COLLIERY-I-0099 / CLOACINA-T-0601).
    last_reactor_prune: Option<Instant>,
    /// Cache of compiled CEL predicates, one for each subscription
    /// (CLOACINA-T-0602). The key is the subscription id; the value is
    /// the expression with its program. So the scheduler can invalidate an entry
    /// when the expression text changes, with no restart. It is an `Arc<Mutex>`
    /// for shared interior mutability across `Scheduler` clones (the active
    /// poller is single-threaded, but the type is `Clone`).
    predicate_cache: PredicateCache,
    /// The trigger schedules whose poll runs now (CLOACINA-T-1077). A poll runs
    /// off the loop. When a trigger is still in this set at its next interval,
    /// the scheduler does not poll it again. The clones of the scheduler share
    /// this set.
    polls_in_flight: CronHeldSet,
    /// The fires that wait for a subscriber of their trigger (CLOACINA-T-1729,
    /// see the `fan_out` module). The clones of the scheduler share this map.
    kept_fires: fan_out::KeptFires,
    /// How long the database can refuse the start of a kept fire before the
    /// fire ends (CLOACINA-T-1747).
    failed_start_limit: Duration,
    /// A cron recovery service runs beside this scheduler (CLOACINA-T-1764).
    /// Then a fire that did not start stays open for it.
    has_cron_recovery: bool,
}

/// A set of schedule ids: the held cron schedules, the held backfills, or the
/// trigger polls in flight.
type CronHeldSet = Arc<parking_lot::Mutex<std::collections::HashSet<UniversalUuid>>>;

/// The compiled predicate of each subscription (CLOACINA-T-0602).
type PredicateCache = Arc<parking_lot::Mutex<HashMap<UniversalUuid, CachedPredicate>>>;

/// The compiled predicate of one subscription.
struct CachedPredicate {
    /// The text that `program` comes from.
    expression: String,
    program: Arc<cel_interpreter::Program>,
    /// Whether the scheduler wrote the warning that the predicate reads a hex
    /// string (CLOACINA-T-1737). It writes the warning one time.
    warned_of_hex: bool,
}

impl Scheduler {
    /// Creates a new unified scheduler.
    ///
    /// # Arguments
    /// * `dal` - Data access layer for database operations
    /// * `executor` - Workflow executor for workflow execution
    /// * `config` - Scheduler configuration
    /// * `shutdown` - Shutdown signal receiver
    pub fn new(
        dal: Arc<DAL>,
        executor: Arc<dyn WorkflowExecutor>,
        config: SchedulerConfig,
        shutdown: watch::Receiver<bool>,
        runtime: Arc<Runtime>,
        cron_change: Arc<Notify>,
    ) -> Self {
        Self {
            dal,
            executor,
            config,
            shutdown,
            runtime,
            cron_change,
            cron_held: Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new())),
            backfill_held: Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new())),
            last_poll_times: HashMap::new(),
            triggers_waiting: HashMap::new(),
            last_reactor_poll: None,
            last_reactor_prune: None,
            predicate_cache: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            polls_in_flight: Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new())),
            kept_fires: fan_out::KeptFires::default(),
            failed_start_limit: fan_out::FAILED_START_LIMIT,
            has_cron_recovery: false,
        }
    }

    /// Tells the scheduler if a cron recovery service runs beside it. An open
    /// fire holds a slot of its schedule, and only that service frees it.
    pub(crate) fn with_cron_recovery(mut self, runs: bool) -> Self {
        self.has_cron_recovery = runs;
        self
    }

    /// Creates a new unified scheduler with default configuration.
    pub fn with_defaults(
        dal: Arc<DAL>,
        executor: Arc<dyn WorkflowExecutor>,
        shutdown: watch::Receiver<bool>,
        runtime: Arc<Runtime>,
    ) -> Self {
        Self::new(
            dal,
            executor,
            SchedulerConfig::default(),
            shutdown,
            runtime,
            Arc::new(Notify::new()),
        )
    }

    // -----------------------------------------------------------------------
    // Run loop
    // -----------------------------------------------------------------------

    /// Runs the main polling loop.
    ///
    /// Ticks at `trigger_base_poll_interval`. On each tick it:
    /// - Records the schedule lag gauge.
    /// - Checks all enabled triggers, with the poll interval of each trigger.
    /// - Polls reactor subscriptions each `reactor_poll_interval`, and prunes
    ///   old reactor firings each `reactor_firings_prune_interval`.
    ///
    /// Apart from the tick, it checks the cron schedules and backfills when the
    /// next one is due. It sleeps no longer than `cron_poll_interval`, and wakes
    /// at once on a cron change.
    ///
    /// The loop continues until a shutdown signal arrives.
    ///
    /// # Errors
    /// The current code returns no error. It logs each failed check and goes on.
    // Cognitive complexity 71 (limit 25), 22 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn run_polling_loop(&mut self) -> Result<(), WorkflowExecutionError> {
        info!(
            "Starting unified scheduler (cron interval: {:?}, trigger base interval: {:?})",
            self.config.cron_poll_interval, self.config.trigger_base_poll_interval,
        );

        let mut interval = tokio::time::interval(self.config.trigger_base_poll_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Timer-driven cron (CLOACINA-T-0743): instead of sweeping every
        // `cron_poll_interval`, cache the next due instant and sleep until it.
        // Recomputed only after a fire or a `cron_change` notification, so the
        // 1 s trigger/reactor tick does NOT re-query the DB for cron.
        //
        // CLOACINA-T-0928: the sleep must be created ONCE and live across loop
        // iterations. The earlier shape rebuilt it from zero every iteration,
        // and the 1 s trigger tick always won the select first — so a sleep
        // longer than ~1 s never accumulated progress and the backstop could
        // never elapse. Now only the branches that consume or invalidate the
        // deadline reset it.
        let (mut next_cron_due, first_delay) = self.next_cron_wake().await;
        let cron_sleep = tokio::time::sleep(first_delay);
        tokio::pin!(cron_sleep);

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    // --- Schedule-lag gauge (CLOACINA-T-1024) ---
                    self.record_schedule_lag(next_cron_due);

                    // --- Triggers ---
                    if let Err(e) = self.check_and_process_triggers().await {
                        error!("Error processing triggers: {}", e);
                    }

                    // --- Reactor subscriptions (COLLIERY-I-0099 / CLOACINA-T-0599) ---
                    let now = Instant::now();
                    let should_poll_reactors = match self.last_reactor_poll {
                        Some(last) => now.duration_since(last) >= self.config.reactor_poll_interval,
                        None => true,
                    };
                    if should_poll_reactors {
                        self.last_reactor_poll = Some(now);
                        if let Err(e) = self.check_and_process_reactor_subscriptions().await {
                            error!("Error processing reactor subscriptions: {}", e);
                        }
                    }

                    // --- Reactor firings TTL prune (COLLIERY-I-0099 / CLOACINA-T-0601) ---
                    let should_prune = match self.last_reactor_prune {
                        Some(last) => {
                            now.duration_since(last) >= self.config.reactor_firings_prune_interval
                        }
                        None => true,
                    };
                    if should_prune {
                        self.last_reactor_prune = Some(now);
                        self.prune_reactor_firings().await;
                    }
                }
                // --- Cron: wake exactly at the next due instant (or backstop) ---
                _ = &mut cron_sleep => {
                    if let Err(e) = self.check_and_execute_cron_schedules().await {
                        error!("Error processing cron schedules: {}", e);
                    }
                    let (due, delay) = self.next_cron_wake().await;
                    next_cron_due = due;
                    // An elapsed Sleep stays ready forever — re-arm it, or this
                    // branch would win every subsequent select (busy loop).
                    cron_sleep.as_mut().reset(tokio::time::Instant::now() + delay);
                }
                // --- Cron schedule changed (registered/enabled/deleted): re-arm ---
                _ = self.cron_change.notified() => {
                    debug!("Cron change notification — recomputing next due time");
                    let (due, delay) = self.next_cron_wake().await;
                    next_cron_due = due;
                    cron_sleep.as_mut().reset(tokio::time::Instant::now() + delay);
                }
                _ = self.shutdown.changed() => {
                    if *self.shutdown.borrow() {
                        info!("Unified scheduler received shutdown signal");
                        break;
                    }
                }
            }
        }

        info!("Unified scheduler polling loop stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scheduler_config_default() {
        let config = SchedulerConfig::default();
        assert_eq!(config.cron_poll_interval, Duration::from_secs(30));
        assert_eq!(config.max_catchup_executions, 100);
        assert_eq!(config.trigger_base_poll_interval, Duration::from_secs(1));
        assert_eq!(config.trigger_poll_timeout, Duration::from_secs(30));
        assert_eq!(config.reactor_poll_interval, Duration::from_secs(1));
        assert_eq!(config.reactor_poll_batch_limit, 100);
        assert_eq!(
            config.reactor_firings_prune_interval,
            Duration::from_secs(3600)
        );
        assert_eq!(
            config.reactor_firings_retention,
            Duration::from_secs(7 * 86_400)
        );
    }

    // -----------------------------------------------------------------------
    // SchedulerConfig tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_scheduler_config_custom() {
        let config = SchedulerConfig {
            cron_poll_interval: Duration::from_secs(60),
            max_catchup_executions: 50,
            cron_held_poll_interval: Duration::from_secs(3),
            trigger_base_poll_interval: Duration::from_secs(5),
            trigger_poll_timeout: Duration::from_secs(10),
            reactor_poll_interval: Duration::from_secs(2),
            reactor_poll_batch_limit: 25,
            reactor_firings_prune_interval: Duration::from_secs(120),
            reactor_firings_retention: Duration::from_secs(86_400),
        };
        assert_eq!(config.cron_poll_interval, Duration::from_secs(60));
        assert_eq!(config.max_catchup_executions, 50);
        assert_eq!(config.trigger_base_poll_interval, Duration::from_secs(5));
        assert_eq!(config.trigger_poll_timeout, Duration::from_secs(10));
        assert_eq!(config.reactor_poll_interval, Duration::from_secs(2));
        assert_eq!(config.reactor_poll_batch_limit, 25);
        assert_eq!(
            config.reactor_firings_prune_interval,
            Duration::from_secs(120)
        );
        assert_eq!(
            config.reactor_firings_retention,
            Duration::from_secs(86_400)
        );
    }

    #[test]
    fn test_scheduler_config_clone() {
        let config = SchedulerConfig::default();
        let cloned = config.clone();
        assert_eq!(cloned.cron_poll_interval, config.cron_poll_interval);
        assert_eq!(cloned.max_catchup_executions, config.max_catchup_executions);
        assert_eq!(
            cloned.trigger_base_poll_interval,
            config.trigger_base_poll_interval
        );
        assert_eq!(cloned.trigger_poll_timeout, config.trigger_poll_timeout);
    }

    #[test]
    fn test_scheduler_config_debug() {
        let config = SchedulerConfig::default();
        let debug_str = format!("{:?}", config);
        assert!(debug_str.contains("SchedulerConfig"));
        assert!(debug_str.contains("cron_poll_interval"));
    }
}
