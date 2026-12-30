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

//! Unified Schedule DAL with runtime backend selection
//!
//! This module gives the operations of the unified `schedules` table. That
//! table replaces the separate `cron_schedules` and `trigger_schedules`
//! tables. It works with the PostgreSQL and the SQLite backends. It selects
//! the implementation at runtime from the type of the database connection.

mod backfill;
mod crud;

use diesel::prelude::*;

use super::DAL;
use crate::dal::unified::models::{NewUnifiedSchedule, UnifiedSchedule};
use crate::database::WriteTransaction;
use crate::database::schema::unified::{schedule_executions, schedules, workflow_packages};
use crate::database::universal_types::{
    DbTimestamp, DbUuid, UniversalBool, UniversalTimestamp, UniversalUuid,
};
use crate::error::ValidationError;
use crate::models::schedule::{CatchupPolicy, CronScheduleOptions, NewSchedule, Schedule};
use chrono::{DateTime, Utc};

/// The end of the last page: 9999-12-31, later than each link. SQLite compares
/// times as text, and this one sorts last there too.
const NO_END: UniversalTimestamp = UniversalTimestamp(
    chrono::NaiveDate::from_ymd_opt(9999, 12, 31)
        .unwrap()
        .and_time(chrono::NaiveTime::MIN)
        .and_utc(),
);

/// The links that one transaction of [`ScheduleDAL::delete`] copies.
const ORIGIN_PAGE: i64 = 1000;

/// Writes schedule `$1` into its runs that have no schedule in their row
/// (CLOACINA-T-1722). It takes the links that started after `$2` and not after
/// `$3`. Both ends are plain comparisons, so SQLite also reads only the links
/// of the page from the index. The newest link of a run counts, as in
/// `run_alerts::schedules_of_runs`.
const COPY_ORIGIN: &str = "\
    UPDATE workflow_executions \
    SET schedule_id = s.id, \
        schedule_type = s.schedule_type, \
        schedule_workflow_name = s.workflow_name, \
        schedule_trigger_name = s.trigger_name, \
        schedule_cron_expression = s.cron_expression, \
        schedule_time = link.scheduled_time \
    FROM schedule_executions link \
    JOIN schedules s ON s.id = link.schedule_id \
    WHERE link.schedule_id = $1 \
      AND link.started_at > $2 \
      AND link.started_at <= $3 \
      AND workflow_executions.id = link.workflow_execution_id \
      AND workflow_executions.schedule_id IS NULL \
      AND NOT EXISTS ( \
          SELECT 1 FROM schedule_executions newer \
          WHERE newer.workflow_execution_id = link.workflow_execution_id \
            AND newer.created_at > link.created_at)";

/// `true` when the package `$user.0` has a version in service that is not in
/// `$user.1` (CLOACINA-T-1755). With `$lock`, the versions of the package keep
/// their state until the transaction ends. The lock is a statement of its own:
/// a statement that waits for a lock does not see each row that the other
/// transaction changed. It runs on a connection of either backend.
macro_rules! other_version_in_service {
    ($conn:expr, $lock:expr, $user:expr) => {{
        let (package_name, loaded): (String, Vec<UniversalUuid>) = $user;
        let locked = if $lock {
            diesel::sql_query("SELECT id FROM workflow_packages WHERE package_name = $1 FOR SHARE")
                .bind::<diesel::sql_types::Text, _>(&package_name)
                .execute($conn)
        } else {
            Ok(0)
        };
        locked.and_then(|_| {
            workflow_packages::table
                .filter(workflow_packages::package_name.eq(package_name))
                .filter(workflow_packages::superseded.eq(UniversalBool::from(false)))
                .filter(workflow_packages::build_status.eq("success"))
                .filter(workflow_packages::id.ne_all(loaded))
                .count()
                .get_result::<i64>($conn)
                .map(|others| others > 0)
        })
    }};
}

/// One fire time that a claim of a cron schedule can take (CLOACINA-T-1020).
/// It also holds the values that the schedule row gets when this fire is the
/// last one taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronFireCandidate {
    /// The fire time. It becomes `scheduled_time` of the schedule execution.
    pub scheduled_time: DateTime<Utc>,
    /// `schedules.last_run_at` when this is the last fire taken.
    pub last_run_at: DateTime<Utc>,
    /// `schedules.next_run_at` when this is the last fire taken. It may be in
    /// the past: the schedule then stays due and the next pass goes on.
    pub next_run_at: DateTime<Utc>,
}

/// A fire that a claim took: its schedule execution row exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedCronFire {
    /// Id of the schedule execution row.
    pub schedule_execution_id: UniversalUuid,
    /// The fire time.
    pub scheduled_time: DateTime<Utc>,
}

/// Result of [`ScheduleDAL::claim_cron_fires`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CronClaimOutcome {
    /// The fires taken, oldest first: a prefix of the candidates.
    Claimed(Vec<ClaimedCronFire>),
    /// The schedule is not due, not active, or its row changed after the
    /// caller read it (another scheduler took the fires). Nothing changed.
    NotClaimed,
    /// The schedule has as many active runs as its limit allows. Nothing
    /// changed: the schedule stays due.
    AtLimit {
        /// Active runs counted under the claim.
        active: i64,
    },
}

/// Data access layer for unified schedule operations with runtime backend selection.
#[derive(Clone)]
pub struct ScheduleDAL<'a> {
    dal: &'a DAL,
}

