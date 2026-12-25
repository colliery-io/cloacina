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

//! CLOACINA-T-1558: `cloacinactl daemon start` from start to shutdown.
//!
//! The test runs the daemon process. It checks the steps of the start, a
//! configuration reload on SIGHUP (one that applies and one that does not
//! parse), and the shutdown on SIGTERM.

#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CTL_BIN: &str = env!("CARGO_BIN_EXE_cloacinactl");

/// The stderr of the daemon, read on a thread as the daemon writes it.
struct DaemonLog(Arc<Mutex<String>>);

impl DaemonLog {
    fn capture(child: &mut Child) -> Self {
        let text = Arc::new(Mutex::new(String::new()));
        let sink = text.clone();
        let stderr = child.stderr.take().expect("stderr is piped");
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut text = sink.lock().unwrap();
                text.push_str(&line);
                text.push('\n');
            }
        });
        Self(text)
    }

    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }

    fn wait_for(&self, needle: &str, timeout: Duration) {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.text().contains(needle) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "the daemon did not log {needle:?} in {timeout:?}; stderr:\n{}",
            self.text()
        );
    }
}

fn signal(child: &Child, name: &str) {
    let status = Command::new("kill")
        .arg(format!("-{name}"))
        .arg(child.id().to_string())
        .status()
        .expect("failed to run kill");
    assert!(status.success(), "kill -{name} failed");
}

fn wait_exit(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    panic!("the daemon did not stop in {timeout:?}");
}

fn ctl(home: &Path, fake_home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(CTL_BIN)
        .arg("--home")
        .arg(home)
        .args(args)
        .env("HOME", fake_home)
        .env_remove("RUST_LOG")
        .output()
        .expect("failed to run cloacinactl")
}

#[test]
fn the_daemon_starts_reloads_on_sighup_and_stops_on_sigterm() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    // A database file with the name of the daemons before CLOACINA-T-0912.
    let legacy = home.join("cloacina.db?mode=rwc&_journal_mode=WAL");
    std::fs::write(&legacy, b"").unwrap();

    let mut child = Command::new(CTL_BIN)
        .arg("daemon")
        .arg("start")
        .arg("--home")
        .arg(&home)
        .args(["--poll-interval", "200"])
        .env("HOME", tmp.path())
        .env_remove("RUST_LOG")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start the daemon");
    let log = DaemonLog::capture(&mut child);

    log.wait_for("Daemon is running.", Duration::from_secs(120));
    log.wait_for("Press Ctrl+C to shut down.", Duration::from_secs(10));
    let text = log.text();
    assert!(text.contains("migrated legacy database file"), "{text}");
    assert!(text.contains("Initial reconciliation:"), "{text}");
    assert!(home.join("cloacina.db").is_file());
    assert!(!legacy.exists());
    assert!(home.join("packages").is_dir());

    // The health socket answers.
    log.wait_for("Health socket listening", Duration::from_secs(10));
    let health = ctl(&home, tmp.path(), &["daemon", "health"]);
    assert!(
        health.status.success(),
        "daemon health failed; stderr:\n{}",
        String::from_utf8_lossy(&health.stderr)
    );

    // A reload adds the watch directory of config.toml.
    let extra = tmp.path().join("extra");
    std::fs::create_dir_all(&extra).unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!(
            "[watch]\ndirectories = [{:?}]\n",
            extra.display().to_string()
        ),
    )
    .unwrap();
    signal(&child, "HUP");
    log.wait_for("Configuration reload complete.", Duration::from_secs(30));
    let text = log.text();
    assert!(
        text.contains(&format!("Added watch directory: {}", extra.display())),
        "{text}"
    );

    // A config.toml that does not parse is not applied; the daemon runs on.
    std::fs::write(home.join("config.toml"), "[watch\n").unwrap();
    signal(&child, "HUP");
    log.wait_for("Configuration not reloaded", Duration::from_secs(30));
    assert!(child.try_wait().unwrap().is_none(), "the daemon stopped");

    signal(&child, "TERM");
    let status = wait_exit(&mut child, Duration::from_secs(60));
    log.wait_for("Daemon shutdown complete.", Duration::from_secs(10));
    assert!(
        status.success(),
        "exit status {status}; stderr:\n{}",
        log.text()
    );
    let text = log.text();
    assert!(text.contains("Received SIGTERM"), "{text}");
    let logs: Vec<_> = std::fs::read_dir(home.join("logs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        logs.iter().any(|name| name.starts_with("cloacina")),
        "{logs:?}"
    );
}
