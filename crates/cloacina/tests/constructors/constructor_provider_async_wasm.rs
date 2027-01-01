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

//! CLOACINA-T-1305 — a WASM provider with async members builds for
//! `wasm32-wasip3` and runs in the host (COLLIERY-I-0700, D1, D8).
//!
//! `async-provider-fixture` sets `[package.metadata.cloacina] wasm-target =
//! "wasm32-wasip3"`. The packaging step builds it as a WASI 0.3 component, and
//! the host (fidius `wasi-p3`) calls its task and trigger members as async
//! exports:
//!   * a task member that waits on the WASI 0.3 clock runs, and many of them
//!     wait at once on one host thread;
//!   * a time limit drops a waiting member;
//!   * a sync member in the same provider runs;
//!   * a trigger member that waits fires and keeps one instance;
//!   * the grants apply to the WASI 0.3 filesystem: a read inside the grant
//!     works, a read outside it fails.
//!
//! A provider with no `wasm-target` key (cloacina-provider-fs) still builds
//! for `wasm32-wasip2` and loads.
//!
//! Feature-gated (`constructors-wasm`). Needs the `wasm32-wasip2` and
//! `wasm32-wasip3` targets.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cloacina::Context;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, WasmTarget, package_constructor_provider,
};
use cloacina::registry::loader::constructor_loader::{TriggerBinding, load_trigger_constructor};
use cloacina::registry::loader::grants::{GrantSpec, ResolvedGrants, translate};
use cloacina::registry::loader::load_task_constructor;
use cloacina::trigger::TriggerResult;
use serde::Serialize;

const ASYNC_PROVIDER: &str = "async-provider-fixture";
const FS_PROVIDER: &str = "cloacina-provider-fs";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Package a provider crate with the packaging step of `cloacinactl
/// constructor package`, and unpack it into a fresh search path. Each
/// provider is packaged once per test binary.
fn packaged(crate_dir: PathBuf) -> (tempfile::TempDir, Option<WasmTarget>) {
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new(crate_dir);
    opts.output = Some(archive.clone());
    opts.release = false;
    let result = package_constructor_provider(&opts).expect("package the provider");
    let root = out.path().join("providers");
    cloacina_workflow_plugin::unpack_limit::unpack_package(&archive, &root)
        .expect("unpack the provider");
    (out, result.wasm_target)
}

fn async_provider() -> &'static (tempfile::TempDir, Option<WasmTarget>) {
    static P: OnceLock<(tempfile::TempDir, Option<WasmTarget>)> = OnceLock::new();
    P.get_or_init(|| {
        packaged(repo_root().join("examples/constructor-contract/async-provider-fixture"))
    })
}

fn async_root() -> PathBuf {
    async_provider().0.path().join("providers")
}

/// The `.wasm` component under a search path.
fn component_bytes(root: &Path) -> Vec<u8> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|x| x.to_str()) == Some("wasm") {
                return std::fs::read(path).unwrap();
            }
        }
    }
    panic!("no .wasm component under {}", root.display());
}

fn imports_wasi_03(component: &[u8]) -> bool {
    component.windows(6).any(|w| w == b"@0.3.0")
}

#[derive(Serialize)]
struct NoConfig {}

#[derive(Serialize)]
struct TickConfig {
    ms: u64,
}

#[derive(Serialize)]
struct PathConfig {
    path: String,
}

fn nap_context(ms: u64) -> Context<serde_json::Value> {
    let mut ctx = Context::new();
    ctx.insert("ms", serde_json::json!(ms)).unwrap();
    ctx
}

#[test]
fn the_async_provider_builds_for_wasip3_as_a_wasi_03_component() {
    assert_eq!(async_provider().1, Some(WasmTarget::Wasip3));
    let component = component_bytes(&async_root());
    assert!(
        imports_wasi_03(&component),
        "the component imports WASI 0.3 interfaces"
    );
}

/// An async task member that waits on the WASI 0.3 clock runs to its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_async_task_member_that_waits_runs() {
    let task = load_task_constructor(
        async_root(),
        ASYNC_PROVIDER,
        "nap",
        &NoConfig {},
        &ResolvedGrants::deny_all(),
    )
    .expect("load the nap member");

    let start = Instant::now();
    let out = task.execute(nap_context(200)).await.expect("nap runs");
    assert_eq!(out.get("slept_ms"), Some(&serde_json::json!(200)));
    assert!(
        start.elapsed() >= Duration::from_millis(200),
        "the member waited"
    );
}

