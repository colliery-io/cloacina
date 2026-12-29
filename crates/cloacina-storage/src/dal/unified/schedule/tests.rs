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

//! The unit tests of `schedule`.

use super::*;
use crate::database::Database;
use crate::database::universal_types::UniversalTimestamp;
use crate::models::schedule::NewSchedule;
use std::time::Duration;

#[cfg(feature = "sqlite")]
async fn unique_dal() -> DAL {
    let url = format!(
        "file:sched_test_{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let db = Database::new(&url, "", 5);
    db.run_migrations()
        .await
        .expect("migrations should succeed");
    DAL::new(db)
}

// ── create + get_by_id ──────────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_create_cron_schedule() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let new = NewSchedule::cron("my_workflow", "0 2 * * *", next_run);

    let schedule = dal.schedule().create(new).await.unwrap();

    assert_eq!(schedule.schedule_type, "cron");
    assert_eq!(schedule.workflow_name, "my_workflow");
    assert_eq!(schedule.cron_expression.as_deref(), Some("0 2 * * *"));
    assert_eq!(schedule.timezone.as_deref(), Some("UTC"));
    assert_eq!(schedule.catchup_policy.as_deref(), Some("skip"));
    assert!(schedule.is_enabled());
    assert!(schedule.is_cron());
    assert!(!schedule.is_trigger());
    assert!(schedule.next_run_at.is_some());
}

// ── poll claim (CLOACINA-T-1077) ─────────────────────────────────

