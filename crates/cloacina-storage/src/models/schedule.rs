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

//! Domain models of the schedules of workflows: cron, trigger and backfill.
//!
//! This module gives the domain structures of the `schedules` and
//! `schedule_executions` tables. One table holds both cron and trigger rows.

use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The catch-up policies for the missed fires of a cron schedule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum CatchupPolicy {
    /// Missed fires do not run. Stored as `skip`.
    Skip,
    /// Each missed fire runs. Stored as `run_all`.
    RunAll,
}

impl From<CatchupPolicy> for String {
    fn from(policy: CatchupPolicy) -> Self {
        match policy {
            CatchupPolicy::Skip => "skip".to_string(),
            CatchupPolicy::RunAll => "run_all".to_string(),
        }
    }
}

impl From<String> for CatchupPolicy {
    fn from(s: String) -> Self {
        match s.as_str() {
            "run_all" => CatchupPolicy::RunAll,
            "run_once" => CatchupPolicy::Skip,
            _ => CatchupPolicy::Skip,
        }
    }
}

impl From<&str> for CatchupPolicy {
    fn from(s: &str) -> Self {
        Self::from(s.to_string())
    }
}

impl CatchupPolicy {
    /// The name stored in `schedules.catchup_policy`.
    pub fn as_str(&self) -> &'static str {
        match self {
            CatchupPolicy::Skip => "skip",
            CatchupPolicy::RunAll => "run_all",
        }
    }

    /// Reads a declared policy: `"skip"` or `"run_all"`, nothing else
    /// (CLOACINA-T-1020). `From<&str>` reads a stored value and turns an
    /// unknown one into `Skip`; a declaration with a typing error must fail.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` is not `"skip"` or `"run_all"`.
    pub fn parse_declared(value: &str) -> Result<Self, String> {
        match value {
            "skip" => Ok(CatchupPolicy::Skip),
            "run_all" => Ok(CatchupPolicy::RunAll),
            other => Err(format!(
                "invalid catch-up policy '{}': use \"skip\" or \"run_all\"",
                other
            )),
        }
    }
}

/// What a declaration sets on a cron schedule, next to its expression and
/// timezone (CLOACINA-T-1020). `None` in a field means "not declared": a new
/// schedule gets the default, and an existing schedule keeps its value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CronScheduleOptions {
    /// Catch-up policy. Default for a new schedule: `Skip`.
    pub catchup_policy: Option<CatchupPolicy>,
    /// The most runs of the schedule that may be active at once, 1 or more.
    /// At the limit the scheduler takes no fire and leaves the schedule due.
    /// Not declared: a `RunAll` schedule runs one fire at a time, a `Skip`
    /// schedule has no limit.
    pub max_active_runs: Option<i32>,
}

impl CronScheduleOptions {
    /// Builds the options from declared values, as the trigger metadata, the
    /// instance API and the Python bindings carry them.
    ///
    /// # Errors
    ///
    /// Returns an error when `max_active_runs` is 0 or does not fit in an `i32`.
    /// Returns an error when `catchup_policy` is not `"skip"` or `"run_all"`.
    pub fn from_declared(
        catchup_policy: Option<&str>,
        max_active_runs: Option<u32>,
    ) -> Result<Self, String> {
        let max_active_runs = match max_active_runs {
            None => None,
            Some(0) => {
                return Err("invalid max_active_runs 0: use 1 or more, or leave it out".to_string());
            }
            Some(limit) => Some(
                i32::try_from(limit)
                    .map_err(|_| format!("invalid max_active_runs {}: it is too large", limit))?,
            ),
        };
        Ok(Self {
            catchup_policy: catchup_policy
                .map(CatchupPolicy::parse_declared)
                .transpose()?,
            max_active_runs,
        })
    }

    /// Sets the declared values on a new schedule row.
    pub fn apply_to(&self, new_schedule: &mut NewSchedule) {
        if let Some(policy) = &self.catchup_policy {
            new_schedule.catchup_policy = Some(policy.as_str().to_string());
        }
        if let Some(limit) = self.max_active_runs {
            new_schedule.max_active_runs = Some(limit);
        }
    }
}