/// Eight members that each wait 400 ms run at once on a 1-thread runtime:
/// a waiting WASI 0.3 member holds no host thread.
#[tokio::test(flavor = "current_thread")]
async fn waiting_members_hold_no_host_thread() {
    let task = load_task_constructor(
        async_root(),
        ASYNC_PROVIDER,
        "nap",
        &NoConfig {},
        &ResolvedGrants::deny_all(),
    )
    .expect("load the nap member");

    let start = Instant::now();
    let runs: Vec<_> = (0..8).map(|_| task.execute(nap_context(400))).collect();
    for out in futures::future::join_all(runs).await {
        assert_eq!(
            out.expect("nap runs").get("slept_ms"),
            Some(&serde_json::json!(400))
        );
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(8 * 400 / 2),
        "8 waits of 400 ms ran at once, took {elapsed:?}"
    );
}

/// A time limit drops a member that waits: the call ends at the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_member_is_dropped_at_the_time_limit() {
    let task = load_task_constructor(
        async_root(),
        ASYNC_PROVIDER,
        "nap",
        &NoConfig {},
        &ResolvedGrants::deny_all(),
    )
    .expect("load the nap member");

    let start = Instant::now();
    let limited = tokio::time::timeout(
        Duration::from_millis(150),
        task.execute(nap_context(10_000)),
    )
    .await;
    assert!(limited.is_err(), "the limit stops the member");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "ended at the limit"
    );

    // The member runs again after the cancel.
    let out = task.execute(nap_context(10)).await.expect("nap runs again");
    assert_eq!(out.get("slept_ms"), Some(&serde_json::json!(10)));
}

/// A sync (`fn`) member in a `wasm32-wasip3` provider runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_member_in_a_wasip3_provider_runs() {
    let task = load_task_constructor(
        async_root(),
        ASYNC_PROVIDER,
        "shout",
        &NoConfig {},
        &ResolvedGrants::deny_all(),
    )
    .expect("load the shout member");
    let mut ctx = Context::new();
    ctx.insert("name", serde_json::json!("robin")).unwrap();
    let out = task.execute(ctx).await.expect("shout runs");
    assert_eq!(out.get("result"), Some(&serde_json::json!("ROBIN")));
}

/// Copy the provider under `from` to `to`, and add a custom section with new
/// content to its component. The component does the same work, but no process
/// has compiled its bytes before.
fn copy_with_a_new_component(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            copy_with_a_new_component(&path, &target);
            continue;
        }
        let mut bytes = std::fs::read(&path).unwrap();
        if path.extension().and_then(|x| x.to_str()) == Some("wasm") {
            // Section id 0, the size, and a name of 16 bytes with its length.
            bytes.extend([0, 17, 16]);
            bytes.extend(format!("{:016x}", rand::random::<u64>()).bytes());
        }
        std::fs::write(target, bytes).unwrap();
    }
}

/// CLOACINA-T-1734: the load compiles the component, and a run only builds an
/// instance from it. So a run takes a small part of the time of the load.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_does_not_compile_the_component() {
    let copy = tempfile::tempdir().unwrap();
    copy_with_a_new_component(&async_root(), copy.path());

    let start = Instant::now();
    let task = load_task_constructor(
        copy.path(),
        ASYNC_PROVIDER,
        "shout",
        &NoConfig {},
        &ResolvedGrants::deny_all(),
    )
    .expect("load the shout member");
    let load = start.elapsed();

    let mut runs = Vec::new();
    for _ in 0..21 {
        let mut ctx = Context::new();
        ctx.insert("name", serde_json::json!("robin")).unwrap();
        let start = Instant::now();
        task.execute(ctx).await.expect("shout runs");
        runs.push(start.elapsed());
    }
    let first = runs[0];
    runs.sort();
    let run = runs[runs.len() / 2];
    println!("load {load:?}, first run {first:?}, median run {run:?}");
    assert!(run * 4 < load, "a run took {run:?}, the load {load:?}");
}