/// The cursor of a trigger (CLOACINA-T-1307). A new row has none. A saved
/// cursor reads back. A new registration of the trigger keeps it. `None`
/// clears it.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_trigger_cursor_is_saved_kept_and_cleared() {
    let dal = unique_dal().await;
    let interval = Duration::from_secs(30);
    let row = dal
        .schedule()
        .upsert_trigger(NewSchedule::trigger("watch_rows", "wf", interval))
        .await
        .unwrap();
    assert!(row.trigger_cursor.is_none());
    assert_eq!(row.trigger_cursor_value().unwrap(), None);

    dal.schedule()
        .set_trigger_cursor(row.id, Some(r#"{"last_id":42}"#.to_string()))
        .await
        .unwrap();
    let saved = dal.schedule().get_by_id(row.id).await.unwrap();
    assert_eq!(
        saved.trigger_cursor_value().unwrap(),
        Some(serde_json::json!({"last_id": 42}))
    );

    let again = dal
        .schedule()
        .upsert_trigger(NewSchedule::trigger("watch_rows", "wf", interval))
        .await
        .unwrap();
    assert_eq!(again.id, row.id);
    assert_eq!(again.trigger_cursor.as_deref(), Some(r#"{"last_id":42}"#));

    dal.schedule()
        .set_trigger_cursor(row.id, None)
        .await
        .unwrap();
    assert!(
        dal.schedule()
            .get_by_id(row.id)
            .await
            .unwrap()
            .trigger_cursor
            .is_none()
    );
}

/// Of two schedulers that read the same row, one takes the poll. A
/// scheduler takes the next poll only after the interval. The DAL stores
/// and clears the reason of a poll with no answer. No scheduler takes a
/// paused row.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn one_scheduler_takes_each_poll_of_a_trigger() {
    let dal = unique_dal().await;
    let interval = Duration::from_secs(30);
    let row = dal
        .schedule()
        .upsert_trigger(NewSchedule::trigger("watch_inbox", "wf", interval))
        .await
        .unwrap();
    assert!(dal.schedule().has_active_poll_triggers().await.unwrap());
    let read = row.last_poll_at.map(DateTime::<Utc>::from);
    let now = Utc::now();

    assert!(
        dal.schedule()
            .claim_trigger_poll(row.id, read, now, interval)
            .await
            .unwrap()
    );
    // The second scheduler read the same row: it loses.
    assert!(
        !dal.schedule()
            .claim_trigger_poll(row.id, read, now, interval)
            .await
            .unwrap()
    );

    // From the new row: not due before the interval, due after it.
    let polled = dal.schedule().get_by_id(row.id).await.unwrap();
    let last = polled.last_poll_at.map(DateTime::<Utc>::from);
    assert!(last.is_some());
    let soon = now + chrono::Duration::seconds(10);
    assert!(
        !dal.schedule()
            .claim_trigger_poll(row.id, last, soon, interval)
            .await
            .unwrap()
    );
    let later = now + chrono::Duration::seconds(31);
    assert!(
        dal.schedule()
            .claim_trigger_poll(row.id, last, later, interval)
            .await
            .unwrap()
    );

    dal.schedule()
        .set_last_poll_error(row.id, Some("no live agent".to_string()))
        .await
        .unwrap();
    let errored = dal.schedule().get_by_id(row.id).await.unwrap();
    assert_eq!(errored.last_poll_error.as_deref(), Some("no live agent"));
    dal.schedule()
        .set_last_poll_error(row.id, None)
        .await
        .unwrap();
    assert!(
        dal.schedule()
            .get_by_id(row.id)
            .await
            .unwrap()
            .last_poll_error
            .is_none()
    );

    dal.schedule().pause(row.id).await.unwrap();
    assert!(!dal.schedule().has_active_poll_triggers().await.unwrap());
    let paused = dal.schedule().get_by_id(row.id).await.unwrap();
    let far = now + chrono::Duration::days(1);
    assert!(
        !dal.schedule()
            .claim_trigger_poll(
                row.id,
                paused.last_poll_at.map(DateTime::<Utc>::from),
                far,
                interval
            )
            .await
            .unwrap()
    );
}

// ── named instances (CLOACINA-T-0894 server surface) ──────────────

/// The load-bearing safety property of an UNSCHEDULED instance: the server
/// route creates it with `next_run_at = NULL`, and the scheduler's due
/// query must never select it. `NULL <= now` is never true in SQL, but the
/// whole "optional cron" design rests on that, so assert it rather than
/// reason about it.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn unscheduled_instance_is_never_due() {
    let dal = unique_dal().await;

    let mut unscheduled = NewSchedule::cron("wf", "", UniversalTimestamp::now());
    unscheduled.cron_expression = None;
    unscheduled.next_run_at = None;
    unscheduled.instance_name = Some("nightly_params".to_string());
    unscheduled.params = Some(r#"{"mode":"copy"}"#.to_string());
    let created = dal.schedule().create(unscheduled).await.unwrap();
    assert!(created.next_run_at.is_none());
    assert!(created.is_enabled(), "enabled reflects the request");

    // Far-future `now` — a scheduled row would certainly be due by then.
    let due = dal
        .schedule()
        .get_due_cron_schedules(chrono::Utc::now() + chrono::Duration::days(3650))
        .await
        .unwrap();
    assert!(
        !due.iter().any(|s| s.id == created.id),
        "an unscheduled instance must never be selected as due"
    );
}

/// A scheduled instance keeps its params and instance_name through the
/// round trip, and the due query CAN select it. This is the counterpart
/// to the test above. Thus the test above cannot pass only because
/// nothing is ever due.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn scheduled_instance_round_trips_and_becomes_due() {
    let dal = unique_dal().await;

    let mut scheduled = NewSchedule::cron(
        "wf",
        "0 * * * *",
        UniversalTimestamp(chrono::Utc::now() - chrono::Duration::minutes(1)),
    );
    scheduled.instance_name = Some("prod".to_string());
    scheduled.params = Some(r#"{"source":"/data"}"#.to_string());
    let created = dal.schedule().create(scheduled).await.unwrap();

    let found = dal
        .schedule()
        .find_by_instance_name("wf", "prod")
        .await
        .unwrap()
        .expect("instance should be findable by name");
    assert_eq!(found.id, created.id);
    assert_eq!(found.params.as_deref(), Some(r#"{"source":"/data"}"#));

    let due = dal
        .schedule()
        .get_due_cron_schedules(chrono::Utc::now())
        .await
        .unwrap();
    assert!(
        due.iter().any(|s| s.id == created.id),
        "a past-due scheduled instance must be selected"
    );
}

/// The list endpoint filters to named instances; anonymous schedules for
/// the same workflow must not leak into it.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn find_by_workflow_distinguishes_named_from_anonymous() {
    let dal = unique_dal().await;

    let anon = NewSchedule::cron("wf", "0 * * * *", UniversalTimestamp::now());
    dal.schedule().create(anon).await.unwrap();

    let mut named = NewSchedule::cron("wf", "0 * * * *", UniversalTimestamp::now());
    named.instance_name = Some("prod".to_string());
    dal.schedule().create(named).await.unwrap();

    let all = dal.schedule().find_by_workflow("wf").await.unwrap();
    assert_eq!(all.len(), 2);
    let named_only: Vec<_> = all.iter().filter(|s| s.instance_name.is_some()).collect();
    assert_eq!(named_only.len(), 1);
    assert_eq!(named_only[0].instance_name.as_deref(), Some("prod"));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_upsert_cron_is_idempotent() {
    // CLOACINA-T-0669: re-registering the same packaged cron (same workflow +
    // cron + timezone) must update the existing row, not insert a duplicate.
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();

    let first = dal
        .schedule()
        .upsert_cron(NewSchedule::cron("wf", "*/15 * * * * *", next_run))
        .await
        .unwrap();
    // A second register (as the reconciler does on every re-load) — same id.
    let second = dal
        .schedule()
        .upsert_cron(NewSchedule::cron("wf", "*/15 * * * * *", next_run))
        .await
        .unwrap();
    assert_eq!(first.id, second.id, "re-register must reuse the same row");

    let crons = dal
        .schedule()
        .list(Some("cron"), false, 100, 0)
        .await
        .unwrap();
    assert_eq!(
        crons.len(),
        1,
        "exactly one cron schedule after re-register"
    );

    // A different cron expression for the same workflow is a distinct
    // schedule, so it inserts a new row rather than overwriting.
    dal.schedule()
        .upsert_cron(NewSchedule::cron("wf", "0 0 * * *", next_run))
        .await
        .unwrap();
    let crons = dal
        .schedule()
        .list(Some("cron"), false, 100, 0)
        .await
        .unwrap();
    assert_eq!(
        crons.len(),
        2,
        "a different cron expression is a new schedule"
    );
}

/// CLOACINA-T-1020: the insert and a new registration write a declared
/// catch-up policy. A new registration that declares none keeps the value
/// on the row.
/// CLOACINA-T-1042: the insert of the upsert cannot double. A second
/// insert of the same identity writes nothing.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn insert_cron_if_absent_writes_one_row_for_one_identity() {
    let dal = unique_dal().await;
    let row = || {
        let now = UniversalTimestamp::now();
        let new = NewSchedule::cron("wf", "0 * * * *", now);
        NewUnifiedSchedule {
            id: UniversalUuid::new_v4(),
            schedule_type: new.schedule_type,
            workflow_name: new.workflow_name,
            enabled: UniversalBool::from(true),
            cron_expression: new.cron_expression,
            timezone: new.timezone,
            catchup_policy: new.catchup_policy,
            start_date: None,
            end_date: None,
            trigger_name: None,
            poll_interval_ms: None,
            allow_concurrent: None,
            next_run_at: new.next_run_at,
            created_at: now,
            updated_at: now,
            params: None,
            instance_name: None,
            max_active_runs: None,
        }
    };
    assert!(dal.schedule().insert_cron_if_absent(row()).await.unwrap());
    assert!(!dal.schedule().insert_cron_if_absent(row()).await.unwrap());
    // No timezone is UTC: the same identity.
    let mut no_timezone = row();
    no_timezone.timezone = None;
    assert!(
        !dal.schedule()
            .insert_cron_if_absent(no_timezone)
            .await
            .unwrap()
    );
    // Another timezone is another schedule.
    let mut other_timezone = row();
    other_timezone.timezone = Some("Europe/Paris".to_string());
    assert!(
        dal.schedule()
            .insert_cron_if_absent(other_timezone)
            .await
            .unwrap()
    );

    let rows = dal.schedule().find_by_workflow("wf").await.unwrap();
    assert_eq!(rows.len(), 2);
}

/// CLOACINA-T-1042: registrations of one schedule at the same moment (two
/// replicas that load one package) leave one row, and each caller gets
/// it.
#[cfg(feature = "sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_upsert_cron_leaves_one_row() {
    // A database file: connections of a shared in-memory database do
    // not wait for each other's table locks.
    let dir = tempfile::tempdir().expect("temp dir");
    let url = format!("sqlite://{}", dir.path().join("schedules.db").display());
    let db = Database::new(&url, "", 4);
    db.run_migrations().await.expect("migrations");
    let dal = DAL::new(db);
    let next_run = UniversalTimestamp::now();
    for round in 0..25 {
        let workflow = format!("wf_{round}");
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let dal = dal.clone();
            let workflow = workflow.clone();
            tasks.push(tokio::spawn(async move {
                dal.schedule()
                    .upsert_cron(NewSchedule::cron(&workflow, "0 * * * *", next_run))
                    .await
                    .expect("upsert")
                    .id
            }));
        }
        let mut ids = Vec::new();
        for task in tasks {
            ids.push(task.await.expect("task"));
        }
        let rows = dal.schedule().find_by_workflow(&workflow).await.unwrap();
        assert_eq!(rows.len(), 1, "one row for {workflow}");
        assert!(
            ids.iter().all(|id| *id == rows[0].id),
            "each caller gets the one row"
        );
    }
}

/// CLOACINA-T-1042: the unique index is for anonymous cron schedules.
/// Named instances of the same workflow and expression are free. The
/// database refuses a second plain `create` of the same identity.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn cron_identity_index_leaves_instances_free() {
    let dal = unique_dal().await;
    let now = UniversalTimestamp::now();
    let anonymous = dal
        .schedule()
        .upsert_cron(NewSchedule::cron("wf", "0 * * * *", now))
        .await
        .unwrap();
    for name in ["prod", "staging"] {
        let mut instance = NewSchedule::cron("wf", "0 * * * *", now);
        instance.instance_name = Some(name.to_string());
        dal.schedule().create(instance).await.unwrap();
    }
    // The upsert does not take an instance for the anonymous schedule.
    let again = dal
        .schedule()
        .upsert_cron(NewSchedule::cron("wf", "0 * * * *", now))
        .await
        .unwrap();
    assert_eq!(again.id, anonymous.id);
    assert_eq!(
        dal.schedule().find_by_workflow("wf").await.unwrap().len(),
        3
    );

    assert!(
        dal.schedule()
            .create(NewSchedule::cron("wf", "0 * * * *", now))
            .await
            .is_err(),
        "a second anonymous schedule of one identity is a unique violation"
    );
}