/// The limit on active runs that the scheduler applies to a cron schedule
/// (CLOACINA-T-1020). `None` is no limit.
///
/// A declared limit wins. With no declared limit, a `run_all` schedule runs
/// one fire at a time. Its missed fires run in order, and a long backlog
/// cannot start everything at once. A `skip` schedule has no limit.
#[doc(hidden)] // Not API: the engine uses it.
pub fn effective_max_active_runs(
    catchup_policy: Option<&str>,
    max_active_runs: Option<i32>,
) -> Option<i64> {
    match max_active_runs {
        Some(limit) => Some(i64::from(limit.max(1))),
        None => match CatchupPolicy::from(catchup_policy.unwrap_or("skip")) {
            CatchupPolicy::RunAll => Some(1),
            CatchupPolicy::Skip => None,
        },
    }
}

/// The type of a schedule. The type decides which fields apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduleType {
    /// A schedule that fires on a cron expression. Stored as `cron`.
    Cron,
    /// A schedule that polls a trigger. Stored as `trigger`.
    Trigger,
    /// A backfill: a bounded second schedule for one workflow
    /// (CLOACINA-T-1020).
    Backfill,
}

impl From<&str> for ScheduleType {
    fn from(s: &str) -> Self {
        match s {
            "trigger" => ScheduleType::Trigger,
            "backfill" => ScheduleType::Backfill,
            _ => ScheduleType::Cron,
        }
    }
}

impl From<String> for ScheduleType {
    fn from(s: String) -> Self {
        Self::from(s.as_str())
    }
}

impl std::fmt::Display for ScheduleType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduleType::Cron => write!(f, "cron"),
            ScheduleType::Trigger => write!(f, "trigger"),
            ScheduleType::Backfill => write!(f, "backfill"),
        }
    }
}

/// A schedule record (domain type).
///
/// Holds the fields of both cron and trigger schedules. A field that does not
/// apply to the `schedule_type` is `None`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    /// The id of the schedule row.
    pub id: UniversalUuid,
    /// The type of the schedule as text: `cron`, `trigger` or `backfill`.
    pub schedule_type: String,
    /// The name of the workflow that the schedule starts.
    pub workflow_name: String,
    /// The deliberate on/off flag of the schedule.
    pub enabled: UniversalBool,

    // Cron-specific
    /// The cron expression. `None` on a trigger row.
    pub cron_expression: Option<String>,
    /// The timezone of the cron expression, for example `UTC`.
    pub timezone: Option<String>,
    /// The catch-up policy as text: `skip` or `run_all`.
    pub catchup_policy: Option<String>,
    /// The time before which the schedule does not fire, when it has one.
    pub start_date: Option<UniversalTimestamp>,
    /// The time after which the schedule does not fire, when it has one.
    pub end_date: Option<UniversalTimestamp>,

    // Trigger-specific
    /// The name of the trigger. `None` on a cron row.
    pub trigger_name: Option<String>,
    /// The time between two polls of the trigger, in milliseconds.
    pub poll_interval_ms: Option<i32>,
    /// Whether a trigger may start an execution while one with the same context
    /// hash is active.
    pub allow_concurrent: Option<UniversalBool>,

    // Shared scheduling state
    /// The next time at which the scheduler fires the schedule.
    pub next_run_at: Option<UniversalTimestamp>,
    /// The time of the last fire that the scheduler took.
    pub last_run_at: Option<UniversalTimestamp>,
    /// The time of the last poll of the trigger.
    pub last_poll_at: Option<UniversalTimestamp>,

    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,

    /// Transient operator pause (CLOACINA-T-0749). When set, the scheduler does
    /// not fire this schedule. Distinct from `enabled` (deliberate on/off).
    pub paused: UniversalBool,
    /// The time of the pause, when the schedule has one.
    pub paused_at: Option<UniversalTimestamp>,

    // COLLIERY-I-0115: named parameterized instance (both NULL for anonymous
    // schedules). `params` = the instance's FULLY-RESOLVED bound parameters
    // (JSON object, defaults snapshotted at instantiation); merged into the
    // context at every fire. `instance_name` = human management identity,
    // unique per workflow.
    /// The bound parameters of a named instance, as a JSON object in text.
    /// `None` for a schedule with no instance name.
    pub params: Option<String>,
    /// The name of the instance, unique for each workflow. `None` for a schedule
    /// with no instance name.
    pub instance_name: Option<String>,

    /// The most runs of this cron schedule that may be active at once
    /// (CLOACINA-T-1020). `None` = not declared: a `run_all` schedule runs
    /// one fire at a time, a `skip` schedule has no limit. `serde(default)`
    /// keeps older serialized schedules readable.
    #[serde(default)]
    pub max_active_runs: Option<i32>,

    /// The range of a backfill row, as JSON (CLOACINA-T-1020): see
    /// [`BackfillSpec`](crate::models::backfill::BackfillSpec). `None` on a
    /// cron or trigger row.
    #[serde(default)]
    pub backfill: Option<String>,

    /// Why the last poll of this trigger gave no answer (CLOACINA-T-1077):
    /// no agent, no answer in time, a refusal, or the trigger's own error.
    /// `None` after a poll that answered fire or skip, and on a cron row.
    #[serde(default)]
    pub last_poll_error: Option<String>,

    /// The cursor of this trigger, as JSON text (CLOACINA-T-1307): the value
    /// its last poll returned, given back to the next poll. `None` when the
    /// trigger has none, and on a cron row. Read it with
    /// [`Schedule::trigger_cursor_value`].
    #[serde(default)]
    pub trigger_cursor: Option<String>,
}

