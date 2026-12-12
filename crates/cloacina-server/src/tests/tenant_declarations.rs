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

//! The declarations of the tenants file and its apply state
//! (CLOACINA-T-1513).
//!
//! - The DAL marks a tenant and a pool declared and undeclared, and lists them.
//! - The DAL reads and writes the state of the file.
//! - Tenant removal deletes the tenant's declarations.
//! - Migration 116 applies and reverts on a new schema and on a schema at the
//!   level of 0.13.1.
//!
//! They need Postgres, like the other tests of this crate.

use super::*;

use cloacina::dal::unified::{DeclarationStatus, TenantDeclarationRow};
use cloacina::database::{DatabaseAdmin, POSTGRES_MIGRATIONS, TenantConfig};
use diesel::connection::SimpleConnection;
use diesel::migration::{Migration, MigrationSource};
use diesel::pg::{Pg, PgConnection};
use diesel::prelude::*;
use diesel_migrations::MigrationHarness;

/// The migration of this task.
const MIGRATION_116: &str = "116";

/// The last migration of 0.13.1.
const LAST_OF_0131: &str = "115";

const TABLES: [&str; 2] = ["tenant_declarations", "tenants_file_state"];

fn dal(state: &AppState) -> cloacina::dal::DAL {
    cloacina::dal::DAL::new(state.database.clone())
}

async fn make_tenant(cleanup: &Cleanup, state: &AppState, label: &str) -> String {
    let name = cleanup.tenant(&format!(
        "t1513_{}_{}",
        label,
        uuid::Uuid::new_v4().simple()
    ));
    DatabaseAdmin::new(state.database.clone())
        .create_tenant(TenantConfig {
            schema_name: name.clone(),
            username: name.clone(),
            password: "testpass123".to_string(),
        })
        .await
        .expect("create tenant");
    name
}

/// The declarations of `tenant`, by pool (the tenant row first).
async fn rows_of(state: &AppState, tenant: &str) -> Vec<TenantDeclarationRow> {
    dal(state)
        .tenant_declarations()
        .list()
        .await
        .expect("list")
        .into_iter()
        .filter(|r| r.tenant_id == tenant)
        .collect()
}

#[tokio::test]
#[serial]
async fn declarations_round_trip() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let tenant = cleanup.tenant(&format!("t1513_rt_{}", uuid::Uuid::new_v4().simple()));
    let decl = dal(&state);
    let decl = decl.tenant_declarations();

    assert!(decl.get(&tenant, None).await.unwrap().is_none());

    decl.declare(&tenant, None, "digest-1").await.unwrap();
    decl.declare(&tenant, Some("gpu"), "digest-1")
        .await
        .unwrap();
    decl.declare(&tenant, Some("default"), "digest-1")
        .await
        .unwrap();

    let rows = rows_of(&state, &tenant).await;
    let pools: Vec<Option<&str>> = rows.iter().map(|r| r.pool.as_deref()).collect();
    assert_eq!(pools, vec![None, Some("default"), Some("gpu")], "{rows:?}");
    assert!(
        rows.iter()
            .all(|r| r.status == DeclarationStatus::Declared && r.file_digest == "digest-1"),
        "{rows:?}"
    );
    let first = decl.get(&tenant, None).await.unwrap().expect("tenant row");

    // A later file declares it again: the digest moves, `declared_at` stays.
    decl.declare(&tenant, None, "digest-2").await.unwrap();
    let again = decl.get(&tenant, None).await.unwrap().expect("tenant row");
    assert_eq!(again.file_digest, "digest-2");
    assert_eq!(again.declared_at, first.declared_at);
    assert!(again.updated_at >= first.updated_at);

    // Undeclare a pool: only that row changes. A second call changes nothing.
    assert!(decl.undeclare(&tenant, Some("gpu")).await.unwrap());
    assert!(!decl.undeclare(&tenant, Some("gpu")).await.unwrap());
    assert!(!decl.undeclare(&tenant, Some("absent")).await.unwrap());
    let gpu = decl.get(&tenant, Some("gpu")).await.unwrap().unwrap();
    assert_eq!(gpu.status, DeclarationStatus::Undeclared);
    assert_eq!(gpu.file_digest, "digest-1");
    let default = decl.get(&tenant, Some("default")).await.unwrap().unwrap();
    assert_eq!(default.status, DeclarationStatus::Declared);

    // Declared again: back to declared.
    decl.declare(&tenant, Some("gpu"), "digest-3")
        .await
        .unwrap();
    let gpu = decl.get(&tenant, Some("gpu")).await.unwrap().unwrap();
    assert_eq!(gpu.status, DeclarationStatus::Declared);
    assert_eq!(gpu.file_digest, "digest-3");

    delete_rows_of(&tenant);
}

