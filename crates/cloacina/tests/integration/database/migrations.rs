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

//! PostgreSQL checks of CLOACINA-T-1042: migrations under the advisory lock,
//! migration 060 on a schema that has doubles, concurrent registrations of one
//! cron schedule, and the delete of a schedule that has runs. Each test works
//! in a schema of its own and drops it.

#![cfg(feature = "postgres")]

use cloacina::dal::DAL;
use cloacina::database::Database;
use cloacina::database::migration_lock::{
    run_pending_postgres_migrations_locked, run_pending_postgres_migrations_locked_as,
};
use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::models::schedule::NewSchedule;
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use serial_test::serial;

use crate::fixtures::postgres_test_url;

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
}

fn count(conn: &mut PgConnection, sql: &str) -> i64 {
    diesel::sql_query(sql)
        .get_result::<Count>(conn)
        .expect("count")
        .count
}

/// A connection whose search path is a new, empty schema.
fn connect_to(schema: &str) -> PgConnection {
    let mut conn = PgConnection::establish(&postgres_test_url()).expect("connect");
    conn.batch_execute(&format!(
        "CREATE SCHEMA IF NOT EXISTS {schema}; SET search_path TO {schema}, public;"
    ))
    .expect("schema");
    conn
}

fn new_schema_name(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn drop_schema(schema: &str) {
    let mut conn = PgConnection::establish(&postgres_test_url()).expect("connect");
    conn.batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE;"))
        .expect("drop schema");
}

/// Two processes that start together on a schema with every migration
/// pending: both calls succeed, one runs the migrations and the other finds
/// none.
#[test]
#[serial]
fn two_concurrent_migration_runs_both_succeed() {
    let schema = new_schema_name("mig_lock");
    // The schema exists before the two runs start.
    drop(connect_to(&schema));

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let run = || {
        let schema = schema.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            let mut conn = connect_to(&schema);
            barrier.wait();
            run_pending_postgres_migrations_locked(&mut conn)
        })
    };
    let (first, second) = (run(), run());
    let first = first.join().expect("thread");
    let second = second.join().expect("thread");

    let mut conn = connect_to(&schema);
    let applied = count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM __diesel_schema_migrations",
    );
    let index = count(
        &mut conn,
        &format!(
            "SELECT COUNT(*) AS count FROM pg_indexes \
             WHERE schemaname = '{schema}' AND indexname = 'idx_schedules_cron_identity'"
        ),
    );
    drop(conn);
    drop_schema(&schema);

    let mut ran = [first.expect("first run"), second.expect("second run")];
    ran.sort();
    assert_eq!(ran[0], 0, "the run that waited finds nothing pending");
    assert_eq!(
        ran[1] as i64, applied,
        "the other run applied each migration"
    );
    assert_eq!(index, 1, "migration 060 made its index");
}

/// CLOACINA-T-1778: a server of 0.15 names its connections `<tenant>$server`.
/// While one is open, 0.16 does not take over a schema of 0.15 and changes
/// nothing. A connection of a server of 0.16 does not count. After the step,
/// 0.15 cannot read the row, and a restart, a patch and the next minor go on.
#[test]
#[serial]
fn a_connected_0_15_server_stops_the_step_to_0_16() {
    #[derive(QueryableByName)]
    struct Row {
        #[diesel(sql_type = diesel::sql_types::Text)]
        written_by: String,
    }
    fn row(conn: &mut PgConnection) -> String {
        diesel::sql_query("SELECT written_by FROM cloacina_schema_release")
            .get_result::<Row>(conn)
            .expect("release row")
            .written_by
    }
    let schema = new_schema_name("full_stop");
    let mut conn = connect_to(&schema);
    run_pending_postgres_migrations_locked_as(&mut conn, "0.15.0").expect("migrations");
    let row_of_0_15 = row(&mut conn);

    let server = |name: &str| {
        let mut server = PgConnection::establish(&postgres_test_url()).expect("connect");
        server
            .batch_execute(&format!("SET application_name TO '{name}'"))
            .expect("name");
        server
    };
    let new_server = server("acme$server$cloacina");
    let old_servers = [server("acme$server"), server("failed:acme$server")];
    let refused = run_pending_postgres_migrations_locked_as(&mut conn, "0.16.0");
    let row_after_refusal = row(&mut conn);
    drop(old_servers);
    // PostgreSQL ends the session a moment after the client is gone.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM pg_stat_activity WHERE application_name LIKE '%acme$server'",
    ) > 0
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let taken = run_pending_postgres_migrations_locked_as(&mut conn, "0.16.0");
    let row_of_0_16 = row(&mut conn);

    // From here on, a connection of that name stops nothing.
    let late = server("acme$server");
    let later = ["0.16.0", "0.16.1", "0.17.0", "0.16.1"]
        .map(|own| run_pending_postgres_migrations_locked_as(&mut conn, own));
    let row_of_0_17 = row(&mut conn);
    drop((late, new_server, conn));
    drop_schema(&schema);

    assert_eq!(row_of_0_15, "0.15.0");
    let error = refused.expect_err("two connections of 0.15 are open");
    assert!(error.starts_with("2 connection(s)"), "{error}");
    assert!(error.contains("of acme$server from"), "{error}");
    assert_eq!(row_after_refusal, "0.15.0");
    assert_eq!(taken, Ok(0), "the step over the full stop");
    assert!(
        row_of_0_16.starts_with("0.16.0 (full stop"),
        "{row_of_0_16}"
    );
    assert_eq!(later, [Ok(0), Ok(0), Ok(0), Ok(0)]);
    assert_eq!(row_of_0_17, "0.17.0");
}