impl Schedule {
    /// The cursor of this trigger (CLOACINA-T-1307), decoded from
    /// [`Schedule::trigger_cursor`]. `None` when it has none.
    ///
    /// # Errors
    ///
    /// Returns a `TriggerError` when the stored cursor is not valid JSON.
    pub fn trigger_cursor_value(
        &self,
    ) -> Result<Option<serde_json::Value>, crate::trigger::TriggerError> {
        crate::trigger::cursor::decode_cursor(self.trigger_cursor.as_deref())
    }

    /// Returns true if this is a backfill: a bounded second schedule for
    /// one workflow (CLOACINA-T-1020).
    pub fn is_backfill(&self) -> bool {
        self.get_type() == ScheduleType::Backfill
    }

    /// Returns the schedule type as an enum.
    pub fn get_type(&self) -> ScheduleType {
        ScheduleType::from(self.schedule_type.as_str())
    }

    /// Returns true if this is a cron schedule.
    pub fn is_cron(&self) -> bool {
        self.get_type() == ScheduleType::Cron
    }

    /// Returns true if this is a trigger schedule.
    pub fn is_trigger(&self) -> bool {
        self.get_type() == ScheduleType::Trigger
    }

    /// Returns true if the `enabled` flag of the schedule is on.
    pub fn is_enabled(&self) -> bool {
        self.enabled.is_true()
    }

    /// Returns true if the `paused` flag of the schedule is on (CLOACINA-T-0749).
    /// The scheduler does not fire a paused schedule, also when `enabled` is on.
    pub fn is_paused(&self) -> bool {
        self.paused.is_true()
    }

    /// Returns the poll interval as a Duration (trigger schedules only).
    pub fn poll_interval(&self) -> Option<Duration> {
        self.poll_interval_ms
            .map(|ms| Duration::from_millis(ms as u64))
    }

    /// Returns true if the schedule allows concurrent executions (trigger
    /// schedules only). `None` reads as false.
    pub fn allows_concurrent(&self) -> bool {
        self.allow_concurrent
            .as_ref()
            .map(|b| b.is_true())
            .unwrap_or(false)
    }
}

/// The data of a new schedule record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewSchedule {
    /// The type of the schedule as text: `cron`, `trigger` or `backfill`.
    pub schedule_type: String,
    /// The name of the workflow that the schedule starts.
    pub workflow_name: String,
    /// The deliberate on/off flag of the schedule.
    pub enabled: Option<UniversalBool>,

    // Cron-specific
    /// The cron expression. `None` for a trigger schedule.
    pub cron_expression: Option<String>,
    /// The timezone of the cron expression, for example `UTC`.
    pub timezone: Option<String>,
    /// The catch-up policy as text: `skip` or `run_all`.
    pub catchup_policy: Option<String>,
    /// The time before which the schedule does not fire, when it has one.
    pub start_date: Option<UniversalTimestamp>,
    /// The time after which the schedule does not fire, when it has one.
    pub end_date: Option<UniversalTimestamp>,

    // Trigger-specific
    /// The name of the trigger. `None` for a cron schedule.
    pub trigger_name: Option<String>,
    /// The time between two polls of the trigger, in milliseconds.
    pub poll_interval_ms: Option<i32>,
    /// Whether a trigger may start an execution while one with the same context
    /// hash is active.
    pub allow_concurrent: Option<UniversalBool>,

    // Shared
    /// The first time at which the scheduler fires the schedule.
    pub next_run_at: Option<UniversalTimestamp>,

    // COLLIERY-I-0115: named parameterized instance (None = anonymous schedule).
    /// The bound parameters of a named instance, as a JSON object in text.
    pub params: Option<String>,
    /// The name of the instance, unique for each workflow.
    pub instance_name: Option<String>,

    /// CLOACINA-T-1020: limit on active runs of a cron schedule (None = not
    /// declared).
    #[serde(default)]
    pub max_active_runs: Option<i32>,
}