#[tokio::test]
#[serial]
async fn the_file_state_round_trip() {
    let state = test_state().await;
    let decl = dal(&state);
    let decl = decl.tenant_declarations();
    // The table has one row; start from none.
    connect()
        .batch_execute("SET search_path TO cloacina_global, public; DELETE FROM tenants_file_state")
        .expect("clear");

    assert!(decl.file_state().await.unwrap().is_none());

    // A refused first file: errors, nothing applied.
    let errors = vec![
        "tenants[0].name: not a valid tenant name".to_string(),
        "tenants[1].pools.gpu.max_agents: must be 0 or more".to_string(),
    ];
    decl.record_file_errors("bad-1", &errors).await.unwrap();
    let s = decl.file_state().await.unwrap().expect("state");
    assert_eq!(s.applied_digest, None);
    assert_eq!(s.applied_at, None);
    assert_eq!(s.errors_digest.as_deref(), Some("bad-1"));
    assert_eq!(s.errors, Some(errors.clone()));

    // An apply: the errors go.
    decl.record_file_applied("good-1").await.unwrap();
    let s = decl.file_state().await.unwrap().expect("state");
    assert_eq!(s.applied_digest.as_deref(), Some("good-1"));
    let applied_at = s.applied_at.expect("applied_at");
    assert_eq!(s.errors, None);
    assert_eq!(s.errors_digest, None);

    // A refused file after it: the last apply stays.
    decl.record_file_errors("bad-2", &errors[..1])
        .await
        .unwrap();
    let s = decl.file_state().await.unwrap().expect("state");
    assert_eq!(s.applied_digest.as_deref(), Some("good-1"));
    assert_eq!(s.applied_at, Some(applied_at));
    assert_eq!(s.errors_digest.as_deref(), Some("bad-2"));
    assert_eq!(s.errors, Some(errors[..1].to_vec()));

    connect()
        .batch_execute("SET search_path TO cloacina_global, public; DELETE FROM tenants_file_state")
        .expect("clear");
}

#[tokio::test]
#[serial]
async fn tenant_removal_deletes_its_declarations() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let a = make_tenant(&cleanup, &state, "rma").await;
    let b = make_tenant(&cleanup, &state, "rmb").await;
    let decl = dal(&state);
    let decl = decl.tenant_declarations();
    for tenant in [&a, &b] {
        decl.declare(tenant, None, "d").await.unwrap();
        decl.declare(tenant, Some("default"), "d").await.unwrap();
    }
    decl.undeclare(&a, Some("default")).await.unwrap();

    // The fleet step of the removal deletes them.
    let admin = DatabaseAdmin::new(state.database.clone());
    admin
        .remove_tenant_fleet_rows(&a)
        .await
        .expect("fleet rows");
    assert!(rows_of(&state, &a).await.is_empty());
    assert_eq!(
        rows_of(&state, &b).await.len(),
        2,
        "the other tenant keeps its rows"
    );

    // The last step deletes them too, for a removal that skips the fleet step.
    decl.declare(&b, Some("gpu"), "d").await.unwrap();
    state.tenant_databases.evict(&b).await;
    admin.remove_tenant(&b, &b).await.expect("remove tenant");
    assert!(rows_of(&state, &b).await.is_empty());

    state.tenant_databases.evict(&a).await;
    let _ = admin.remove_tenant(&a, &a).await;
}

// ---------------------------------------------------------------------------
// Migration 116
// ---------------------------------------------------------------------------

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
}

fn connect() -> PgConnection {
    PgConnection::establish(TEST_DB_URL).expect("connect")
}

