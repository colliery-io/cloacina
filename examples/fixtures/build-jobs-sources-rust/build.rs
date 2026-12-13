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

//! CLOACINA-T-1487: this build script is the tenant code of the build step.
//! It fails the build when it can see a package source credential: an
//! environment variable, a mount of the sources Secret or of the fetch
//! step's private folder, or a file of git or cargo that holds a token. The
//! lane's tokens start with `TOKEN_MARKER`, so a copy of one is found
//! anywhere. A failure names what it found, never a value.

use std::path::{Path, PathBuf};

const TOKEN_MARKER: &str = "cloacina-e2e-secret-";
/// The folders of the fetch step (crates/cloacina-server/src/actuator/compiler.rs).
const FETCH_ONLY_DIRS: [&str; 2] = [
    "/var/cloacina/package-sources",
    "/var/cloacina/fetch-private",
];
/// Files this size or larger are not read.
const MAX_READ: u64 = 1 << 20;

fn holds_marker(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() < MAX_READ => std::fs::read(path)
            .map(|bytes| {
                bytes
                    .windows(TOKEN_MARKER.len())
                    .any(|w| w == TOKEN_MARKER.as_bytes())
            })
            .unwrap_or(false),
        _ => false,
    }
}

/// Each file under `dir` that holds the marker.
fn walk(dir: &Path, found: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => walk(&path, found),
            Ok(t) if t.is_file() && holds_marker(&path) => {
                found.push(format!("file {} holds a token", path.display()))
            }
            _ => {}
        }
    }
}

fn main() {
    let mut found = Vec::new();
    for (name, value) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if value.to_string_lossy().contains(TOKEN_MARKER) {
            found.push(format!("env {name} holds a token"));
        }
        let fetch_only = name.ends_with("_TOKEN")
            || name.contains("CREDENTIAL")
            || name == "GIT_CONFIG_GLOBAL"
            || name == "GIT_ASKPASS"
            || name == "SSH_AUTH_SOCK";
        if fetch_only {
            found.push(format!("env {name} is set"));
        }
    }
    for dir in FETCH_ONLY_DIRS {
        if Path::new(dir).exists() {
            found.push(format!("{dir} is mounted"));
        }
    }
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        files.push(home.join(".git-credentials"));
        files.push(home.join(".gitconfig"));
        walk(&home.join("fetch"), &mut found);
    }
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME").map(PathBuf::from) {
        files.push(cargo_home.join("credentials.toml"));
        files.push(cargo_home.join("credentials"));
        files.push(cargo_home.join("config.toml"));
        // The checkouts of the git dependency: a URL with a login would be here.
        walk(&cargo_home.join("git"), &mut found);
    }
    for file in files {
        if holds_marker(&file) {
            found.push(format!("file {} holds a token", file.display()));
        }
    }
    if !found.is_empty() {
        found.sort();
        found.dedup();
        panic!(
            "CLOACINA-T-1487: the build step can read a package source credential: {}",
            found.join("; ")
        );
    }
    cloacina_build::configure();
}
