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

//! Run-finished notices for the server's alert webhook (CLOACINA-T-1024).
//!
//! When a run reaches Failed, Completed or Cancelled, the DAL can write one
//! `delivery_outbox` row in the same transaction as the status change. The row
//! goes to [`RECIPIENT`] and holds a [`RunFinishedNotice`]. A sender
//! in `cloacina-server` claims the row, sends the webhook and acks the row.
//! This crate sends nothing.
//!
//! The rows are off by default. A server with an alert webhook calls
//! `enable` at start-up with the outcomes it sends. With no call, the DAL
//! writes no row and nothing else changes.
//!
//! The module is public, with `enable`, `schedule_of_run` and the parsers,
//! only with the feature `server-internal` (CLOACINA-T-1449). Without it, the
//! DAL uses the rest in the crate.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

use crate::dal::unified::models::NewUnifiedDeliveryOutbox;
use crate::database::universal_types::{UniversalBinary, UniversalTimestamp, UniversalUuid};
#[cfg(feature = "server-internal")]
use {
    crate::dal::DAL,
    crate::database::schema::unified::{
        schedule_executions, schedules, workflow_execution_schedules,
    },
    crate::error::ValidationError,
    chrono::{DateTime, Utc},
    diesel::prelude::*,
};

/// The outbox recipient of run-finished notices.
pub const RECIPIENT: &str = "alert_webhook";

/// The outbox kind of run-finished notices.
pub const KIND: &str = "workflow_execution_finished";

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunOutcome {
    /// The run failed.
    Failed,
    /// The run completed.
    Completed,
    /// The run ended with a cancel.
    Cancelled,
}

impl RunOutcome {
    /// The lower-case name: `failed`, `completed`, `cancelled`.
    pub fn as_str(&self) -> &'static str {
        match self {
            RunOutcome::Failed => "failed",
            RunOutcome::Completed => "completed",
            RunOutcome::Cancelled => "cancelled",
        }
    }

    const fn bit(self) -> u8 {
        match self {
            RunOutcome::Failed => 1,
            RunOutcome::Completed => 2,
            RunOutcome::Cancelled => 4,
        }
    }
}

/// The parts of `RunOutcome` that only the server uses.
#[cfg(feature = "server-internal")]
impl RunOutcome {
    /// All outcomes.
    pub const ALL: [RunOutcome; 3] = [
        RunOutcome::Failed,
        RunOutcome::Completed,
        RunOutcome::Cancelled,
    ];

    /// Reads a lower-case name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "failed" => Some(RunOutcome::Failed),
            "completed" => Some(RunOutcome::Completed),
            "cancelled" => Some(RunOutcome::Cancelled),
            _ => None,
        }
    }
}

/// The outcomes that write a notice, as a bit mask. 0 = none.
static ENABLED: AtomicU8 = AtomicU8::new(0);

#[cfg(feature = "server-internal")]
fn mask_of(outcomes: &[RunOutcome]) -> u8 {
    outcomes.iter().fold(0, |mask, o| mask | o.bit())
}

/// Switches on the notices for these outcomes, for the whole process. An empty
/// list switches them off.
#[cfg(feature = "server-internal")]
pub fn enable(outcomes: &[RunOutcome]) {
    ENABLED.store(mask_of(outcomes), Ordering::Relaxed);
}

/// Whether a run that ends with `outcome` writes a notice.
pub fn is_enabled(outcome: RunOutcome) -> bool {
    ENABLED.load(Ordering::Relaxed) & outcome.bit() != 0
}

/// The payload of a notice row: which run ended and how. The sender reads the
/// rest from the run's own rows when it sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFinishedNotice {
    /// The id of the workflow execution that ended.
    pub execution_id: uuid::Uuid,
    /// `failed`, `completed` or `cancelled`.
    pub outcome: String,
}

