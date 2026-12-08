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

//! The steps that wait for the migration lock, run by two servers at once
//! (CLOACINA-T-1299). CLOACINA-T-1295 found a fault: a session that waits for
//! the lock in its transaction can act on the catalog that it read before the
//! wait. Each test here gives two "servers" an admin pool of one connection.
//! Each session first reads the catalog for the name. Then the test runs the
//! step on both at once, round after round.
//!
//! All tests share the database. Each test makes names of its own and drops
//! them at the end (CLOACINA-T-1193).

use super::*;

use cloacina::database::{
    AdminError, DatabaseAdmin, TenantConfig, build_role_name, server_role_name,
};
use cloacina::security::{BindOutcome, SecretError, SecretStore, tenant_org_id};
use diesel::connection::SimpleConnection;
use diesel::prelude::*;

const ROUNDS: usize = 20;

fn admin_connection() -> PgConnection {
    PgConnection::establish(TEST_DB_URL).expect("connect")
}

/// The admin pool of one "server": one connection. Thus each step of the
/// server runs on the session that read the catalog before.
fn server_pool() -> cloacina::Database {
    cloacina::Database::new(TEST_DB_URL, "cloacina", 1)
}

fn unique(label: &str) -> String {
    format!(
        "t1299_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

/// Runs `sql` on the one connection of `db`: the session reads the catalog.
async fn read_catalog(db: &cloacina::Database, sql: String) {
    let conn = db.get_postgres_connection().await.expect("checkout");
    conn.interact(move |conn| conn.batch_execute(&sql))
        .await
        .expect("interact")
        .expect("catalog read");
}

fn report(step: &str, failures: &[String]) {
    eprintln!("{step}: {} failed rounds of {ROUNDS}", failures.len());
}

/// Two creates of one new tenant at once. One create makes the tenant, and
/// the other gets the answer that it exists. Neither fails on the schema that
/// the other made.
#[tokio::test]
#[serial]
async fn two_creates_of_one_new_tenant_make_it_once() {
    let cleanup = Cleanup::new();
    let one = server_pool();
    let two = server_pool();
    let admin_one = DatabaseAdmin::new(one.clone());
    let admin_two = DatabaseAdmin::new(two.clone());

    let mut failures = Vec::new();
    for round in 0..ROUNDS {
        let name = cleanup.tenant(&unique("create"));
        let look_up = format!("SELECT to_regnamespace('{name}'), to_regrole('{name}')");
        read_catalog(&one, look_up.clone()).await;
        read_catalog(&two, look_up).await;

        let config = || TenantConfig {
            schema_name: name.clone(),
            username: name.clone(),
            password: String::new(),
        };
        let (first, second) = tokio::join!(
            admin_one.create_tenant(config()),
            admin_two.create_tenant(config())
        );
        // The credentials hold a password: only the outcome is kept.
        let outcome = |result: Result<_, AdminError>| match result {
            Ok(_) => "created".to_string(),
            Err(AdminError::TenantExists { .. }) => "exists".to_string(),
            Err(e) => e.to_string(),
        };
        let mut outcomes = [outcome(first), outcome(second)];
        outcomes.sort();
        if outcomes != ["created", "exists"] {
            failures.push(format!("round {round}: {outcomes:?}"));
        }
        let _ = admin_one.remove_tenant(&name, &name).await;
    }
    one.close();
    two.close();

    report("tenant create", &failures);
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Runs `ensure` on two pools at once, `ROUNDS` times, for a role that each
/// session looked up before. Drops the role after each round. Returns the
/// failed rounds.
async fn race_role_step<F, Fut>(schema: &str, role: &str, ensure: F) -> Vec<String>
where
    F: Fn(DatabaseAdmin) -> Fut,
    Fut: std::future::Future<Output = Result<(), AdminError>>,
{
    admin_connection()
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .expect("make the schema");
    let one = server_pool();
    let two = server_pool();

    let mut failures = Vec::new();
    for round in 0..ROUNDS {
        let look_up = format!("SELECT to_regrole('\"{role}\"')");
        read_catalog(&one, look_up.clone()).await;
        read_catalog(&two, look_up).await;

        let (first, second) = tokio::join!(
            ensure(DatabaseAdmin::new(one.clone())),
            ensure(DatabaseAdmin::new(two.clone()))
        );
        for result in [first, second] {
            if let Err(e) = result {
                failures.push(format!("round {round}: {e}"));
            }
        }
        admin_connection()
            .batch_execute(&format!(
                "DROP OWNED BY \"{role}\"; DROP ROLE IF EXISTS \"{role}\""
            ))
            .expect("drop the role for the next round");
    }
    one.close();
    two.close();
    failures
}

/// Two servers make one tenant's server role at once: both succeed.
#[tokio::test]
#[serial]
async fn two_servers_make_one_server_role_at_once() {
    let cleanup = Cleanup::new();
    let schema = cleanup.tenant(&unique("srole"));
    let role = server_role_name(&schema);
    let failures = race_role_step(&schema, &role, |admin| {
        let schema = schema.clone();
        async move { admin.ensure_server_role(&schema).await }
    })
    .await;
    report("ensure_server_role", &failures);
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Two servers make one tenant's build role at once: both succeed.
#[tokio::test]
#[serial]
async fn two_servers_make_one_build_role_at_once() {
    let cleanup = Cleanup::new();
    let schema = cleanup.tenant(&unique("brole"));
    let role = build_role_name(&schema);
    let failures = race_role_step(&schema, &role, |admin| {
        let schema = schema.clone();
        async move { admin.ensure_build_role(&schema).await }
    })
    .await;
    report("ensure_build_role", &failures);
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Writes the data key of the tenant and one secret in the old form (no
/// associated data), in place of what the tenant has.
fn write_old_form_rows(schema: &str, org: &str, kek: &[u8]) {
    let dek = [3u8; 32];
    let wrapped = cloacina::crypto::encrypt_bytes(&dek, kek).expect("wrap");
    let sealed = cloacina::crypto::encrypt_bytes(br#"{"token":"t"}"#, &dek).expect("seal");
    let mut conn = admin_connection();
    conn.batch_execute(&format!(
        "DELETE FROM {schema}.secrets; DELETE FROM {schema}.tenant_data_keys;"
    ))
    .expect("clear the rows");
    diesel::sql_query(format!(
        "INSERT INTO {schema}.tenant_data_keys (org_id, wrapped_dek) VALUES ($1::uuid, $2)"
    ))
    .bind::<diesel::sql_types::Text, _>(org)
    .bind::<diesel::sql_types::Binary, _>(&wrapped)
    .execute(&mut conn)
    .expect("old-form data key");
    diesel::sql_query(format!(
        "INSERT INTO {schema}.secrets (org_id, name, field_names, encrypted_fields) \
         VALUES ($1::uuid, 'api', '[\"token\"]', $2)"
    ))
    .bind::<diesel::sql_types::Text, _>(org)
    .bind::<diesel::sql_types::Binary, _>(&sealed)
    .execute(&mut conn)
    .expect("old-form secret");
}

/// Two servers rewrite the stored secrets of one tenant at once. One server
/// rewrites them, and the other finds them bound.
#[tokio::test]
#[serial]
async fn two_servers_bind_one_tenants_secrets_at_once() {
    let cleanup = Cleanup::new();
    let admin_db = cloacina::Database::new(TEST_DB_URL, "cloacina", 1);
    let tenant = cleanup.tenant(&unique("bind"));
    DatabaseAdmin::new(admin_db.clone())
        .create_tenant(TenantConfig {
            schema_name: tenant.clone(),
            username: tenant.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");
    let kek = [7u8; 32];
    let org = tenant_org_id(&tenant);
    let pool = || {
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 1, Some(&tenant))
            .expect("tenant pool")
    };
    let one = pool();
    let two = pool();
    let store_one = SecretStore::new(cloacina::dal::DAL::new(one.clone()));
    let store_two = SecretStore::new(cloacina::dal::DAL::new(two.clone()));
    // Each session reads the tenant's tables before the first round.
    for store in [&store_one, &store_two] {
        assert_eq!(
            store.bind_stored_rows(org, &kek).await.expect("first look"),
            BindOutcome::NoDataKey
        );
    }

    let mut failures = Vec::new();
    for round in 0..ROUNDS {
        write_old_form_rows(&tenant, &org.0.to_string(), &kek);
        let (first, second) = tokio::join!(
            store_one.bind_stored_rows(org, &kek),
            store_two.bind_stored_rows(org, &kek)
        );
        let outcome = |result: Result<BindOutcome, SecretError>| match result {
            Ok(BindOutcome::Rewritten {
                secrets: 1,
                skipped,
            }) if skipped.is_empty() => "rewritten".to_string(),
            Ok(BindOutcome::AlreadyBound) => "bound".to_string(),
            Ok(other) => format!("{other:?}"),
            Err(e) => e.to_string(),
        };
        let mut outcomes = [outcome(first), outcome(second)];
        outcomes.sort();
        if outcomes != ["bound", "rewritten"] {
            failures.push(format!("round {round}: {outcomes:?}"));
        }
    }
    one.close();
    two.close();
    let _ = DatabaseAdmin::new(admin_db.clone())
        .remove_tenant(&tenant, &tenant)
        .await;
    admin_db.close();

    report("secret binding", &failures);
    assert!(failures.is_empty(), "{failures:#?}");
}