/// Every migration of this server version, oldest first.
fn all_migrations() -> Vec<Box<dyn Migration<Pg>>> {
    let mut migrations =
        MigrationSource::<Pg>::migrations(&POSTGRES_MIGRATIONS).expect("migrations");
    migrations.sort_by(|a, b| a.name().version().cmp(&b.name().version()));
    migrations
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

/// A new schema with the migrations up to and with `last` (all if `None`).
/// Returns a connection whose `search_path` is the schema.
fn schema_at(schema: &str, last: Option<&str>) -> PgConnection {
    let mut conn = connect();
    conn.batch_execute(&format!(
        "CREATE SCHEMA {schema}; SET search_path TO {schema};"
    ))
    .expect("schema");
    conn.applied_migrations().expect("migrations table");
    for m in all_migrations() {
        if last.is_some_and(|last| m.name().version().to_string().as_str() > last) {
            break;
        }
        conn.run_migration(m.as_ref()).expect("migration");
    }
    conn
}

fn drop_schema(schema: &str) {
    connect()
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP ROLE IF EXISTS \"{}\";",
            cloacina::database::build_role_name(schema)
        ))
        .expect("drop schema");
}

fn migration_116() -> Box<dyn Migration<Pg>> {
    all_migrations()
        .into_iter()
        .find(|m| m.name().version().to_string() == MIGRATION_116)
        .expect("migration 116")
}

/// Up, a row in each table, down, up again.
fn up_down_up(conn: &mut PgConnection, schema: &str) {
    for table in TABLES {
        assert!(has_table(schema, table), "{schema}.{table} after up");
    }
    conn.batch_execute(
        "INSERT INTO tenant_declarations (tenant_id, pool, status, file_digest) \
             VALUES ('acme', '', 'declared', 'd1'), ('acme', 'gpu', 'undeclared', 'd1'); \
         INSERT INTO tenants_file_state (id, applied_digest, applied_at) \
             VALUES (1, 'd1', now());",
    )
    .expect("rows");
    // One row only, and a known status only.
    assert!(
        conn.batch_execute("INSERT INTO tenants_file_state (id) VALUES (2)")
            .is_err()
    );
    assert!(
        conn.batch_execute(
            "INSERT INTO tenant_declarations (tenant_id, pool, status, file_digest) \
             VALUES ('acme', 'x', 'maybe', 'd1')"
        )
        .is_err()
    );

    conn.revert_migration(migration_116().as_ref())
        .expect("down");
    for table in TABLES {
        assert!(!has_table(schema, table), "{schema}.{table} after down");
    }
    conn.run_migration(migration_116().as_ref())
        .expect("up again");
    for table in TABLES {
        assert!(has_table(schema, table), "{schema}.{table} after up again");
    }
}

#[tokio::test]
#[serial]
async fn migration_116_applies_and_reverts_on_a_new_schema() {
    let schema = format!("t1513_new_{}", uuid::Uuid::new_v4().simple());
    let mut conn = schema_at(&schema, None);
    up_down_up(&mut conn, &schema);
    drop(conn);
    drop_schema(&schema);
}

#[tokio::test]
#[serial]
async fn migration_116_applies_and_reverts_on_a_schema_of_0131() {
    let schema = format!("t1513_old_{}", uuid::Uuid::new_v4().simple());
    let mut conn = schema_at(&schema, Some(LAST_OF_0131));
    for table in TABLES {
        assert!(!has_table(&schema, table), "0.13.1 has no {table}");
    }
    let pending: Vec<String> = conn
        .pending_migrations(POSTGRES_MIGRATIONS)
        .expect("pending")
        .iter()
        .map(|m| m.name().version().to_string())
        .collect();
    assert!(pending.contains(&MIGRATION_116.to_string()), "{pending:?}");
    conn.run_pending_migrations(POSTGRES_MIGRATIONS)
        .expect("pending migrations");
    up_down_up(&mut conn, &schema);
    drop(conn);
    drop_schema(&schema);
}

/// Deletes the declarations of a tenant that has no schema. The global
/// tables are in `cloacina_global` after a server start, else in `public`.
fn delete_rows_of(tenant: &str) {
    let mut conn = connect();
    conn.batch_execute("SET search_path TO cloacina_global, public")
        .expect("search path");
    diesel::sql_query("DELETE FROM tenant_declarations WHERE tenant_id = $1")
        .bind::<diesel::sql_types::Text, _>(tenant)
        .execute(&mut conn)
        .expect("delete");
}