impl NewSchedule {
    /// Creates a new cron schedule.
    pub fn cron(
        workflow_name: &str,
        cron_expression: &str,
        next_run_at: UniversalTimestamp,
    ) -> Self {
        Self {
            schedule_type: "cron".to_string(),
            workflow_name: workflow_name.to_string(),
            enabled: Some(UniversalBool::new(true)),
            cron_expression: Some(cron_expression.to_string()),
            timezone: Some("UTC".to_string()),
            catchup_policy: Some("skip".to_string()),
            start_date: None,
            end_date: None,
            trigger_name: None,
            poll_interval_ms: None,
            allow_concurrent: None,
            next_run_at: Some(next_run_at),
            params: None,
            instance_name: None,
            max_active_runs: None,
        }
    }

    /// Creates a new trigger schedule.
    pub fn trigger(trigger_name: &str, workflow_name: &str, poll_interval: Duration) -> Self {
        Self {
            schedule_type: "trigger".to_string(),
            workflow_name: workflow_name.to_string(),
            enabled: Some(UniversalBool::new(true)),
            cron_expression: None,
            timezone: None,
            catchup_policy: None,
            start_date: None,
            end_date: None,
            trigger_name: Some(trigger_name.to_string()),
            poll_interval_ms: Some(poll_interval.as_millis() as i32),
            allow_concurrent: Some(UniversalBool::new(false)),
            next_run_at: None,
            params: None,
            instance_name: None,
            max_active_runs: None,
        }
    }
}

/// A schedule execution record (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleExecution {
    /// The id of the schedule execution row.
    pub id: UniversalUuid,
    /// The id of the schedule that fired.
    pub schedule_id: UniversalUuid,
    /// The id of the workflow execution that the fire started, when it started one.
    pub workflow_execution_id: Option<UniversalUuid>,

    // Cron-specific
    /// The fire time of a cron schedule.
    pub scheduled_time: Option<UniversalTimestamp>,
    /// The time at which the scheduler took the fire.
    pub claimed_at: Option<UniversalTimestamp>,

    // Trigger-specific
    /// The hash of the context of a trigger fire. The scheduler uses it to find
    /// an active execution with the same context.
    pub context_hash: Option<String>,

    /// The start time of the schedule execution. The DAL sets it to the time of
    /// the insert.
    pub started_at: UniversalTimestamp,
    /// The time at which the execution completed, when it did.
    pub completed_at: Option<UniversalTimestamp>,
    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,

    // Recovery accounting (CLOACINA-T-0926). These live on the audit row rather
    // than in the recovery service's process memory so the attempt cap survives
    // a restart, and so replicas can CAS for ownership of a lost handoff.
    // `serde(default)` keeps older serialized payloads readable.
    /// Number of recovery re-fire attempts already spent on this handoff.
    #[serde(default)]
    pub recovery_attempts: i32,
    /// Recovery service instance that currently owns the re-fire, if any.
    #[serde(default)]
    pub recovery_claimed_by: Option<UniversalUuid>,
    /// Last liveness beat from the claim owner; a stale beat frees the claim.
    #[serde(default)]
    pub recovery_heartbeat_at: Option<UniversalTimestamp>,
}

