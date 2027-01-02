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

//! The state of a reactor over a restart of its process, on each backend: the
//! batches of a batch accumulator (CLOACINA-T-1792), and the events of a
//! stream source (CLOACINA-T-1794), and a graph that binds late
//! (CLOACINA-T-1796).

use cloacina::dal::unified::DAL;
use cloacina::database::Database;

mod batches;
mod late_graph;
mod stream_kill;

/// The database of a test.
#[derive(Clone, Copy, PartialEq)]
enum Backend {
    #[cfg(feature = "sqlite")]
    Sqlite,
    #[cfg(feature = "postgres")]
    Postgres,
}

/// Where the processes of one test keep their state.
#[derive(Clone)]
struct Place {
    url: String,
    /// The PostgreSQL schema. `None` for SQLite.
    schema: Option<String>,
}

impl Place {
    async fn open(&self) -> DAL {
        let database = Database::new_with_schema(&self.url, "cloacina", 2, self.schema.as_deref());
        #[cfg(feature = "postgres")]
        if let Some(ref schema) = self.schema {
            database.setup_schema(schema).await.unwrap();
        }
        database.run_migrations().await.unwrap();
        DAL::new(database)
    }
}

/// The store of one test: a new SQLite file, or a new PostgreSQL schema. It
/// goes away with this value.
struct Store {
    place: Place,
    _dir: Option<tempfile::TempDir>,
}

impl Store {
    fn new(backend: Backend) -> Self {
        match backend {
            #[cfg(feature = "sqlite")]
            Backend::Sqlite => {
                let (dir, url) = cloacina::database::test_database_file();
                Self {
                    place: Place { url, schema: None },
                    _dir: Some(dir),
                }
            }
            #[cfg(feature = "postgres")]
            Backend::Postgres => Self {
                place: Place {
                    url: crate::fixtures::postgres_test_url(),
                    schema: Some(format!("t1794_{}", uuid::Uuid::new_v4().simple())),
                },
                _dir: None,
            },
        }
    }
}

#[cfg(feature = "postgres")]
impl Drop for Store {
    fn drop(&mut self) {
        use diesel::connection::SimpleConnection;
        use diesel::{Connection, PgConnection};
        let Some(ref schema) = self.place.schema else {
            return;
        };
        let dropped = PgConnection::establish(&self.place.url)
            .map_err(|e| e.to_string())
            .and_then(|mut conn| {
                conn.batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
                    .map_err(|e| e.to_string())
            });
        if let Err(e) = dropped {
            eprintln!("the schema {schema} stays: {e}");
        }
    }
}

/// Makes a test of each function for each backend of the build. The SQLite lane
/// takes the tests with `sqlite` in the name, and the PostgreSQL lane the
/// others.
macro_rules! on_each_backend {
    ($($test:ident),* $(,)?) => {
        #[cfg(feature = "sqlite")]
        mod sqlite {

            $(#[test] fn $test() { super::$test(super::Backend::Sqlite) })*
        }
        #[cfg(feature = "postgres")]
        mod postgres {
            $(#[test] fn $test() { super::$test(super::Backend::Postgres) })*
        }
    };
}
use on_each_backend;
