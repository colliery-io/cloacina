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

//! The background retention of execution history and acked outbox rows
//! (CLOACINA-T-1023).
//!
//! Each finished execution leaves rows in `workflow_executions`,
//! `task_executions`, `task_execution_metadata`, `contexts`,
//! `execution_events`, `recovery_events`, `schedule_executions` and
//! `delivery_outbox`. Without this loop, nothing removes them.
//!
//! The run-history period and the outbox period are off by default
//! (CLOACINA-T-1092 for the outbox period). An operator sets a period to turn
//! a delete on. The stored output of task attempts (CLOACINA-T-1091) has its
//! own period, on by default at 30 days. When every period is off, the loop
//! does not start.
//!
//! On each tick, the loop does these steps for the admin (`public`) schema,
//! and then for each tenant schema:
//!
//! 1. It deletes finished executions older than the run-history period, with
//!    their dependent rows (`cloacina::dal::unified::RetentionDAL`).
//! 2. It deletes the `delivery_outbox` rows with an ack older than the outbox
//!    period.
//! 3. It deletes the `task_attempt_outputs` rows older than the task output
//!    period.
//!
//! Each step works in batches of a fixed size. A cap limits the batches for
//! each schema in each tick. Thus one tick cannot run for long or hold large
//! transactions. A backlog (the first start on an old database) drains over
//! some ticks.
//!
//! # One replica at a time
//!
//! Each replica runs the loop. Each tick needs a Postgres advisory lock with
//! its own key ([`RETENTION_LOCK_KEY`]), the pattern of CLOACINA-A-0008. A
//! replica that does not get the lock skips the tick. A replica takes the lock
//! for each tick. Thus two replicas can each run a pass in one interval, one
//! after the other. A second delete does no harm, so this costs only a second
//! scan.
//!
//! This is not `--log-retention-days`, which only limits the number of log
//! files on disk.

use std::time::Duration;

use cloacina::dal::unified::DAL;
use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::error::ValidationError;
use cloacina_service_dal::{RunHistoryDeleted, ServiceDal};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::AppState;
use crate::autoscaler::limit::{NO_ANSWER, STEP_LIMIT, StepLimit};

/// The advisory-lock key of the retention loop. It is not the key of the
/// fleet control loop, so the two loops never block each other. It holds the
/// task number (`1023`), so that a text search finds it.
pub const RETENTION_LOCK_KEY: i64 = 8_111_023;

/// The number of finished executions that one transaction removes.
const RUN_HISTORY_BATCH: i64 = 200;
/// The maximum number of run-history batches for each schema in one tick (5,000 executions).
const RUN_HISTORY_MAX_BATCHES: usize = 25;
/// The number of acked outbox rows that one statement removes.
const OUTBOX_BATCH: i64 = 5_000;
/// The maximum number of outbox batches for each schema in one tick (100,000 rows).
const OUTBOX_MAX_BATCHES: usize = 20;
/// The number of task output rows that one statement removes (CLOACINA-T-1091).
/// A row can hold up to the output cap, so the batch is small.
const TASK_OUTPUT_BATCH: i64 = 500;
/// The maximum number of task output batches for each schema in one tick (10,000 rows).
const TASK_OUTPUT_MAX_BATCHES: usize = 20;

/// The counter of the removed rows, with the label `table`.
pub const ROWS_DELETED_METRIC: &str = "cloacina_retention_rows_deleted_total";
/// The counter of the schema passes that failed.
pub const ERRORS_METRIC: &str = "cloacina_retention_errors_total";

/// What the retention loop keeps and how often it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionConfig {
    /// How long to keep finished executions. `None` turns run-history retention off.
    pub run_history: Option<Duration>,
    /// How long to keep acked `delivery_outbox` rows. `None` turns it off.
    pub outbox_acked: Option<Duration>,
    /// How long to keep the stored output of task attempts (CLOACINA-T-1091).
    /// `None` turns it off. It runs when run-history retention is on, and also
    /// when it is off.
    pub task_output: Option<Duration>,
    /// The time between two passes.
    pub interval: Duration,
}

/// The default of `--task-output-retention-days` (CLOACINA-T-1091).
pub const DEFAULT_TASK_OUTPUT_RETENTION_DAYS: u64 = 30;

