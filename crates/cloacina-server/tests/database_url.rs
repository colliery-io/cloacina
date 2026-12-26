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

//! The server refuses a database URL that is not PostgreSQL at once
//! (CLOACINA-T-1629). The test starts the binary as an operator does, with a
//! SQLite URL and the default wait for the database (60 s).

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SERVER_BIN: &str = env!("CARGO_BIN_EXE_cloacina-server");

#[test]
fn a_sqlite_url_stops_the_start_at_once_and_names_postgresql() {
    let home = tempfile::tempdir().expect("make a home");
    let url = format!("sqlite://{}", home.path().join("cloacina.db").display());
    let mut child = Command::new(SERVER_BIN)
        .args(["--database-url", &url, "--bind", "127.0.0.1:0", "--home"])
        .arg(home.path())
        .env_remove("DATABASE_URL")
        .env_remove("CLOACINA_DATABASE_WAIT_TIMEOUT_S")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn cloacina-server");

    // The refusal takes well under a second. The limit is wide because the
    // first launch of a new binary can take some seconds on macOS; it stays
    // far below the wait for the database.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut exited = false;
    while !exited && Instant::now() < deadline {
        exited = child.try_wait().expect("poll the server").is_some();
        if !exited {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = child.kill();
    let output = child.wait_with_output().expect("failed to wait for child");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(exited, "the server still ran after 20 s; stderr:\n{stderr}");
    assert!(!output.status.success(), "the server exited with 0");
    assert!(
        stderr.contains("needs a PostgreSQL database"),
        "the message does not name PostgreSQL; stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("Waiting for the database"),
        "the server tried the database; stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("cloacina.db"),
        "the message holds the URL; stderr:\n{stderr}"
    );
}
