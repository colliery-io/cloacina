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

//! SQLite databases for the tests of the Cloacina crates.
//!
//! Each one is a file in the temporary folder, as a real SQLite deployment
//! has. Do not open `file:...?mode=memory&cache=shared` in a test. A second
//! writer of a table there fails at once with `SQLITE_LOCKED`, and
//! `busy_timeout` does not help (CLOACINA-T-1369).

use super::Database;

/// A new SQLite database with the migrations applied. Its file goes away
/// with the last clone of the `Database`.
pub async fn test_database() -> Database {
    let db = Database::new("sqlite://:memory:", "", 1);
    db.run_migrations().await.expect("run the migrations");
    db
}

/// The URL of a new SQLite file with no tables, for a test that opens one
/// database more than one time. The file goes away with the `TempDir`.
pub fn test_database_file() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("make a temporary folder");
    let url = dir.path().join("test.db").display().to_string();
    (dir, url)
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use diesel::prelude::*;
    use std::time::Duration;

    /// A writer waits for the writer before it, and does not fail at once.
    /// The path is the one that a pool of the product opens.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_writer_waits_for_the_first() {
        let db = test_database().await;
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let first = db.get_sqlite_connection().await.unwrap();
        let second = db.get_sqlite_connection().await.unwrap();
        let holder = tokio::spawn(async move {
            first
                .interact(move |conn| {
                    conn.immediate_transaction(|conn| {
                        diesel::sql_query("DELETE FROM contexts").execute(conn)?;
                        locked_tx.send(()).unwrap();
                        std::thread::sleep(Duration::from_millis(200));
                        QueryResult::Ok(())
                    })
                })
                .await
                .unwrap()
        });
        let written = second
            .interact(move |conn| {
                locked_rx.recv().unwrap();
                diesel::sql_query("DELETE FROM contexts").execute(conn)
            })
            .await
            .unwrap();
        assert_eq!(written, Ok(0));
        assert_eq!(holder.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn the_files_go_away_with_the_database() {
        let db = test_database().await;
        let conn = db.get_sqlite_connection().await.unwrap();
        let path = conn
            .interact(|conn| {
                diesel::select(diesel::dsl::sql::<diesel::sql_types::Text>(
                    "(SELECT file FROM pragma_database_list WHERE name = 'main')",
                ))
                .get_result::<String>(conn)
            })
            .await
            .unwrap()
            .unwrap();
        let files = ["", "-wal", "-shm"].map(|end| format!("{path}{end}"));
        let left = || files.iter().filter(|f| std::path::Path::new(f).exists());
        assert_eq!(left().count(), 3, "SQLite keeps three files: {files:?}");
        // The connection closes after the last clone drops, as a connection of
        // the pool does.
        drop(db);
        drop(conn);
        assert_eq!(left().collect::<Vec<_>>(), Vec::<&String>::new());
    }
}
