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

//! The clean-up of the tenants and roles that a test makes (CLOACINA-T-1193).
//!
//! Postgres roles belong to the cluster, not to one database. Thus a scratch
//! database that a test drops leaves them. A test that makes a tenant, a build
//! role or a server role holds a [`Cleanup`], and names each one in it. The
//! guard goes out of scope at the end of the test, or when the test panics.
//! Then it drops each schema and each role that the test gave it.
//!
//! The roles of a tenant are its user, its build role and its server role. The guard
//! also drops the build role and the server role with the names of 0.15.
//!
//! Hold the guard before the first thing that the test makes. Thus the guard
//! drops after each connection of the test.

use diesel::connection::SimpleConnection;
use diesel::pg::PgConnection;
use diesel::prelude::*;

use cloacina::database::{build_role_name, server_role_name};

/// The names that a test never drops: the user and the public tenant of the
/// test database.
const KEPT: &[&str] = &["cloacina", "public"];

/// The build role of a tenant in the test database.
pub(crate) fn build_role(tenant: &str) -> String {
    build_role_name(tenant, test_database_name())
}

/// The server role of a tenant in the test database.
pub(crate) fn server_role(tenant: &str) -> String {
    server_role_name(tenant, test_database_name())
}

/// The name of the test database, from its URL.
pub(crate) fn test_database_name() -> &'static str {
    let (_, name) = super::TEST_DB_URL
        .rsplit_once('/')
        .expect("a database in the url");
    name.split('?').next().unwrap_or(name)
}

/// Drops the roles that a server start made for `public` in the scratch
/// database `database`. Call it after the drop of the database.
pub(crate) fn drop_public_roles(conn: &mut PgConnection, database: &str) {
    for role in [
        build_role_name("public", database),
        server_role_name("public", database),
    ] {
        if let Err(e) = conn.batch_execute(&format!("DROP ROLE IF EXISTS \"{role}\"")) {
            eprintln!("clean-up: role {role} stays: {e}");
        }
    }
}

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

/// Drops the tenants and roles that a test made, when it goes out of scope.
#[derive(Default)]
pub(crate) struct Cleanup {
    schemas: std::sync::Mutex<Vec<String>>,
    roles: std::sync::Mutex<Vec<String>>,
}

impl Cleanup {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A tenant: its schema, its user (same name), its build role and its
    /// server role. Returns the name.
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
        roles.push(build_role(name));
        roles.push(server_role(name));
        // The names of 0.15, for a test that makes them (CLOACINA-T-1714).
        roles.push(format!("{name}$build"));
        roles.push(format!("{name}$server"));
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
                server_role(&made),
                server_role(&made)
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
        server_role(&name),
        build_role(&name),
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