impl<'a> ScheduleDAL<'a> {
    /// Creates a new ScheduleDAL instance.
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Creates a new schedule record in the database.
    ///
    /// Only one anonymous cron schedule (no `instance_name`) can exist for
    /// each workflow name, cron expression and timezone. A second `create`
    /// with the same three is a unique violation (index
    /// `idx_schedules_cron_identity`, CLOACINA-T-1042). To register such a
    /// schedule again, use `upsert_cron`.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the insert fails.
    /// The insert fails, for example, on a unique violation of `idx_schedules_cron_identity`.
    /// It also returns an error when the read of the new row fails.
    pub async fn create(&self, new_schedule: NewSchedule) -> Result<Schedule, ValidationError> {
        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();

        let new_unified = NewUnifiedSchedule {
            id,
            schedule_type: new_schedule.schedule_type,
            workflow_name: new_schedule.workflow_name,
            enabled: new_schedule
                .enabled
                .unwrap_or_else(|| UniversalBool::from(true)),
            cron_expression: new_schedule.cron_expression,
            timezone: new_schedule.timezone,
            catchup_policy: new_schedule.catchup_policy,
            start_date: new_schedule.start_date,
            end_date: new_schedule.end_date,
            trigger_name: new_schedule.trigger_name,
            poll_interval_ms: new_schedule.poll_interval_ms,
            allow_concurrent: new_schedule.allow_concurrent,
            next_run_at: new_schedule.next_run_at,
            created_at: now,
            updated_at: now,
            params: new_schedule.params,
            instance_name: new_schedule.instance_name,
            max_active_runs: new_schedule.max_active_runs,
        };

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(schedules::table)
                .values(&new_unified)
                .execute(conn)
        })?;

        let result: UnifiedSchedule =
            crate::interact_on_backend!(self.dal, |conn| schedules::table.find(id).first(conn))?;

        Ok(result.into())
    }

    /// Look up a NAMED instance schedule by `(workflow_name, instance_name)`
    /// (COLLIERY-I-0115). `Ok(None)` when no such instance exists.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn find_by_instance_name(
        &self,
        workflow_name: &str,
        instance_name: &str,
    ) -> Result<Option<Schedule>, ValidationError> {
        let wf = workflow_name.to_string();
        let inst = instance_name.to_string();
        let result: Option<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::workflow_name.eq(wf))
                .filter(schedules::instance_name.eq(inst))
                .first(conn)
                .optional()
        })?;
        Ok(result.map(Into::into))
    }

    /// Retrieves a schedule by its ID.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no schedule has this id.
    pub async fn get_by_id(&self, id: UniversalUuid) -> Result<Schedule, ValidationError> {
        let result: UnifiedSchedule =
            crate::interact_on_backend!(self.dal, |conn| schedules::table.find(id).first(conn))?;
        Ok(result.into())
    }

    /// Lists schedules with optional filtering by type and enabled status.
    ///
    /// With no type, the list holds the cron and trigger schedules. A
    /// backfill (CLOACINA-T-1020) is not a live schedule: ask for the type
    /// `"backfill"`, or use `list_backfills`.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn list(
        &self,
        schedule_type: Option<&str>,
        enabled_only: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Schedule>, ValidationError> {
        let schedule_type = schedule_type.map(|s| s.to_string());
        let enabled_true = UniversalBool::from(true);
        let results: Vec<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            let mut query = schedules::table.into_boxed();

            match schedule_type {
                Some(ref stype) => query = query.filter(schedules::schedule_type.eq(stype)),
                None => query = query.filter(schedules::schedule_type.ne("backfill")),
            }

            if enabled_only {
                query = query.filter(schedules::enabled.eq(enabled_true));
            }

            query
                .order(schedules::created_at.desc())
                .limit(limit)
                .offset(offset)
                .load(conn)
        })?;

        Ok(results.into_iter().map(|r| r.into()).collect())
    }

    /// Enables a schedule.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn enable(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        let enabled_true = UniversalBool::from(true);

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::enabled.eq(enabled_true),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Disables a schedule.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn disable(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        let enabled_false = UniversalBool::from(false);

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::enabled.eq(enabled_false),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Pauses a schedule (CLOACINA-T-0749). The scheduler does not fire it until
    /// an operator resumes it. This is not `disable`: a pause is a transient
    /// operator state.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn pause(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        let paused_true = UniversalBool::from(true);

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::paused.eq(paused_true),
                    schedules::paused_at.eq(Some(now)),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Resumes a paused schedule (CLOACINA-T-0749). It clears the paused flag,
    /// so the scheduler fires the schedule again. It does not change
    /// `next_run_at`. The catch-up policy of the schedule controls the fires
    /// missed during the pause. With `skip` (the default), the scheduler fires
    /// once and drops the other missed fires.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn resume(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        let paused_false = UniversalBool::from(false);

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::paused.eq(paused_false),
                    schedules::paused_at.eq(None::<UniversalTimestamp>),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Deletes a schedule from the database.
    ///
    /// The delete also deletes the links to the runs that the schedule
    /// started. So a run with only the link first gets the schedule in its own
    /// row (CLOACINA-T-1722). The copy goes in pages, oldest link first. Each
    /// page is a transaction of its own, so a run in flight waits for one page
    /// at most. The last page and the delete are one transaction. A stop
    /// in the middle leaves the schedule and correct copies, and the next
    /// delete does the rest.
    ///
    /// SQLite has one writer. There, each page also deletes its links
    /// (CLOACINA-T-1705), so another writer waits for one page at most. A stop
    /// in the middle then leaves the schedule without its oldest links.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the copy or the delete fails.
    pub async fn delete(&self, id: UniversalUuid) -> Result<(), ValidationError> {
        self.delete_when(id, None).await.map(|_| ())
    }

    /// Deletes a schedule of the package `package_name`, as [`Self::delete`]
    /// does, when the package needs it no more (CLOACINA-T-1755). That is when
    /// `loaded` has the version in service, or when no version is in service.
    /// Returns `false` when a different version is in service: the schedule
    /// then stays.
    ///
    /// The last check and the delete are one transaction. On PostgreSQL, a
    /// share lock on the versions of the package makes a change of them wait.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the read, the copy or the delete fails.
    pub async fn delete_of_package(
        &self,
        id: UniversalUuid,
        package_name: &str,
        loaded: Vec<UniversalUuid>,
    ) -> Result<bool, ValidationError> {
        let user = (package_name.to_string(), loaded);
        // On SQLite, a page of the copy deletes its links. So check first.
        let first = user.clone();
        let needed = crate::interact_on_backend!(self.dal, |conn| {
            other_version_in_service!(conn, false, first)
        })?;
        if needed {
            return Ok(false);
        }
        self.delete_when(id, Some(user)).await
    }

    /// The delete of [`Self::delete`], and of [`Self::delete_of_package`] when
    /// `user` has a package name and the versions that are loaded.
    async fn delete_when(
        &self,
        id: UniversalUuid,
        user: Option<(String, Vec<UniversalUuid>)>,
    ) -> Result<bool, ValidationError> {
        let lock = super::workflow_packages::row_locks(self.dal);
        let mut after = UniversalTimestamp(DateTime::UNIX_EPOCH);
        while let Some(end) = self.copy_origin_page(id, after).await? {
            after = end;
        }
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                if let Some(user) = user
                    && other_version_in_service!(conn, lock, user)?
                {
                    return Ok(false);
                }
                diesel::sql_query(COPY_ORIGIN)
                    .bind::<DbUuid, _>(id)
                    .bind::<DbTimestamp, _>(after)
                    .bind::<DbTimestamp, _>(NO_END)
                    .execute(conn)?;
                diesel::delete(schedules::table.find(id)).execute(conn)?;
                Ok(true)
            })
        })
        .map_err(Into::into)
    }

    /// Copies the schedule to the runs of the next full page of links that
    /// started after `after`. Returns the start time of the last link of the
    /// page. `None`: there is no full page, and the call copies nothing. On
    /// SQLite, the call also deletes the links of the page.
    async fn copy_origin_page(
        &self,
        id: UniversalUuid,
        after: UniversalTimestamp,
    ) -> Result<Option<UniversalTimestamp>, ValidationError> {
        let one_writer = !super::workflow_packages::row_locks(self.dal);
        let end = crate::interact_on_backend!(self.dal, |conn| {
            let end: Option<UniversalTimestamp> = schedule_executions::table
                .filter(schedule_executions::schedule_id.eq(id))
                .filter(schedule_executions::started_at.gt(after))
                .order(schedule_executions::started_at.asc())
                .select(schedule_executions::started_at)
                .offset(ORIGIN_PAGE - 1)
                .first(conn)
                .optional()?;
            if let Some(end) = end {
                diesel::sql_query(COPY_ORIGIN)
                    .bind::<DbUuid, _>(id)
                    .bind::<DbTimestamp, _>(after)
                    .bind::<DbTimestamp, _>(end)
                    .execute(conn)?;
                if one_writer {
                    diesel::delete(
                        schedule_executions::table
                            .filter(schedule_executions::schedule_id.eq(id))
                            .filter(schedule_executions::started_at.gt(after))
                            .filter(schedule_executions::started_at.le(end)),
                    )
                    .execute(conn)?;
                }
            }
            Ok::<_, diesel::result::Error>(end)
        })?;
        Ok(end)
    }

    /// The workflows that an operator paused. A schedule of one of them does
    /// not fire: it stays due, as a paused schedule does (CLOACINA-T-1698).
    async fn paused_workflows(&self) -> Result<Vec<String>, ValidationError> {
        self.dal
            .workflow_packages()
            .paused_workflow_names()
            .await
            .map_err(|e| ValidationError::ExecutionFailed {
                message: format!("Failed to read the paused workflows: {e}"),
            })
    }

    /// Retrieves all enabled, not paused cron schedules that are due for
    /// execution. A schedule of a paused workflow is not in the list.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_due_cron_schedules(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<Schedule>, ValidationError> {
        let now_ts = UniversalTimestamp::from(now);
        let enabled_true = UniversalBool::from(true);

        let paused_workflows = self.paused_workflows().await?;
        let results: Vec<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::schedule_type.eq("cron"))
                .filter(schedules::enabled.eq(enabled_true))
                .filter(schedules::paused.eq(UniversalBool::from(false)))
                .filter(schedules::workflow_name.ne_all(paused_workflows))
                .filter(schedules::next_run_at.le(Some(now_ts)))
                .order(schedules::next_run_at.asc())
                .load(conn)
        })?;

        Ok(results.into_iter().map(|r| r.into()).collect())
    }

    /// Earliest `next_run_at` over all enabled, not paused cron schedules, or
    /// `None` when there are none. It leaves out the schedules of a paused
    /// workflow. The timer-driven scheduler uses it in its
    /// sleep-until-next-due loop (CLOACINA-T-0743). The scheduler sleeps until
    /// this instant, and does not poll on a fixed interval.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn next_cron_due_time(&self) -> Result<Option<DateTime<Utc>>, ValidationError> {
        let enabled_true = UniversalBool::from(true);

        let paused_workflows = self.paused_workflows().await?;
        let earliest: Option<UniversalTimestamp> = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::schedule_type.eq("cron"))
                .filter(schedules::enabled.eq(enabled_true))
                .filter(schedules::paused.eq(UniversalBool::from(false)))
                .filter(schedules::workflow_name.ne_all(paused_workflows))
                .filter(schedules::next_run_at.is_not_null())
                .order(schedules::next_run_at.asc())
                .select(schedules::next_run_at)
                .first::<Option<UniversalTimestamp>>(conn)
                .optional()
        })?
        .flatten();

        Ok(earliest.map(DateTime::<Utc>::from))
    }

    /// Atomically claims and updates a cron schedule's timing.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update transaction fails.
    pub async fn claim_and_update_cron(
        &self,
        id: UniversalUuid,
        current_time: DateTime<Utc>,
        last_run: DateTime<Utc>,
        next_run: DateTime<Utc>,
    ) -> Result<bool, ValidationError> {
        crate::dispatch_backend!(
            self.dal.backend(),
            self.claim_and_update_cron_postgres(id, current_time, last_run, next_run)
                .await,
            self.claim_and_update_cron_sqlite(id, current_time, last_run, next_run)
                .await
        )
    }

    /// Takes the next fires of a due cron schedule, or of a due backfill, in
    /// one transaction (CLOACINA-T-1020).
    ///
    /// `candidates` are the fire times that the caller wants, oldest first.
    /// The claim takes as many of them as the limit on active runs allows. It
    /// writes one schedule execution row for each. Then it moves `last_run_at`
    /// and `next_run_at` to the values of the last fire that it took. So the
    /// claim does not lose a fire that it leaves: the schedule row still
    /// points at it.
    ///
    /// Three things make this safe with more than one scheduler:
    ///
    /// * The first statement is an UPDATE of the schedule row that requires
    ///   `next_run_at` to equal `expected_next_run`, the value the caller
    ///   read. A scheduler that computed its candidates from an older row
    ///   matches nothing. (`next_run_at <= now` alone is not enough: a
    ///   schedule with a backlog stays due after a claim.)
    /// * That UPDATE locks the row until the transaction ends, so the count
    ///   of active runs and the new rows of two schedulers cannot interleave.
    /// * The claim writes the rows in the same transaction. So a later claim
    ///   counts them, also before the handoff of the runs.
    ///
    /// A run is active while its schedule execution row is open
    /// (`completed_at IS NULL`) and has no link to a workflow execution in a
    /// terminal state. A row with no link counts: its handoff is in flight,
    /// or it waits for the cron recovery sweep.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn claim_cron_fires(
        &self,
        id: UniversalUuid,
        current_time: DateTime<Utc>,
        expected_next_run: DateTime<Utc>,
        candidates: Vec<CronFireCandidate>,
        max_active_runs: Option<i64>,
    ) -> Result<CronClaimOutcome, ValidationError> {
        use crate::dal::unified::models::NewUnifiedScheduleExecution;
        use crate::database::schema::unified::{schedule_executions, workflow_executions};

        if candidates.is_empty() {
            return Ok(CronClaimOutcome::NotClaimed);
        }

        let current_ts = UniversalTimestamp::from(current_time);
        let expected_ts = UniversalTimestamp::from(expected_next_run);
        let now = UniversalTimestamp::now();
        let enabled_true = UniversalBool::from(true);

        let outcome = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                // Lock the row and check that it is the row the caller read.
                // The assignment changes nothing.
                let locked = diesel::update(schedules::table.find(id))
                    .filter(schedules::schedule_type.eq_any(["cron", "backfill"]))
                    .filter(schedules::next_run_at.eq(Some(expected_ts)))
                    .filter(schedules::next_run_at.le(Some(current_ts)))
                    .filter(schedules::enabled.eq(enabled_true))
                    .filter(schedules::paused.eq(UniversalBool::from(false)))
                    .set(schedules::workflow_name.eq(schedules::workflow_name))
                    .execute(conn)?;
                if locked != 1 {
                    return Ok(CronClaimOutcome::NotClaimed);
                }

                let take = match max_active_runs {
                    None => candidates.len(),
                    Some(limit) => {
                        let active: i64 = schedule_executions::table
                            .left_join(
                                workflow_executions::table
                                    .on(schedule_executions::workflow_execution_id
                                        .eq(workflow_executions::id.nullable())),
                            )
                            .filter(schedule_executions::schedule_id.eq(id))
                            .filter(schedule_executions::completed_at.is_null())
                            .filter(
                                schedule_executions::workflow_execution_id.is_null().or(
                                    workflow_executions::status
                                        .nullable()
                                        .ne("Completed")
                                        .and(workflow_executions::status.nullable().ne("Failed"))
                                        .and(
                                            workflow_executions::status.nullable().ne("Cancelled"),
                                        ),
                                ),
                            )
                            .count()
                            .get_result(conn)?;
                        let free = (limit - active).max(0) as usize;
                        if free == 0 {
                            return Ok(CronClaimOutcome::AtLimit { active });
                        }
                        free.min(candidates.len())
                    }
                };

                let mut claimed = Vec::with_capacity(take);
                for candidate in &candidates[..take] {
                    let row_id = UniversalUuid::new_v4();
                    let row = NewUnifiedScheduleExecution {
                        id: row_id,
                        schedule_id: id,
                        workflow_execution_id: None,
                        scheduled_time: Some(UniversalTimestamp::from(candidate.scheduled_time)),
                        claimed_at: Some(now),
                        context_hash: None,
                        started_at: now,
                        created_at: now,
                        updated_at: now,
                    };
                    diesel::insert_into(schedule_executions::table)
                        .values(&row)
                        .execute(conn)?;
                    claimed.push(ClaimedCronFire {
                        schedule_execution_id: row_id,
                        scheduled_time: candidate.scheduled_time,
                    });
                }

                let last = &candidates[take - 1];
                diesel::update(schedules::table.find(id))
                    .set((
                        schedules::last_run_at.eq(Some(UniversalTimestamp::from(last.last_run_at))),
                        schedules::next_run_at.eq(Some(UniversalTimestamp::from(last.next_run_at))),
                        schedules::updated_at.eq(now),
                    ))
                    .execute(conn)?;

                Ok(CronClaimOutcome::Claimed(claimed))
            })
        })?;

        Ok(outcome)
    }

    /// Gives back fires that a claim took and whose runs did not start
    /// (CLOACINA-T-1697). It moves the schedule back, so that the first of them
    /// is due again, and deletes their schedule execution rows.
    ///
    /// `claimed_next_run` is the `next_run_at` that the claim wrote. When the
    /// schedule has another value, or does not exist, the function changes
    /// nothing and returns `false`. `last_run` and `next_run` are the times
    /// from before the first of the fires.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn return_cron_fires(
        &self,
        id: UniversalUuid,
        schedule_execution_ids: Vec<UniversalUuid>,
        claimed_next_run: DateTime<Utc>,
        last_run: Option<DateTime<Utc>>,
        next_run: DateTime<Utc>,
    ) -> Result<bool, ValidationError> {
        use crate::database::schema::unified::schedule_executions;

        let claimed_ts = UniversalTimestamp::from(claimed_next_run);
        let last_run_ts = last_run.map(UniversalTimestamp::from);
        let next_run_ts = UniversalTimestamp::from(next_run);
        let now = UniversalTimestamp::now();

        let returned = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let moved = diesel::update(schedules::table.find(id))
                    .filter(schedules::next_run_at.eq(Some(claimed_ts)))
                    .set((
                        schedules::last_run_at.eq(last_run_ts),
                        schedules::next_run_at.eq(Some(next_run_ts)),
                        schedules::updated_at.eq(now),
                    ))
                    .execute(conn)?;
                if moved != 1 {
                    return Ok(false);
                }
                diesel::delete(
                    schedule_executions::table
                        .filter(schedule_executions::id.eq_any(&schedule_execution_ids)),
                )
                .execute(conn)?;
                Ok(true)
            })
        })?;
        Ok(returned)
    }

    /// The earliest `next_run_at` of the enabled, not paused cron schedules,
    /// without the schedules in `excluded` (CLOACINA-T-1020). The scheduler
    /// excludes the schedules that it holds at their limit on active runs.
    /// They stay due, and their due time must not hide the next fire of the
    /// others. It also leaves out the schedules of a paused workflow.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn next_cron_due_time_excluding(
        &self,
        excluded: Vec<UniversalUuid>,
    ) -> Result<Option<DateTime<Utc>>, ValidationError> {
        let enabled_true = UniversalBool::from(true);

        let paused_workflows = self.paused_workflows().await?;
        let earliest: Option<UniversalTimestamp> = crate::interact_on_backend!(self.dal, |conn| {
            let mut query = schedules::table
                .filter(schedules::schedule_type.eq("cron"))
                .filter(schedules::enabled.eq(enabled_true))
                .filter(schedules::paused.eq(UniversalBool::from(false)))
                .filter(schedules::workflow_name.ne_all(paused_workflows))
                .filter(schedules::next_run_at.is_not_null())
                .into_boxed();
            for id in excluded {
                query = query.filter(schedules::id.ne(id));
            }
            query
                .order(schedules::next_run_at.asc())
                .select(schedules::next_run_at)
                .first::<Option<UniversalTimestamp>>(conn)
                .optional()
        })?
        .flatten();

        Ok(earliest.map(DateTime::<Utc>::from))
    }

    /// Updates the last run and next run times for a schedule.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn update_schedule_times(
        &self,
        id: UniversalUuid,
        last_run: DateTime<Utc>,
        next_run: DateTime<Utc>,
    ) -> Result<(), ValidationError> {
        let last_run_ts = UniversalTimestamp::from(last_run);
        let next_run_ts = UniversalTimestamp::from(next_run);
        let now = UniversalTimestamp::now();

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::last_run_at.eq(Some(last_run_ts)),
                    schedules::next_run_at.eq(Some(next_run_ts)),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Takes each name of `trigger_names` from the schedules `replaced`
    /// (CLOACINA-T-1697), so that a new version of their package can use it.
    /// A cron schedule loses the name. When `cron` is true, the names are for
    /// cron schedules. The function then deletes a poll schedule with such a
    /// name, because the name is its identity.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when a statement fails.
    pub async fn release_trigger_names(
        &self,
        replaced: Vec<UniversalUuid>,
        trigger_names: Vec<String>,
        cron: bool,
    ) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                diesel::update(
                    schedules::table
                        .filter(schedules::id.eq_any(&replaced))
                        .filter(schedules::schedule_type.eq("cron"))
                        .filter(schedules::trigger_name.eq_any(&trigger_names)),
                )
                .set((
                    schedules::trigger_name.eq(None::<String>),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)?;
                if cron {
                    diesel::delete(
                        schedules::table
                            .filter(schedules::id.eq_any(&replaced))
                            .filter(schedules::schedule_type.eq("trigger"))
                            .filter(schedules::trigger_name.eq_any(&trigger_names)),
                    )
                    .execute(conn)?;
                }
                Ok(())
            })
        })?;
        Ok(())
    }

    /// Writes the options of a cron schedule (CLOACINA-T-1697). An option that
    /// the declaration does not have gets its default. `upsert_cron_declared` keeps the
    /// value of the row for it.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn replace_cron_options(
        &self,
        id: UniversalUuid,
        options: &CronScheduleOptions,
    ) -> Result<(), ValidationError> {
        let policy = options
            .catchup_policy
            .as_ref()
            .unwrap_or(&CatchupPolicy::Skip)
            .as_str();
        let max_active_runs = options.max_active_runs;
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::catchup_policy.eq(Some(policy)),
                    schedules::max_active_runs.eq(max_active_runs),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;
        Ok(())
    }

    /// Gives a cron schedule the name of its trigger (CLOACINA-T-1612), so
    /// that the trigger list and an execution show it. `trigger_name` is
    /// unique in a schema. When another schedule holds the name, the row
    /// keeps its value and the result is `false`.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn name_cron_schedule(
        &self,
        id: UniversalUuid,
        trigger_name: &str,
    ) -> Result<bool, ValidationError> {
        let name = trigger_name.to_string();
        let now = UniversalTimestamp::now();
        let named: bool = crate::interact_on_backend!(self.dal, |conn| {
            let taken: i64 = schedules::table
                .filter(schedules::trigger_name.eq(&name))
                .filter(schedules::id.ne(id))
                .count()
                .get_result(conn)?;
            if taken > 0 {
                return Ok::<_, diesel::result::Error>(false);
            }
            diesel::update(
                schedules::table
                    .find(id)
                    .filter(schedules::schedule_type.eq("cron"))
                    .filter(
                        schedules::trigger_name
                            .is_null()
                            .or(schedules::trigger_name.ne(&name)),
                    ),
            )
            .set((
                schedules::trigger_name.eq(Some(&name)),
                schedules::updated_at.eq(now),
            ))
            .execute(conn)?;
            Ok(true)
        })?;
        Ok(named)
    }

    /// Writes the time of the last fire of a trigger schedule
    /// (CLOACINA-T-1612). A cron schedule gets `last_run_at` from its claim.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn record_trigger_fire(
        &self,
        id: UniversalUuid,
        fired_at: DateTime<Utc>,
    ) -> Result<(), ValidationError> {
        let fired_at = UniversalTimestamp::from(fired_at);
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::last_run_at.eq(Some(fired_at)),
                    schedules::updated_at.eq(fired_at),
                ))
                .execute(conn)
        })?;
        Ok(())
    }

    /// Retrieves all enabled, not paused trigger schedules. A trigger of a
    /// paused workflow is not in the list.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_enabled_triggers(&self) -> Result<Vec<Schedule>, ValidationError> {
        let enabled_true = UniversalBool::from(true);

        let paused_workflows = self.paused_workflows().await?;
        let results: Vec<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::schedule_type.eq("trigger"))
                .filter(schedules::enabled.eq(enabled_true))
                .filter(schedules::paused.eq(UniversalBool::from(false)))
                .filter(schedules::workflow_name.ne_all(paused_workflows))
                .order(schedules::created_at.asc())
                .load(conn)
        })?;

        Ok(results.into_iter().map(|r| r.into()).collect())
    }

    /// Updates the last poll time for a trigger schedule.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn update_last_poll(
        &self,
        id: UniversalUuid,
        last_poll_at: DateTime<Utc>,
    ) -> Result<(), ValidationError> {
        let last_poll_ts = UniversalTimestamp::from(last_poll_at);
        let now = UniversalTimestamp::now();

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::last_poll_at.eq(Some(last_poll_ts)),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }

    /// Take the next poll of a trigger schedule (CLOACINA-T-1077).
    ///
    /// Sets `last_poll_at` to `now` only when all of these are true:
    ///
    /// - the row is an enabled, unpaused trigger row;
    /// - its `last_poll_at` still holds `read_last_poll_at`, the value that
    ///   the caller read;
    /// - that value is at least `interval` before `now`, or there is none.
    ///
    /// `true`: this caller polls. More than one scheduler can use one
    /// database (server replicas). Then one of them wins each interval. The
    /// compare on the read value makes the update a compare-and-set on both
    /// backends.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn claim_trigger_poll(
        &self,
        id: UniversalUuid,
        read_last_poll_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        interval: std::time::Duration,
    ) -> Result<bool, ValidationError> {
        if let Some(last) = read_last_poll_at {
            let due = chrono::Duration::from_std(interval)
                .ok()
                .and_then(|interval| last.checked_add_signed(interval));
            match due {
                Some(due) if due <= now => {}
                _ => return Ok(false),
            }
        }
        let read_ts = read_last_poll_at.map(UniversalTimestamp::from);
        let now_ts = UniversalTimestamp::from(now);
        let enabled_true = UniversalBool::from(true);

        let updated = crate::interact_on_backend!(self.dal, |conn| {
            let target = schedules::table
                .find(id)
                .filter(schedules::schedule_type.eq("trigger"))
                .filter(schedules::enabled.eq(enabled_true))
                .filter(schedules::paused.eq(UniversalBool::from(false)));
            match read_ts {
                Some(read) => diesel::update(target.filter(schedules::last_poll_at.eq(read)))
                    .set((
                        schedules::last_poll_at.eq(Some(now_ts)),
                        schedules::updated_at.eq(now_ts),
                    ))
                    .execute(conn),
                None => diesel::update(target.filter(schedules::last_poll_at.is_null()))
                    .set((
                        schedules::last_poll_at.eq(Some(now_ts)),
                        schedules::updated_at.eq(now_ts),
                    ))
                    .execute(conn),
            }
        })?;

        Ok(updated == 1)
    }

    /// Record why the last poll of a trigger gave no answer, or clear it
    /// with `None` after a poll that answered (CLOACINA-T-1077).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn set_last_poll_error(
        &self,
        id: UniversalUuid,
        error: Option<String>,
    ) -> Result<(), ValidationError> {
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set(schedules::last_poll_error.eq(error))
                .execute(conn)
        })?;
        Ok(())
    }

    /// Save the cursor of a trigger after a poll that answered skip
    /// (CLOACINA-T-1307). `None` clears it. A fire does not use this: it saves
    /// the cursor in the transaction that creates the run (see
    /// [`CursorSave`](crate::trigger::CursorSave)).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn set_trigger_cursor(
        &self,
        id: UniversalUuid,
        cursor: Option<String>,
    ) -> Result<(), ValidationError> {
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set(schedules::trigger_cursor.eq(cursor))
                .execute(conn)
        })?;
        Ok(())
    }

    /// Whether this schema has an enabled, unpaused poll trigger
    /// (CLOACINA-T-1077). The fleet control loop keeps one agent for a
    /// tenant that has one.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn has_active_poll_triggers(&self) -> Result<bool, ValidationError> {
        let enabled_true = UniversalBool::from(true);
        let count: i64 = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::schedule_type.eq("trigger"))
                .filter(schedules::enabled.eq(enabled_true))
                .filter(schedules::paused.eq(UniversalBool::from(false)))
                .count()
                .get_result(conn)
        })?;
        Ok(count > 0)
    }

    /// Upserts a trigger schedule by trigger_name.
    ///
    /// # Errors
    ///
    /// Returns `ValidationError::DatabaseQuery` when `new_schedule` has no `trigger_name`.
    /// Also returns an error when it cannot get a database connection, or when a query, insert or update fails.
    pub async fn upsert_trigger(
        &self,
        new_schedule: NewSchedule,
    ) -> Result<Schedule, ValidationError> {
        let trigger_name =
            new_schedule
                .trigger_name
                .clone()
                .ok_or_else(|| ValidationError::DatabaseQuery {
                    message: "trigger_name is required for upsert_trigger".to_string(),
                })?;

        let trigger_name_check = trigger_name.clone();

        // Check if a schedule with this trigger_name already exists
        let existing: Option<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::trigger_name.eq(trigger_name_check))
                .filter(schedules::schedule_type.eq("trigger"))
                .first(conn)
                .optional()
        })?;

        if let Some(existing) = existing {
            // Update existing schedule
            let now = UniversalTimestamp::now();
            let existing_id = existing.id;
            let workflow_name = new_schedule.workflow_name;
            let poll_interval_ms = new_schedule.poll_interval_ms;
            let allow_concurrent = new_schedule.allow_concurrent;
            let enabled = new_schedule
                .enabled
                .unwrap_or_else(|| UniversalBool::from(true));

            crate::interact_on_backend!(self.dal, |conn| {
                diesel::update(schedules::table.find(existing_id))
                    .set((
                        schedules::workflow_name.eq(workflow_name),
                        schedules::poll_interval_ms.eq(poll_interval_ms),
                        schedules::allow_concurrent.eq(allow_concurrent),
                        schedules::enabled.eq(enabled),
                        schedules::updated_at.eq(now),
                    ))
                    .execute(conn)
            })?;

            let result: UnifiedSchedule = crate::interact_on_backend!(self.dal, |conn| {
                schedules::table.find(existing_id).first(conn)
            })?;

            Ok(result.into())
        } else {
            // Insert new schedule
            let id = UniversalUuid::new_v4();
            let now = UniversalTimestamp::now();

            let new_unified = NewUnifiedSchedule {
                id,
                schedule_type: new_schedule.schedule_type,
                workflow_name: new_schedule.workflow_name,
                enabled: new_schedule
                    .enabled
                    .unwrap_or_else(|| UniversalBool::from(true)),
                cron_expression: new_schedule.cron_expression,
                timezone: new_schedule.timezone,
                catchup_policy: new_schedule.catchup_policy,
                start_date: new_schedule.start_date,
                end_date: new_schedule.end_date,
                trigger_name: new_schedule.trigger_name,
                poll_interval_ms: new_schedule.poll_interval_ms,
                allow_concurrent: new_schedule.allow_concurrent,
                next_run_at: new_schedule.next_run_at,
                created_at: now,
                updated_at: now,
                params: new_schedule.params,
                instance_name: new_schedule.instance_name,
                max_active_runs: new_schedule.max_active_runs,
            };

            crate::interact_on_backend!(self.dal, |conn| {
                diesel::insert_into(schedules::table)
                    .values(&new_unified)
                    .execute(conn)
            })?;

            let result: UnifiedSchedule =
                crate::interact_on_backend!(self.dal, |conn| schedules::table
                    .find(id)
                    .first(conn))?;

            Ok(result.into())
        }
    }

    /// `upsert_cron` with what the declaration sets on
    /// the schedule (CLOACINA-T-1020). A new row gets the declared values. A
    /// row that exists gets each declared value and keeps the others. So a
    /// re-load of a package that declares no catch-up policy does not undo a
    /// policy that an operator set on the row.
    ///
    /// Two callers at the same moment get the same row (CLOACINA-T-1042). An
    /// example is two server replicas that load one package. The insert is
    /// `ON CONFLICT DO NOTHING` on the unique index
    /// `idx_schedules_cron_identity`. The caller whose insert wrote nothing
    /// reads the row of the other.
    ///
    /// # Errors
    ///
    /// Returns `ValidationError::DatabaseQuery` when `new_schedule` has no `cron_expression`.
    /// It also returns `ValidationError::DatabaseQuery` when the read finds no row after the insert of another caller.
    /// Also returns an error when it cannot get a database connection, or when a query, insert or update fails.
    pub async fn upsert_cron_declared(
        &self,
        mut new_schedule: NewSchedule,
        options: &CronScheduleOptions,
    ) -> Result<Schedule, ValidationError> {
        options.apply_to(&mut new_schedule);
        let declared_catchup = options
            .catchup_policy
            .as_ref()
            .map(|policy| policy.as_str().to_string());
        let declared_max_active_runs = options.max_active_runs;
        // Identity of a cron schedule: (workflow_name, cron_expression,
        // timezone). Re-registering the same packaged cron on a reconcile
        // re-load updates the existing row instead of inserting a duplicate.
        let cron_expression =
            new_schedule
                .cron_expression
                .clone()
                .ok_or_else(|| ValidationError::DatabaseQuery {
                    message: "cron_expression is required for upsert_cron".to_string(),
                })?;
        let workflow_name = new_schedule.workflow_name.clone();
        let timezone = new_schedule.timezone.clone();
        let next_run_at = new_schedule.next_run_at;
        let enabled = new_schedule
            .enabled
            .unwrap_or_else(|| UniversalBool::from(true));

        let existing = match self
            .find_cron_by_identity(&workflow_name, &cron_expression, timezone.as_deref())
            .await?
        {
            Some(existing) => existing,
            None => {
                let id = UniversalUuid::new_v4();
                let now = UniversalTimestamp::now();
                let new_unified = NewUnifiedSchedule {
                    id,
                    schedule_type: new_schedule.schedule_type,
                    workflow_name: new_schedule.workflow_name,
                    enabled,
                    cron_expression: new_schedule.cron_expression,
                    timezone: new_schedule.timezone,
                    catchup_policy: new_schedule.catchup_policy,
                    start_date: new_schedule.start_date,
                    end_date: new_schedule.end_date,
                    trigger_name: new_schedule.trigger_name,
                    poll_interval_ms: new_schedule.poll_interval_ms,
                    allow_concurrent: new_schedule.allow_concurrent,
                    next_run_at: new_schedule.next_run_at,
                    created_at: now,
                    updated_at: now,
                    params: new_schedule.params,
                    instance_name: new_schedule.instance_name,
                    max_active_runs: new_schedule.max_active_runs,
                };
                if self.insert_cron_if_absent(new_unified).await? {
                    let result: UnifiedSchedule =
                        crate::interact_on_backend!(self.dal, |conn| schedules::table
                            .find(id)
                            .first(conn))?;
                    return Ok(result.into());
                }
                // Another caller inserted the row between the read and the
                // insert. Go on with its row, as for a row that existed.
                self.find_cron_by_identity(&workflow_name, &cron_expression, timezone.as_deref())
                    .await?
                    .ok_or_else(|| ValidationError::DatabaseQuery {
                        message: format!(
                            "cron schedule of workflow '{}' was removed while it was registered",
                            workflow_name
                        ),
                    })?
            }
        };

        let now = UniversalTimestamp::now();
        let existing_id = existing.id;

        // `next_run_at` and `last_run_at` of a row that exists are the
        // state of the schedule: a registration does not move them
        // (CLOACINA-T-1041). A load after a restart would else erase the
        // fires that were missed. Only a row with no `next_run_at` gets
        // the new one.
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(existing_id))
                .set((
                    schedules::enabled.eq(enabled),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(existing_id))
                .filter(schedules::next_run_at.is_null())
                .set(schedules::next_run_at.eq(next_run_at))
                .execute(conn)
        })?;

        if let Some(policy) = declared_catchup {
            crate::interact_on_backend!(self.dal, |conn| {
                diesel::update(schedules::table.find(existing_id))
                    .set(schedules::catchup_policy.eq(Some(policy)))
                    .execute(conn)
            })?;
        }
        if let Some(limit) = declared_max_active_runs {
            crate::interact_on_backend!(self.dal, |conn| {
                diesel::update(schedules::table.find(existing_id))
                    .set(schedules::max_active_runs.eq(Some(limit)))
                    .execute(conn)
            })?;
        }

        let result: UnifiedSchedule = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table.find(existing_id).first(conn)
        })?;
        Ok(result.into())
    }

    /// The anonymous cron schedule with this identity: workflow name, cron
    /// expression and timezone (no timezone is UTC). A named instance and a
    /// row of another schedule type are never it. With more than one row (a
    /// schema that does not have the unique index yet), the oldest.
    async fn find_cron_by_identity(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: Option<&str>,
    ) -> Result<Option<UnifiedSchedule>, ValidationError> {
        let wf = workflow_name.to_string();
        let cron = cron_expression.to_string();
        let tz = timezone.unwrap_or("UTC").to_string();
        let existing: Option<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            let mut q = schedules::table
                .filter(schedules::schedule_type.eq("cron"))
                .filter(schedules::instance_name.is_null())
                .filter(schedules::workflow_name.eq(wf))
                .filter(schedules::cron_expression.eq(cron))
                .into_boxed();
            q = if tz == "UTC" {
                q.filter(schedules::timezone.is_null().or(schedules::timezone.eq(tz)))
            } else {
                q.filter(schedules::timezone.eq(tz))
            };
            q.order((schedules::created_at.asc(), schedules::id.asc()))
                .first(conn)
                .optional()
        })?;
        Ok(existing)
    }

    /// Inserts an anonymous cron schedule unless a row with its identity is
    /// there (`ON CONFLICT DO NOTHING`, on both backends). Returns whether it
    /// wrote the row. The unique index `idx_schedules_cron_identity`
    /// (migration 060) makes a second insert a conflict.
    async fn insert_cron_if_absent(
        &self,
        new_unified: NewUnifiedSchedule,
    ) -> Result<bool, ValidationError> {
        let inserted: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(schedules::table)
                .values(&new_unified)
                .on_conflict_do_nothing()
                .execute(conn)
        })?;
        Ok(inserted == 1)
    }

    /// Retrieves a schedule by its trigger name.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_by_trigger_name(
        &self,
        name: &str,
    ) -> Result<Option<Schedule>, ValidationError> {
        let name_owned = name.to_string();
        let result: Option<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::trigger_name.eq(name_owned))
                .filter(schedules::schedule_type.eq("trigger"))
                .first(conn)
                .optional()
        })?;

        Ok(result.map(|r| r.into()))
    }

    /// Finds schedules by workflow name.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn find_by_workflow(
        &self,
        workflow_name: &str,
    ) -> Result<Vec<Schedule>, ValidationError> {
        let name_owned = workflow_name.to_string();
        let results: Vec<UnifiedSchedule> = crate::interact_on_backend!(self.dal, |conn| {
            schedules::table
                .filter(schedules::workflow_name.eq(name_owned))
                .order(schedules::created_at.desc())
                .load(conn)
        })?;

        Ok(results.into_iter().map(|r| r.into()).collect())
    }

    /// Updates the cron expression and timezone for a cron schedule.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn update_cron_expression_and_timezone(
        &self,
        id: UniversalUuid,
        cron_expression: Option<&str>,
        timezone: Option<&str>,
        next_run: DateTime<Utc>,
    ) -> Result<(), ValidationError> {
        let cron_expression_owned = cron_expression.map(|s| s.to_string());
        let timezone_owned = timezone.map(|s| s.to_string());
        let next_run_ts = UniversalTimestamp::from(next_run);
        let now = UniversalTimestamp::now();

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(schedules::table.find(id))
                .set((
                    schedules::cron_expression.eq(cron_expression_owned),
                    schedules::timezone.eq(timezone_owned),
                    schedules::next_run_at.eq(Some(next_run_ts)),
                    schedules::updated_at.eq(now),
                ))
                .execute(conn)
        })?;

        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<'a> ScheduleDAL<'a> {
    /// Upserts a cron schedule by its identity (workflow_name, cron_expression,
    /// timezone). Idempotent (CLOACINA-T-0669, CLOACINA-T-1041). A new
    /// registration of the same packaged cron trigger keeps the row that
    /// exists, with its `next_run_at` and `last_run_at`. An example is each
    /// reconcile re-load. It does not insert a duplicate. Returns the
    /// resulting schedule.
    ///
    /// # Errors
    ///
    /// Returns the errors of `upsert_cron_declared`.
    pub async fn upsert_cron(
        &self,
        new_schedule: NewSchedule,
    ) -> Result<Schedule, ValidationError> {
        self.upsert_cron_declared(new_schedule, &CronScheduleOptions::default())
            .await
    }
}

#[cfg(test)]
mod tests;