impl RetentionConfig {
    /// Builds the config from the server flags. `0` for a period means "off"
    /// (keep for ever); the interval is at least one second.
    pub fn from_flags(
        run_history_days: u64,
        outbox_acked_s: u64,
        task_output_days: u64,
        interval_s: u64,
    ) -> Self {
        Self {
            run_history: (run_history_days > 0)
                .then(|| Duration::from_secs(run_history_days.saturating_mul(86_400))),
            outbox_acked: (outbox_acked_s > 0).then(|| Duration::from_secs(outbox_acked_s)),
            task_output: (task_output_days > 0)
                .then(|| Duration::from_secs(task_output_days.saturating_mul(86_400))),
            interval: Duration::from_secs(interval_s.max(1)),
        }
    }

    /// `false` when every period is off. Then the loop does not start.
    pub fn enabled(&self) -> bool {
        self.run_history.is_some() || self.outbox_acked.is_some() || self.task_output.is_some()
    }
}

impl Default for RetentionConfig {
    /// The defaults of the server flags. Run history and acked outbox rows stay
    /// for ever: each delete is off until an operator sets its period. Task
    /// output stays 30 days. A pass runs each five minutes.
    fn default() -> Self {
        Self::from_flags(0, 0, DEFAULT_TASK_OUTPUT_RETENTION_DAYS, 300)
    }
}

/// The rows that one pass removed from one schema.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SchemaSweep {
    /// The rows removed with finished executions, for each table.
    pub run_history: RunHistoryDeleted,
    /// Acked `delivery_outbox` rows removed.
    pub outbox_acked: usize,
    /// `task_attempt_outputs` rows removed by their own age (CLOACINA-T-1091).
    pub task_output: usize,
    /// A batch cap stopped the pass. The next tick continues.
    pub more: bool,
}

/// `now - period`. For a period that chrono cannot hold, it gives a time far in the past.
fn cutoff(now: chrono::DateTime<chrono::Utc>, period: Duration) -> UniversalTimestamp {
    let period = chrono::Duration::from_std(period).unwrap_or(chrono::Duration::MAX);
    UniversalTimestamp::from(
        now.checked_sub_signed(period)
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC),
    )
}

/// The error of a step that got no answer in its limit.
fn no_answer() -> ValidationError {
    ValidationError::ExecutionFailed {
        message: NO_ANSWER.to_string(),
    }
}

/// Runs one retention pass on `schema`, the schema of `dal`.
///
/// Each step runs, also when a different step fails. After it tries all
/// steps, the function returns the first error, with what it removed. A step
/// that gets no answer in `limit` ends the pass of the schema
/// (CLOACINA-T-1726).
async fn sweep_schema(
    schema: &str,
    dal: &DAL,
    limit: &StepLimit,
    cfg: &RetentionConfig,
    now: chrono::DateTime<chrono::Utc>,
) -> (SchemaSweep, Option<ValidationError>) {
    let mut sweep = SchemaSweep::default();
    let mut first_error = None;

    if let Some(period) = cfg.run_history {
        let runs = dal.retention();
        let delete = runs.delete_finished_executions(
            cutoff(now, period),
            RUN_HISTORY_BATCH,
            RUN_HISTORY_MAX_BATCHES,
        );
        match limit.run_part("run history", schema, delete).await {
            Some(Ok((deleted, more))) => {
                sweep.run_history = deleted;
                sweep.more |= more;
            }
            Some(Err(e)) => first_error = Some(e),
            None => {
                limit.note(schema, false);
                return (sweep, Some(no_answer()));
            }
        }
    }

    if let Some(period) = cfg.outbox_acked {
        let cut = cutoff(now, period);
        let mut hit_cap = true;
        for _ in 0..OUTBOX_MAX_BATCHES {
            let outbox = dal.delivery_outbox();
            let delete = outbox.delete_acked_older_than(cut, OUTBOX_BATCH);
            let Some(deleted) = limit.run_part("outbox", schema, delete).await else {
                limit.note(schema, false);
                return (sweep, Some(first_error.unwrap_or_else(no_answer)));
            };
            match deleted {
                Ok(n) => {
                    sweep.outbox_acked += n;
                    if (n as i64) < OUTBOX_BATCH {
                        hit_cap = false;
                        break;
                    }
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                    hit_cap = false;
                    break;
                }
            }
        }
        sweep.more |= hit_cap;
    }

    // CLOACINA-T-1091: task output by its own age, whether run history is
    // kept or not.
    if let Some(period) = cfg.task_output {
        let cut = cutoff(now, period);
        let mut hit_cap = true;
        for _ in 0..TASK_OUTPUT_MAX_BATCHES {
            let tasks = dal.task_execution();
            let delete = tasks.delete_attempt_outputs_older_than(cut, TASK_OUTPUT_BATCH);
            let Some(deleted) = limit.run_part("task output", schema, delete).await else {
                limit.note(schema, false);
                return (sweep, Some(first_error.unwrap_or_else(no_answer)));
            };
            match deleted {
                Ok(n) => {
                    sweep.task_output += n;
                    if (n as i64) < TASK_OUTPUT_BATCH {
                        hit_cap = false;
                        break;
                    }
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                    hit_cap = false;
                    break;
                }
            }
        }
        sweep.more |= hit_cap;
    }

    limit.note(schema, true);
    (sweep, first_error)
}

