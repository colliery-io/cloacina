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

//! The trigger check of the scheduler loop.
//!
//! On each tick, the loop polls each enabled trigger whose poll interval has
//! passed. It does not poll a trigger whose workflow is not in the runtime
//! (CLOACINA-T-1641). A poll runs off the loop. When the trigger fires, the scheduler
//! hands off a run of its workflow, and of each other workflow that the
//! trigger fires. This module also holds the trigger API of the scheduler.

use super::fan_out::{KEPT_FIRE_READ_INTERVAL, StartFailure};
use super::{CronHeldSet, Scheduler};
use crate::context::Context;
use crate::database::universal_types::UniversalUuid;
use crate::error::ValidationError;
use crate::executor::WorkflowExecutionError;
use crate::models::schedule::{NewSchedule, NewScheduleExecution, Schedule};
use crate::trigger::{CursorSave, Trigger, TriggerError, TriggerResult};
use chrono::{DateTime, Utc};
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};

/// How often the completion accounting of a trigger-fired run reads the
/// status of its workflow execution (CLOACINA-T-1019).
const TRIGGER_COMPLETION_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How many status reads in a row may fail before the completion accounting
/// of a trigger-fired run gives up and leaves the row open (CLOACINA-T-1019).
const TRIGGER_COMPLETION_MAX_READ_ERRORS: u32 = 20;

/// How often a kept fire looks for its workflow again
/// (CLOACINA-T-1713).
pub(super) const KEPT_FIRE_CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// A trigger that is due and waits for the load of its workflow or of its
/// code (CLOACINA-T-1641).
#[derive(Clone)]
pub(super) struct WaitingTrigger {
    /// When the scheduler first found the trigger due and not loaded.
    since: Instant,
    /// The wait passed its limit, and the schedule row has the reason.
    reported: bool,
}

/// Takes a trigger schedule out of the set of polls in flight when its poll
/// task ends, also when the task panics (CLOACINA-T-1077).
struct PollInFlight {
    set: CronHeldSet,
    id: UniversalUuid,
}

impl Drop for PollInFlight {
    fn drop(&mut self) {
        self.set.lock().remove(&self.id);
    }
}

/// What happens to a fire that waits for its workflow (CLOACINA-T-1713).
enum KeptFire {
    /// The workflow is there: start its run, with this schedule row.
    Start(Box<Schedule>),
    /// The runtime does not have the workflow, or a pause holds the trigger.
    Wait,
    /// The trigger does not exist any more.
    End,
}

/// The answer of one trigger poll (CLOACINA-T-1307).
struct TriggerPoll {
    /// Fire or skip.
    result: TriggerResult,
    /// The cursor the trigger returned. `None`: it returned none, and the
    /// stored cursor stays. JSON `null` clears it.
    cursor: Option<serde_json::Value>,
}

/// A fire on its way to its run.
struct Fire {
    /// The context of the trigger, as JSON.
    context: String,
    /// The hash of the context, for the check for an active execution.
    context_hash: String,
    /// The new cursor, if the poll returned one.
    cursor: Option<CursorSave>,
    /// The id of the run. Each try has the same id, so a fire starts one run
    /// (CLOACINA-T-1747).
    run_id: uuid::Uuid,
    /// The open `schedule_executions` row of an earlier try, when the
    /// database refused its end. The next try uses it again: as a different
    /// open row, it would stop the fire.
    open_row: Option<UniversalUuid>,
}

/// A try to start the run of a fire that failed.
struct FailedStart {
    message: String,
    failure: StartFailure,
}

/// The cursor change to save after a poll (CLOACINA-T-1308). It is `None`
/// when the trigger returned the cursor it got, so there is nothing to write.
/// Else it is the new cursor, with JSON `null` for "no cursor", which clears
/// the stored one.
fn cursor_change(
    last: Option<serde_json::Value>,
    next: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    if next == last {
        None
    } else {
        Some(next.unwrap_or(serde_json::Value::Null))
    }
}