/// CLOACINA-T-1042: migration 060 on a database that has doubles. The row
/// with the latest `last_run_at` stays. The schedule execution rows of
/// the others move to it (one row per fire time). The migration does not
/// touch other schedules. The test runs on SQLite; the PostgreSQL file
/// has the same statements.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migration_060_merges_double_cron_schedules() {
    use crate::models::schedule::NewScheduleExecution;
    use diesel::connection::SimpleConnection;

    const UP: &str = include_str!(
        "../../../database/migrations/sqlite/060_unique_cron_schedule_identity/up.sql"
    );
    assert_eq!(
        UP,
        include_str!(
            "../../../database/migrations/postgres/060_unique_cron_schedule_identity/up.sql"
        ),
        "both backends run the same statements"
    );

    let dal = unique_dal().await;
    let run_sql = |sql: &'static str| {
        let dal = dal.clone();
        async move {
            let conn = dal.database.get_sqlite_connection().await.expect("conn");
            conn.interact(move |conn| conn.batch_execute(sql))
                .await
                .expect("interact")
                .expect("sql");
        }
    };
    // The state before the migration: no index, so doubles can exist.
    run_sql("DROP INDEX idx_schedules_cron_identity;").await;

    let hour =
        |n: i64| chrono::DateTime::<Utc>::from_timestamp(1_800_000_000 + n * 3600, 0).unwrap();
    let new =
        |workflow: &str| NewSchedule::cron(workflow, "0 * * * *", UniversalTimestamp(hour(9)));
    let a = dal.schedule().create(new("wf")).await.unwrap();
    let b = dal.schedule().create(new("wf")).await.unwrap();
    let c = dal.schedule().create(new("wf")).await.unwrap();
    let other = dal.schedule().create(new("other")).await.unwrap();
    let mut instance = new("wf");
    instance.instance_name = Some("prod".to_string());
    let instance = dal.schedule().create(instance).await.unwrap();
    // `b` ran last. `c` never ran.
    dal.schedule()
        .update_schedule_times(a.id, hour(1), hour(2))
        .await
        .unwrap();
    dal.schedule()
        .update_schedule_times(b.id, hour(3), hour(4))
        .await
        .unwrap();

    // Fire times 1 and 2 on `a`, 2 and 3 on `b` (2 is the double fire),
    // 4 on `c`, 2 on the instance and on the other schedule.
    for (schedule, fire) in [
        (a.id, 1),
        (a.id, 2),
        (b.id, 2),
        (b.id, 3),
        (c.id, 4),
        (instance.id, 2),
        (other.id, 2),
    ] {
        dal.schedule_execution()
            .create(NewScheduleExecution {
                schedule_id: schedule,
                workflow_execution_id: None,
                scheduled_time: Some(UniversalTimestamp(hour(fire))),
                claimed_at: None,
                context_hash: None,
            })
            .await
            .unwrap();
    }
    let b_row_for_fire_2 = dal
        .schedule_execution()
        .list_by_schedule(b.id, 100, 0)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.scheduled_time.map(|t| t.0) == Some(hour(2)))
        .unwrap()
        .id;

    run_sql(UP).await;

    let mut left: Vec<_> = dal
        .schedule()
        .find_by_workflow("wf")
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    left.sort_by_key(|id| id.0);
    let mut expected = vec![b.id, instance.id];
    expected.sort_by_key(|id| id.0);
    assert_eq!(
        left, expected,
        "the row that ran last stays; the instance stays"
    );
    let kept = dal.schedule().get_by_id(b.id).await.unwrap();
    assert_eq!(kept.last_run_at.map(|t| t.0), Some(hour(3)));
    assert_eq!(kept.next_run_at.map(|t| t.0), Some(hour(4)));

    let rows = dal
        .schedule_execution()
        .list_by_schedule(b.id, 100, 0)
        .await
        .unwrap();
    let mut fires: Vec<_> = rows
        .iter()
        .filter_map(|row| row.scheduled_time.map(|t| t.0))
        .collect();
    fires.sort();
    assert_eq!(fires, vec![hour(1), hour(2), hour(3), hour(4)]);
    assert!(
        rows.iter().any(|row| row.id == b_row_for_fire_2),
        "for the double fire, the row of the kept schedule stays"
    );
    for untouched in [instance.id, other.id] {
        let rows = dal
            .schedule_execution()
            .list_by_schedule(untouched, 100, 0)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
    }

    // The index is there again.
    assert!(dal.schedule().create(new("wf")).await.is_err());
}

