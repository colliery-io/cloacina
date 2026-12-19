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

//! The provider manifest that the macros of a fixture emit (CLOACINA-T-1453).
//!
//! A test program uses it with `mod common { pub mod macro_manifest; }`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The provider manifest JSON that the `emit_manifest` binary of the fixture
/// at `fixture` prints.
///
/// The first call runs `cargo run --bin emit_manifest` in `fixture`, with the
/// target folder of the fixture. The test program keeps the output for each
/// later call. A test program uses one fixture: a call with a different
/// fixture panics.
pub fn macro_manifest_json(fixture: &Path) -> &'static str {
    static JSON: OnceLock<(PathBuf, String)> = OnceLock::new();
    let (first, json) = JSON.get_or_init(|| (fixture.to_path_buf(), emit_manifest(fixture)));
    assert_eq!(first, fixture, "a test program uses one fixture");
    json
}

/// Runs `emit_manifest` in `fixture` and returns what it prints.
fn emit_manifest(fixture: &Path) -> String {
    let out = Command::new("cargo")
        .args(["run", "--quiet", "--bin", "emit_manifest"])
        .current_dir(fixture)
        .env("CARGO_TARGET_DIR", fixture.join("target"))
        .output()
        .expect("spawn cargo run --bin emit_manifest");
    assert!(
        out.status.success(),
        "emit_manifest failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("emit_manifest stdout is UTF-8")
}
