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

//! The cron check of the scheduler loop.
//!
//! The loop sleeps until the next due cron schedule, at most
//! `cron_poll_interval`. Then it claims the due schedules and hands off one
//! run for each fire time that it takes. The `backfill` module holds the
//! backfill pass of the same check.

use super::Scheduler;
use super::fan_out::StartFailure;
use crate::context::Context;
use crate::cron_evaluator::CronEvaluator;
use crate::dal::unified::schedule::{ClaimedCronFire, CronClaimOutcome, CronFireCandidate};
use crate::database::universal_types::UniversalUuid;
use crate::executor::WorkflowExecutionError;
use crate::models::schedule::{CatchupPolicy, Schedule};
use chrono::{DateTime, Utc};
use std::time::Duration;
use tracing::{debug, error, info, warn};

/// Counts the passes of the cron check in this process. A test uses it to see
/// that a schedule held at its limit does not make the loop spin.
#[cfg(test)]
static CRON_CHECK_PASSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How long the timer-driven cron loop should sleep before its next check
/// (CLOACINA-T-0743), given the next due instant, the current time, and the
/// backstop. It is pure, so tests can check it deterministically:
/// - next due in the future, sooner than the backstop → sleep until it
/// - next due in the future, beyond the backstop → sleep the backstop (re-check)
/// - next due now/past → `ZERO` (fire immediately)
/// - no schedules (`None`) → sleep the backstop
pub(super) fn compute_cron_sleep_delay(
    next_due: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    backstop: Duration,
) -> Duration {
    match next_due {
        Some(t) if t <= now => Duration::ZERO,
        Some(t) => (t - now).to_std().unwrap_or(Duration::ZERO).min(backstop),
        None => backstop,
    }
}

/// Writes the keys that the scheduler owns into the context of a cron run.
/// The keys are `scheduled_time`, `schedule_id`, `schedule_timezone`,
/// `schedule_expression`, and the interval that the run covers
/// (CLOACINA-T-1020). Its start, `interval_start`, is the fire time of the
/// expression before `scheduled_time`; its end, `interval_end`, is
/// `scheduled_time`. Times are RFC 3339 in UTC. On a run of a backfill, also
/// `backfill_id`.
///
/// The cron fire path calls it after it merges the bound params, and it
/// replaces a key that is already there. So on a scheduled run the values of
/// the scheduler win. The cron recovery sweep also uses it, so a recovered
/// run gets the same interval as the run it replaces.
pub(crate) fn stamp_cron_fire_keys(
    context: &mut Context<serde_json::Value>,
    schedule: &Schedule,
    scheduled_time: DateTime<Utc>,
) -> Result<(), WorkflowExecutionError> {
    let cron_expr = schedule.cron_expression.as_deref().unwrap_or("* * * * *");
    let tz = schedule.timezone.as_deref().unwrap_or("UTC");
    let interval_start = CronEvaluator::new(cron_expr, tz)
        .and_then(|evaluator| evaluator.previous_execution(scheduled_time))
        .map_err(|e| WorkflowExecutionError::ExecutionFailed {
            message: format!("Cron evaluation error: {}", e),
        })?;

    let mut keys = vec![
        ("scheduled_time", scheduled_time.to_rfc3339()),
        ("schedule_id", schedule.id.to_string()),
        ("schedule_timezone", tz.to_string()),
        (
            "schedule_expression",
            schedule.cron_expression.clone().unwrap_or_default(),
        ),
        (
            crate::workflow_instance::INTERVAL_START_KEY,
            interval_start.to_rfc3339(),
        ),
        (
            crate::workflow_instance::INTERVAL_END_KEY,
            scheduled_time.to_rfc3339(),
        ),
    ];
    // A run of a backfill also names its backfill (CLOACINA-T-1020).
    if schedule.is_backfill() {
        keys.push((
            crate::workflow_instance::BACKFILL_ID_KEY,
            schedule.id.to_string(),
        ));
    }
    for (key, value) in keys {
        let value = serde_json::Value::String(value);
        if context.update(key, value.clone()).is_err() {
            context
                .insert(key, value)
                .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                    message: format!("Context error: {}", e),
                })?;
        }
    }
    Ok(())
}