/// CLOACINA-T-1041: a registration of a schedule that exists keeps
/// `next_run_at` and `last_run_at`. An example is a package load after a
/// restart. So the missed fires are still due.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn upsert_cron_keeps_the_times_of_a_row_that_exists() {
    let dal = unique_dal().await;
    let hour =
        |n: i64| chrono::DateTime::<Utc>::from_timestamp(1_800_000_000 + n * 3600, 0).unwrap();
    let first = dal
        .schedule()
        .upsert_cron(NewSchedule::cron(
            "wf",
            "0 * * * *",
            UniversalTimestamp(hour(1)),
        ))
        .await
        .unwrap();
    dal.schedule()
        .update_schedule_times(first.id, hour(1), hour(2))
        .await
        .unwrap();

    let mut again = NewSchedule::cron("wf", "0 * * * *", UniversalTimestamp(hour(9)));
    again.enabled = Some(UniversalBool::from(true));
    let second = dal.schedule().upsert_cron(again).await.unwrap();

    assert_eq!(second.id, first.id);
    assert_eq!(second.last_run_at.map(|t| t.0), Some(hour(1)));
    assert_eq!(second.next_run_at.map(|t| t.0), Some(hour(2)));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn upsert_cron_declared_sets_and_keeps_the_catchup_policy() {
    use crate::models::schedule::{CatchupPolicy, CronScheduleOptions};

    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let new = || NewSchedule::cron("wf", "0 * * * *", next_run);
    let run_all = CronScheduleOptions {
        catchup_policy: Some(CatchupPolicy::RunAll),
        max_active_runs: None,
    };
    let skip = CronScheduleOptions {
        catchup_policy: Some(CatchupPolicy::Skip),
        max_active_runs: Some(4),
    };

    // Not declared: a new schedule gets the default.
    let plain = dal.schedule().upsert_cron(new()).await.unwrap();
    assert_eq!(plain.catchup_policy.as_deref(), Some("skip"));

    // Declared on a re-registration: the row changes.
    let declared = dal
        .schedule()
        .upsert_cron_declared(new(), &run_all)
        .await
        .unwrap();
    assert_eq!(declared.id, plain.id);
    assert_eq!(declared.catchup_policy.as_deref(), Some("run_all"));

    assert_eq!(declared.max_active_runs, None);

    // Not declared on a re-registration: the row keeps its value.
    let kept = dal.schedule().upsert_cron(new()).await.unwrap();
    assert_eq!(kept.catchup_policy.as_deref(), Some("run_all"));

    // Declared again: back to skip, now with a limit on active runs.
    let back = dal
        .schedule()
        .upsert_cron_declared(new(), &skip)
        .await
        .unwrap();
    assert_eq!(back.catchup_policy.as_deref(), Some("skip"));
    assert_eq!(back.max_active_runs, Some(4));

    // A re-registration that declares no limit keeps the limit.
    let kept = dal
        .schedule()
        .upsert_cron_declared(new(), &run_all)
        .await
        .unwrap();
    assert_eq!(kept.catchup_policy.as_deref(), Some("run_all"));
    assert_eq!(kept.max_active_runs, Some(4));

    // Declared on insert.
    let mut other = NewSchedule::cron("wf", "0 0 * * *", next_run);
    other.timezone = Some("America/New_York".to_string());
    let inserted = dal
        .schedule()
        .upsert_cron_declared(other, &run_all)
        .await
        .unwrap();
    assert_ne!(inserted.id, plain.id);
    assert_eq!(inserted.catchup_policy.as_deref(), Some("run_all"));
}

/// CLOACINA-T-1612: a cron schedule gets the name of its trigger, unless
/// another schedule holds the name.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_cron_schedule_gets_the_name_of_its_trigger() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let nightly = dal
        .schedule()
        .upsert_cron(NewSchedule::cron("wf", "0 0 * * *", next_run))
        .await
        .unwrap();
    assert_eq!(nightly.trigger_name, None);

    assert!(
        dal.schedule()
            .name_cron_schedule(nightly.id, "nightly")
            .await
            .unwrap()
    );
    // A second load of the package gives the name again.
    assert!(
        dal.schedule()
            .name_cron_schedule(nightly.id, "nightly")
            .await
            .unwrap()
    );
    let row = dal.schedule().get_by_id(nightly.id).await.unwrap();
    assert_eq!(row.trigger_name.as_deref(), Some("nightly"));
    assert_eq!(row.schedule_type, "cron");

    // The name is taken: the other schedule keeps no name, and no error.
    let hourly = dal
        .schedule()
        .upsert_cron(NewSchedule::cron("wf", "0 * * * *", next_run))
        .await
        .unwrap();
    assert!(
        !dal.schedule()
            .name_cron_schedule(hourly.id, "nightly")
            .await
            .unwrap()
    );
    let row = dal.schedule().get_by_id(hourly.id).await.unwrap();
    assert_eq!(row.trigger_name, None);

    // The poll path does not take a cron schedule for a poll trigger.
    assert!(
        dal.schedule()
            .get_enabled_triggers()
            .await
            .unwrap()
            .is_empty()
    );
}

/// CLOACINA-T-1612: a fire of a poll trigger writes `last_run_at`.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_trigger_fire_writes_the_last_run_time() {
    let dal = unique_dal().await;
    let new = NewSchedule::trigger("file_watcher", "process_files", Duration::from_secs(30));
    let schedule = dal.schedule().create(new).await.unwrap();
    assert_eq!(schedule.last_run_at, None);

    let fired_at = chrono::Utc::now();
    dal.schedule()
        .record_trigger_fire(schedule.id, fired_at)
        .await
        .unwrap();
    let row = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert_eq!(
        row.last_run_at.map(|t| t.0.timestamp_millis()),
        Some(fired_at.timestamp_millis())
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_create_trigger_schedule() {
    let dal = unique_dal().await;
    let new = NewSchedule::trigger("file_watcher", "process_files", Duration::from_secs(30));

    let schedule = dal.schedule().create(new).await.unwrap();

    assert_eq!(schedule.schedule_type, "trigger");
    assert_eq!(schedule.workflow_name, "process_files");
    assert_eq!(schedule.trigger_name.as_deref(), Some("file_watcher"));
    assert_eq!(schedule.poll_interval_ms, Some(30_000));
    assert!(schedule.is_trigger());
    assert!(schedule.cron_expression.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_by_id() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let created = dal
        .schedule()
        .create(NewSchedule::cron("wf1", "*/5 * * * *", next_run))
        .await
        .unwrap();

    let fetched = dal.schedule().get_by_id(created.id).await.unwrap();

    assert_eq!(fetched.id, created.id);
    assert_eq!(fetched.workflow_name, "wf1");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_by_id_not_found() {
    let dal = unique_dal().await;
    let bogus_id = UniversalUuid::new_v4();
    let result = dal.schedule().get_by_id(bogus_id).await;
    assert!(result.is_err());
}

// ── list with filters ───────────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_list_all() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();

    dal.schedule()
        .create(NewSchedule::cron("wf_a", "0 * * * *", next_run))
        .await
        .unwrap();
    dal.schedule()
        .create(NewSchedule::trigger(
            "trig_b",
            "wf_b",
            Duration::from_secs(10),
        ))
        .await
        .unwrap();

    let all = dal.schedule().list(None, false, 100, 0).await.unwrap();
    assert_eq!(all.len(), 2);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_list_by_schedule_type() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();

    dal.schedule()
        .create(NewSchedule::cron("wf_a", "0 * * * *", next_run))
        .await
        .unwrap();
    dal.schedule()
        .create(NewSchedule::trigger(
            "trig_b",
            "wf_b",
            Duration::from_secs(10),
        ))
        .await
        .unwrap();

    let crons = dal
        .schedule()
        .list(Some("cron"), false, 100, 0)
        .await
        .unwrap();
    assert_eq!(crons.len(), 1);
    assert_eq!(crons[0].schedule_type, "cron");

    let triggers = dal
        .schedule()
        .list(Some("trigger"), false, 100, 0)
        .await
        .unwrap();
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].schedule_type, "trigger");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_list_enabled_only() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();

    let s1 = dal
        .schedule()
        .create(NewSchedule::cron("wf_a", "0 * * * *", next_run))
        .await
        .unwrap();
    dal.schedule()
        .create(NewSchedule::cron("wf_b", "0 1 * * *", next_run))
        .await
        .unwrap();

    // Disable the first one
    dal.schedule().disable(s1.id).await.unwrap();

    let enabled = dal.schedule().list(None, true, 100, 0).await.unwrap();
    assert_eq!(enabled.len(), 1);
    assert_eq!(enabled[0].workflow_name, "wf_b");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_list_limit_and_offset() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();

    for i in 0..5 {
        dal.schedule()
            .create(NewSchedule::cron(
                &format!("wf_{}", i),
                "0 * * * *",
                next_run,
            ))
            .await
            .unwrap();
    }

    let page1 = dal.schedule().list(None, false, 2, 0).await.unwrap();
    assert_eq!(page1.len(), 2);

    let page2 = dal.schedule().list(None, false, 2, 2).await.unwrap();
    assert_eq!(page2.len(), 2);

    let page3 = dal.schedule().list(None, false, 2, 4).await.unwrap();
    assert_eq!(page3.len(), 1);
}

