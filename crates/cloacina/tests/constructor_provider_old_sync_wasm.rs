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

//! CLOACINA-T-1306 — an old synchronous WASM provider loads and runs on this
//! host, and the host keeps the instance rule (COLLIERY-I-0700, D10).
//!
//! The fixture `old-sync-provider-fixture` is built with the RELEASED
//! cloacina 0.12.0 macros and contract (crates.io, fidius 0.5.10): its task
//! and trigger members declare interface version 1 and export sync `execute`
//! and `poll`. The host calls them with `call_method_async`, which runs a
//! sync WASI 0.2 export through wasmtime's async call.
//!
//! Each member counts its calls in a static of the WASM instance:
//!   * two runs of the task both count 1: each run gets a new instance;
//!   * two polls of the trigger count 1 then 2: the trigger keeps one.
//!
//! Feature-gated (`constructors-wasm`). The fixture build needs the
//! `wasm32-wasip2` target and the 0.12.0 crates from crates.io.
#![cfg(feature = "constructors-wasm")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use cloacina::Context;
use cloacina::registry::loader::constructor_loader::{TriggerBinding, load_trigger_constructor};
use cloacina::registry::loader::grants::ResolvedGrants;
use cloacina::registry::loader::load_task_constructor;
use cloacina::trigger::TriggerResult;
use cloacina_constructor_contract::ProviderManifest;
use serde::Serialize;

const PACKAGE: &str = "old-sync-provider";

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/constructor-contract/old-sync-provider-fixture")
}

/// Build the old provider to a wasm component once; return its bytes.
fn component() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let fixture = fixture_dir();
        let status = Command::new("cargo")
            .args(["build", "--lib", "--target", "wasm32-wasip2", "--release"])
            .current_dir(&fixture)
            .env("CARGO_TARGET_DIR", fixture.join("target"))
            .status()
            .expect("spawn cargo build --target wasm32-wasip2");
        assert!(
            status.success(),
            "old-sync-provider-fixture wasm build failed"
        );
        std::fs::read(fixture.join("target/wasm32-wasip2/release/old_sync_provider_fixture.wasm"))
            .expect("read built wasm component")
    })
}

/// The provider manifest, from the fixture's `emit_manifest` bin.
fn manifest_json() -> &'static str {
    static JSON: OnceLock<String> = OnceLock::new();
    JSON.get_or_init(|| {
        let out = Command::new("cargo")
            .args(["run", "--quiet", "--bin", "emit_manifest"])
            .current_dir(fixture_dir())
            .env("CARGO_TARGET_DIR", fixture_dir().join("target"))
            .output()
            .expect("spawn cargo run --bin emit_manifest");
        assert!(
            out.status.success(),
            "emit_manifest failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("emit_manifest stdout is UTF-8")
    })
}

fn stage(root: &Path) {
    let dir = root.join(PACKAGE);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("old_sync_provider_fixture.wasm"), component()).unwrap();
    std::fs::write(
        dir.join("package.toml"),
        format!(
            "[package]\nname = \"{PACKAGE}\"\nversion = \"0.1.0\"\n\
             interface = \"task-constructor\"\ninterface_version = 1\nruntime = \"wasm\"\n\n\
             [metadata]\ncategory = \"constructor\"\n\n\
             [wasm]\ncomponent = \"old_sync_provider_fixture.wasm\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("provider.json"), manifest_json()).unwrap();
}

#[derive(Serialize)]
struct PrefixConfig {
    prefix: String,
}

#[derive(Serialize)]
struct LabelConfig {
    label: String,
}

#[test]
fn the_old_provider_declares_interface_version_1() {
    let provider = ProviderManifest::from_json(manifest_json()).expect("manifest parses");
    for name in ["count_runs", "count_polls"] {
        assert_eq!(
            provider.constructor(name).unwrap().interface_version,
            1,
            "{name}"
        );
    }
}

/// An old sync task member loads and runs, and each run gets a new instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_sync_task_member_runs_and_each_run_gets_a_new_instance() {
    let tmp = tempfile::tempdir().unwrap();
    stage(tmp.path());
    let task = load_task_constructor(
        tmp.path(),
        PACKAGE,
        "count_runs",
        &PrefixConfig {
            prefix: "old-".into(),
        },
        &ResolvedGrants::deny_all(),
    )
    .expect("load the old task member");

    for _ in 0..2 {
        let mut ctx = Context::new();
        ctx.insert("name", serde_json::json!("world")).unwrap();
        let out = task.execute(ctx).await.expect("old task execute");
        assert_eq!(out.get("result"), Some(&serde_json::json!("old-world")));
        assert_eq!(
            out.get("run"),
            Some(&serde_json::json!(1)),
            "a new instance for each run"
        );
    }
}

/// An old sync trigger member loads and fires, and keeps one instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_sync_trigger_member_fires_and_keeps_one_instance() {
    let tmp = tempfile::tempdir().unwrap();
    stage(tmp.path());
    let trigger = load_trigger_constructor(
        tmp.path(),
        PACKAGE,
        "count_polls",
        &LabelConfig {
            label: "old".into(),
        },
        TriggerBinding::default(),
        &ResolvedGrants::deny_all(),
    )
    .expect("load the old trigger member");

    for expected in [1, 2] {
        match trigger.poll().await.expect("old trigger poll") {
            TriggerResult::Fire(Some(ctx)) => {
                assert_eq!(ctx.get("label"), Some(&serde_json::json!("old")));
                assert_eq!(
                    ctx.get("poll"),
                    Some(&serde_json::json!(expected)),
                    "one instance for the trigger"
                );
            }
            other => panic!("expected a fire with a context, got {other:?}"),
        }
    }
}