/// Migration 060 on a schema that has doubles: the row that ran last stays,
/// the schedule execution rows of the others move to it with one row per
/// fire time, and an instance and another workflow are not touched.
#[test]
#[serial]
fn migration_060_merges_double_cron_schedules() {
    let schema = new_schema_name("mig_060");
    let mut conn = connect_to(&schema);
    run_pending_postgres_migrations_locked(&mut conn).expect("migrations");

    // The state before the migration: no index, and doubles.
    conn.batch_execute(
        "DROP INDEX idx_schedules_cron_identity;
         INSERT INTO schedules (id, schedule_type, workflow_name, cron_expression, timezone, instance_name, last_run_at, created_at) VALUES
           ('00000000-0000-0000-0000-00000000000a', 'cron', 'wf', '0 * * * *', 'UTC', NULL, '2026-01-01 01:00:00', '2026-01-01 00:00:00'),
           ('00000000-0000-0000-0000-00000000000b', 'cron', 'wf', '0 * * * *', NULL,  NULL, '2026-01-01 03:00:00', '2026-01-01 00:00:01'),
           ('00000000-0000-0000-0000-00000000000c', 'cron', 'wf', '0 * * * *', 'UTC', NULL, NULL,                  '2026-01-01 00:00:02'),
           ('00000000-0000-0000-0000-00000000000d', 'cron', 'other', '0 * * * *', 'UTC', NULL, NULL,               '2026-01-01 00:00:03'),
           ('00000000-0000-0000-0000-00000000000e', 'cron', 'wf', '0 * * * *', 'UTC', 'prod', NULL,                '2026-01-01 00:00:04');
         INSERT INTO schedule_executions (id, schedule_id, scheduled_time) VALUES
           ('10000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-00000000000a', '2026-01-01 01:00:00'),
           ('10000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-00000000000a', '2026-01-01 02:00:00'),
           ('10000000-0000-0000-0000-000000000003', '00000000-0000-0000-0000-00000000000b', '2026-01-01 02:00:00'),
           ('10000000-0000-0000-0000-000000000004', '00000000-0000-0000-0000-00000000000b', '2026-01-01 03:00:00'),
           ('10000000-0000-0000-0000-000000000005', '00000000-0000-0000-0000-00000000000c', '2026-01-01 04:00:00'),
           ('10000000-0000-0000-0000-000000000006', '00000000-0000-0000-0000-00000000000d', '2026-01-01 02:00:00'),
           ('10000000-0000-0000-0000-000000000007', '00000000-0000-0000-0000-00000000000e', '2026-01-01 02:00:00');",
    )
    .expect("doubles");

    let up = include_str!(
        "../../../../cloacina-storage/src/database/migrations/postgres/060_unique_cron_schedule_identity/up.sql"
    );
    let migrated = conn.batch_execute(up);

    let kept = count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM schedules \
         WHERE workflow_name = 'wf' AND instance_name IS NULL \
           AND id = '00000000-0000-0000-0000-00000000000b'",
    );
    let schedules = count(&mut conn, "SELECT COUNT(*) AS count FROM schedules");
    let on_kept = count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM schedule_executions \
         WHERE schedule_id = '00000000-0000-0000-0000-00000000000b'",
    );
    let kept_row_of_the_double_fire = count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM schedule_executions \
         WHERE id = '10000000-0000-0000-0000-000000000003'",
    );
    let executions = count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM schedule_executions",
    );
    let second_insert = conn.batch_execute(
        "INSERT INTO schedules (id, schedule_type, workflow_name, cron_expression, timezone) \
         VALUES (gen_random_uuid(), 'cron', 'wf', '0 * * * *', 'UTC');",
    );
    drop(conn);
    drop_schema(&schema);

    migrated.expect("migration 060");
    assert_eq!(kept, 1, "the row with the latest last_run_at stays");
    assert_eq!(schedules, 3, "kept row, other workflow, instance");
    assert_eq!(on_kept, 4, "fire times 1 to 4, one row each");
    assert_eq!(kept_row_of_the_double_fire, 1);
    assert_eq!(executions, 6, "one row of the double fire is removed");
    assert!(second_insert.is_err(), "the index refuses a double");
}