// ── enable / disable ────────────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_enable_disable() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let schedule = dal
        .schedule()
        .create(NewSchedule::cron("wf", "0 * * * *", next_run))
        .await
        .unwrap();
    assert!(schedule.is_enabled());

    dal.schedule().disable(schedule.id).await.unwrap();
    let disabled = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert!(!disabled.is_enabled());

    dal.schedule().enable(schedule.id).await.unwrap();
    let re_enabled = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert!(re_enabled.is_enabled());
}

// ── delete ──────────────────────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let schedule = dal
        .schedule()
        .create(NewSchedule::cron("wf", "0 * * * *", next_run))
        .await
        .unwrap();

    dal.schedule().delete(schedule.id).await.unwrap();

    let result = dal.schedule().get_by_id(schedule.id).await;
    assert!(result.is_err());
}

/// CLOACINA-T-1722: runs from before migration 118 have only the link to
/// their schedule. The delete gives each of them the schedule, over more than
/// one page, also when many links started at one time. It does not
/// change a run that a newer link ties to another schedule, and a run keeps
/// the schedule that it has.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_delete_copies_the_schedule_to_the_runs_with_only_the_link() {
    use diesel::connection::SimpleConnection;

    #[derive(diesel::QueryableByName, Debug, PartialEq)]
    struct Counts {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        copied: i64,
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        by_newer_link: i64,
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        kept: i64,
    }

    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let new = NewSchedule::cron("wf", "0 * * * *", next_run);
    let schedule = dal.schedule().create(new).await.unwrap();
    let new = NewSchedule::cron("wf", "5 * * * *", next_run);
    let other = dal.schedule().create(new).await.unwrap();
    let (first, second) = (schedule.id.0.simple(), other.id.0.simple());
    // 3500 runs. Runs 1001 to 2500 started at one time. Run 7 also has a newer
    // link to the other schedule. Run 8 has a schedule in its row.
    let sql = format!(
        "CREATE TABLE seed AS
           WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3500)
           SELECT i, CAST(printf('%016d', i) AS BLOB) AS run,
                  strftime('%Y-%m-%dT%H:%M:%S+00:00', '2026-01-01',
                      '+' || iif(i BETWEEN 1001 AND 2500, 1001, i) || ' seconds') AS time
           FROM n;
         INSERT INTO workflow_executions
             (id, workflow_name, status, started_at, created_at, updated_at)
           SELECT run, 'wf', 'Completed', time, time, time FROM seed;
         UPDATE workflow_executions SET schedule_id = X'0A' WHERE id = CAST('0000000000000008' AS BLOB);
         INSERT INTO schedule_executions
             (id, schedule_id, workflow_execution_id, scheduled_time, started_at, created_at, updated_at)
           SELECT randomblob(16), X'{first}', run,
                  strftime('%Y-%m-%dT%H:%M:%S+00:00', '2026-01-01', '+' || i || ' seconds'),
                  time, time, time FROM seed
           UNION ALL
           SELECT randomblob(16), X'{second}', run, NULL, time, '2026-02-01T00:00:00+00:00', time
           FROM seed WHERE i = 7;"
    );
    crate::interact_on_backend!(&dal, |conn| conn.batch_execute(&sql)).unwrap();

    dal.schedule().delete(schedule.id).await.unwrap();

    assert!(dal.schedule().get_by_id(schedule.id).await.is_err());
    let sql = format!(
        "SELECT
           SUM(schedule_id = X'{first}' AND schedule_type = 'cron' AND schedule_workflow_name = 'wf'
               AND schedule_cron_expression = '0 * * * *' AND schedule_trigger_name IS NULL
               AND schedule_time = (SELECT strftime('%Y-%m-%dT%H:%M:%S+00:00', '2026-01-01',
                   '+' || i || ' seconds') FROM seed WHERE run = id)) AS copied,
           SUM(id = CAST('0000000000000007' AS BLOB) AND schedule_id IS NULL) AS by_newer_link,
           SUM(schedule_id = X'0A') AS kept
         FROM workflow_executions"
    );
    let counts: Counts =
        crate::interact_on_backend!(&dal, |conn| diesel::sql_query(sql).get_result(conn)).unwrap();
    assert_eq!(
        counts,
        Counts {
            copied: 3498,
            by_newer_link: 1,
            kept: 1
        }
    );
}

// ── find_by_workflow ────────────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_find_by_workflow() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();

    dal.schedule()
        .create(NewSchedule::cron("shared_wf", "0 * * * *", next_run))
        .await
        .unwrap();
    dal.schedule()
        .create(NewSchedule::trigger(
            "trig",
            "shared_wf",
            Duration::from_secs(5),
        ))
        .await
        .unwrap();
    dal.schedule()
        .create(NewSchedule::cron("other_wf", "0 1 * * *", next_run))
        .await
        .unwrap();

    let results = dal.schedule().find_by_workflow("shared_wf").await.unwrap();
    assert_eq!(results.len(), 2);
    for s in &results {
        assert_eq!(s.workflow_name, "shared_wf");
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_find_by_workflow_no_match() {
    let dal = unique_dal().await;
    let results = dal
        .schedule()
        .find_by_workflow("nonexistent")
        .await
        .unwrap();
    assert!(results.is_empty());
}

// ── update_schedule_times ───────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_update_schedule_times() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let schedule = dal
        .schedule()
        .create(NewSchedule::cron("wf", "0 * * * *", next_run))
        .await
        .unwrap();

    let last_run = Utc::now();
    let new_next_run = last_run + chrono::Duration::hours(1);

    dal.schedule()
        .update_schedule_times(schedule.id, last_run, new_next_run)
        .await
        .unwrap();

    let updated = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert!(updated.last_run_at.is_some());
    assert!(updated.next_run_at.is_some());
}

