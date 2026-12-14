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

//! CLOACINA-T-1455: the help text of each `cloacinactl` command is the same
//! as the snapshot in `tests/help/`.
//!
//! The test walks the command tree from the `Commands:` list of each help
//! text. For each command, it compares the `--help` and the `-h` output with
//! one snapshot file. Set `CLOACINACTL_UPDATE_HELP=1` to write the snapshots
//! again.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const CTL_BIN: &str = env!("CARGO_BIN_EXE_cloacinactl");

/// The hidden commands. A help text does not list them.
const HIDDEN: &[&[&str]] = &[&["emit-flags"]];

/// Runs `cloacinactl <path> <flag>` with a fixed, clean environment, and
/// gives stdout.
fn help(path: &[String], flag: &str) -> String {
    let out = Command::new(CTL_BIN)
        .env_clear()
        .env("HOME", "/nonexistent-home")
        .args(path)
        .arg(flag)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "`cloacinactl {} {flag}` failed: {}",
        path.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Gives the subcommand names of the `Commands:` list of a help text.
fn subcommands(text: &str) -> Vec<String> {
    text.lines()
        .skip_while(|l| *l != "Commands:")
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(str::to_string)
        .collect()
}

fn snapshot_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/help")
}

fn file_name(path: &[String]) -> String {
    let mut parts = vec!["cloacinactl".to_string()];
    parts.extend(path.iter().cloned());
    format!("{}.txt", parts.join("__"))
}

#[test]
fn help_text_matches_snapshots() {
    let update = std::env::var_os("CLOACINACTL_UPDATE_HELP").is_some();
    let dir = snapshot_dir();
    if update {
        std::fs::create_dir_all(&dir).unwrap();
    }

    let mut queue: Vec<Vec<String>> = vec![vec![]];
    queue.extend(
        HIDDEN
            .iter()
            .map(|p| p.iter().map(|s| s.to_string()).collect()),
    );
    let mut seen = BTreeSet::new();
    let mut failures = Vec::new();

    while let Some(path) = queue.pop() {
        let long = help(&path, "--help");
        let short = help(&path, "-h");
        for name in subcommands(&long) {
            let mut child = path.clone();
            child.push(name);
            queue.push(child);
        }

        let name = file_name(&path);
        let actual = format!("$ --help\n{long}\n$ -h\n{short}");
        let file = dir.join(&name);
        if update {
            std::fs::write(&file, &actual).unwrap();
        } else {
            match std::fs::read_to_string(&file) {
                Ok(expected) if expected == actual => {}
                Ok(_) => failures.push(format!("{name}: help text differs")),
                Err(_) => failures.push(format!("{name}: no snapshot")),
            }
        }
        seen.insert(name);
    }

    if !update {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if !seen.contains(&name) {
                failures.push(format!("{name}: snapshot of no command"));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "help snapshots differ ({} commands):\n{}",
        seen.len(),
        failures.join("\n")
    );
}