/// Adds the counts of one schema to the counter of each table.
fn record(sweep: &SchemaSweep) {
    for (table, n) in sweep.run_history.per_table() {
        // `delivery_outbox` gets the acked rows too, and
        // `task_attempt_outputs` the rows removed by age: one series per
        // table.
        let n = match table {
            "delivery_outbox" => n + sweep.outbox_acked,
            "task_attempt_outputs" => n + sweep.task_output,
            _ => n,
        };
        if n > 0 {
            metrics::counter!(ROWS_DELETED_METRIC, "table" => table).increment(n as u64);
        }
    }
}

fn describe_metrics() {
    metrics::describe_counter!(
        ROWS_DELETED_METRIC,
        "Rows removed by the background retention job (CLOACINA-T-1023), by \
         `table`: workflow_executions, task_executions, \
         task_execution_metadata, contexts, execution_events, recovery_events, \
         schedule_executions, delivery_outbox, workflow_execution_package_pins, \
         task_attempt_errors, task_attempt_outputs. Summed over the admin \
         schema and all tenant schemas."
    );
    metrics::describe_counter!(
        ERRORS_METRIC,
        "Retention passes over one schema that failed. The pass is retried on \
         the next tick; sustained growth means run history is not being \
         removed."
    );
}

/// Starts the retention loop. It starts no loop when every period is off.
#[cfg(feature = "postgres")]
pub fn spawn(state: AppState, cfg: RetentionConfig, mut shutdown: watch::Receiver<bool>) {
    describe_metrics();
    if !cfg.enabled() {
        info!("retention: off (every period is 0)");
        return;
    }
    info!(
        run_history_days = cfg.run_history.map(|d| d.as_secs() / 86_400),
        outbox_acked_s = cfg.outbox_acked.map(|d| d.as_secs()),
        task_output_days = cfg.task_output.map(|d| d.as_secs() / 86_400),
        interval_s = cfg.interval.as_secs(),
        "retention loop started (one replica per tick)"
    );

    tokio::spawn(async move {
        let limit = StepLimit::of_loop("retention", STEP_LIMIT);
        // The first pass runs one interval after boot, not during startup.
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + cfg.interval, cfg.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    crate::autoscaler::leader::with_advisory_leadership(
                        &state.database,
                        RETENTION_LOCK_KEY,
                        "retention",
                        || run_pass(&state, &cfg, &limit),
                    )
                    .await;
                }
                res = shutdown.changed() => {
                    if res.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });
}