// ── get_due_cron_schedules ──────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_due_cron_schedules() {
    let dal = unique_dal().await;
    // Create a schedule that is already past due
    let past = UniversalTimestamp::from(Utc::now() - chrono::Duration::hours(1));
    let due_schedule = dal
        .schedule()
        .create(NewSchedule::cron("due_wf", "0 * * * *", past))
        .await
        .unwrap();

    // Create a schedule that is in the future
    let future = UniversalTimestamp::from(Utc::now() + chrono::Duration::hours(1));
    dal.schedule()
        .create(NewSchedule::cron("future_wf", "0 * * * *", future))
        .await
        .unwrap();

    // Create a trigger schedule (should not appear)
    dal.schedule()
        .create(NewSchedule::trigger(
            "trig",
            "trig_wf",
            Duration::from_secs(10),
        ))
        .await
        .unwrap();

    let due = dal
        .schedule()
        .get_due_cron_schedules(Utc::now())
        .await
        .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, due_schedule.id);
}

// ── claim_and_update_cron ───────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_claim_and_update_cron() {
    let dal = unique_dal().await;
    let past = UniversalTimestamp::from(Utc::now() - chrono::Duration::hours(1));
    let schedule = dal
        .schedule()
        .create(NewSchedule::cron("wf", "0 * * * *", past))
        .await
        .unwrap();

    let now = Utc::now();
    let next = now + chrono::Duration::hours(1);
    let claimed = dal
        .schedule()
        .claim_and_update_cron(schedule.id, now, now, next)
        .await
        .unwrap();
    assert!(claimed);

    // Second claim should fail (next_run is now in the future)
    let claimed_again = dal
        .schedule()
        .claim_and_update_cron(schedule.id, now, now, next)
        .await
        .unwrap();
    assert!(!claimed_again);
}

// ── claim_cron_fires (CLOACINA-T-1020) ──────────────────────────

/// Hourly fire times `first, first + 1h, ...`, as the scheduler builds
/// them for a `run_all` schedule. Each one moves the row to itself and to
/// the fire after it.
#[cfg(feature = "sqlite")]
fn hourly_candidates(first: DateTime<Utc>, count: i64) -> Vec<CronFireCandidate> {
    (0..count)
        .map(|i| {
            let fire = first + chrono::Duration::hours(i);
            CronFireCandidate {
                scheduled_time: fire,
                last_run_at: fire,
                next_run_at: fire + chrono::Duration::hours(1),
            }
        })
        .collect()
}

/// A cron schedule whose row says: the last fire taken is `last_run`, and
/// the next one is an hour later. Each call makes a schedule of its own
/// workflow: one workflow has one anonymous schedule per expression.
#[cfg(feature = "sqlite")]
async fn schedule_with_backlog(dal: &DAL, last_run: DateTime<Utc>) -> Schedule {
    let created = dal
        .schedule()
        .create(NewSchedule::cron(
            &format!("wf_{}", uuid::Uuid::new_v4()),
            "0 * * * *",
            UniversalTimestamp::from(last_run + chrono::Duration::hours(1)),
        ))
        .await
        .unwrap();
    dal.schedule()
        .update_schedule_times(created.id, last_run, last_run + chrono::Duration::hours(1))
        .await
        .unwrap();
    dal.schedule().get_by_id(created.id).await.unwrap()
}

/// With no limit, a claim takes each candidate, writes a row for each and
/// moves the schedule to the last one. The schedule stays due when the
/// fire after the last one is in the past. A second claim from the old
/// row (before the first claim) matches nothing.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn claim_cron_fires_moves_the_schedule_to_the_last_fire_taken() {
    let dal = unique_dal().await;
    let now = Utc::now();
    let t0 = now - chrono::Duration::hours(10);
    let schedule = schedule_with_backlog(&dal, t0).await;
    let read_next_run = schedule.next_run_at.unwrap().0;
    let first = t0 + chrono::Duration::hours(1);

    let outcome = dal
        .schedule()
        .claim_cron_fires(
            schedule.id,
            now,
            read_next_run,
            hourly_candidates(first, 3),
            None,
        )
        .await
        .unwrap();
    let CronClaimOutcome::Claimed(claimed) = outcome else {
        panic!("expected a claim, got {outcome:?}");
    };
    assert_eq!(
        claimed.iter().map(|c| c.scheduled_time).collect::<Vec<_>>(),
        vec![
            first,
            first + chrono::Duration::hours(1),
            first + chrono::Duration::hours(2)
        ]
    );

    let after = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert_eq!(
        after.last_run_at.unwrap().0,
        first + chrono::Duration::hours(2),
        "last_run_at is the last fire taken, not the time of the claim"
    );
    assert_eq!(
        after.next_run_at.unwrap().0,
        first + chrono::Duration::hours(3)
    );
    assert!(after.next_run_at.unwrap().0 < now, "the schedule stays due");

    let rows = dal
        .schedule_execution()
        .list_by_schedule(schedule.id, 10, 0)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.claimed_at.is_some()
        && row.workflow_execution_id.is_none()
        && row.completed_at.is_none()));

    // A second scheduler that read the row before the claim: the schedule
    // is still due, but its `next_run_at` is no longer the one it read.
    let stale = dal
        .schedule()
        .claim_cron_fires(
            schedule.id,
            now,
            read_next_run,
            hourly_candidates(first, 3),
            None,
        )
        .await
        .unwrap();
    assert_eq!(stale, CronClaimOutcome::NotClaimed);
    assert_eq!(
        dal.schedule_execution()
            .list_by_schedule(schedule.id, 10, 0)
            .await
            .unwrap()
            .len(),
        3,
        "a claim that matches nothing writes no row"
    );

    // The next pass reads the row again and goes on from the fourth fire.
    let next = dal
        .schedule()
        .claim_cron_fires(
            schedule.id,
            now,
            after.next_run_at.unwrap().0,
            hourly_candidates(first + chrono::Duration::hours(3), 2),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(next, CronClaimOutcome::Claimed(ref c) if c.len() == 2));
}

/// With a limit, a claim takes only as many fires as there are free
/// slots. At the limit it changes nothing: the schedule stays due with
/// the same times. A row with a completion mark frees its slot.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn claim_cron_fires_takes_what_the_limit_on_active_runs_allows() {
    let dal = unique_dal().await;
    let now = Utc::now();
    let t0 = now - chrono::Duration::hours(10);
    let schedule = schedule_with_backlog(&dal, t0).await;
    let first = t0 + chrono::Duration::hours(1);

    // Limit 2, three candidates: two are taken.
    let outcome = dal
        .schedule()
        .claim_cron_fires(
            schedule.id,
            now,
            schedule.next_run_at.unwrap().0,
            hourly_candidates(first, 3),
            Some(2),
        )
        .await
        .unwrap();
    let CronClaimOutcome::Claimed(claimed) = outcome else {
        panic!("expected a claim, got {outcome:?}");
    };
    assert_eq!(claimed.len(), 2);
    let after = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert_eq!(
        after.last_run_at.unwrap().0,
        first + chrono::Duration::hours(1)
    );
    assert_eq!(
        after.next_run_at.unwrap().0,
        first + chrono::Duration::hours(2)
    );

    // At the limit: nothing is taken and the row does not change.
    let third = first + chrono::Duration::hours(2);
    let held = dal
        .schedule()
        .claim_cron_fires(
            schedule.id,
            now,
            after.next_run_at.unwrap().0,
            hourly_candidates(third, 3),
            Some(2),
        )
        .await
        .unwrap();
    assert_eq!(held, CronClaimOutcome::AtLimit { active: 2 });
    let unchanged = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert_eq!(unchanged.last_run_at, after.last_run_at);
    assert_eq!(unchanged.next_run_at, after.next_run_at);
    assert_eq!(unchanged.updated_at, after.updated_at);

    // One run ends: one slot, one more fire.
    dal.schedule_execution()
        .complete(claimed[0].schedule_execution_id, Utc::now())
        .await
        .unwrap();
    let outcome = dal
        .schedule()
        .claim_cron_fires(
            schedule.id,
            now,
            after.next_run_at.unwrap().0,
            hourly_candidates(third, 3),
            Some(2),
        )
        .await
        .unwrap();
    let CronClaimOutcome::Claimed(claimed) = outcome else {
        panic!("expected a claim, got {outcome:?}");
    };
    assert_eq!(
        claimed.iter().map(|c| c.scheduled_time).collect::<Vec<_>>(),
        vec![third]
    );
}

