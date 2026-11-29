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

//! CLOACINA-T-1155: `cloacina-server` takes its home from `CLOACINA_HOME`
//! when `--home` is not given, and `--home` wins over the variable.
//!
//! The server makes `<home>/logs` before it reaches the database, so a
//! server with no database to reach shows which home it took.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SERVER_BIN: &str = env!("CARGO_BIN_EXE_cloacina-server");

fn spawn_server(env_home: &Path, flag_home: Option<&Path>) -> Child {
    let mut cmd = Command::new(SERVER_BIN);
    cmd.args([
        "--database-url",
        "postgres://nobody:nobody@127.0.0.1:1/nonexistent",
        "--bind",
        "127.0.0.1:0",
        "--database-wait-timeout-s",
        "0",
    ]);
    if let Some(home) = flag_home {
        cmd.arg("--home").arg(home);
    }
    // A stand-in `HOME` beside the homes, so no run writes to the real one.
    let fake_home = env_home.parent().expect("the home has a parent");
    cmd.env("CLOACINA_HOME", env_home)
        .env("HOME", fake_home)
        .env("USERPROFILE", fake_home)
        .env_remove("DATABASE_URL")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn cloacina-server")
}

/// Waits until `dir` exists, or the server exits, or 30 seconds pass.
fn wait_for_dir(child: &mut Child, dir: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if dir.is_dir() {
            return true;
        }
        if let Ok(Some(_)) = child.try_wait() {
            return dir.is_dir();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    dir.is_dir()
}

#[test]
fn server_home_comes_from_cloacina_home() {
    let tmp = tempfile::tempdir().unwrap();
    let env_home = tmp.path().join("from-env");

    let mut child = spawn_server(&env_home, None);
    let made = wait_for_dir(&mut child, &env_home.join("logs"));
    let _ = child.kill();
    let _ = child.wait();

    assert!(made, "the server did not make its logs under CLOACINA_HOME");
}

#[test]
fn server_home_flag_wins_over_cloacina_home() {
    let tmp = tempfile::tempdir().unwrap();
    let env_home = tmp.path().join("from-env");
    let flag_home = tmp.path().join("from-flag");

    let mut child = spawn_server(&env_home, Some(&flag_home));
    let made = wait_for_dir(&mut child, &flag_home.join("logs"));
    let _ = child.kill();
    let _ = child.wait();

    assert!(made, "the server did not make its logs under --home");
    assert!(
        !env_home.exists(),
        "the server used CLOACINA_HOME though --home was given"
    );
}