/// One pass: the admin schema, then each tenant schema. The pass over the
/// schemas ends when some schemas in a row get no answer in `limit`.
#[cfg(feature = "postgres")]
// Cognitive complexity 61 (limit 25), 12 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run_pass(state: &AppState, cfg: &RetentionConfig, limit: &StepLimit) {
    let now = chrono::Utc::now();
    let mut schemas: Vec<String> = vec!["public".to_string()];
    let admin = cloacina::database::DatabaseAdmin::new(state.database.clone());
    let tenants = limit
        .run("list the tenants", admin.list_tenant_schemas())
        .await
        .ok_or_else(|| NO_ANSWER.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    match tenants {
        Ok(tenants) => schemas.extend(tenants),
        Err(e) => {
            // Still sweep the admin schema; the tenants wait for the next tick.
            metrics::counter!(ERRORS_METRIC).increment(1);
            warn!(error = %e, "retention: could not list tenant schemas");
        }
    }

    limit.start_pass(&mut schemas, |s| s);
    for schema in schemas {
        if limit.gave_up() {
            break;
        }
        let resolve = state.tenant_databases.resolve(&schema, &state.database);
        let Some(resolved) = limit.run_part("open the database", &schema, resolve).await else {
            limit.note(&schema, false);
            metrics::counter!(ERRORS_METRIC).increment(1);
            continue;
        };
        let db = match resolved {
            Ok(db) => db,
            Err(e) => {
                metrics::counter!(ERRORS_METRIC).increment(1);
                warn!(schema = %schema, error = %e, "retention: no database for schema");
                continue;
            }
        };
        let (sweep, error) = sweep_schema(&schema, &DAL::new(db), limit, cfg, now).await;
        record(&sweep);
        if let Some(e) = error {
            metrics::counter!(ERRORS_METRIC).increment(1);
            warn!(schema = %schema, error = %e, "retention: pass failed; retrying next tick");
        }
        let removed = sweep.run_history.total() + sweep.outbox_acked + sweep.task_output;
        if removed > 0 {
            info!(
                schema = %schema,
                runs = sweep.run_history.workflow_executions,
                rows = removed,
                outbox_acked = sweep.outbox_acked,
                task_output = sweep.task_output,
                more = sweep.more,
                "retention: removed rows"
            );
        } else {
            debug!(schema = %schema, "retention: nothing to remove");
        }
    }

    // CLOACINA-T-1080: the global outbox, `cloacina_global.delivery_outbox`,
    // through the admin pool. `public`'s own notices were cleared above.
    let global_cfg = RetentionConfig {
        run_history: None,
        ..*cfg
    };
    let (sweep, error) = sweep_schema(
        "(global)",
        &DAL::new(state.database.clone()),
        limit,
        &global_cfg,
        now,
    )
    .await;
    record(&sweep);
    if let Some(e) = error {
        metrics::counter!(ERRORS_METRIC).increment(1);
        warn!(error = %e, "retention: global outbox pass failed; retrying next tick");
    } else if sweep.outbox_acked > 0 {
        info!(
            outbox_acked = sweep.outbox_acked,
            more = sweep.more,
            "retention: removed rows of the global outbox"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// By default, run history and acked outbox rows stay. Task output goes
    /// after 30 days (CLOACINA-T-1091), so the loop runs by default.
    #[test]
    fn defaults_keep_run_history_and_acked_outbox_rows_and_not_task_output() {
        let cfg = RetentionConfig::default();
        assert_eq!(cfg.run_history, None);
        assert_eq!(cfg.outbox_acked, None);
        assert_eq!(cfg.task_output, Some(Duration::from_secs(30 * 86_400)));
        assert_eq!(cfg.interval, Duration::from_secs(300));
        assert!(cfg.enabled());
    }

    #[test]
    fn zero_turns_a_period_off() {
        let cfg = RetentionConfig::from_flags(0, 60, 0, 30);
        assert_eq!(cfg.run_history, None);
        assert_eq!(cfg.outbox_acked, Some(Duration::from_secs(60)));
        assert_eq!(cfg.task_output, None);
        assert!(cfg.enabled());

        let cfg = RetentionConfig::from_flags(7, 0, 0, 30);
        assert_eq!(cfg.run_history, Some(Duration::from_secs(7 * 86_400)));
        assert_eq!(cfg.outbox_acked, None);
        assert!(cfg.enabled());

        // Task output alone, with run history kept for ever.
        let cfg = RetentionConfig::from_flags(0, 0, 2, 30);
        assert_eq!(cfg.task_output, Some(Duration::from_secs(2 * 86_400)));
        assert!(cfg.enabled());

        assert!(!RetentionConfig::from_flags(0, 0, 0, 30).enabled());
    }

    #[test]
    fn interval_is_at_least_one_second_and_huge_values_do_not_overflow() {
        assert_eq!(
            RetentionConfig::from_flags(1, 1, 1, 0).interval,
            Duration::from_secs(1)
        );
        let cfg = RetentionConfig::from_flags(u64::MAX, u64::MAX, u64::MAX, u64::MAX);
        // A period longer than time itself: the cutoff saturates, nothing is
        // old enough, nothing panics.
        let cut = cutoff(chrono::Utc::now(), cfg.run_history.unwrap());
        assert!(cut.0 < chrono::Utc::now() - chrono::Duration::days(365 * 1000));
    }

    #[test]
    fn lock_key_differs_from_the_fleet_control_key() {
        assert_ne!(
            RETENTION_LOCK_KEY,
            crate::autoscaler::leader::FLEET_CONTROL_LOCK_KEY
        );
    }
}
