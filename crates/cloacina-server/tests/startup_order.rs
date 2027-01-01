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

//! The order of the start phases and of the graceful shutdown of the server
//! (CLOACINA-T-1436). The test starts the binary against a database of its own
//! in the Postgres of the server tests, waits until it serves `/health`, sends SIGTERM, and reads
//! the log lines of each phase from stderr in order.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const SERVER_BIN: &str = env!("CARGO_BIN_EXE_cloacina-server");

/// The database of the server tests. `CLOACINA_SERVER_TEST_DATABASE_URL` at
/// build time points the test at a different database.
const TEST_DB_URL: &str = match option_env!("CLOACINA_SERVER_TEST_DATABASE_URL") {
    Some(url) => url,
    None => "postgres://cloacina:cloacina@localhost:15432/cloacina",
};

/// A new, empty database, and the roles that a server makes for it. The drop
/// removes them. The database of the server tests has the tenants of other
/// tests, and a start applies the migrations of each tenant.
struct OwnDatabase {
    name: String,
}

impl OwnDatabase {
    fn new() -> Self {
        let name = format!("t1436_{}", uuid::Uuid::new_v4().simple());
        sql(&format!("CREATE DATABASE {name}"));
        Self { name }
    }

    fn url(&self) -> String {
        let (server, _) = TEST_DB_URL
            .rsplit_once('/')
            .expect("the URL names a database");
        format!("{server}/{}", self.name)
    }
}

impl Drop for OwnDatabase {
    fn drop(&mut self) {
        let name = &self.name;
        sql(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        for role in ["build", "server"] {
            sql(&format!("DROP ROLE IF EXISTS \"public${role}${name}\""));
        }
    }
}

/// Runs one statement on the database of the server tests.
fn sql(statement: &str) {
    use diesel::connection::SimpleConnection;
    use diesel::{Connection, PgConnection};
    PgConnection::establish(TEST_DB_URL)
        .expect("connect to the test database")
        .batch_execute(statement)
        .expect(statement);
}

/// The log lines of a start, in the order the phases write them.
const START_LINES: &[&str] = &[
    "Starting API server",
    "Default executor configured",
    "reactive graphs run on agents, in the graph runner",
    "Connected to Postgres, migrations applied",
    "reactor ownership session established",
    "fleet actuator initialized",
    "Fleet executor registered on dispatcher under key 'fleet'",
    "API server is running on http://",
];

/// The log lines of a graceful shutdown, in order.
const SHUTDOWN_LINES: &[&str] = &[
    "Received SIGTERM",
    "Shutting down graph scheduler...",
    "Computation graph scheduler shutdown complete",
    "Shutting down workflow runner...",
    "Shutting down tenant runner cache...",
    "API server shutdown complete",
];

/// The port in the start line of the server, `... running on
/// http://127.0.0.1:<port>`.
fn port_of(start_line: &str) -> u16 {
    let (_, address) = start_line
        .rsplit_once("http://")
        .expect("the start line has the address");
    let (_, port) = address
        .trim()
        .rsplit_once(':')
        .expect("the address has a port");
    port.parse().expect("the port is a number")
}

/// The status line of `GET <path>` on `port`.
fn get_status_line(port: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to the server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set a read timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .expect("send the request");
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response.lines().next().unwrap_or_default().to_string()
}

/// Checks that each line of `expected` is in `log`, in that order.
fn assert_in_order(log: &[String], expected: &[&str]) {
    let mut at = 0;
    for want in expected {
        match log[at..].iter().position(|line| line.contains(want)) {
            Some(found) => at += found + 1,
            None => panic!(
                "log line {want:?} is missing or out of order; stderr:\n{}",
                log.join("\n")
            ),
        }
    }
}

#[test]
fn start_phases_and_shutdown_run_in_order() {
    let home = tempfile::tempdir().expect("make a home");
    let database = OwnDatabase::new();
    // Port 0: the server binds a port that the system chooses and names it
    // in its start line (CLOACINA-T-1633). A port that the test finds and
    // releases first can go to another process before the server binds it.
    let mut child = Command::new(SERVER_BIN)
        .args(["--database-url", &database.url(), "--bind", "127.0.0.1:0"])
        .arg("--home")
        .arg(home.path())
        .env("RUST_LOG", "info")
        .env_remove("DATABASE_URL")
        .env_remove("CLOACINA_FLEET_ACTUATOR")
        .env_remove("CLOACINA_TENANTS_FILE")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn cloacina-server");

    // Read stderr on a thread, so that a full pipe never blocks the server.
    let stderr = child.stderr.take().expect("stderr is piped");
    let (lines_tx, lines_rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut log = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut port = None;
    while port.is_none() && Instant::now() < deadline {
        match lines_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if line.contains("API server is running on http://") {
                    port = Some(port_of(&line));
                }
                log.push(line);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(Some(status)) = child.try_wait() {
                    panic!(
                        "the server exited ({status}) before it served; stderr:\n{}",
                        log.join("\n")
                    );
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let Some(port) = port else {
        let exited = child.try_wait();
        let _ = child.kill();
        panic!(
            "the server did not start (exit: {exited:?}); stderr:\n{}",
            log.join("\n")
        );
    };

    let health = get_status_line(port, "/health");
    assert!(health.contains(" 200 "), "GET /health: {health}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM failed");

    let status = child.wait().expect("wait for the server");
    reader.join().expect("the stderr reader ends");
    log.extend(lines_rx.try_iter());
    assert!(
        status.success(),
        "the server exited with {status}; stderr:\n{}",
        log.join("\n")
    );

    assert_in_order(&log, START_LINES);
    let after_start = log
        .iter()
        .position(|line| line.contains("API server is running on http://"))
        .expect("the start line is in the log");
    assert_in_order(&log[after_start..], SHUTDOWN_LINES);
}