/// A claim does not take a schedule that is not due, not enabled or
/// paused.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn claim_cron_fires_needs_a_due_active_schedule() {
    let dal = unique_dal().await;
    let now = Utc::now();
    let t0 = now - chrono::Duration::hours(10);
    let first = t0 + chrono::Duration::hours(1);

    let disabled = schedule_with_backlog(&dal, t0).await;
    dal.schedule().disable(disabled.id).await.unwrap();
    let paused = schedule_with_backlog(&dal, t0).await;
    dal.schedule().pause(paused.id).await.unwrap();
    // Due in the future: its fire time has not come.
    let future = schedule_with_backlog(&dal, now).await;

    for schedule in [disabled, paused, future] {
        let outcome = dal
            .schedule()
            .claim_cron_fires(
                schedule.id,
                now,
                schedule.next_run_at.unwrap().0,
                hourly_candidates(first, 1),
                Some(1),
            )
            .await
            .unwrap();
        assert_eq!(outcome, CronClaimOutcome::NotClaimed);
    }
}

/// The due time of a held schedule does not hide the due time of the
/// other schedules.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn next_cron_due_time_excluding_leaves_out_the_held_schedules() {
    let dal = unique_dal().await;
    let now = Utc::now();
    let held = schedule_with_backlog(&dal, now - chrono::Duration::hours(10)).await;
    let other = schedule_with_backlog(&dal, now).await;

    assert_eq!(
        dal.schedule().next_cron_due_time().await.unwrap(),
        held.next_run_at.map(|t| t.0)
    );
    assert_eq!(
        dal.schedule()
            .next_cron_due_time_excluding(vec![held.id])
            .await
            .unwrap(),
        other.next_run_at.map(|t| t.0)
    );
    assert_eq!(
        dal.schedule()
            .next_cron_due_time_excluding(vec![held.id, other.id])
            .await
            .unwrap(),
        None
    );
}

