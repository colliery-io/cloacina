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

//! The clean-up of the tenants and roles a test makes (CLOACINA-T-1193).
//!
//! Postgres roles belong to the cluster, not to one database: a scratch
//! database that is dropped leaves them. A test that makes a tenant, a build
//! role or a server role holds a [`Cleanup`] and names each one in it. When
//! the guard goes out of scope, at the end of the test or when it panics,
//! it drops each schema it was given and each role: the tenant's user, its
//! `$build` and `$server` roles, and each role it was given by name.
//!
//! Hold the guard before the first thing the test makes, so it is dropped
//! after every connection of the test.

use diesel::connection::SimpleConnection;
use diesel::pg::PgConnection;
use diesel::prelude::*;

use cloacina::database::{build_role_name, server_role_name};

/// The roles of the dev database that a test never drops.
const KEPT: &[&str] = &["cloacina", "public", "public$build", "public$server"];

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

/// Drops, when it goes out of scope, the tenants and roles a test made.
#[derive(Default)]
pub(crate) struct Cleanup {
    schemas: std::sync::Mutex<Vec<String>>,
    roles: std::sync::Mutex<Vec<String>>,
}

impl Cleanup {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A tenant: its schema, its user (same name) and its `$build` and
    /// `$server` roles. Returns the name.
    pub(crate) fn tenant(&self, name: &str) -> String {
        assert!(
            !KEPT.contains(&name),
            "a test does not drop the tenant {name}"
        );
        self.schemas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name.to_string());
        let mut roles = self.roles.lock().unwrap_or_else(|e| e.into_inner());
        roles.push(name.to_string());
        roles.push(build_role_name(name));
        roles.push(server_role_name(name));
        name.to_string()
    }

    /// One role by name.
    pub(crate) fn role(&self, name: &str) {
        assert!(
            !KEPT.contains(&name),
            "a test does not drop the role {name}"
        );
        self.roles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name.to_string());
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let schemas = std::mem::take(self.schemas.get_mut().unwrap_or_else(|e| e.into_inner()));
        let roles = std::mem::take(self.roles.get_mut().unwrap_or_else(|e| e.into_inner()));
        if schemas.is_empty() && roles.is_empty() {
            return;
        }
        let mut conn = match PgConnection::establish(super::TEST_DB_URL) {
            Ok(conn) => conn,
            Err(e) => {
                eprintln!("clean-up: no connection, roles {roles:?} stay: {e}");
                return;
            }
        };
        // A lock held by a connection of the test ends the wait with an
        // error, not a hang.
        let _ = conn.batch_execute("SET lock_timeout = '10s'");
        for schema in &schemas {
            if let Err(e) =
                conn.batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
            {
                eprintln!("clean-up: schema {schema} stays: {e}");
            }
        }
        for role in &roles {
            let present =
                diesel::sql_query("SELECT COUNT(*) AS n FROM pg_roles WHERE rolname = $1")
                    .bind::<diesel::sql_types::Text, _>(role)
                    .get_result::<Count>(&mut conn)
                    .map(|c| c.n > 0)
                    .unwrap_or(true);
            if !present {
                continue;
            }
            // The grants of the role in this database go first; Postgres
            // refuses to drop a role that still has some.
            let sql = format!("DROP OWNED BY \"{role}\"; DROP ROLE IF EXISTS \"{role}\"");
            if let Err(e) = conn.batch_execute(&sql) {
                eprintln!("clean-up: role {role} stays: {e}");
            }
        }
    }
}

/// A test that fails after it made a tenant still drops its schema and its
/// roles (CLOACINA-T-1300).
#[test]
#[serial_test::serial]
fn a_failing_test_still_drops_its_roles() {
    let name = format!(
        "t1300_fails_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let made = name.clone();
    let outcome = std::panic::catch_unwind(move || {
        let cleanup = Cleanup::new();
        cleanup.tenant(&made);
        PgConnection::establish(super::TEST_DB_URL)
            .expect("connect")
            .batch_execute(&format!(
                "CREATE SCHEMA \"{made}\"; CREATE ROLE \"{made}\" NOLOGIN; \
                 CREATE ROLE \"{}\" NOLOGIN; GRANT USAGE ON SCHEMA \"{made}\" TO \"{}\"",
                server_role_name(&made),
                server_role_name(&made)
            ))
            .expect("make the schema and roles");
        panic!("the test fails after it made {made}");
    });
    assert!(outcome.is_err(), "the test body fails");

    let mut conn = PgConnection::establish(super::TEST_DB_URL).expect("connect");
    let left = diesel::sql_query(
        "SELECT COUNT(*) AS n FROM pg_roles WHERE rolname = ANY($1) \
         UNION ALL SELECT COUNT(*) AS n FROM pg_namespace WHERE nspname = $2",
    )
    .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(vec![
        name.clone(),
        server_role_name(&name),
        build_role_name(&name),
    ])
    .bind::<diesel::sql_types::Text, _>(&name)
    .load::<Count>(&mut conn)
    .expect("count");
    assert_eq!(
        left.iter().map(|c| c.n).collect::<Vec<_>>(),
        vec![0, 0],
        "roles, then the schema, of {name}"
    );
}
