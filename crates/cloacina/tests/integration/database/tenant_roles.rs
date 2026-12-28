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

//! The roles of a tenant belong to the PostgreSQL server, not to one
//! database (CLOACINA-T-1663). A dropped database leaves them. These tests
//! make databases of their own.

#![cfg(feature = "postgres")]

use cloacina::database::{AdminError, Database, DatabaseAdmin, TenantConfig};
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use serial_test::serial;

use crate::fixtures::postgres_test_url;

fn new_name(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

/// A database of one test. It goes with its value.
struct OwnDatabase {
    name: String,
}

impl OwnDatabase {
    fn new() -> Self {
        let name = new_name("t1663_db");
        server_sql(&format!("CREATE DATABASE {name}"));
        Self { name }
    }

    fn admin(&self) -> DatabaseAdmin {
        let mut url = url::Url::parse(&postgres_test_url()).expect("the test URL parses");
        url.set_path(&self.name);
        DatabaseAdmin::new(Database::new(url.as_str(), "cloacina", 1))
    }
}

impl Drop for OwnDatabase {
    fn drop(&mut self) {
        server_sql(&format!("DROP DATABASE {} WITH (FORCE)", self.name));
    }
}

fn server_sql(sql: &str) {
    let mut conn = PgConnection::establish(&postgres_test_url()).expect("connect");
    conn.batch_execute(sql).expect("server sql");
}

fn config(tenant: &str) -> TenantConfig {
    TenantConfig {
        schema_name: tenant.to_string(),
        username: tenant.to_string(),
        password: String::new(),
    }
}

/// The outcome of a create, with no credentials in it.
async fn create(admin: &DatabaseAdmin, tenant: &str) -> Result<(), AdminError> {
    admin.create_tenant(config(tenant)).await.map(|_| ())
}

/// A tenant is made, its database is dropped, and the tenant is made again.
/// The first try says that the user is left and how to remove it. The removal
/// of the tenant drops the roles, and the second try makes the tenant.
#[tokio::test]
#[serial]
async fn a_tenant_of_a_dropped_database_is_made_again() {
    let tenant = new_name("t1663_again");
    let old = OwnDatabase::new();
    create(&old.admin(), &tenant)
        .await
        .expect("the first create");
    drop(old);

    let new = OwnDatabase::new();
    let admin = new.admin();
    let refused = create(&admin, &tenant).await;
    let removed = admin.remove_tenant(&tenant, &tenant).await;
    let made = create(&admin, &tenant).await;
    let exists = create(&admin, &tenant).await;
    let cleaned = admin.remove_tenant(&tenant, &tenant).await;

    let Err(AdminError::InvalidConfig { message }) = refused else {
        panic!("the create does not name the cause: {refused:?}");
    };
    assert!(message.contains("No database uses it"), "{message}");
    assert!(
        message.contains(&format!("remove the tenant '{tenant}' to drop its roles")),
        "{message}"
    );
    removed.expect("the removal drops the roles that were left");
    made.expect("the tenant is made again");
    assert!(
        matches!(&exists, Err(AdminError::TenantExists { name }) if *name == tenant),
        "{exists:?}"
    );
    cleaned.expect("clean up");
}

/// Two databases of one server. The user of a tenant of the first database is
/// refused in the second one, and a removal in the second one does not drop
/// it.
#[tokio::test]
#[serial]
async fn the_user_of_a_different_database_is_not_taken_over() {
    let tenant = new_name("t1663_used");
    let first = OwnDatabase::new();
    let second = OwnDatabase::new();
    create(&first.admin(), &tenant).await.expect("create");

    let refused = create(&second.admin(), &tenant).await;
    let removed = second.admin().remove_tenant(&tenant, &tenant).await;
    let still_there = create(&first.admin(), &tenant).await;
    let cleaned = first.admin().remove_tenant(&tenant, &tenant).await;

    let Err(AdminError::InvalidConfig { message }) = refused else {
        panic!("the create does not name the cause: {refused:?}");
    };
    assert!(
        message.contains("A database of the server uses it: choose a different name"),
        "{message}"
    );
    let removal = removed.expect_err("PostgreSQL refuses to drop a user that has rights");
    assert!(
        removal.to_string().contains("cannot be dropped"),
        "{removal}"
    );
    assert!(
        matches!(&still_there, Err(AdminError::TenantExists { .. })),
        "{still_there:?}"
    );
    cleaned.expect("clean up");
}