impl Scheduler {
    /// Checks all enabled triggers and processes those that are due.
    // Cognitive complexity 43 (limit 25), 8 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn check_and_process_triggers(
        &mut self,
    ) -> Result<(), WorkflowExecutionError> {
        debug!("Checking trigger schedules");

        let schedules = self
            .dal
            .schedule()
            .get_enabled_triggers()
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get trigger schedules: {}", e),
            })?;

        if schedules.is_empty() {
            debug!("No enabled trigger schedules found");
            return Ok(());
        }

        let now = Instant::now();
        self.triggers_waiting
            .retain(|id, _| schedules.iter().any(|schedule| schedule.id == *id));

        for schedule in schedules {
            let trigger_name = schedule
                .trigger_name
                .as_deref()
                .unwrap_or("unknown")
                .to_string();

            // Check if this trigger is due for polling
            let poll_interval = schedule
                .poll_interval()
                .unwrap_or(self.config.trigger_base_poll_interval);
            let last_poll = self.last_poll_times.get(&trigger_name);

            let should_poll = match last_poll {
                Some(last) => now.duration_since(*last) >= poll_interval,
                None => true,
            };

            if !should_poll {
                continue;
            }

            // No poll for a workflow that this runner does not know
            // (CLOACINA-T-1641), as for a cron fire (CLOACINA-T-1041). The
            // load of a package writes the schedule row of a trigger and
            // registers the trigger before the workflow, and a runner that
            // starts has the row before the package. A fire taken then
            // cannot start its run and is lost. The trigger stays due: the
            // loop looks at it again on each tick, and polls it once the
            // workflow is loaded.
            //
            // The same for the trigger itself (CLOACINA-T-1697): its row is
            // there while a new version of its package loads, and its workflow
            // can be in another package.
            if self.runtime.get_workflow(&schedule.workflow_name).is_none() {
                let missing = format!("workflow '{}'", schedule.workflow_name);
                self.wait_for_load(&schedule, &trigger_name, &missing, now)
                    .await;
                continue;
            }
            if self.runtime.get_trigger(&trigger_name).is_none() {
                self.wait_for_load(&schedule, &trigger_name, "its code", now)
                    .await;
                continue;
            }
            self.triggers_waiting.remove(&schedule.id);

            // CLOACINA-T-1077: a poll still running at its next interval is
            // not started again; the next interval is skipped.
            if self.polls_in_flight.lock().contains(&schedule.id) {
                debug!(
                    "Trigger '{}': its last poll is still running; this interval is skipped",
                    trigger_name
                );
                metrics::counter!("cloacina_trigger_polls_total", "outcome" => "in_flight")
                    .increment(1);
                self.last_poll_times.insert(trigger_name, now);
                continue;
            }

            // CLOACINA-T-1077: take the poll in the database, so that of two
            // schedulers on one database (server replicas) one polls.
            let claimed = self
                .dal
                .schedule()
                .claim_trigger_poll(
                    schedule.id,
                    schedule.last_poll_at.map(DateTime::<Utc>::from),
                    Utc::now(),
                    poll_interval,
                )
                .await;
            self.last_poll_times.insert(trigger_name.clone(), now);
            match claimed {
                Ok(true) => {}
                Ok(false) => {
                    debug!(
                        "Trigger '{}': not due in the database, or polled by another scheduler",
                        trigger_name
                    );
                    continue;
                }
                Err(e) => {
                    warn!("Trigger '{}': poll claim failed: {}", trigger_name, e);
                    continue;
                }
            }

            // The poll runs off the loop: a poll waits for its trigger (on an
            // agent, for a server), and the loop must not wait with it.
            self.polls_in_flight.lock().insert(schedule.id);
            let guard = PollInFlight {
                set: self.polls_in_flight.clone(),
                id: schedule.id,
            };
            let this = self.clone();
            tokio::spawn(async move {
                let _guard = guard;
                if let Err(e) = this.process_trigger(&schedule).await {
                    error!("Failed to process trigger '{}': {}", trigger_name, e);
                }
            });
        }

        Ok(())
    }

    /// Notes that a due trigger waits for the load of `missing`, its workflow
    /// or its code (CLOACINA-T-1641).
    ///
    /// The first tick of a wait logs a warning. A wait is normal for the time
    /// of a package load. A wait longer than `trigger_poll_timeout` is not a
    /// load. The scheduler then logs an error once and writes the reason on
    /// the schedule row, where the trigger list shows it. The trigger still
    /// waits. The first poll after the load clears the reason.
    async fn wait_for_load(
        &mut self,
        schedule: &Schedule,
        trigger_name: &str,
        missing: &str,
        now: Instant,
    ) {
        let limit = self.config.trigger_poll_timeout;
        let waiting = self.triggers_waiting.entry(schedule.id).or_insert_with(|| {
            warn!(
                "Trigger '{}' is due but {} is not loaded; it is not polled",
                trigger_name, missing
            );
            WaitingTrigger {
                since: now,
                reported: false,
            }
        });
        if waiting.reported || now.duration_since(waiting.since) < limit {
            return;
        }
        waiting.reported = true;
        let reason = format!("{missing} is not loaded; the trigger is not polled");
        error!(
            "Trigger '{}' waited {:?} for a load: {}",
            trigger_name, limit, reason
        );
        self.record_poll_error(schedule, Some(reason)).await;
    }

    /// Record the reason a poll gave no answer, or clear the one of an
    /// earlier poll (CLOACINA-T-1077).
    async fn record_poll_error(&self, schedule: &Schedule, error: Option<String>) {
        if error.is_none() && schedule.last_poll_error.is_none() {
            return;
        }
        if let Err(e) = self
            .dal
            .schedule()
            .set_last_poll_error(schedule.id, error)
            .await
        {
            warn!(
                "Failed to record the poll result of trigger {:?}: {}",
                schedule.trigger_name, e
            );
        }
    }

    /// Processes a single trigger schedule.
    async fn process_trigger(&self, schedule: &Schedule) -> Result<(), TriggerError> {
        let trigger_name = schedule.trigger_name.as_deref().unwrap_or("unknown");

        debug!(
            "Processing trigger '{}' (workflow: {})",
            trigger_name, schedule.workflow_name
        );

        // Get the trigger instance from the scoped runtime
        let polled = match self.runtime.get_trigger(trigger_name) {
            Some(trigger) => self.poll_trigger(trigger.as_ref(), schedule).await,
            None => Err(TriggerError::TriggerNotFound {
                name: trigger_name.to_string(),
            }),
        };
        self.apply_poll(schedule, polled).await
    }

    /// Polls a trigger once, with its time limit, and gives its answer.
    ///
    /// The trigger cursor (CLOACINA-T-1307, CLOACINA-T-1308): the poll reads the
    /// last cursor from the schedule row and gives it to the trigger.
    /// The field [`TriggerPoll::cursor`] holds the change to the cursor that the trigger
    /// returns (see [`cursor_change`]).
    async fn poll_trigger(
        &self,
        trigger: &dyn Trigger,
        schedule: &Schedule,
    ) -> Result<TriggerPoll, TriggerError> {
        let trigger_name = schedule.trigger_name.as_deref().unwrap_or("unknown");
        let last_cursor = schedule.trigger_cursor_value()?;

        // Poll the trigger with timeout. A trigger whose poll runs on an
        // agent says how long the server waits for the answer
        // (CLOACINA-T-1077). `last_poll_at` was set by the claim.
        let wait = trigger
            .poll_wait()
            .unwrap_or(self.config.trigger_poll_timeout);
        match tokio::time::timeout(wait, trigger.poll_with_cursor(last_cursor.clone())).await {
            Ok(Ok((result, next))) => Ok(TriggerPoll {
                result,
                cursor: cursor_change(last_cursor, next),
            }),
            Ok(Err(e)) => Err(TriggerError::from(e)),
            Err(_) => Err(TriggerError::PollError {
                message: format!("Trigger '{}' poll timed out after {:?}", trigger_name, wait),
            }),
        }
    }

    /// Acts on the answer of one poll. It records a failed poll, saves the
    /// cursor of a skip, or fires the workflow and saves the cursor with the
    /// run (CLOACINA-T-1307). A failed poll, a cursor over the limit, or a
    /// fire that fails keeps the old cursor.
    ///
    /// A new version of a package can unload the workflow during the poll, and
    /// the database can refuse the start. A fire with no new cursor then waits
    /// for the load (CLOACINA-T-1713) or for the database (CLOACINA-T-1747). A
    /// fire with one does not wait: the next poll gets the old cursor and sees
    /// the same rows.
    // Over the limit of cognitive complexity from the tracing macro calls:
    // Clippy counts the branches in each macro expansion.
    #[allow(clippy::cognitive_complexity)]
    async fn apply_poll(
        &self,
        schedule: &Schedule,
        polled: Result<TriggerPoll, TriggerError>,
    ) -> Result<(), TriggerError> {
        let trigger_name = schedule.trigger_name.as_deref().unwrap_or("unknown");

        // A cursor over the limit fails the poll.
        let polled = polled.and_then(|poll| {
            let cursor = match &poll.cursor {
                Some(value) => Some(CursorSave {
                    schedule_id: schedule.id,
                    cursor: crate::trigger::cursor::encode_cursor(value)?,
                }),
                None => None,
            };
            Ok((poll.result, cursor))
        });
        let (poll_result, cursor) = match polled {
            Ok(answer) => {
                self.record_poll_error(schedule, None).await;
                answer
            }
            Err(e) => {
                error!("Trigger '{}' poll error: {}", trigger_name, e);
                self.record_poll_error(schedule, Some(e.to_string())).await;
                metrics::counter!("cloacina_trigger_polls_total", "outcome" => "error")
                    .increment(1);
                return Err(e);
            }
        };

        // Check if trigger should fire
        if !poll_result.should_fire() {
            debug!("Trigger '{}' returned Skip", trigger_name);
            metrics::counter!("cloacina_trigger_polls_total", "outcome" => "skip").increment(1);
            return self.save_skip_cursor(cursor).await;
        }
        metrics::counter!("cloacina_trigger_polls_total", "outcome" => "fire").increment(1);

        // Compute context hash for deduplication
        let context_hash = poll_result.context_hash();
        let not_scheduled = |schedule: &Schedule, message: String| {
            error!(
                "Failed to execute workflow '{}' for trigger '{}': {}",
                schedule.workflow_name, trigger_name, message
            );
            TriggerError::WorkflowSchedulingFailed {
                workflow: schedule.workflow_name.clone(),
                message,
            }
        };
        let context = poll_result
            .into_context()
            .unwrap_or_else(Context::new)
            .to_json()
            .map_err(|e| not_scheduled(schedule, e.to_string()))?;
        let mut fire = Fire {
            context,
            context_hash,
            cursor,
            run_id: uuid::Uuid::new_v4(),
            open_row: None,
        };

        let mut schedule = schedule.clone();
        let mut refused_since: Option<Instant> = None;
        loop {
            let failed = match self.start_fire(&schedule, trigger_name, &mut fire).await {
                Ok(()) => return Ok(()),
                Err(failed) => failed,
            };
            let pause = match failed.failure {
                _ if fire.cursor.is_some() => None,
                StartFailure::NotLoaded => Some(KEPT_FIRE_CHECK_INTERVAL),
                StartFailure::Database => match refused_since {
                    None => {
                        refused_since = Some(Instant::now());
                        Some(KEPT_FIRE_CHECK_INTERVAL)
                    }
                    Some(since) if since.elapsed() < self.failed_start_limit => {
                        Some(KEPT_FIRE_READ_INTERVAL)
                    }
                    Some(_) => None,
                },
                StartFailure::Final => None,
            };
            if let Some(pause) = pause {
                warn!(
                    "Trigger '{}' fired, but the run of its workflow '{}' did not start; \
                     the fire waits: {}",
                    trigger_name, schedule.workflow_name, failed.message
                );
                if let Some(loaded) = self.wait_with_fire(&schedule, trigger_name, pause).await {
                    schedule = loaded;
                    continue;
                }
            }
            return Err(not_scheduled(&schedule, failed.message));
        }
    }

    /// Opens the `schedule_executions` row of a fire, and gives its id. It
    /// gives `None` when the context has an active execution. The fire then
    /// starts no run, and the server saves its cursor as for a skip.
    async fn open_fire_row(
        &self,
        schedule: &Schedule,
        trigger_name: &str,
        fire: &Fire,
    ) -> Result<Option<UniversalUuid>, TriggerError> {
        // Check for duplicate active execution (unless allow_concurrent)
        if !schedule.allows_concurrent()
            && self
                .dal
                .schedule_execution()
                .has_active_execution(schedule.id, &fire.context_hash)
                .await
                .map_err(|e| TriggerError::ConnectionPool(e.to_string()))?
        {
            debug!(
                "Trigger '{}' has active execution with same context hash, skipping",
                trigger_name
            );
            // The run in flight has this context: the poll's work is
            // taken, so its cursor is saved as for a skip.
            self.save_skip_cursor(fire.cursor.clone()).await?;
            return Ok(None);
        }
        info!(
            "Trigger '{}' fired, scheduling workflow '{}'",
            trigger_name, schedule.workflow_name
        );
        // Create execution audit record before handoff
        self.create_trigger_execution_audit(schedule.id, &fire.context_hash)
            .await
            .map(|row| Some(row.id))
    }

    /// Makes one try to start the run of a fire.
    async fn start_fire(
        &self,
        schedule: &Schedule,
        trigger_name: &str,
        fire: &mut Fire,
    ) -> Result<(), FailedStart> {
        let row = match fire.open_row {
            Some(row) => row,
            None => match self.open_fire_row(schedule, trigger_name, fire).await {
                Ok(Some(row)) => row,
                Ok(None) => return Ok(()),
                Err(e) => {
                    return Err(FailedStart {
                        message: e.to_string(),
                        failure: StartFailure::Database,
                    });
                }
            },
        };

        // Hand off to the workflow executor. The handoff does not wait for
        // the run: a wait here would hold the one scheduler loop, and with
        // it every other trigger poll and cron fire, for the length of the
        // run (CLOACINA-T-1019).
        let handoff = match Context::from_json(fire.context.clone()) {
            Ok(context) => {
                self.execute_trigger_workflow(schedule, context, fire.run_id, fire.cursor.clone())
                    .await
            }
            Err(e) => Err(WorkflowExecutionError::ExecutionFailed {
                message: format!("Context error: {}", e),
            }),
        };
        let error = match handoff {
            Ok(workflow_execution_id) => {
                info!(
                    "Successfully scheduled workflow '{}' for trigger '{}' (execution: {})",
                    schedule.workflow_name, trigger_name, workflow_execution_id
                );
                self.record_fired(schedule, trigger_name, row, workflow_execution_id)
                    .await;
                return Ok(());
            }
            Err(e) => e,
        };

        // Mark execution as completed (failed). A kept fire makes a new
        // row at its next start: an open row would hold back each later
        // fire with this context after a stop of the server.
        let ended = self
            .dal
            .schedule_execution()
            .complete(row, Utc::now())
            .await;
        fire.open_row = ended.is_err().then_some(row);
        if let Err(e) = ended {
            warn!(
                "Failed to mark schedule execution as completed after failure: {}",
                e
            );
        }
        Err(FailedStart {
            message: error.to_string(),
            failure: StartFailure::of(&error),
        })
    }

    /// Holds a fire whose workflow left the runtime before its run started
    /// (CLOACINA-T-1713), or whose start the database refused. The wait ends
    /// after `pause`, when the runtime has the workflow. The function gives
    /// the schedule as it is then, because a new version can name another
    /// workflow for the trigger. It gives `None` when the trigger does not
    /// exist any more, or when the scheduler stops. The fire ends then with no
    /// run.
    ///
    /// A pause of the trigger holds the fire until the resume. The caller has
    /// the mark of a poll in flight, so this scheduler does not poll the
    /// trigger again.
    async fn wait_with_fire(
        &self,
        schedule: &Schedule,
        trigger_name: &str,
        mut pause: Duration,
    ) -> Option<Schedule> {
        let mut shutdown = self.shutdown.clone();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                _ = shutdown.wait_for(|stop| *stop) => return None,
            }
            pause = KEPT_FIRE_CHECK_INTERVAL;
            match self.kept_fire(schedule.id, trigger_name).await {
                Ok(KeptFire::Start(row)) => return Some(*row),
                Ok(KeptFire::Wait) => {}
                Ok(KeptFire::End) => return None,
                Err(e) => warn!("Trigger '{}': schedule read failed: {}", trigger_name, e),
            }
        }
    }

    /// What the schedule row and the runtime say about a kept fire now.
    async fn kept_fire(
        &self,
        schedule_id: UniversalUuid,
        trigger_name: &str,
    ) -> Result<KeptFire, ValidationError> {
        let schedules = self.dal.schedule();
        let row = schedules.get_by_trigger_name(trigger_name).await?;
        let Some(row) = row.filter(|row| row.id == schedule_id) else {
            return Ok(KeptFire::End);
        };
        // The runtime first, then the pauses. In the other order, a pause and
        // then a load between the two reads start a run in the pause.
        if self.runtime.get_workflow(&row.workflow_name).is_none() {
            return Ok(KeptFire::Wait);
        }
        // The enabled triggers leave out a trigger with a pause, and one
        // whose workflow has a pause.
        let enabled = schedules.get_enabled_triggers().await?;
        Ok(enabled
            .into_iter()
            .find(|row| row.id == schedule_id)
            .filter(|row| self.runtime.get_workflow(&row.workflow_name).is_some())
            .map_or(KeptFire::Wait, |row| KeptFire::Start(Box::new(row))))
    }

    /// Records a fire that started its run. It writes the link to the run and
    /// the time of the fire. A task off the loop writes the end of the run.
    async fn record_fired(
        &self,
        schedule: &Schedule,
        trigger_name: &str,
        schedule_execution_id: UniversalUuid,
        workflow_execution_id: UniversalUuid,
    ) {
        // Link the execution to the workflow execution at handoff
        if let Err(e) = self
            .dal
            .schedule_execution()
            .update_workflow_execution_id(schedule_execution_id, workflow_execution_id)
            .await
        {
            warn!(
                "Failed to link schedule execution to workflow execution: {}",
                e
            );
        }

        // CLOACINA-T-1612: the trigger list shows the last fire.
        if let Err(e) = self
            .dal
            .schedule()
            .record_trigger_fire(schedule.id, Utc::now())
            .await
        {
            warn!(
                "Failed to write the last run time of trigger '{}': {}",
                trigger_name, e
            );
        }

        // Completion accounting, off the loop: the row stays open
        // while the run is in flight (that is what the dedup by
        // context hash reads) and is marked complete when it ends.
        let this = self.clone();
        let trigger_name = trigger_name.to_string();
        tokio::spawn(async move {
            this.complete_trigger_execution_when_done(
                schedule_execution_id,
                workflow_execution_id,
                &trigger_name,
            )
            .await;
        });
    }

    /// Saves the cursor of a poll that started no run (CLOACINA-T-1307).
    async fn save_skip_cursor(&self, cursor: Option<CursorSave>) -> Result<(), TriggerError> {
        let Some(save) = cursor else {
            return Ok(());
        };
        self.dal
            .schedule()
            .set_trigger_cursor(save.schedule_id, save.cursor)
            .await
            .map_err(|e| TriggerError::ConnectionPool(e.to_string()))
    }

    /// Waits for a trigger-fired workflow execution to reach a terminal state,
    /// then marks its schedule execution row complete (CLOACINA-T-1019).
    ///
    /// Runs on its own Tokio task, never inside the scheduler loop. When a
    /// status read fails, it reads again. A row marked complete while the run
    /// may still be live would let the same context fire a second run that
    /// overlaps the first. After [`TRIGGER_COMPLETION_MAX_READ_ERRORS`]
    /// consecutive failures, or on shutdown, it leaves the row open and linked.
    /// The cron recovery sweep backfills the completion of a linked row once its
    /// run is terminal.
    // Cognitive complexity 33 (limit 25), 12 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn complete_trigger_execution_when_done(
        &self,
        schedule_execution_id: UniversalUuid,
        workflow_execution_id: UniversalUuid,
        trigger_name: &str,
    ) {
        let mut shutdown = self.shutdown.clone();
        let mut consecutive_errors = 0u32;

        loop {
            if *shutdown.borrow() {
                debug!(
                    "Shutdown while waiting for trigger '{}' execution {}; leaving schedule execution {} open",
                    trigger_name, workflow_execution_id, schedule_execution_id
                );
                return;
            }

            match self
                .executor
                .get_execution_status(workflow_execution_id.0)
                .await
            {
                Ok(status) if status.is_terminal() => break,
                Ok(_) => consecutive_errors = 0,
                Err(e) => {
                    consecutive_errors += 1;
                    if consecutive_errors >= TRIGGER_COMPLETION_MAX_READ_ERRORS {
                        warn!(
                            "Could not read the status of workflow execution {} (trigger '{}') {} times in a row; leaving schedule execution {} open: {}",
                            workflow_execution_id,
                            trigger_name,
                            consecutive_errors,
                            schedule_execution_id,
                            e
                        );
                        return;
                    }
                }
            }

            tokio::select! {
                _ = tokio::time::sleep(TRIGGER_COMPLETION_POLL_INTERVAL) => {}
                changed = shutdown.changed() => {
                    if changed.is_err() {
                        // The shutdown sender is gone: the scheduler is gone.
                        return;
                    }
                }
            }
        }

        if let Err(e) = self
            .dal
            .schedule_execution()
            .complete(schedule_execution_id, Utc::now())
            .await
        {
            warn!(
                "Failed to mark schedule execution {} complete for trigger '{}': {}",
                schedule_execution_id, trigger_name, e
            );
        }
    }

    /// Creates an audit record for a trigger execution.
    async fn create_trigger_execution_audit(
        &self,
        schedule_id: UniversalUuid,
        context_hash: &str,
    ) -> Result<crate::models::schedule::ScheduleExecution, TriggerError> {
        let new_execution = NewScheduleExecution {
            schedule_id,
            workflow_execution_id: None,
            scheduled_time: None,
            claimed_at: None,
            context_hash: Some(context_hash.to_string()),
        };

        let execution = self
            .dal
            .schedule_execution()
            .create(new_execution)
            .await
            .map_err(|e| TriggerError::ConnectionPool(e.to_string()))?;

        debug!(
            "Created trigger execution audit record {} for schedule {}",
            execution.id, schedule_id
        );

        Ok(execution)
    }

    /// Hands a trigger workflow off to the workflow executor and returns the
    /// id of the workflow execution. It does not wait for the run to end.
    // Cognitive complexity 47 (limit 25), 12 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn execute_trigger_workflow(
        &self,
        schedule: &Schedule,
        mut context: Context<serde_json::Value>,
        run_id: uuid::Uuid,
        cursor: Option<CursorSave>,
    ) -> Result<UniversalUuid, WorkflowExecutionError> {
        let trigger_name = schedule.trigger_name.as_deref().unwrap_or("unknown");

        // COLLIERY-I-0115: bound instance params override same-named keys in
        // the trigger-produced payload (OQ-3); reserved keys stamped after.
        if let Some(ref params_json) = schedule.params {
            crate::workflow_instance::merge_instance_params(&mut context, params_json).map_err(
                |e| WorkflowExecutionError::ExecutionFailed {
                    message: format!("instance params merge: {}", e),
                },
            )?;
        }

        context
            .insert("trigger_name", serde_json::json!(trigger_name))
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Context error: {}", e),
            })?;
        context
            .insert("triggered_at", serde_json::json!(Utc::now().to_rfc3339()))
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Context error: {}", e),
            })?;

        // CLOACINA-T-0778: snapshot the context before executing so every
        // fanned-out workflow receives an identical copy (Context isn't Clone).
        let ctx_json = context
            .to_json()
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Context serialize error: {}", e),
            })?;

        // Primary: the trigger's `on` workflow. Drives the audit record + return
        // value, and propagates a handoff error. `execute_async` returns as
        // soon as the execution exists (CLOACINA-T-1019).
        // CLOACINA-T-1123: as a cron fire, the schedule's priority if it was
        // created with one. CLOACINA-T-1307: the trigger's cursor is saved in
        // the transaction that creates the run.
        let handle = self
            .executor
            .execute_async_as(
                run_id,
                &schedule.workflow_name,
                context,
                crate::execution_planner::RunPriority::fired_by(schedule.id.0),
                cursor,
            )
            .await?;
        let execution_id = handle.execution_id;

        debug!(
            "Successfully handed off workflow '{}' to executor (execution_id: {})",
            schedule.workflow_name, execution_id
        );

        // CLOACINA-T-0778: fan out to every OTHER workflow subscribed to this
        // trigger via `#[workflow(triggers = […])]` — a trigger is a single point
        // that multiple workflows link to, and an auto-fire must reach all of them
        // (matching the manual fire, CLOACINA-T-0777). Best-effort: a secondary
        // failure is logged, never fails the primary. Skipped for cron schedules
        // (no trigger_name) — they bind exactly one workflow.
        if schedule.trigger_name.is_some() {
            self.fan_out(schedule, trigger_name, &ctx_json).await;
        }

        Ok(UniversalUuid(execution_id))
    }

    // -----------------------------------------------------------------------
    // Trigger management (public API)
    // -----------------------------------------------------------------------

    /// Registers a trigger with the scheduler.
    ///
    /// Stores the trigger configuration in the database, for recovery across
    /// restarts. The runtime of the scheduler must also hold the trigger, for
    /// the poll function itself.
    ///
    /// # Arguments
    /// * `trigger` - The trigger instance to register
    /// * `workflow_name` - Name of the workflow to fire when the trigger fires
    ///
    /// # Errors
    /// Returns a `ValidationError` when the database upsert of the schedule fails.
    pub async fn register_trigger(
        &self,
        trigger: &dyn Trigger,
        workflow_name: &str,
    ) -> Result<Schedule, ValidationError> {
        let mut new_schedule =
            NewSchedule::trigger(trigger.name(), workflow_name, trigger.poll_interval());
        new_schedule.allow_concurrent = Some(crate::database::universal_types::UniversalBool::new(
            trigger.allow_concurrent(),
        ));

        // Upsert to handle re-registration
        self.dal.schedule().upsert_trigger(new_schedule).await
    }

    /// Disables a trigger by name.
    ///
    /// # Errors
    /// Returns a `ValidationError` when the database read or update fails. An unknown name is
    /// not an error.
    pub async fn disable_trigger(&self, trigger_name: &str) -> Result<(), ValidationError> {
        if let Some(schedule) = self
            .dal
            .schedule()
            .get_by_trigger_name(trigger_name)
            .await?
        {
            self.dal.schedule().disable(schedule.id).await?;
            info!("Disabled trigger '{}'", trigger_name);
        }
        Ok(())
    }

    /// Enables a trigger by name.
    ///
    /// # Errors
    /// Returns a `ValidationError` when the database read or update fails. An unknown name is
    /// not an error.
    pub async fn enable_trigger(&self, trigger_name: &str) -> Result<(), ValidationError> {
        if let Some(schedule) = self
            .dal
            .schedule()
            .get_by_trigger_name(trigger_name)
            .await?
        {
            self.dal.schedule().enable(schedule.id).await?;
            info!("Enabled trigger '{}'", trigger_name);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
