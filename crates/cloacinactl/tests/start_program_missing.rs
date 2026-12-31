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

//! CLOACINA-T-1691: `server start` and `compiler start` with no server and
//! no compiler on the `PATH` name the missing program, and leave the home as
//! it was.

use std::path::Path;
use std::process::Command;

fn start(home: &Path, noun: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_cloacinactl"))
        .arg("--home")
        .arg(home)
        .args([noun, "start", "--database-url"])
        .arg("postgres://user@192.0.2.10/none")
        .env("PATH", home.join("no-programs"))
        .env("HOME", home)
        .output()
        .expect("failed to run cloacinactl");
    assert!(!out.status.success(), "{noun} start had no program to run");
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn a_missing_program_is_named_and_leaves_no_pid_file() {
    for noun in ["server", "compiler"] {
        let home = tempfile::tempdir().unwrap();
        let error = start(home.path(), noun);
        assert!(
            error.contains(&format!("`cloacina-{noun}` is not on your PATH")),
            "{error}"
        );
        assert!(
            error.contains(&format!("cargo install cloacina-{noun}@")),
            "{error}"
        );
        assert!(!home.path().join(format!("{noun}.pid")).exists());
    }
}

#[test]
fn a_failed_start_keeps_the_pid_file_of_a_running_process() {
    for noun in ["server", "compiler"] {
        let home = tempfile::tempdir().unwrap();
        let pid_file = home.path().join(format!("{noun}.pid"));
        std::fs::write(&pid_file, "4242").unwrap();
        start(home.path(), noun);
        assert_eq!(std::fs::read_to_string(&pid_file).unwrap(), "4242");
    }
}
