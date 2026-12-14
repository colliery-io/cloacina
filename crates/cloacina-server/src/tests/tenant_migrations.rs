/*
 *  Copyright 2026 Colliery Software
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

//! The server start migrates each tenant schema (CLOACINA-T-1056). The tests
//! need Postgres, like the other server tests.
//!
//! A test tenant is a schema made with the older migrations only: each
//! migration before [`FIRST_NEW_MIGRATION`]. That is a tenant that an older
//! server version created.
//!
//! The tests give the start step the names of their own tenants
//! (`TenantSchemas::Named`), not each schema, because all tests share the
//! test database.

use super::*;

use crate::startup_migrations::{StartMigrationError, TenantSchemas, migrate_at_start};
use cloacina::database::{DatabaseAdmin, POSTGRES_MIGRATIONS};
use diesel::connection::SimpleConnection;
use diesel::migration::{Migration, MigrationSource};
use diesel::pg::{Pg, PgConnection};
use diesel::prelude::*;
use diesel_migrations::MigrationHarness;

/// The first migration that the old tenants of these tests do not have. It
/// makes the table `audit_events`.
const FIRST_NEW_MIGRATION: &str = "056_create_audit_events";

/// A table that the old tenants do not have.
const NEW_TABLE: &str = "audit_events";

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
}

#[derive(QueryableByName)]
struct SchemaOfTable {
    #[diesel(sql_type = diesel::sql_types::Text)]
    nspname: String,
}

fn connect() -> PgConnection {
    PgConnection::establish(TEST_DB_URL).expect("connect")
}

/// Each migration of this server version, oldest first.
fn all_migrations() -> Vec<Box<dyn Migration<Pg>>> {
    let mut migrations =
        MigrationSource::<Pg>::migrations(&POSTGRES_MIGRATIONS).expect("migrations");
    migrations.sort_by(|a, b| a.name().version().cmp(&b.name().version()));
    migrations
}

/// Makes a tenant schema as an older server version made it: the migrations
/// before [`FIRST_NEW_MIGRATION`] and no other. Returns its name and its count
/// of migrations. `cleanup` drops the schema, and the roles that a start made
/// for it, at the end of the test (CLOACINA-T-1193).
fn make_old_tenant(cleanup: &Cleanup, label: &str) -> (String, i64) {
    let tenant = cleanup.tenant(&format!(
        "t1056_{}_{}",
        label,
        uuid::Uuid::new_v4().simple()
    ));
    let mut conn = connect();
    conn.batch_execute(&format!(
        "CREATE SCHEMA {tenant}; SET search_path TO {tenant}, public;"
    ))
    .expect("schema");
    // Makes the tenant's own `__diesel_schema_migrations`.
    conn.applied_migrations().expect("migrations table");

    let migrations = all_migrations();
    let old: Vec<_> = migrations
        .iter()
        .take_while(|m| m.name().to_string() != FIRST_NEW_MIGRATION)
        .collect();
    assert!(
        old.len() < migrations.len(),
        "{FIRST_NEW_MIGRATION} is a migration of this version"
    );
    for migration in &old {
        conn.run_migration(migration.as_ref())
            .expect("older migration");
    }
    (tenant, old.len() as i64)
}

fn drop_tenants(tenants: &[&str]) {
    let mut conn = connect();
    for tenant in tenants {
        // The build role that the migration run made (CLOACINA-T-1063)
        // goes too; its grants went with the schema.
        conn.batch_execute(&format!(
            "DROP SCHEMA IF EXISTS {tenant} CASCADE; DROP ROLE IF EXISTS \"{}\";",
            cloacina::database::build_role_name(tenant)
        ))
        .expect("drop schema");
    }
}

/// The count of migrations of the schema.
fn applied(schema: &str) -> i64 {
    diesel::sql_query(format!(
        "SELECT COUNT(*) AS count FROM {schema}.__diesel_schema_migrations"
    ))
    .get_result::<Count>(&mut connect())
    .expect("count")
    .count
}

fn has_table(schema: &str, table: &str) -> bool {
    diesel::sql_query(
        "SELECT COUNT(*) AS count FROM pg_tables WHERE schemaname = $1 AND tablename = $2",
    )
    .bind::<diesel::sql_types::Text, _>(schema)
    .bind::<diesel::sql_types::Text, _>(table)
    .get_result::<Count>(&mut connect())
    .expect("count")
    .count
        == 1
}

/// The schema whose table a query on `table` reads. The query uses a
/// connection of the tenant as the server opens one (`search_path` =
/// `<tenant>, public`). `None`: no such table, and the query is an error.
async fn schema_a_tenant_query_lands_in(tenant: &str, table: &'static str) -> Option<String> {
    let database =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 1, Some(tenant))
            .expect("tenant database");
    let landed = {
        let conn = database
            .get_postgres_connection()
            .await
            .expect("tenant connection");
        conn.interact(move |conn| {
            diesel::sql_query(
                "SELECT n.nspname::text AS nspname \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.oid = to_regclass($1)",
            )
            .bind::<diesel::sql_types::Text, _>(table)
            .get_result::<SchemaOfTable>(conn)
            .optional()
        })
        .await
        .expect("interact")
        .expect("query")
        .map(|row| row.nspname)
    };
    database.close();
    landed
}

fn admin_database() -> cloacina::Database {
    cloacina::Database::new(TEST_DB_URL, "cloacina", 2)
}

/// The defect: an older version makes a tenant, then a start of this version
/// occurs. The start brings the tenant schema to this version.
///
/// Before the start, the tenant has no `audit_events`. A query of the tenant
/// on that name reads the table of `public` (finding 24 of the security
/// sweep). After the start, the query reads the own table of the tenant.
#[tokio::test]
#[serial]
async fn server_start_migrates_a_tenant_schema_made_at_an_older_level() {
    let database = admin_database();
    // `public` is at this version, as after any start.
    database.run_migrations().await.expect("public migrations");

    let cleanup = Cleanup::new();
    let (tenant, old_level) = make_old_tenant(&cleanup, "old");
    let total = all_migrations().len() as i64;
    let lands_before = schema_a_tenant_query_lands_in(&tenant, NEW_TABLE).await;

    let result = migrate_at_start(
        &database,
        TenantSchemas::Named(std::slice::from_ref(&tenant)),
    )
    .await;

    let level_after = applied(&tenant);
    let lands_after = schema_a_tenant_query_lands_in(&tenant, NEW_TABLE).await;
    database.close();
    drop_tenants(&[&tenant]);

    assert!(old_level < total, "the tenant starts behind this version");
    assert_eq!(
        lands_before.as_deref(),
        Some("public"),
        "before the migration, the tenant's query on {NEW_TABLE} reads the table of public"
    );
    let migrated = result.expect("start migrations");
    assert_eq!(
        level_after, total,
        "the tenant schema has every migration after the start (it had {old_level})"
    );
    assert_eq!(migrated.tenants_changed, vec![tenant.clone()]);
    assert_eq!(
        lands_after.as_deref(),
        Some(tenant.as_str()),
        "after the migration, the tenant's query on {NEW_TABLE} reads the tenant's own table"
    );
}

/// One tenant fails at its last migration. The error names the tenant. Its
/// schema is as before: the start rolls back the migrations that ran before
/// the failure. The start tries the other tenant after it and migrates it.
#[tokio::test]
#[serial]
async fn a_tenant_that_fails_is_named_and_the_other_tenant_is_migrated() {
    let database = admin_database();
    database.run_migrations().await.expect("public migrations");

    let cleanup = Cleanup::new();
    let (broken, old_level) = make_old_tenant(&cleanup, "broken");
    let (sound, _) = make_old_tenant(&cleanup, "sound");
    let total = all_migrations().len() as i64;
    // Migration 060 makes an index with this name: it now fails in `broken`,
    // after 056 and 057 ran.
    connect()
        .batch_execute(&format!(
            "CREATE TABLE {broken}.idx_schedules_cron_identity (x INT);"
        ))
        .expect("blocker");

    let result = migrate_at_start(
        &database,
        TenantSchemas::Named(&[broken.clone(), sound.clone()]),
    )
    .await;

    let broken_level = applied(&broken);
    let broken_has_new_table = has_table(&broken, NEW_TABLE);
    let sound_level = applied(&sound);
    database.close();
    drop_tenants(&[&broken, &sound]);

    let error = result.expect_err("the start fails");
    let message = error.to_string();
    let StartMigrationError::Tenants { tenants, failures } = error else {
        panic!("not a tenant failure: {message}");
    };
    assert_eq!(tenants, 2);
    assert_eq!(failures.len(), 1, "{message}");
    assert_eq!(failures[0].tenant, broken);
    assert!(
        failures[0].error.contains("idx_schedules_cron_identity"),
        "the cause is in the error: {message}"
    );
    assert!(message.contains(&broken), "the error names the tenant");
    assert!(
        !message.contains(&sound),
        "the error names no tenant that migrated: {message}"
    );
    assert_eq!(broken_level, old_level, "the failed tenant is as before");
    assert!(
        !broken_has_new_table,
        "the migrations before the failed one are rolled back"
    );
    assert_eq!(sound_level, total, "the other tenant is migrated");
}

/// Two servers start together. Both starts succeed, and the migrations of the
/// tenant ran once. One start ran them, and the other found none pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn two_starts_together_migrate_a_tenant_once() {
    let first = admin_database();
    let second = admin_database();
    first.run_migrations().await.expect("public migrations");

    let cleanup = Cleanup::new();
    let (tenant, _) = make_old_tenant(&cleanup, "pair");
    let total = all_migrations().len() as i64;
    let names = vec![tenant.clone()];

    let (a, b) = tokio::join!(
        migrate_at_start(&first, TenantSchemas::Named(&names)),
        migrate_at_start(&second, TenantSchemas::Named(&names)),
    );

    let level_after = applied(&tenant);
    first.close();
    second.close();
    drop_tenants(&[&tenant]);

    let mut changed = [
        a.expect("first start").tenants_changed.len(),
        b.expect("second start").tenants_changed.len(),
    ];
    changed.sort();
    assert_eq!(changed, [0, 1], "one start migrated the tenant");
    assert_eq!(level_after, total);
}

/// Stops the runner, and drops the cached database of `tenant` on `state`.
async fn forget_tenant(state: &AppState, tenant: &str) {
    let _ = state.tenant_runners.evict(tenant).await;
    state.tenant_databases.evict(tenant).await;
}

/// CLOACINA-T-1093, the defect: the start step of this version ran. Then an
/// older replica makes a tenant at an older level, during a rolling upgrade.
/// When this replica makes the runner of the tenant, the tenant schema holds
/// each migration of this version.
#[tokio::test]
#[serial]
async fn t1093_a_replica_migrates_a_tenant_schema_when_it_first_makes_its_runner() {
    let state = test_state().await;
    migrate_at_start(&state.database, TenantSchemas::Named(&[]))
        .await
        .expect("start migrations");

    let cleanup = Cleanup::new();
    let (tenant, old_level) = make_old_tenant(&cleanup, "roll");
    let total = all_migrations().len() as i64;

    let made = crate::tenant_runner_cache::ensure_runner(&state, &tenant).await;
    let has_runner = state.tenant_runners.contains(&tenant).await;
    let level_after = applied(&tenant);
    forget_tenant(&state, &tenant).await;
    drop_tenants(&[&tenant]);

    assert!(old_level < total, "the tenant starts behind this version");
    made.expect("the runner is made");
    assert!(has_runner);
    assert_eq!(
        level_after, total,
        "the tenant schema has every migration once its runner is made (it had {old_level})"
    );
}

/// CLOACINA-T-1093: the server does not change a tenant with nothing pending,
/// and its runner starts as before.
#[tokio::test]
#[serial]
async fn t1093_a_tenant_with_nothing_pending_gets_its_runner_as_before() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let (tenant, _) = make_old_tenant(&cleanup, "current");
    DatabaseAdmin::new(state.database.clone())
        .migrate_tenant_schema(&tenant)
        .await
        .expect("bring the tenant to this version");
    let total = all_migrations().len() as i64;

    let ran =
        crate::startup_migrations::migrate_tenant_on_first_open(&state.database, &tenant).await;
    let made = crate::tenant_runner_cache::ensure_runner(&state, &tenant).await;
    let has_runner = state.tenant_runners.contains(&tenant).await;
    let level_after = applied(&tenant);
    forget_tenant(&state, &tenant).await;
    drop_tenants(&[&tenant]);

    assert_eq!(ran, Ok(0), "nothing pending, nothing ran");
    made.expect("the runner is made");
    assert!(has_runner);
    assert_eq!(level_after, total);
}

/// CLOACINA-T-1093: a tenant whose migration fails at this step gets no runner
/// and no change. The error names the tenant. A route of the tenant answers
/// 500. When the cause goes away, the next try migrates it and makes the
/// runner.
#[tokio::test]
#[serial]
async fn t1093_a_tenant_that_fails_to_migrate_gets_no_runner_and_its_routes_answer_500() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let (tenant, old_level) = make_old_tenant(&cleanup, "fails");
    let total = all_migrations().len() as i64;
    // Migration 060 makes an index with this name: it fails in this tenant.
    connect()
        .batch_execute(&format!(
            "CREATE TABLE {tenant}.idx_schedules_cron_identity (x INT);"
        ))
        .expect("blocker");

    let made = crate::tenant_runner_cache::ensure_runner(&state, &tenant).await;
    let has_runner = state.tenant_runners.contains(&tenant).await;
    let level_failed = applied(&tenant);
    let (route_status, route_body) = send_request(
        build_router(state.clone()),
        axum::http::Request::builder()
            .method("GET")
            .uri(format!("/v1/tenants/{tenant}/workflows"))
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;

    connect()
        .batch_execute(&format!("DROP TABLE {tenant}.idx_schedules_cron_identity;"))
        .expect("remove the blocker");
    let retried = crate::tenant_runner_cache::ensure_runner(&state, &tenant).await;
    let has_runner_after = state.tenant_runners.contains(&tenant).await;
    let level_after = applied(&tenant);
    forget_tenant(&state, &tenant).await;
    drop_tenants(&[&tenant]);

    let error = made.expect_err("the runner is not made");
    assert!(
        error.contains(&tenant),
        "the error names the tenant: {error}"
    );
    assert!(!has_runner, "no runner for a tenant that failed to migrate");
    assert_eq!(level_failed, old_level, "the failed tenant is unchanged");
    assert_eq!(
        route_status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "body: {route_body:?}"
    );
    retried.expect("the next try makes the runner");
    assert!(has_runner_after);
    assert_eq!(level_after, total);
}

/// CLOACINA-T-1093: two replicas open the same tenant at the same moment. Both
/// succeed, and the migrations ran once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn t1093_two_replicas_that_open_a_tenant_together_migrate_it_once() {
    let first = admin_database();
    let second = admin_database();
    let cleanup = Cleanup::new();
    let (tenant, _) = make_old_tenant(&cleanup, "both");
    let total = all_migrations().len() as i64;

    let (a, b) = tokio::join!(
        crate::startup_migrations::migrate_tenant_on_first_open(&first, &tenant),
        crate::startup_migrations::migrate_tenant_on_first_open(&second, &tenant),
    );
    let level_after = applied(&tenant);
    first.close();
    second.close();
    drop_tenants(&[&tenant]);

    let a = a.expect("first replica");
    let b = b.expect("second replica");
    assert_eq!(a.min(b), 0, "one replica found nothing pending: {a}, {b}");
    assert!(a.max(b) > 0, "one replica migrated: {a}, {b}");
    assert_eq!(level_after, total);
}

/// CLOACINA-T-1093: the server does not migrate a schema with no migrations
/// table, because this server did not make that tenant. A schema at a newer
/// level, with a version that this binary does not know, opens with nothing
/// run.
#[tokio::test]
#[serial]
async fn t1093_other_schemas_and_newer_tenants_are_not_changed() {
    let database = admin_database();
    let cleanup = Cleanup::new();
    let other = cleanup.tenant(&format!("t1093_other_{}", uuid::Uuid::new_v4().simple()));
    connect()
        .batch_execute(&format!(
            "CREATE SCHEMA {other}; CREATE TABLE {other}.notes (x INT);"
        ))
        .expect("other schema");
    let (newer, _) = make_old_tenant(&cleanup, "newer");
    DatabaseAdmin::new(database.clone())
        .migrate_tenant_schema(&newer)
        .await
        .expect("bring the tenant to this version");
    connect()
        .batch_execute(&format!(
            "INSERT INTO {newer}.__diesel_schema_migrations (version) VALUES ('99991231000000');"
        ))
        .expect("a version of a newer binary");
    let newer_level = applied(&newer);

    let other_ran =
        crate::startup_migrations::migrate_tenant_on_first_open(&database, &other).await;
    let other_has_tables = has_table(&other, "workflow_packages");
    let newer_ran =
        crate::startup_migrations::migrate_tenant_on_first_open(&database, &newer).await;
    let newer_level_after = applied(&newer);
    database.close();
    drop_tenants(&[&other, &newer]);

    assert_eq!(other_ran, Ok(0));
    assert!(!other_has_tables, "no cloacina table in another schema");
    assert_eq!(newer_ran, Ok(0));
    assert_eq!(newer_level_after, newer_level);
}

/// The release of this binary, with its minor moved by `minors`.
fn release_ahead(minors: u64) -> String {
    use cloacina::database::schema_release::{RELEASE, Release};
    let own = Release::parse(RELEASE).expect("release");
    format!("{}.{}.0", own.major, own.minor + minors)
}

/// Marks `tenant` as last migrated by `release`, as a newer server does.
fn mark_written_by(tenant: &str, release: &str) {
    connect()
        .batch_execute(&format!(
            "CREATE TABLE IF NOT EXISTS {tenant}.cloacina_schema_release \
             (id INTEGER PRIMARY KEY, written_by TEXT NOT NULL, \
              written_at TIMESTAMP NOT NULL DEFAULT now()); \
             INSERT INTO {tenant}.cloacina_schema_release (id, written_by) VALUES (1, '{release}') \
             ON CONFLICT (id) DO UPDATE SET written_by = EXCLUDED.written_by;"
        ))
        .expect("release row");
}

#[derive(QueryableByName)]
struct WrittenBy {
    #[diesel(sql_type = diesel::sql_types::Text)]
    written_by: String,
}

fn written_by(schema: &str) -> Option<String> {
    diesel::sql_query(format!(
        "SELECT written_by FROM {schema}.cloacina_schema_release WHERE id = 1"
    ))
    .get_result::<WrittenBy>(&mut connect())
    .optional()
    .expect("release row")
    .map(|row| row.written_by)
}

/// CLOACINA-T-1087: the start migrates a schema with no release row (from
/// before the table), and records this release in it.
#[tokio::test]
#[serial]
async fn t1087_the_start_records_its_release_in_each_schema_it_migrates() {
    let database = admin_database();
    let cleanup = Cleanup::new();
    let (tenant, _) = make_old_tenant(&cleanup, "norow");
    let result = migrate_at_start(
        &database,
        TenantSchemas::Named(std::slice::from_ref(&tenant)),
    )
    .await;
    let tenant_release = written_by(&tenant);
    let public_release = written_by("public");
    database.close();
    drop_tenants(&[&tenant]);

    result.expect("start migrations");
    let own = cloacina::database::schema_release::RELEASE;
    assert_eq!(tenant_release.as_deref(), Some(own));
    assert!(public_release.is_some(), "public has its release row");
}

/// CLOACINA-T-1087: a tenant schema two minors ahead of this server stops the
/// start. The error names the tenant and both releases. The schema does not
/// change.
#[tokio::test]
#[serial]
async fn t1087_a_schema_two_minors_ahead_stops_the_start() {
    let database = admin_database();
    database.run_migrations().await.expect("public migrations");
    let cleanup = Cleanup::new();
    let (tenant, old_level) = make_old_tenant(&cleanup, "ahead2");
    let ahead = release_ahead(2);
    mark_written_by(&tenant, &ahead);

    let result = migrate_at_start(
        &database,
        TenantSchemas::Named(std::slice::from_ref(&tenant)),
    )
    .await;
    let level_after = applied(&tenant);
    let release_after = written_by(&tenant);
    database.close();
    drop_tenants(&[&tenant]);

    let message = result.expect_err("the start stops").to_string();
    assert!(message.contains(&tenant), "{message}");
    assert!(message.contains(&ahead), "{message}");
    assert!(
        message.contains(cloacina::database::schema_release::RELEASE),
        "{message}"
    );
    assert_eq!(level_after, old_level, "no migration ran");
    assert_eq!(release_after.as_deref(), Some(ahead.as_str()));
}

/// CLOACINA-T-1087: a tenant schema exactly one minor ahead starts with no
/// migration, and keeps the newer release in its row. This occurs during a
/// roll, when this server is the previous minor.
#[tokio::test]
#[serial]
async fn t1087_a_schema_one_minor_ahead_starts_without_migrating() {
    let database = admin_database();
    database.run_migrations().await.expect("public migrations");
    let cleanup = Cleanup::new();
    let (tenant, old_level) = make_old_tenant(&cleanup, "ahead1");
    let ahead = release_ahead(1);
    mark_written_by(&tenant, &ahead);

    let result = migrate_at_start(
        &database,
        TenantSchemas::Named(std::slice::from_ref(&tenant)),
    )
    .await;
    let first_open =
        crate::startup_migrations::migrate_tenant_on_first_open(&database, &tenant).await;
    let level_after = applied(&tenant);
    let release_after = written_by(&tenant);
    database.close();
    drop_tenants(&[&tenant]);

    let migrated = result.expect("the start goes on");
    assert!(migrated.tenants_changed.is_empty());
    assert_eq!(first_open, Ok(0));
    assert_eq!(level_after, old_level, "no migration ran");
    assert_eq!(release_after.as_deref(), Some(ahead.as_str()));
}

/// CLOACINA-T-1087: the read of a schema by the compiler. The schema is behind
/// before the migration of the server, and current after it. The compiler
/// writes nothing.
#[tokio::test]
#[serial]
async fn t1087_the_compiler_status_of_a_tenant_schema() {
    use cloacina::database::schema_release::{RELEASE, schema_status};
    let admin = admin_database();
    let cleanup = Cleanup::new();
    let (tenant, _) = make_old_tenant(&cleanup, "status");
    let tenant_db =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 1, Some(&tenant))
            .expect("tenant database");
    let level_before = applied(&tenant);
    let before = schema_status(&tenant_db).await;
    let level_after_read = applied(&tenant);
    DatabaseAdmin::new(admin.clone())
        .migrate_tenant_schema(&tenant)
        .await
        .expect("migrate");
    let after = schema_status(&tenant_db).await;
    tenant_db.close();
    admin.close();
    drop_tenants(&[&tenant]);

    let before = before.expect("status before");
    assert_eq!(before.written_by, None);
    assert_eq!(
        before.pending as i64,
        all_migrations().len() as i64 - level_before
    );
    assert_eq!(level_after_read, level_before, "the read changes nothing");
    let after = after.expect("status after");
    assert_eq!(after.pending, 0);
    assert_eq!(after.written_by.as_deref(), Some(RELEASE));
}

/// The list that the server migrates at start has each schema that holds
/// migrations, and no schema without a migrations table.
#[tokio::test]
#[serial]
async fn the_start_list_has_the_schemas_that_hold_migrations() {
    let database = admin_database();
    let cleanup = Cleanup::new();
    let (tenant, _) = make_old_tenant(&cleanup, "listed");
    let other = cleanup.tenant(&format!("t1056_other_{}", uuid::Uuid::new_v4().simple()));
    connect()
        .batch_execute(&format!(
            "CREATE SCHEMA {other}; CREATE TABLE {other}.notes (x INT);"
        ))
        .expect("other schema");

    let listed = DatabaseAdmin::new(database.clone())
        .list_migrated_tenant_schemas()
        .await;
    database.close();
    drop_tenants(&[&tenant, &other]);

    let listed = listed.expect("list");
    assert!(listed.contains(&tenant), "a tenant schema is in the list");
    assert!(
        !listed.contains(&other),
        "a schema with no migrations table is not a tenant"
    );
    assert!(!listed.iter().any(|schema| schema == "public"));
}

/// CLOACINA-T-1401: a tenant that ran migration 111 before CLOACINA-T-1379
/// changed it has no `reactor_checkpoints`. It has the three checkpoint
/// columns on `reactor_assignments`. A start of this version gives it the
/// shape of a new tenant.
#[tokio::test]
#[serial]
async fn a_tenant_that_ran_the_first_migration_111_gets_reactor_checkpoints() {
    let database = admin_database();
    database.run_migrations().await.expect("public migrations");

    let cleanup = Cleanup::new();
    let tenant = cleanup.tenant(&format!("t1401_{}", uuid::Uuid::new_v4().simple()));
    let mut conn = connect();
    conn.batch_execute(&format!(
        "CREATE SCHEMA {tenant}; SET search_path TO {tenant}, public;"
    ))
    .expect("schema");
    conn.applied_migrations().expect("migrations table");
    for migration in all_migrations()
        .iter()
        .take_while(|m| m.name().version().to_string() != "112")
    {
        conn.run_migration(migration.as_ref()).expect("migration");
    }
    // Migration 111 as it was when it first ran on main.
    conn.batch_execute(&format!(
        "DROP TABLE {tenant}.reactor_checkpoints; \
         ALTER TABLE {tenant}.reactor_assignments \
           ADD COLUMN checkpoint BYTEA NULL, \
           ADD COLUMN checkpoint_version BIGINT NULL, \
           ADD COLUMN checkpoint_at TIMESTAMP NULL;"
    ))
    .expect("the first migration 111");
    let before = has_table(&tenant, "reactor_checkpoints");

    let result = migrate_at_start(
        &database,
        TenantSchemas::Named(std::slice::from_ref(&tenant)),
    )
    .await;

    let after = has_table(&tenant, "reactor_checkpoints");
    let old_columns = diesel::sql_query(
        "SELECT COUNT(*) AS count FROM information_schema.columns \
         WHERE table_schema = $1 AND table_name = 'reactor_assignments' \
         AND column_name IN ('checkpoint', 'checkpoint_version', 'checkpoint_at')",
    )
    .bind::<diesel::sql_types::Text, _>(&tenant)
    .get_result::<Count>(&mut connect())
    .expect("count")
    .count;
    let level = applied(&tenant);
    database.close();
    drop_tenants(&[&tenant]);

    result.expect("start migrations");
    assert!(
        !before,
        "the first migration 111 made no reactor_checkpoints"
    );
    assert!(after, "the start makes reactor_checkpoints in the tenant");
    assert_eq!(old_columns, 0, "the old checkpoint columns are gone");
    assert_eq!(level, all_migrations().len() as i64);
}
