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

//! PostgreSQL checks of `Database::get_connection_with_schema`
//! (CLOACINA-T-1443): the `search_path` and the session role of each kind of
//! pool, the errors of a failed `SET`, and the strict check. Each test works
//! in a schema of its own and drops it.

#![cfg(feature = "postgres")]

use cloacina::database::Database;
use cloacina::database::connection::{is_strict_search_path, set_strict_search_path};
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use serial_test::serial;

use crate::fixtures::postgres_test_url;

#[derive(QueryableByName)]
struct PathRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    path: String,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    schema: Option<String>,
    #[diesel(sql_type = diesel::sql_types::Text)]
    user_name: String,
}

fn new_name(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn admin_sql(sql: &str) {
    let mut conn = PgConnection::establish(&postgres_test_url()).expect("connect");
    conn.batch_execute(sql).expect("admin sql");
}

/// The `search_path`, `current_schema()` and `current_user` of one checkout.
async fn checkout_state(db: &Database) -> PathRow {
    let conn = db
        .get_connection_with_schema()
        .await
        .expect("checkout must succeed");
    conn.interact(|conn| {
        diesel::sql_query(
            "SELECT current_setting('search_path') AS path, \
             current_schema() AS schema, current_user::text AS user_name",
        )
        .get_result::<PathRow>(conn)
    })
    .await
    .expect("interact")
    .expect("query")
}

/// The text of the error of one checkout that must fail.
async fn checkout_error(db: &Database) -> String {
    match db.get_connection_with_schema().await {
        Ok(_) => panic!("checkout must fail"),
        Err(e) => e.to_string(),
    }
}

/// A tenant pool sets `search_path` to the tenant schema, then `public`.
#[tokio::test]
#[serial]
async fn a_tenant_pool_sets_the_tenant_schema_first() {
    let schema = new_name("t1443_tenant");
    admin_sql(&format!("CREATE SCHEMA {schema};"));
    let db = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema));

    let state = checkout_state(&db).await;
    assert_eq!(state.path, format!("{schema}, public"));
    assert_eq!(state.schema.as_deref(), Some(schema.as_str()));

    db.close();
    admin_sql(&format!("DROP SCHEMA {schema} CASCADE;"));
}

/// A pool with a search path head sets `search_path` to the head, then
/// `public`. A head of `public` sets `public` only.
#[tokio::test]
#[serial]
async fn a_pool_with_a_search_path_head_sets_the_head_first() {
    let head = new_name("t1443_head");
    admin_sql(&format!("CREATE SCHEMA {head};"));
    let db = Database::new(&postgres_test_url(), "cloacina", 2)
        .with_search_path_head(&head)
        .expect("head");
    let state = checkout_state(&db).await;
    assert_eq!(state.path, format!("{head}, public"));
    assert_eq!(state.schema.as_deref(), Some(head.as_str()));
    db.close();

    let public = Database::new(&postgres_test_url(), "cloacina", 2)
        .with_search_path_head("public")
        .expect("head");
    let state = checkout_state(&public).await;
    assert_eq!(state.path, "public");
    public.close();

    admin_sql(&format!("DROP SCHEMA {head} CASCADE;"));
}

/// A pool with no tenant schema and no head runs no `SET`: the checkout
/// keeps the default `search_path` of the server.
#[tokio::test]
#[serial]
async fn a_plain_pool_keeps_the_default_search_path() {
    let db = Database::new(&postgres_test_url(), "cloacina", 2);
    let state = checkout_state(&db).await;
    assert_eq!(state.path, "\"$user\", public");
    db.close();
}

/// A session role that does not exist: the `SET` fails, and the checkout
/// returns an error that names the tenant schema or the head.
#[tokio::test]
#[serial]
async fn a_failed_set_role_returns_an_error_that_names_the_schema() {
    let schema = new_name("t1443_norole");
    admin_sql(&format!("CREATE SCHEMA {schema};"));
    let missing_role = new_name("t1443_missing");

    let tenant = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema))
        .with_session_role(&missing_role)
        .expect("role");
    let err = checkout_error(&tenant).await;
    assert!(
        err.contains(&format!("search_path setup failed for tenant '{schema}'")),
        "{err}"
    );
    assert!(err.contains(&missing_role), "{err}");
    tenant.close();

    let head = Database::new(&postgres_test_url(), "cloacina", 2)
        .with_search_path_head(&schema)
        .and_then(|db| db.with_session_role(&missing_role))
        .expect("head and role");
    let err = checkout_error(&head).await;
    assert!(
        err.contains(&format!("search_path setup failed for tenant '{schema}'")),
        "{err}"
    );
    assert!(err.contains(&missing_role), "{err}");
    head.close();

    admin_sql(&format!("DROP SCHEMA {schema} CASCADE;"));
}