/// An async trigger member waits, fires, and keeps one instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_async_trigger_member_waits_fires_and_keeps_one_instance() {
    let trigger = load_trigger_constructor(
        async_root(),
        ASYNC_PROVIDER,
        "slow_tick",
        &TickConfig { ms: 100 },
        TriggerBinding::default(),
        &ResolvedGrants::deny_all(),
    )
    .expect("load the slow_tick member");

    for expected in [1, 2] {
        let start = Instant::now();
        match trigger.poll().await.expect("slow_tick polls") {
            TriggerResult::Fire(Some(ctx)) => {
                assert_eq!(
                    ctx.get("tick"),
                    Some(&serde_json::json!(expected)),
                    "one instance for the trigger"
                );
            }
            other => panic!("expected a fire with a context, got {other:?}"),
        }
        assert!(
            start.elapsed() >= Duration::from_millis(100),
            "the poll waited"
        );
    }
}

/// The grants apply to a WASI 0.3 member: it reads a file in the granted
/// directory, and fails to read a file outside it, through the WASI 0.3
/// filesystem and through `std::fs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grants_apply_to_a_wasi_03_member() {
    let granted = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let granted_dir = granted.path().canonicalize().unwrap();
    let outside_dir = outside.path().canonicalize().unwrap();
    let inside_file = granted_dir.join("inside.txt");
    let outside_file = outside_dir.join("outside.txt");
    std::fs::write(&inside_file, "inside").unwrap();
    std::fs::write(&outside_file, "outside").unwrap();

    let grants = translate(&GrantSpec {
        fs: vec![format!("ro:{}", granted_dir.display())],
        ..GrantSpec::default()
    })
    .expect("translate the grant");
    let task = load_task_constructor(
        async_root(),
        ASYNC_PROVIDER,
        "read_text",
        &NoConfig {},
        &grants,
    )
    .expect("load the read_text member");

    for via in ["wasi", "std"] {
        let read = |path: &Path| {
            let mut ctx = Context::new();
            ctx.insert("path", serde_json::json!(path.display().to_string()))
                .unwrap();
            ctx.insert("via", serde_json::json!(via)).unwrap();
            task.execute(ctx)
        };

        let out = read(&inside_file)
            .await
            .unwrap_or_else(|e| panic!("{via}: read inside the grant: {e}"));
        assert_eq!(out.get("text"), Some(&serde_json::json!("inside")), "{via}");

        // The member's own read fails: its error names the file.
        let denied = match read(&outside_file).await {
            Ok(ctx) => panic!(
                "{via}: a read outside the grant must fail, got {:?}",
                ctx.get("text")
            ),
            Err(e) => e.to_string(),
        };
        eprintln!("{via}: outside the grant: {denied}");
        assert!(denied.contains("outside.txt"), "{via}: {denied}");
    }

    // Through the granted directory with `..`: the WASI 0.3 `open-at` of the
    // host refuses a path that leaves the preopen.
    let escape = granted_dir
        .join("..")
        .join(outside_dir.file_name().unwrap())
        .join("outside.txt");
    let mut ctx = Context::new();
    ctx.insert("path", serde_json::json!(escape.display().to_string()))
        .unwrap();
    ctx.insert("via", serde_json::json!("wasi")).unwrap();
    let denied = match task.execute(ctx).await {
        Ok(ctx) => panic!("a `..` escape must fail, got {:?}", ctx.get("text")),
        Err(e) => e.to_string(),
    };
    eprintln!("wasi: `..` escape: {denied}");
    assert!(
        denied.contains("open "),
        "the host refused the open: {denied}"
    );
}

/// A provider with no `wasm-target` key and only sync members still builds
/// for `wasm32-wasip2`, as a WASI 0.2 component, and loads and runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_provider_still_builds_for_wasip2_and_loads() {
    let (out, target) = packaged(repo_root().join("providers/cloacina-provider-fs"));
    assert_eq!(target, Some(WasmTarget::Wasip2));
    let root = out.path().join("providers");
    assert!(
        !imports_wasi_03(&component_bytes(&root)),
        "a WASI 0.2 component"
    );

    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path().canonicalize().unwrap();
    let file = dir_path.join("note.txt");
    std::fs::write(&file, "hello").unwrap();
    let grants = translate(&GrantSpec {
        fs: vec![format!("ro:{}", dir_path.display())],
        ..GrantSpec::default()
    })
    .expect("translate the grant");
    let task = load_task_constructor(
        &root,
        FS_PROVIDER,
        "read_file",
        &PathConfig {
            path: file.display().to_string(),
        },
        &grants,
    )
    .expect("load read_file");
    let out = task.execute(Context::new()).await.expect("read_file runs");
    assert_eq!(out.get("contents"), Some(&serde_json::json!("hello")));
}