impl RunFinishedNotice {
    /// Makes a notice for `execution_id` with the name of `outcome`.
    pub fn new(execution_id: uuid::Uuid, outcome: RunOutcome) -> Self {
        Self {
            execution_id,
            outcome: outcome.as_str().to_string(),
        }
    }

    /// The JSON bytes stored in the outbox row.
    pub fn to_bytes(&self) -> Vec<u8> {
        // Two plain fields: serialization cannot fail.
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// The parts of `RunFinishedNotice` that only the server uses.
#[cfg(feature = "server-internal")]
impl RunFinishedNotice {
    /// Reads the payload of an outbox row. `None` when it is not a notice.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }

    /// The outcome, or `None` for a name that [`RunOutcome`] does not know.
    pub fn run_outcome(&self) -> Option<RunOutcome> {
        RunOutcome::parse(&self.outcome)
    }
}

/// The outbox row for a run that just ended. The DAL inserts it in the
/// transaction that changes the status.
pub(crate) fn outbox_row(
    execution_id: UniversalUuid,
    outcome: RunOutcome,
    tenant: Option<String>,
    now: UniversalTimestamp,
) -> NewUnifiedDeliveryOutbox {
    NewUnifiedDeliveryOutbox {
        recipient: RECIPIENT.to_string(),
        kind: KIND.to_string(),
        tenant_id: tenant,
        payload: UniversalBinary::from(RunFinishedNotice::new(execution_id.0, outcome).to_bytes()),
        delivery_state: "pending".to_string(),
        delivery_attempts: 0,
        created_at: now,
    }
}

/// The schedule that started a run.
#[cfg(feature = "server-internal")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSchedule {
    /// The ID of the schedule.
    pub schedule_id: UniversalUuid,
    /// `cron`, `trigger` or `backfill`.
    pub schedule_type: String,
    /// The workflow that the schedule starts.
    pub workflow_name: String,
    /// The name of a trigger schedule. `None` for a schedule with no name.
    pub trigger_name: Option<String>,
    /// The cron expression of a cron schedule.
    pub cron_expression: Option<String>,
    /// The time the cron schedule asked for. `None` for a trigger.
    pub scheduled_time: Option<DateTime<Utc>>,
}

/// The columns of `schedules` that [`schedules_of_runs`] reads.
#[cfg(feature = "server-internal")]
type ScheduleColumns = (String, String, Option<String>, Option<String>);

/// The id of a run, and the schedule in its row.
#[cfg(feature = "server-internal")]
type StoredSchedule = (
    UniversalUuid,
    Option<UniversalUuid>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<UniversalTimestamp>,
);

/// The schedule that started each of these runs, by run id
/// (CLOACINA-T-1612). A run that [`schedule_of_run`] gives `None` for has no
/// entry.
///
/// The run has the schedule in its own row (CLOACINA-T-1640), so the answer
/// stays after a delete of the schedule. For a run with no schedule in its
/// row, the function reads the link in `schedule_executions`. The runs from
/// before migration 118 have only that link, and a server of release 0.15
/// writes only that link. The migration does not fill them in
/// (CLOACINA-T-1722). So this read stays for as long as such runs can exist,
/// and the default keeps the run history for ever.
///
/// # Errors
/// Returns a `ValidationError` when the database connection or a query fails.
#[cfg(feature = "server-internal")]
pub async fn schedules_of_runs(
    dal: &DAL,
    execution_ids: &[UniversalUuid],
) -> Result<std::collections::HashMap<UniversalUuid, RunSchedule>, ValidationError> {
    if execution_ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let ids: Vec<UniversalUuid> = execution_ids.to_vec();
    let found = crate::interact_on_backend!(dal, |conn| {
        let stored: Vec<StoredSchedule> = workflow_execution_schedules::table
            .filter(workflow_execution_schedules::id.eq_any(&ids))
            .filter(workflow_execution_schedules::schedule_id.is_not_null())
            .load(conn)?;
        let mut found: std::collections::HashMap<UniversalUuid, RunSchedule> = stored
            .into_iter()
            .filter_map(
                |(id, schedule_id, schedule_type, workflow, trigger_name, cron, time)| {
                    let schedule = RunSchedule {
                        schedule_id: schedule_id?,
                        schedule_type: schedule_type?,
                        workflow_name: workflow?,
                        trigger_name,
                        cron_expression: cron,
                        scheduled_time: time.map(|t| t.0),
                    };
                    Some((id, schedule))
                },
            )
            .collect();
        let ids: Vec<Option<UniversalUuid>> = ids
            .into_iter()
            .filter(|id| !found.contains_key(id))
            .map(Some)
            .collect();
        if ids.is_empty() {
            return Ok(found);
        }

        // Oldest first: a later link of one run replaces an earlier one.
        let links: Vec<(
            Option<UniversalUuid>,
            UniversalUuid,
            Option<UniversalTimestamp>,
        )> = schedule_executions::table
            .filter(schedule_executions::workflow_execution_id.eq_any(ids))
            .order(schedule_executions::created_at.asc())
            .select((
                schedule_executions::workflow_execution_id,
                schedule_executions::schedule_id,
                schedule_executions::scheduled_time,
            ))
            .load(conn)?;
        let schedule_ids: Vec<UniversalUuid> = links.iter().map(|link| link.1).collect();
        let rows: Vec<(UniversalUuid, ScheduleColumns)> = schedules::table
            .filter(schedules::id.eq_any(schedule_ids))
            .select((
                schedules::id,
                (
                    schedules::schedule_type,
                    schedules::workflow_name,
                    schedules::trigger_name,
                    schedules::cron_expression,
                ),
            ))
            .load(conn)?;
        let rows: std::collections::HashMap<UniversalUuid, ScheduleColumns> =
            rows.into_iter().collect();
        for (execution_id, schedule_id, scheduled_time) in links {
            let (Some(execution_id), Some(columns)) = (execution_id, rows.get(&schedule_id)) else {
                continue;
            };
            let (schedule_type, workflow_name, trigger_name, cron_expression) = columns.clone();
            found.insert(
                execution_id,
                RunSchedule {
                    schedule_id,
                    schedule_type,
                    workflow_name,
                    trigger_name,
                    cron_expression,
                    scheduled_time: scheduled_time.map(|t| t.0),
                },
            );
        }
        Ok::<_, diesel::result::Error>(found)
    })?;
    Ok(found)
}

/// The schedule that started this run, as it was at the fire. `None` when no
/// schedule did (a manual run, or a run started from code).
///
/// # Errors
/// Returns a `ValidationError` when the database connection or a query fails.
#[cfg(feature = "server-internal")]
pub async fn schedule_of_run(
    dal: &DAL,
    execution_id: UniversalUuid,
) -> Result<Option<RunSchedule>, ValidationError> {
    Ok(schedules_of_runs(dal, &[execution_id])
        .await?
        .remove(&execution_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_alert_outcome_names_round_trip() {
        for outcome in RunOutcome::ALL {
            assert_eq!(RunOutcome::parse(outcome.as_str()), Some(outcome));
        }
        assert_eq!(RunOutcome::parse("paused"), None);
    }

    #[test]
    fn run_alert_mask_holds_only_the_given_outcomes() {
        assert_eq!(mask_of(&[]), 0);
        let mask = mask_of(&[RunOutcome::Failed, RunOutcome::Cancelled]);
        assert_ne!(mask & RunOutcome::Failed.bit(), 0);
        assert_eq!(mask & RunOutcome::Completed.bit(), 0);
        assert_ne!(mask & RunOutcome::Cancelled.bit(), 0);
    }

    #[test]
    fn run_alert_notice_round_trips_and_rejects_other_payloads() {
        let id = uuid::Uuid::new_v4();
        let notice = RunFinishedNotice::new(id, RunOutcome::Failed);
        let back = RunFinishedNotice::from_bytes(&notice.to_bytes()).unwrap();
        assert_eq!(back, notice);
        assert_eq!(back.run_outcome(), Some(RunOutcome::Failed));
        assert!(RunFinishedNotice::from_bytes(b"not json").is_none());
    }

    /// The relay and the sweeper leave notice rows alone: only the alert
    /// sender handles them.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn run_alert_rows_are_not_seen_by_the_relay_or_the_sweeper() {
        use crate::models::delivery_outbox::NewDeliveryOutbox;

        let url = format!(
            "file:run_alert_relay_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = crate::database::Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        let dal = DAL::new(db);
        let outbox = dal.delivery_outbox();
        let enqueue = |recipient: &str| NewDeliveryOutbox {
            recipient: recipient.to_string(),
            kind: KIND.to_string(),
            tenant_id: None,
            payload: b"{}".to_vec(),
        };
        let pending_notice = outbox.enqueue(enqueue(RECIPIENT)).await.unwrap();
        let claimed_notice = outbox.enqueue(enqueue(RECIPIENT)).await.unwrap();
        outbox.mark_delivered(claimed_notice.id).await.unwrap();
        let other = outbox.enqueue(enqueue("agent:some-agent")).await.unwrap();

        let pending: Vec<i64> = outbox
            .list_pending(10)
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(pending, vec![other.id]);

        let future = UniversalTimestamp(Utc::now() + chrono::Duration::hours(1));
        let stuck: Vec<i64> = outbox
            .list_stuck(future, 10)
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(stuck, vec![other.id]);

        // The alert sender still finds both by recipient.
        let open: Vec<i64> = outbox
            .list_open_for_recipient(RECIPIENT, 10)
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(open, vec![pending_notice.id, claimed_notice.id]);
    }

    /// CLOACINA-T-1640: a run gives the schedule in its own row. A run that has
    /// only the link, as a server of the release before writes it, gives the
    /// schedule of the link.
    #[cfg(all(feature = "sqlite", feature = "server-internal"))]
    #[tokio::test]
    async fn the_schedule_of_a_run_comes_from_the_run_or_its_link() {
        use crate::models::schedule::{NewSchedule, NewScheduleExecution};
        use crate::models::workflow_execution::NewWorkflowExecution;

        let url = format!(
            "file:run_schedule_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = crate::database::Database::new(&url, "", 5);
        db.run_migrations().await.unwrap();
        let dal = DAL::new(db);
        let fire = UniversalTimestamp::now();
        let schedule = dal
            .schedule()
            .create(NewSchedule::cron("wf", "0 * * * *", fire))
            .await
            .unwrap();
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "wf".to_string(),
                workflow_version: "1.0".to_string(),
                status: "Completed".to_string(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        dal.schedule_execution()
            .create(NewScheduleExecution {
                schedule_id: schedule.id,
                workflow_execution_id: Some(run),
                scheduled_time: Some(fire),
                claimed_at: None,
                context_hash: None,
            })
            .await
            .unwrap();
        let from_run = schedule_of_run(&dal, run).await.unwrap().expect("stored");
        assert_eq!(from_run.schedule_id, schedule.id);
        assert_eq!(from_run.cron_expression.as_deref(), Some("0 * * * *"));

        crate::interact_on_backend!(&dal, |conn| {
            diesel::update(workflow_execution_schedules::table.find(run))
                .set((
                    workflow_execution_schedules::schedule_id.eq(None::<UniversalUuid>),
                    workflow_execution_schedules::schedule_type.eq(None::<String>),
                ))
                .execute(conn)
        })
        .unwrap();
        let from_link = schedule_of_run(&dal, run).await.unwrap();
        assert_eq!(from_link.as_ref(), Some(&from_run));

        // CLOACINA-T-1722: the delete copies the schedule of the link.
        dal.schedule().delete(schedule.id).await.unwrap();
        assert_eq!(schedule_of_run(&dal, run).await.unwrap(), Some(from_run));
    }
}