/// Schedule lag in seconds (CLOACINA-T-1024): how far in the past the
/// earliest `next_run_at` of the enabled, not paused cron schedules is. 0 when
/// no schedule is due or there is none.
fn schedule_lag_seconds(next_due: Option<DateTime<Utc>>, now: DateTime<Utc>) -> f64 {
    match next_due {
        Some(t) if t < now => (now - t).num_milliseconds() as f64 / 1000.0,
        _ => 0.0,
    }
}

impl Scheduler {
    /// Query the earliest `next_run_at` over enabled cron schedules. On an error
    /// it logs the error and returns "unknown" (`None`). So a transient DB hiccup
    /// falls back to the backstop and does not stall the loop (CLOACINA-T-0743).
    async fn query_next_cron_due(&self) -> Option<DateTime<Utc>> {
        match self.dal.schedule().next_cron_due_time().await {
            Ok(due) => due,
            Err(e) => {
                warn!("Failed to query next cron due time: {}", e);
                None
            }
        }
    }

    /// Set `cloacina_schedule_lag_seconds` from the cached next-due time
    /// (CLOACINA-T-1024). Runs on each base tick and reads no database. The
    /// cache is the earliest `next_run_at` of the enabled, not paused cron
    /// schedules. The loop reads it again after each cron check, each cron
    /// change, and at least once per `cron_poll_interval`. A due schedule that
    /// nobody takes keeps its `next_run_at`, so the gauge grows until it runs.
    pub(super) fn record_schedule_lag(&self, next_due: Option<DateTime<Utc>>) {
        metrics::gauge!(
            "cloacina_schedule_lag_seconds",
            "tenant" => self.dal.tenant_label().to_string(),
        )
        .set(schedule_lag_seconds(next_due, Utc::now()));
    }

    /// The earliest due time of all cron schedules (for the lag gauge), and how
    /// long the cron loop sleeps before its next check.
    ///
    /// With no held schedule, the sleep follows the earliest due time, as
    /// before. A held schedule stays due, so its due time is in the past
    /// (CLOACINA-T-1020). It would make the sleep zero for as long as the loop
    /// holds it. So the sleep then follows the earliest due time of the OTHER
    /// schedules, but no longer than `cron_held_poll_interval`. The others still
    /// fire on time, and the loop looks at the held ones again.
    ///
    /// The loop calls `next_cron_wake` (in the `backfill` module), which
    /// takes this and wakes sooner for a due backfill.
    pub(super) async fn next_live_cron_wake(&self) -> (Option<DateTime<Utc>>, Duration) {
        let next_due = self.query_next_cron_due().await;
        let held: Vec<UniversalUuid> = self.cron_held.lock().iter().copied().collect();
        if held.is_empty() {
            return (next_due, self.cron_sleep_delay(next_due));
        }
        let delay = match self.dal.schedule().next_cron_due_time_excluding(held).await {
            Ok(others_due) => self
                .cron_sleep_delay(others_due)
                .min(self.config.cron_held_poll_interval),
            Err(e) => {
                warn!("Failed to query next cron due time: {}", e);
                self.config.cron_held_poll_interval
            }
        };
        (next_due, delay)
    }

    /// How long to sleep before the next cron check, given the cached next-due
    /// instant. When it has a due time sooner than the backstop, it sleeps
    /// exactly until then. Else it caps the sleep at `cron_poll_interval`
    /// (the backstop), so the loop still checks again periodically. A due time
    /// in the past gives `ZERO` (fire immediately). (CLOACINA-T-0743)
    fn cron_sleep_delay(&self, next_due: Option<DateTime<Utc>>) -> Duration {
        compute_cron_sleep_delay(next_due, Utc::now(), self.config.cron_poll_interval)
    }