// ── trigger-specific methods ────────────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_enabled_triggers() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();

    dal.schedule()
        .create(NewSchedule::trigger("trig1", "wf1", Duration::from_secs(5)))
        .await
        .unwrap();
    let s2 = dal
        .schedule()
        .create(NewSchedule::trigger(
            "trig2",
            "wf2",
            Duration::from_secs(10),
        ))
        .await
        .unwrap();
    // Cron should not appear
    dal.schedule()
        .create(NewSchedule::cron("cron_wf", "0 * * * *", next_run))
        .await
        .unwrap();

    // Disable one trigger
    dal.schedule().disable(s2.id).await.unwrap();

    let triggers = dal.schedule().get_enabled_triggers().await.unwrap();
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].trigger_name.as_deref(), Some("trig1"));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_update_last_poll() {
    let dal = unique_dal().await;
    let schedule = dal
        .schedule()
        .create(NewSchedule::trigger("trig", "wf", Duration::from_secs(5)))
        .await
        .unwrap();
    assert!(schedule.last_poll_at.is_none());

    let poll_time = Utc::now();
    dal.schedule()
        .update_last_poll(schedule.id, poll_time)
        .await
        .unwrap();

    let updated = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert!(updated.last_poll_at.is_some());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_by_trigger_name() {
    let dal = unique_dal().await;
    dal.schedule()
        .create(NewSchedule::trigger(
            "my_trigger",
            "my_wf",
            Duration::from_secs(10),
        ))
        .await
        .unwrap();

    let found = dal
        .schedule()
        .get_by_trigger_name("my_trigger")
        .await
        .unwrap();
    assert!(found.is_some());
    assert_eq!(found.unwrap().workflow_name, "my_wf");

    let not_found = dal
        .schedule()
        .get_by_trigger_name("nonexistent")
        .await
        .unwrap();
    assert!(not_found.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_upsert_trigger_insert() {
    let dal = unique_dal().await;
    let new = NewSchedule::trigger("upsert_trig", "wf_v1", Duration::from_secs(5));
    let created = dal.schedule().upsert_trigger(new).await.unwrap();
    assert_eq!(created.workflow_name, "wf_v1");

    // Upsert again with changed workflow name
    let updated_new = NewSchedule::trigger("upsert_trig", "wf_v2", Duration::from_secs(15));
    let upserted = dal.schedule().upsert_trigger(updated_new).await.unwrap();
    assert_eq!(upserted.id, created.id); // same record
    assert_eq!(upserted.workflow_name, "wf_v2");
    assert_eq!(upserted.poll_interval_ms, Some(15_000));
}

// ── pause / resume (CLOACINA-T-0749) ──────────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_pause_resume_excludes_due_cron() {
    let dal = unique_dal().await;
    // A past-due cron is normally returned by get_due_cron_schedules.
    let past = UniversalTimestamp::from(Utc::now() - chrono::Duration::hours(1));
    let sched = dal
        .schedule()
        .create(NewSchedule::cron("paused_wf", "0 * * * *", past))
        .await
        .unwrap();
    assert!(!sched.is_paused());

    // Pausing removes it from the due set without disabling it.
    dal.schedule().pause(sched.id).await.unwrap();
    let paused = dal.schedule().get_by_id(sched.id).await.unwrap();
    assert!(paused.is_paused());
    assert!(paused.is_enabled(), "pause must not flip enabled");
    assert!(paused.paused_at.is_some());

    let due = dal
        .schedule()
        .get_due_cron_schedules(Utc::now())
        .await
        .unwrap();
    assert!(
        due.iter().all(|s| s.id != sched.id),
        "paused cron must be excluded from the due set"
    );
    // ...and from the timer's next-due computation (busy-loop guard).
    let next = dal.schedule().next_cron_due_time().await.unwrap();
    assert!(
        next.is_none(),
        "paused cron must not drive the next-due timer"
    );

    // Resuming restores it.
    dal.schedule().resume(sched.id).await.unwrap();
    let resumed = dal.schedule().get_by_id(sched.id).await.unwrap();
    assert!(!resumed.is_paused());
    assert!(resumed.paused_at.is_none());
    let due = dal
        .schedule()
        .get_due_cron_schedules(Utc::now())
        .await
        .unwrap();
    assert!(due.iter().any(|s| s.id == sched.id));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_pause_excludes_enabled_trigger() {
    let dal = unique_dal().await;
    let sched = dal
        .schedule()
        .create(NewSchedule::trigger("pt", "wf", Duration::from_secs(5)))
        .await
        .unwrap();

    dal.schedule().pause(sched.id).await.unwrap();
    let triggers = dal.schedule().get_enabled_triggers().await.unwrap();
    assert!(
        triggers.iter().all(|s| s.id != sched.id),
        "paused trigger must be excluded from the fired set"
    );

    dal.schedule().resume(sched.id).await.unwrap();
    let triggers = dal.schedule().get_enabled_triggers().await.unwrap();
    assert!(triggers.iter().any(|s| s.id == sched.id));
}

// ── update_cron_expression_and_timezone ──────────────────────────

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_update_cron_expression_and_timezone() {
    let dal = unique_dal().await;
    let next_run = UniversalTimestamp::now();
    let schedule = dal
        .schedule()
        .create(NewSchedule::cron("wf", "0 * * * *", next_run))
        .await
        .unwrap();

    let new_next_run = Utc::now() + chrono::Duration::hours(2);
    dal.schedule()
        .update_cron_expression_and_timezone(
            schedule.id,
            Some("30 2 * * *"),
            Some("US/Eastern"),
            new_next_run,
        )
        .await
        .unwrap();

    let updated = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert_eq!(updated.cron_expression.as_deref(), Some("30 2 * * *"));
    assert_eq!(updated.timezone.as_deref(), Some("US/Eastern"));
}

/// CLOACINA-T-1697: a claim gives back its fires from the second one on. The
/// schedule is due for the second fire, and the first keeps its row. A second
/// call finds other times on the schedule and changes nothing.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn return_cron_fires_makes_the_first_of_them_due_again() {
    let dal = unique_dal().await;
    let now = Utc::now();
    let t0 = now - chrono::Duration::hours(10);
    let schedule = schedule_with_backlog(&dal, t0).await;
    let first = t0 + chrono::Duration::hours(1);
    let candidates = hourly_candidates(first, 3);
    let outcome = dal
        .schedule()
        .claim_cron_fires(schedule.id, now, first, candidates.clone(), None)
        .await
        .unwrap();
    let CronClaimOutcome::Claimed(claimed) = outcome else {
        panic!("expected a claim, got {outcome:?}");
    };

    let give_back = async || {
        dal.schedule()
            .return_cron_fires(
                schedule.id,
                claimed[1..]
                    .iter()
                    .map(|c| c.schedule_execution_id)
                    .collect(),
                candidates[2].next_run_at,
                Some(candidates[0].last_run_at),
                claimed[1].scheduled_time,
            )
            .await
            .unwrap()
    };
    assert!(give_back().await);
    assert!(!give_back().await, "the schedule has moved");

    let row = dal.schedule().get_by_id(schedule.id).await.unwrap();
    assert_eq!(row.last_run_at.unwrap().0, first);
    assert_eq!(
        row.next_run_at.unwrap().0,
        first + chrono::Duration::hours(1)
    );
    let rows = dal
        .schedule_execution()
        .list_by_schedule(schedule.id, 10, 0)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![claimed[0].schedule_execution_id]
    );
}

/// CLOACINA-T-1698: during the pause of a workflow none of its schedules is due,
/// and none sets the sleep of the scheduler or the lag gauge. The schedules
/// of the other workflows do not change.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn the_schedules_of_a_paused_workflow_are_not_due() {
    use crate::database::schema::unified::workflow_packages;
    use crate::models::backfill::NewBackfill;
    use diesel::prelude::*;

    let dal = unique_dal().await;
    let now = Utc::now();
    let past = |hours| UniversalTimestamp::from(now - chrono::Duration::hours(hours));
    for (workflow, hours) in [("held_wf", 2), ("open_wf", 1)] {
        let schedules = dal.schedule();
        schedules
            .create(NewSchedule::cron(workflow, "0 * * * *", past(hours)))
            .await
            .unwrap();
        schedules
            .create(NewSchedule::trigger(
                &format!("poll_{workflow}"),
                workflow,
                std::time::Duration::from_secs(5),
            ))
            .await
            .unwrap();
        let backfill = NewBackfill::for_range(
            workflow,
            "0 * * * *",
            "UTC",
            now - chrono::Duration::hours(10 + hours),
            now - chrono::Duration::hours(5),
            None,
            None,
        )
        .unwrap();
        schedules.create_backfill(backfill).await.unwrap();
    }
    let metadata = serde_json::from_value(serde_json::json!({
        "package_name": "held-package",
        "workflow_name": "held_wf",
        "version": "1.0.0",
        "description": null,
        "author": null,
        "tasks": [],
        "graph_data": null,
        "architecture": "any",
        "symbols": [],
    }))
    .unwrap();
    dal.workflow_packages()
        .store_package_metadata(
            &uuid::Uuid::new_v4().to_string(),
            &metadata,
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();

    for (paused, expected) in [(false, vec!["held_wf", "open_wf"]), (true, vec!["open_wf"])] {
        crate::interact_on_backend!(&dal, |conn| {
            diesel::update(workflow_packages::table)
                .set((
                    workflow_packages::build_status.eq("success"),
                    workflow_packages::paused
                        .eq(crate::database::universal_types::UniversalBool(paused)),
                ))
                .execute(conn)
        })
        .unwrap();

        let schedules = dal.schedule();
        let names = |rows: Vec<crate::models::schedule::Schedule>| {
            let mut names: Vec<_> = rows.into_iter().map(|s| s.workflow_name).collect();
            names.sort();
            names
        };
        assert_eq!(
            names(schedules.get_due_cron_schedules(now).await.unwrap()),
            expected
        );
        assert_eq!(
            names(schedules.get_enabled_triggers().await.unwrap()),
            expected
        );
        assert_eq!(
            names(schedules.get_due_backfills(now).await.unwrap()),
            expected
        );
        let earliest = past(if paused { 1 } else { 2 }).0.timestamp();
        for next in [
            schedules.next_cron_due_time().await.unwrap(),
            schedules
                .next_cron_due_time_excluding(vec![])
                .await
                .unwrap(),
        ] {
            assert_eq!(next.unwrap().timestamp(), earliest);
        }
        let first_due = schedules
            .get_due_backfills(now)
            .await
            .unwrap()
            .remove(0)
            .next_run_at
            .unwrap()
            .0;
        assert_eq!(
            schedules
                .next_backfill_due_time_excluding(vec![])
                .await
                .unwrap(),
            Some(first_due)
        );
    }
}
