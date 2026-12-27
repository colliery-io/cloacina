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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// The provider manifest JSON that the `emit_manifest` binary of the fixture
/// at `fixture` prints.
///
/// The first call for a fixture runs `cargo run --bin emit_manifest` in
/// `fixture`, with the target folder of the fixture. The test program keeps
/// the output for each later call.
pub fn macro_manifest_json(fixture: &Path) -> &'static str {
    static JSON: Mutex<Option<HashMap<PathBuf, &'static str>>> = Mutex::new(None);
    // A test that failed in `emit_manifest` left the map as it was.
    let mut json = JSON.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    json.get_or_insert_default()
        .entry(fixture.to_path_buf())
        .or_insert_with(|| emit_manifest(fixture).leak())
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