    /// Checks for due cron schedules and executes them. It runs the backfill
    /// pass first.
    // Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn check_and_execute_cron_schedules(
        &self,
    ) -> Result<(), WorkflowExecutionError> {
        let now = Utc::now();
        debug!("Checking for due cron schedules at {}", now);
        #[cfg(test)]
        CRON_CHECK_PASSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        // The due backfills: schedule rows of their own type, with their own
        // pass (CLOACINA-T-1020, see the `backfill` module).
        self.check_and_execute_backfills(now).await;

        let due_schedules = self
            .dal
            .schedule()
            .get_due_cron_schedules(now)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: e.to_string(),
            })?;

        // A held schedule that is no longer due (disabled, paused, deleted,
        // or moved on by another scheduler) is no longer held.
        {
            let mut held = self.cron_held.lock();
            if !held.is_empty() {
                held.retain(|id| due_schedules.iter().any(|schedule| schedule.id == *id));
            }
        }

        if due_schedules.is_empty() {
            debug!("No due cron schedules found");
            return Ok(());
        }

        info!("Found {} due cron schedule(s)", due_schedules.len());

        // Process each due schedule on its own task (CLOACINA-T-0743). The handoff
        // `executor.execute(...)` blocks until the workflow runs, so processing
        // sequentially made a second schedule due at the same instant wait for
        // the first workflow's entire execution before it was even picked up
        // (observed: ~3–10s, the first workflow's run time). Spawning keeps the
        // scheduler loop non-blocking ("move on immediately" per this module's
        // contract) so co-due schedules dispatch concurrently and the loop
        // returns to its sleep immediately. Per-row `claim_and_update_cron` is
        // atomic, so concurrent processing of distinct schedules is safe.
        for schedule in due_schedules {
            let this = self.clone();
            tokio::spawn(async move {
                if let Err(e) = this.process_cron_schedule(&schedule, now).await {
                    error!("Failed to process cron schedule {}: {}", schedule.id, e);
                }
            });
        }

        Ok(())
    }

    /// Processes one due cron schedule: takes its next fire times and hands
    /// each run off. It does not wait for a run to end.
    ///
    /// The claim (`ScheduleDAL::claim_cron_fires`) decides how many fire times
    /// this pass takes. It takes all of them, or as many as the limit on active
    /// runs allows. The schedule row moves only past the fires that the pass
    /// took. So with `run_all`, a backlog larger than `max_catchup_executions`,
    /// or larger than the limit, stays due. The next pass goes on with it,
    /// oldest first (CLOACINA-T-1020).
    // Cognitive complexity 85 (limit 25), 8 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn process_cron_schedule(
        &self,
        schedule: &Schedule,
        now: DateTime<Utc>,
    ) -> Result<(), WorkflowExecutionError> {
        debug!(
            "Processing cron schedule: {} (workflow: {})",
            schedule.id, schedule.workflow_name
        );

        // Check active time window
        if !self.is_cron_schedule_active(schedule, now) {
            debug!(
                "Cron schedule {} is outside its active time window, skipping",
                schedule.id
            );
            return Ok(());
        }

        let Some(expected_next_run) = schedule.next_run_at.map(|t| t.0) else {
            return Ok(());
        };

        // No fire is taken for a workflow that this runner does not know
        // (CLOACINA-T-1041). When a runner starts, the schedule row of a
        // package is there before the reconciler has loaded the package. A
        // fire taken then cannot start its run and is lost. The schedule
        // stays due, with the schedules that are held: the loop looks at it
        // again each `cron_held_poll_interval` and on each cron change, and
        // takes the fire once the workflow is loaded.
        if self.runtime.get_workflow(&schedule.workflow_name).is_none() {
            if self.cron_held.lock().insert(schedule.id) {
                warn!(
                    "Cron schedule {} is due but its workflow '{}' is not loaded; it stays due",
                    schedule.id, schedule.workflow_name
                );
            }
            return Ok(());
        }

        // The fire times this pass wants, with the schedule times for each.
        let candidates = self.cron_fire_candidates(schedule, now)?;
        if candidates.is_empty() {
            debug!(
                "No execution times calculated for cron schedule {}",
                schedule.id
            );
            return Ok(());
        }

        let outcome = self
            .dal
            .schedule()
            .claim_cron_fires(
                schedule.id,
                now,
                expected_next_run,
                candidates.clone(),
                self.max_active_runs(schedule),
            )
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: e.to_string(),
            })?;

        let claimed = match outcome {
            CronClaimOutcome::Claimed(claimed) => claimed,
            CronClaimOutcome::NotClaimed => {
                debug!(
                    "Cron schedule {} was already claimed by another instance",
                    schedule.id
                );
                return Ok(());
            }
            CronClaimOutcome::AtLimit { active } => {
                debug!(
                    "Cron schedule {} has {} active run(s), its limit; it stays due",
                    schedule.id, active
                );
                self.cron_held.lock().insert(schedule.id);
                return Ok(());
            }
        };
        self.cron_held.lock().remove(&schedule.id);

        info!(
            "Successfully claimed cron schedule {} for {} execution(s)",
            schedule.id,
            claimed.len()
        );

        for (index, fire) in claimed.iter().enumerate() {
            let audit_record_id = fire.schedule_execution_id;
            let scheduled_time = fire.scheduled_time;

            // Hand off to the workflow executor (async — the execution id
            // exists as soon as the handoff is accepted). The schedule
            // execution row was written by the claim, before the handoff.
            match self
                .execute_cron_workflow(schedule, scheduled_time, audit_record_id)
                .await
            {
                Ok(handle) => {
                    let workflow_execution_id = UniversalUuid(handle.execution_id);

                    // Link the row AT HANDOFF (CLOACINA-T-0914 finding 5), so
                    // cron_recovery reads the live workflow execution and
                    // does not take a long run for a lost handoff.
                    if let Err(e) = self
                        .dal
                        .schedule_execution()
                        .update_workflow_execution_id(audit_record_id, workflow_execution_id)
                        .await
                    {
                        error!(
                            "Failed to link audit record {} to workflow execution {} for cron schedule {}: {}",
                            audit_record_id, workflow_execution_id, schedule.id, e
                        );
                    }

                    info!(
                        "Handed off workflow {} for cron schedule {} (scheduled: {})",
                        schedule.workflow_name, schedule.id, scheduled_time
                    );

                    // Mark the row complete when the run ends, on a task of
                    // its own: this function does not wait for the run. The
                    // limit on active runs is what keeps the runs of a
                    // `run_all` backlog from all starting at once.
                    let this = self.clone();
                    let schedule_id = schedule.id;
                    let workflow_name = schedule.workflow_name.clone();
                    tokio::spawn(async move {
                        this.complete_cron_execution_when_done(
                            schedule_id,
                            audit_record_id,
                            workflow_execution_id,
                            &workflow_name,
                        )
                        .await;
                    });
                }
                Err(e) => {
                    // The unload of the package (CLOACINA-T-1697) or a pause
                    // (CLOACINA-T-1772) came between the claim and the start
                    // of the run.
                    if StartFailure::of(&e) == StartFailure::Held
                        && self
                            .return_fires(schedule, &candidates, &claimed, index)
                            .await
                    {
                        self.cron_held.lock().insert(schedule.id);
                        return Ok(());
                    }
                    if self.stays_open(schedule, scheduled_time, &e) {
                        continue;
                    }
                    error!(
                        "Failed to execute workflow {} for cron schedule {} (scheduled: {}): {}",
                        schedule.workflow_name, schedule.id, scheduled_time, e
                    );
                    // Mark execution complete (failed) so cron_recovery does not
                    // treat it as lost and retry it indefinitely.
                    if let Err(e) = self
                        .dal
                        .schedule_execution()
                        .complete(audit_record_id, Utc::now())
                        .await
                    {
                        warn!(
                            "Failed to mark cron schedule execution {} complete after failure: {}",
                            audit_record_id, e
                        );
                    }
                    // The slot of this run is free again.
                    self.cron_change.notify_one();
                }
            }
        }

        Ok(())
    }

    /// Gives the fires of a claim from `from` on back to the schedule
    /// (CLOACINA-T-1697). It is for fires whose workflow this runner does not
    /// know any more, or whose runs a pause holds. The first of them is then due
    /// again. Returns `false` when it did not give them back, for example
    /// because another claim moved the schedule.
    pub(super) async fn return_fires(
        &self,
        schedule: &Schedule,
        candidates: &[CronFireCandidate],
        claimed: &[ClaimedCronFire],
        from: usize,
    ) -> bool {
        let last_run = match from.checked_sub(1) {
            Some(before) => Some(candidates[before].last_run_at),
            None => schedule.last_run_at.map(|t| t.0),
        };
        let next_run = claimed[from].scheduled_time;
        let returned = self
            .dal
            .schedule()
            .return_cron_fires(
                schedule.id,
                claimed[from..]
                    .iter()
                    .map(|fire| fire.schedule_execution_id)
                    .collect(),
                candidates[claimed.len() - 1].next_run_at,
                last_run,
                next_run,
            )
            .await;
        match returned {
            Ok(true) => {
                warn!(
                    "Schedule {}: an unload or a pause of its workflow '{}' came before the run \
                     of {} started; the schedule stays due",
                    schedule.id, schedule.workflow_name, next_run
                );
                true
            }
            Ok(false) => false,
            Err(e) => {
                warn!(
                    "Schedule {}: the fire {} was not given back: {}",
                    schedule.id, next_run, e
                );
                false
            }
        }
    }

    /// Tells if the cron recovery gives this fire its run (CLOACINA-T-1764).
    /// Then its row must stay open. It is so for a fire with no loaded workflow
    /// or with a pause, when another replica took a later fire. The method
    /// [`Self::return_fires`] did not give it back. It is also so after a
    /// database error.
    ///
    /// The recovery starts the run with the id of the row. So a start that the
    /// database recorded in spite of the error gets no second run.
    pub(super) fn stays_open(
        &self,
        schedule: &Schedule,
        scheduled_time: DateTime<Utc>,
        error: &WorkflowExecutionError,
    ) -> bool {
        let stays = self.has_cron_recovery && StartFailure::of(error) != StartFailure::Final;
        if stays {
            warn!(
                "Schedule {}: the run of workflow '{}' for {} did not start; \
                 the cron recovery starts it: {}",
                schedule.id, schedule.workflow_name, scheduled_time, error
            );
        }
        stays
    }

    /// Waits for a cron-fired workflow execution to reach a terminal state, and
    /// marks its schedule execution row complete. Then it wakes the cron loop
    /// (CLOACINA-T-1020). So a schedule held at its limit on active runs takes
    /// its next fire at once.
    ///
    /// Runs on its own Tokio task. The wait can give up, on shutdown or when it
    /// cannot read the status. Then the row stays open and linked. The claim
    /// does not count a row whose run is terminal, and the cron recovery sweep
    /// marks such a row complete.
    async fn complete_cron_execution_when_done(
        &self,
        schedule_id: UniversalUuid,
        schedule_execution_id: UniversalUuid,
        workflow_execution_id: UniversalUuid,
        workflow_name: &str,
    ) {
        self.complete_trigger_execution_when_done(
            schedule_execution_id,
            workflow_execution_id,
            workflow_name,
        )
        .await;
        self.cron_held.lock().remove(&schedule_id);
        self.cron_change.notify_one();
    }

    /// The limit on active runs of a cron schedule. `None` is no limit.
    ///
    /// The declared `max_active_runs` of the schedule, or else the default
    /// of its catch-up policy: one for `run_all`, none for `skip`. See
    /// [`effective_max_active_runs`](crate::models::schedule::effective_max_active_runs).
    pub(super) fn max_active_runs(&self, schedule: &Schedule) -> Option<i64> {
        crate::models::schedule::effective_max_active_runs(
            schedule.catchup_policy.as_deref(),
            schedule.max_active_runs,
        )
    }

    /// Checks if a cron schedule is within its active time window.
    fn is_cron_schedule_active(&self, schedule: &Schedule, now: DateTime<Utc>) -> bool {
        if let Some(start) = &schedule.start_date
            && now < start.0
        {
            return false;
        }
        if let Some(end) = &schedule.end_date
            && now > end.0
        {
            return false;
        }
        true
    }

    /// The fire times that a pass over a due schedule wants, oldest first. Each
    /// comes with the times that the schedule row gets when it is the last fire
    /// taken.
    ///
    /// * `skip`: one fire, at the due time of the schedule. The row moves to
    ///   the next fire after `now`, so the scheduler skips the fire times that it
    ///   missed in between.
    /// * `run_all`: each fire time after the last one taken (`last_run_at`,
    ///   or `created_at` for a schedule that never ran) and before `now`. At
    ///   most `max_catchup_executions` of them. After fire `F` the row has
    ///   `last_run_at = F` and `next_run_at` = the fire after `F`. When that
    ///   is in the past, the schedule stays due, and the next pass starts at
    ///   `F`. Nothing beyond the batch gets lost (CLOACINA-T-1020).
    fn cron_fire_candidates(
        &self,
        schedule: &Schedule,
        now: DateTime<Utc>,
    ) -> Result<Vec<CronFireCandidate>, WorkflowExecutionError> {
        let to_err =
            |e: crate::cron_evaluator::CronError| WorkflowExecutionError::ExecutionFailed {
                message: format!("Cron evaluation error: {}", e),
            };
        let cron_expr = schedule.cron_expression.as_deref().unwrap_or("* * * * *");
        let tz = schedule.timezone.as_deref().unwrap_or("UTC");
        let evaluator = CronEvaluator::new(cron_expr, tz).map_err(to_err)?;

        let policy_str = schedule.catchup_policy.as_deref().unwrap_or("skip");
        match CatchupPolicy::from(policy_str.to_string()) {
            CatchupPolicy::Skip => {
                let scheduled_time = schedule.next_run_at.map(|t| t.0).unwrap_or(now);
                Ok(vec![CronFireCandidate {
                    scheduled_time,
                    last_run_at: now,
                    next_run_at: evaluator.next_execution(now).map_err(to_err)?,
                }])
            }
            CatchupPolicy::RunAll => {
                let start_time = schedule
                    .last_run_at
                    .map(|t| t.0)
                    .unwrap_or(schedule.created_at.0);

                // At least one: a batch of zero would take nothing and leave
                // the schedule due for good.
                let batch = self.config.max_catchup_executions.max(1);
                let missed = evaluator
                    .executions_between(start_time, now, batch)
                    .map_err(to_err)?;

                if missed.len() >= batch {
                    debug!(
                        "Cron schedule {} has at least {} missed fire(s); this pass takes at most that many and the schedule stays due",
                        schedule.id, batch
                    );
                }

                let mut candidates = Vec::with_capacity(missed.len());
                for (index, fire) in missed.iter().enumerate() {
                    let next_run_at = match missed.get(index + 1) {
                        Some(next) => *next,
                        None => evaluator.next_execution(*fire).map_err(to_err)?,
                    };
                    candidates.push(CronFireCandidate {
                        scheduled_time: *fire,
                        last_run_at: *fire,
                        next_run_at,
                    });
                }
                Ok(candidates)
            }
        }
    }

    /// Executes a cron workflow: hands it off to the workflow executor.
    ///
    /// Returns the execution handle. So the caller can link the audit record at
    /// handoff (the execution id exists at once), and wait for completion apart
    /// (CLOACINA-T-0914 finding 5).
    ///
    /// The run gets the id of the audit record of its fire. So when the process
    /// stops before the link, the cron recovery finds the run by that id and
    /// starts no second one (CLOACINA-T-1765).
    pub(super) async fn execute_cron_workflow(
        &self,
        schedule: &Schedule,
        scheduled_time: DateTime<Utc>,
        schedule_execution_id: UniversalUuid,
    ) -> Result<crate::executor::WorkflowExecution, WorkflowExecutionError> {
        let mut context = Context::new();
        // COLLIERY-I-0115: a named instance's bound params are delivered as
        // flat context keys; the reserved scheduler keys below are stamped
        // AFTER (merge skips them), so a binding can never spoof them.
        if let Some(ref params_json) = schedule.params {
            crate::workflow_instance::merge_instance_params(&mut context, params_json).map_err(
                |e| WorkflowExecutionError::ExecutionFailed {
                    message: format!("instance params merge: {}", e),
                },
            )?;
        }
        stamp_cron_fire_keys(&mut context, schedule, scheduled_time)?;

        info!(
            "Executing workflow '{}' for cron schedule {} (scheduled time: {})",
            schedule.workflow_name, schedule.id, scheduled_time
        );

        // CLOACINA-T-1123: a schedule created with a priority gives the run
        // that priority, held to its creator's limit at this fire.
        let handle = self
            .executor
            .execute_async_as(
                schedule_execution_id.0,
                &schedule.workflow_name,
                context,
                crate::execution_planner::RunPriority::fired_by(schedule.id.0),
                None,
            )
            .await?;

        debug!(
            "Successfully handed off workflow '{}' to executor (execution_id: {})",
            schedule.workflow_name, handle.execution_id
        );

        Ok(handle)
    }
}

#[cfg(test)]
mod tests;