/// CLOACINA-T-1722: the delete of a schedule on PostgreSQL gives the schedule
/// to each run that has only the link, as the runs from before migration 118.
/// A run that a newer link ties to another schedule is not changed. A run with
/// no link gets none.
#[tokio::test]
#[serial]
async fn the_delete_of_a_schedule_gives_it_to_the_runs_with_only_the_link() {
    let schema = new_schema_name("schedule_origin");
    let database = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema));
    database.setup_schema(&schema).await.expect("schema");
    let mut conn = connect_to(&schema);
    // 1500 runs: more than one page. Run 1 also has a newer link to the other
    // schedule, and run 1501 has no link.
    conn.batch_execute(
        "INSERT INTO workflow_executions (id, workflow_name, workflow_version, status, started_at)
           SELECT ('20000000-0000-0000-0000-' || lpad(i::text, 12, '0'))::uuid, 'wf', '1', 'Completed',
                  timestamp '2026-01-01' + i * interval '1 second'
           FROM generate_series(1, 1501) i;
         INSERT INTO schedules (id, schedule_type, workflow_name, cron_expression, trigger_name) VALUES
           ('00000000-0000-0000-0000-00000000000a', 'cron', 'wf', '0 * * * *', 'hourly'),
           ('00000000-0000-0000-0000-00000000000b', 'trigger', 'wf', NULL, 'watch');
         INSERT INTO schedule_executions
             (schedule_id, workflow_execution_id, scheduled_time, started_at, created_at)
           SELECT '00000000-0000-0000-0000-00000000000a'::uuid, id, started_at, started_at, started_at
           FROM workflow_executions WHERE id < '20000000-0000-0000-0000-000000001501'
           UNION ALL
           SELECT '00000000-0000-0000-0000-00000000000b'::uuid, id, NULL, started_at, '2026-02-01'
           FROM workflow_executions WHERE id = '20000000-0000-0000-0000-000000000001';",
    )
    .expect("runs with links");

    let id = uuid::Uuid::parse_str("00000000-0000-0000-0000-00000000000a").unwrap();
    let deleted = DAL::new(database.clone())
        .schedule()
        .delete(id.into())
        .await;

    let copied = count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM workflow_executions \
         WHERE schedule_id = '00000000-0000-0000-0000-00000000000a' \
           AND schedule_type = 'cron' AND schedule_workflow_name = 'wf' \
           AND schedule_trigger_name = 'hourly' AND schedule_cron_expression = '0 * * * *' \
           AND schedule_time = started_at",
    );
    let with_none = count(
        &mut conn,
        "SELECT COUNT(*) AS count FROM workflow_executions WHERE schedule_id IS NULL \
           AND id IN ('20000000-0000-0000-0000-000000000001', '20000000-0000-0000-0000-000000001501')",
    );
    let schedules = count(&mut conn, "SELECT COUNT(*) AS count FROM schedules");
    drop(conn);
    database.close();
    drop_schema(&schema);

    deleted.expect("delete");
    assert_eq!((copied, with_none, schedules), (1499, 2, 1));
}