/// A session role that exists: the checkout takes it, with or without the
/// strict check.
#[tokio::test]
#[serial]
async fn a_tenant_pool_takes_its_session_role() {
    let schema = new_name("t1443_role");
    let role = new_name("t1443_role");
    admin_sql(&format!(
        "CREATE SCHEMA {schema}; CREATE ROLE {role} NOLOGIN; \
         GRANT {role} TO CURRENT_USER; GRANT USAGE ON SCHEMA {schema} TO {role};"
    ));
    let db = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema))
        .with_session_role(&role)
        .expect("role");

    let state = checkout_state(&db).await;
    assert_eq!(state.user_name, role);
    assert_eq!(state.schema.as_deref(), Some(schema.as_str()));

    let head = Database::new(&postgres_test_url(), "cloacina", 2)
        .with_search_path_head(&schema)
        .and_then(|db| db.with_session_role(&role))
        .expect("head and role");
    let state = checkout_state(&head).await;
    assert_eq!(state.user_name, role);
    assert_eq!(state.path, format!("{schema}, public"));

    let prev = is_strict_search_path();
    set_strict_search_path(true);
    let strict = db.get_connection_with_schema().await.map(|_| ());
    let strict_head = head.get_connection_with_schema().await.map(|_| ());
    set_strict_search_path(prev);
    strict.expect("the strict check must pass");
    strict_head.expect("the strict check of the head pool must pass");

    db.close();
    head.close();
    admin_sql(&format!("DROP SCHEMA {schema} CASCADE; DROP ROLE {role};"));
}

/// The strict check: when the tenant schema does not exist,
/// `current_schema()` is the next schema of the path (`public`), and the
/// checkout fails. Without the strict check
/// the same checkout succeeds.
#[tokio::test]
#[serial]
async fn the_strict_check_rejects_a_tenant_schema_that_does_not_exist() {
    let schema = new_name("t1443_absent");
    let db = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema));

    let prev = is_strict_search_path();
    set_strict_search_path(false);
    let loose = db.get_connection_with_schema().await.map(|_| ());
    set_strict_search_path(true);
    let strict = db.get_connection_with_schema().await.map(|_| ());
    set_strict_search_path(prev);

    loose.expect("without the strict check the checkout succeeds");
    let err = match strict {
        Ok(()) => panic!("the strict check must fail"),
        Err(e) => e.to_string(),
    };
    assert!(
        err.contains(&format!(
            "search_path mismatch: expected '{schema}', got Some(\"public\")"
        )),
        "{err}"
    );
    db.close();
}

/// `tenant_schema_exists` (CLOACINA-T-1626): `false` for a tenant schema that
/// does not exist, also with the strict check on, and `true` on the same
/// pool after the schema is made. A pool with no tenant schema gives `None`.
#[tokio::test]
#[serial]
async fn a_tenant_pool_says_whether_its_schema_exists() {
    let schema = new_name("t1626_later");
    let db = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema));

    let prev = is_strict_search_path();
    set_strict_search_path(true);
    let absent = db.tenant_schema_exists().await;
    set_strict_search_path(prev);
    assert_eq!(absent, Ok(Some(false)));

    admin_sql(&format!("CREATE SCHEMA {schema}"));
    let present = db.tenant_schema_exists().await;
    admin_sql(&format!("DROP SCHEMA {schema}"));
    assert_eq!(present, Ok(Some(true)));
    db.close();

    let plain = Database::new_with_schema(&postgres_test_url(), "cloacina", 1, None);
    assert_eq!(plain.tenant_schema_exists().await, Ok(None));
    plain.close();
}

/// The strict check on a tenant schema that exists: the checkout succeeds.
#[tokio::test]
#[serial]
async fn the_strict_check_accepts_the_tenant_schema() {
    let schema = new_name("t1443_strict");
    admin_sql(&format!("CREATE SCHEMA {schema};"));
    let db = Database::new_with_schema(&postgres_test_url(), "cloacina", 2, Some(&schema));

    let prev = is_strict_search_path();
    set_strict_search_path(true);
    let strict = db.get_connection_with_schema().await.map(|_| ());
    set_strict_search_path(prev);
    strict.expect("the strict check must pass");

    db.close();
    admin_sql(&format!("DROP SCHEMA {schema} CASCADE;"));
}
