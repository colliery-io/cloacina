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

//! A fresh database for each test. On Postgres, each test gets its own schema
//! of the database at [`TEST_DB_URL`], and [`TestDb::close`] drops it. On SQLite, each test gets a database file in a
//! temporary folder.

use cloacina::dal::DAL;
use cloacina::database::connection::Database;

/// The Postgres database of the tests: the dev Postgres, as for the server
/// tests. `CLOACINA_SERVER_TEST_DATABASE_URL` at compile time points the tests
/// at a different database.
#[cfg(feature = "postgres")]
const TEST_DB_URL: &str = match option_env!("CLOACINA_SERVER_TEST_DATABASE_URL") {
    Some(url) => url,
    None => "postgres://cloacina:cloacina@localhost:15432/cloacina",
};

/// A database with the migrations run, for one test.
pub struct TestDb {
    dal: DAL,
    #[cfg(feature = "postgres")]
    schema: Option<String>,
    #[cfg(feature = "sqlite")]
    _dir: Option<tempfile::TempDir>,
}

impl TestDb {
    /// The DAL of the database.
    pub fn dal(&self) -> DAL {
        self.dal.clone()
    }

    /// Drops the schema of a Postgres test database. A SQLite database goes
    /// with its folder.
    pub async fn close(self) {
        #[cfg(feature = "postgres")]
        if let Some(schema) = self.schema.clone() {
            let conn = self
                .dal
                .database
                .get_postgres_connection()
                .await
                .expect("a Postgres connection");
            conn.interact(move |conn| {
                use diesel::RunQueryDsl;
                diesel::sql_query(format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
                    .execute(conn)
            })
            .await
            .expect("interact")
            .expect("drop the test schema");
        }
    }
}

/// A new Postgres schema with the migrations run.
#[cfg(feature = "postgres")]
pub async fn postgres() -> TestDb {
    let schema = format!("sdal_test_{}", uuid::Uuid::new_v4().simple());
    let (server, name) = TEST_DB_URL
        .rsplit_once('/')
        .expect("the test URL names a database");
    let db = Database::new_with_schema(server, name, 5, Some(&schema));
    db.setup_schema(&schema)
        .await
        .expect("set up the test schema");
    TestDb {
        dal: DAL::new(db),
        schema: Some(schema),
        #[cfg(feature = "sqlite")]
        _dir: None,
    }
}

/// A new SQLite database file with the migrations run.
#[cfg(feature = "sqlite")]
pub async fn sqlite() -> TestDb {
    let dir = tempfile::TempDir::new().expect("a temporary folder");
    let url = format!("sqlite://{}", dir.path().join("test.db").display());
    let db = Database::new(&url, "", 1);
    let conn = db
        .get_sqlite_connection()
        .await
        .expect("a SQLite connection");
    conn.interact(|conn| cloacina::database::run_migrations_sqlite(conn).map(|_| ()))
        .await
        .expect("interact")
        .expect("run the SQLite migrations");
    TestDb {
        dal: DAL::new(db),
        #[cfg(feature = "postgres")]
        schema: None,
        _dir: Some(dir),
    }
}

/// A test database on each backend of the build.
pub async fn all() -> Vec<(&'static str, TestDb)> {
    let mut out = Vec::new();
    #[cfg(feature = "postgres")]
    out.push(("postgres", postgres().await));
    #[cfg(feature = "sqlite")]
    out.push(("sqlite", sqlite().await));
    out
}