/// CLOACINA-T-1755: on PostgreSQL, the delete of a schedule of an unloaded
/// version waits for a change of the version in service that is not committed
/// yet. It then finds that version, and the schedule stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn the_delete_of_a_replaced_schedule_waits_for_a_change_of_the_version() {
    let schema = new_schema_name("replaced_schedule");
    let database = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema));
    database.setup_schema(&schema).await.expect("schema");
    let mut conn = connect_to(&schema);
    let (one, two) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
    let schedule = uuid::Uuid::from_u128(10);
    conn.batch_execute(&format!(
        "INSERT INTO workflow_registry (id, data) VALUES ('{one}', ''), ('{two}', '');
         INSERT INTO workflow_packages
             (id, registry_id, package_name, version, metadata, storage_type, build_status, superseded)
           VALUES ('{one}', '{one}', 'pkg', '1', '{{}}', 'database', 'success', false),
                  ('{two}', '{two}', 'pkg', '2', '{{}}', 'database', 'success', true);
         INSERT INTO schedules (id, schedule_type, workflow_name, cron_expression)
           VALUES ('{schedule}', 'cron', 'wf', '0 * * * *');"
    ))
    .expect("two versions");
    conn.batch_execute(&format!(
        "BEGIN;
         UPDATE workflow_packages SET superseded = true WHERE id = '{one}';
         UPDATE workflow_packages SET superseded = false WHERE id = '{two}';"
    ))
    .expect("a change that is not committed");

    let dal = DAL::new(database.clone());
    let delete = tokio::spawn({
        let dal = dal.clone();
        async move {
            dal.schedule()
                .delete_of_package(schedule.into(), "pkg", vec![one.into()])
                .await
        }
    });
    let mut other = connect_to(&schema);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while count(
        &mut other,
        "SELECT COUNT(*) AS count FROM pg_stat_activity \
         WHERE wait_event_type = 'Lock' AND query LIKE '%workflow_packages%FOR SHARE%'",
    ) == 0
    {
        assert!(
            !delete.is_finished(),
            "the delete waits: {:?}",
            delete.await
        );
        assert!(std::time::Instant::now() < deadline, "the delete waits");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    conn.batch_execute("COMMIT").expect("commit");
    let kept = delete.await.expect("join");
    let deleted = dal
        .schedule()
        .delete_of_package(schedule.into(), "pkg", vec![two.into()])
        .await;
    let left = count(&mut other, "SELECT COUNT(*) AS count FROM schedules");
    drop((conn, other));
    database.close();
    drop_schema(&schema);

    assert!(!kept.expect("the first delete"), "version 2 is in service");
    assert!(deleted.expect("the second delete"));
    assert_eq!(left, 0);
}

/// Registrations of one cron schedule at the same moment, as two replicas
/// that load one package: one row, and each caller gets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn concurrent_upsert_cron_leaves_one_row() {
    let schema = new_schema_name("upsert_cron");
    let database = Database::new_with_schema(&postgres_test_url(), "cloacina", 4, Some(&schema));
    database.setup_schema(&schema).await.expect("schema");
    let dal = DAL::new(database.clone());

    let mut failures = Vec::new();
    for round in 0..10 {
        let workflow = format!("wf_{round}");
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let dal = dal.clone();
            let workflow = workflow.clone();
            tasks.push(tokio::spawn(async move {
                dal.schedule()
                    .upsert_cron(NewSchedule::cron(
                        &workflow,
                        "0 * * * *",
                        UniversalTimestamp::now(),
                    ))
                    .await
                    .map(|schedule| schedule.id)
            }));
        }
        let mut ids = Vec::new();
        for task in tasks {
            match task.await.expect("task") {
                Ok(id) => ids.push(id),
                Err(e) => failures.push(format!("{workflow}: {e}")),
            }
        }
        let rows = dal
            .schedule()
            .find_by_workflow(&workflow)
            .await
            .expect("rows");
        if rows.len() != 1 || ids.iter().any(|id| *id != rows[0].id) {
            failures.push(format!("{workflow}: {} row(s)", rows.len()));
        }
    }
    database.close();
    drop_schema(&schema);

    assert!(failures.is_empty(), "{failures:?}");
}