/// The data of a new schedule execution record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewScheduleExecution {
    /// The id of the schedule that fired.
    pub schedule_id: UniversalUuid,
    /// The id of the workflow execution that the fire started, when it started one.
    pub workflow_execution_id: Option<UniversalUuid>,
    /// The fire time of a cron schedule.
    pub scheduled_time: Option<UniversalTimestamp>,
    /// The time at which the scheduler took the fire.
    pub claimed_at: Option<UniversalTimestamp>,
    /// The hash of the context of a trigger fire.
    pub context_hash: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::universal_types::current_timestamp;

    #[test]
    fn test_schedule_type_conversions() {
        assert_eq!(ScheduleType::from("cron"), ScheduleType::Cron);
        assert_eq!(ScheduleType::from("trigger"), ScheduleType::Trigger);
        assert_eq!(ScheduleType::from("unknown"), ScheduleType::Cron);
        assert_eq!(ScheduleType::Cron.to_string(), "cron");
        assert_eq!(ScheduleType::Trigger.to_string(), "trigger");
    }

    /// CLOACINA-T-1020: a declared policy has two values; a stored one that
    /// is unknown still reads as `Skip`.
    #[test]
    fn declared_catchup_policy_is_strict() {
        assert_eq!(
            CatchupPolicy::parse_declared("skip"),
            Ok(CatchupPolicy::Skip)
        );
        assert_eq!(
            CatchupPolicy::parse_declared("run_all"),
            Ok(CatchupPolicy::RunAll)
        );
        assert!(CatchupPolicy::parse_declared("all").is_err());
        assert!(CatchupPolicy::parse_declared("").is_err());
        assert_eq!(CatchupPolicy::from("all"), CatchupPolicy::Skip);

        assert!(CronScheduleOptions::from_declared(Some("RUN_ALL"), None).is_err());
        assert_eq!(
            CronScheduleOptions::from_declared(None, None),
            Ok(CronScheduleOptions::default())
        );

        let now = current_timestamp();
        let mut schedule = NewSchedule::cron("wf", "0 * * * *", now);
        CronScheduleOptions::default().apply_to(&mut schedule);
        assert_eq!(schedule.catchup_policy.as_deref(), Some("skip"));
        CronScheduleOptions::from_declared(Some("run_all"), None)
            .unwrap()
            .apply_to(&mut schedule);
        assert_eq!(schedule.catchup_policy.as_deref(), Some("run_all"));
        assert_eq!(schedule.max_active_runs, None);
    }

    /// CLOACINA-T-1020: a declared limit is 1 or more, and the limit the
    /// scheduler applies follows the declaration, then the policy.
    #[test]
    fn declared_max_active_runs_and_the_limit_in_effect() {
        assert!(CronScheduleOptions::from_declared(None, Some(0)).is_err());
        assert!(CronScheduleOptions::from_declared(None, Some(u32::MAX)).is_err());
        let options = CronScheduleOptions::from_declared(None, Some(4)).unwrap();
        assert_eq!(options.max_active_runs, Some(4));

        let now = current_timestamp();
        let mut schedule = NewSchedule::cron("wf", "0 * * * *", now);
        assert_eq!(schedule.max_active_runs, None);
        options.apply_to(&mut schedule);
        assert_eq!(schedule.max_active_runs, Some(4));
        assert_eq!(schedule.catchup_policy.as_deref(), Some("skip"));

        // Not declared: run_all runs one at a time, skip has no limit.
        assert_eq!(effective_max_active_runs(Some("run_all"), None), Some(1));
        assert_eq!(effective_max_active_runs(Some("skip"), None), None);
        assert_eq!(effective_max_active_runs(None, None), None);
        // Declared: the declaration wins for both policies.
        assert_eq!(effective_max_active_runs(Some("run_all"), Some(8)), Some(8));
        assert_eq!(effective_max_active_runs(Some("skip"), Some(1)), Some(1));
    }

    #[test]
    fn test_new_cron_schedule() {
        let now = current_timestamp();
        let schedule = NewSchedule::cron("my_workflow", "0 2 * * *", now);
        assert_eq!(schedule.schedule_type, "cron");
        assert_eq!(schedule.workflow_name, "my_workflow");
        assert_eq!(schedule.cron_expression.as_deref(), Some("0 2 * * *"));
        assert!(schedule.trigger_name.is_none());
    }

    #[test]
    fn test_new_trigger_schedule() {
        let schedule =
            NewSchedule::trigger("file_watcher", "process_files", Duration::from_secs(5));
        assert_eq!(schedule.schedule_type, "trigger");
        assert_eq!(schedule.workflow_name, "process_files");
        assert_eq!(schedule.trigger_name.as_deref(), Some("file_watcher"));
        assert_eq!(schedule.poll_interval_ms, Some(5000));
        assert!(schedule.cron_expression.is_none());
    }

    #[test]
    fn test_schedule_helpers() {
        let now = current_timestamp();
        let schedule = Schedule {
            id: UniversalUuid::new_v4(),
            schedule_type: "trigger".to_string(),
            workflow_name: "test".to_string(),
            enabled: UniversalBool::new(true),
            cron_expression: None,
            timezone: None,
            catchup_policy: None,
            start_date: None,
            end_date: None,
            trigger_name: Some("my_trigger".to_string()),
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
        };

        assert!(schedule.is_trigger());
        assert!(!schedule.is_cron());
        assert!(schedule.is_enabled());
        assert_eq!(schedule.poll_interval(), Some(Duration::from_secs(5)));
        assert!(!schedule.allows_concurrent());
    }
}
