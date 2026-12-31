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

//! CLOACINA-T-1758: a process loads many versions of a Rust package one after
//! the other, and opens the library of each version one time. A version that
//! no run needs keeps no threads.
//!
//! A system limits the libraries that one process can hold. On macOS each
//! library takes a thread-local key, and a process has 512. The test is a
//! program of its own, so it counts only the libraries of its own runner.
//!
//! `CLOACINA_TEST_PACKAGE_VERSIONS` sets the number of versions (default 12).
//! With `--nocapture` the test writes the libraries, threads, open files and
//! memory of the process as the versions load.

#![cfg(feature = "sqlite")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cloacina::Context;
use cloacina::dal::UnifiedRegistryStorage;
use cloacina::executor::{WorkflowExecutor, WorkflowStatus};
use cloacina::registry::PackageLoader;
use cloacina::registry::package_description::PackageDescription;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};

const PACKAGE: &str = "run-versions-rust";
const WORKFLOW: &str = "run_versions_workflow";
/// The version that the one build of the fixture writes. The test puts each
/// other version, of the same length, in its place.
const BUILT_VERSION: &str = "77.0.100";

/// The version with this number.
fn version(number: usize) -> String {
    format!("77.0.{}", 100 + number)
}

/// The fixture, built at [`BUILT_VERSION`].
struct Built {
    library: Vec<u8>,
    /// What the compiler stores with a build. Without it, the store of each
    /// build opens the library too.
    description: PackageDescription,
}

fn build_fixture() -> Built {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/fixtures")
        .join(PACKAGE);
    let target = tempfile::TempDir::new().expect("target folder");
    let status = std::process::Command::new(env!("CARGO"))
        .arg("build")
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", target.path())
        .env("CARGO_PROFILE_DEV_DEBUG", "line-tables-only")
        .env("FIXTURE_VERSION", BUILT_VERSION)
        .status()
        .expect("start cargo build of the fixture");
    assert!(status.success(), "the fixture builds");
    let ext = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let library = target
        .path()
        .join("debug")
        .join(format!("librun_versions_rust.{ext}"));
    Built {
        description: PackageLoader::describe_library(&library).expect("describe the library"),
        library: std::fs::read(library).expect("read the library"),
    }
}

/// The library at `version`: the built library with the text of the version
/// changed, so 200 versions do not need 200 builds.
fn library(built: &[u8], version: &str) -> Vec<u8> {
    let mut bytes = built.to_vec();
    let mut places = 0;
    let mut at = 0;
    while let Some(found) = bytes[at..]
        .windows(BUILT_VERSION.len())
        .position(|w| w == BUILT_VERSION.as_bytes())
    {
        at += found;
        bytes[at..at + version.len()].copy_from_slice(version.as_bytes());
        places += 1;
    }
    assert!(places > 0, "the library holds {BUILT_VERSION}");
    sign(bytes)
}

/// macOS ends a process that maps a library with a wrong signature.
#[cfg(target_os = "macos")]
fn sign(bytes: Vec<u8>) -> Vec<u8> {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("library.dylib");
    std::fs::write(&path, bytes).expect("write the library");
    let out = std::process::Command::new("codesign")
        .args(["--force", "--sign", "-"])
        .arg(&path)
        .output()
        .expect("start codesign");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(&path).expect("read the library")
}

#[cfg(not(target_os = "macos"))]
fn sign(bytes: Vec<u8>) -> Vec<u8> {
    bytes
}

/// The source package of the fixture at this version, as an upload sends it.
fn archive(version: &str) -> Vec<u8> {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/fixtures")
        .join(PACKAGE);
    let temp = tempfile::TempDir::new().expect("tempdir");
    let source = temp.path().join(PACKAGE);
    std::fs::create_dir_all(source.join("src")).expect("source folder");
    for file in ["Cargo.toml", "src/lib.rs"] {
        std::fs::copy(fixture.join(file), source.join(file)).expect("copy a source file");
    }
    let manifest = std::fs::read_to_string(fixture.join("package.toml")).expect("the manifest");
    std::fs::write(
        source.join("package.toml"),
        manifest.replace("version = \"0.1.0\"", &format!("version = \"{version}\"")),
    )
    .expect("package.toml");
    let archive = temp.path().join("fixture.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).expect("pack the fixture");
    std::fs::read(&archive).expect("read the archive")
}

/// The number of libraries that the process has open.
#[cfg(target_os = "macos")]
fn open_libraries() -> usize {
    unsafe extern "C" {
        fn _dyld_image_count() -> u32;
    }
    // SAFETY: the function has no argument and reads a counter of dyld.
    unsafe { _dyld_image_count() as usize }
}

#[cfg(not(target_os = "macos"))]
fn open_libraries() -> usize {
    std::fs::read_to_string("/proc/self/maps")
        .expect("read the maps")
        .lines()
        .filter_map(|line| line.split_once('/').map(|(_, path)| path.to_string()))
        .collect::<std::collections::HashSet<_>>()
        .len()
}

/// The thread-local keys that the process can still make.
fn free_keys() -> usize {
    let mut keys = Vec::new();
    loop {
        let mut key: libc::pthread_key_t = 0;
        // SAFETY: `key` is a valid place for the new key.
        if unsafe { libc::pthread_key_create(&mut key, None) } != 0 {
            break;
        }
        keys.push(key);
    }
    for key in &keys {
        // SAFETY: the loop above made the key, and no other code has it.
        unsafe { libc::pthread_key_delete(*key) };
    }
    keys.len()
}

/// The number of threads of the process.
fn threads() -> usize {
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("ps")
            .args(["-M", "-p", &std::process::id().to_string()])
            .output();
        out.map_or(0, |o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .count()
                .saturating_sub(1)
        })
    } else {
        std::fs::read_dir("/proc/self/task").map_or(0, |d| d.count())
    }
}

/// One line with what the process uses.
fn usage(loaded: usize) -> String {
    let ps = |field: &str| {
        let out = std::process::Command::new("ps")
            .args(["-o", field, "-p", &std::process::id().to_string()])
            .output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    let files = std::fs::read_dir("/dev/fd").map_or(0, |d| d.count());
    format!(
        "{loaded} versions: {} libraries, {} free keys, {} threads, {files} open files, {} KiB",
        open_libraries(),
        free_keys(),
        threads(),
        ps("rss="),
    )
}

async fn wait_until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let limit = Duration::from_secs(60);
    let deadline = Instant::now() + limit;
    while !done().await {
        assert!(Instant::now() < deadline, "no {what} in {limit:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Stores a version as built, and waits until new runs go to it.
async fn load(runner: &DefaultRunner, built: &Built, version: &str) {
    let db = runner.database();
    let mut registry =
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
            .expect("registry");
    let id = registry
        .register_workflow_package(archive(version))
        .await
        .expect("register the package");
    registry.claim_next_build().await.expect("claim the build");
    registry
        .mark_build_success_described(
            id,
            library(&built.library, version),
            &built.description,
            Default::default(),
            Vec::new(),
            Vec::new(),
        )
        .await
        .expect("mark the package built");
    wait_until(&format!("version {version} in service"), async || {
        runner
            .runtime()
            .get_workflow(WORKFLOW)
            .and_then(|w| w.topological_sort().ok())
            .and_then(|tasks| runner.runtime().task_version(&tasks[0]))
            .is_some_and(|v| v.version == version)
    })
    .await;
}

/// Runs the workflow. Returns the version that its second task wrote.
async fn run(runner: &DefaultRunner, gate: &Path) -> Option<String> {
    std::fs::write(gate, "").expect("the gate");
    let mut context = Context::new();
    context
        .insert("gate", serde_json::json!(gate.display().to_string()))
        .expect("context");
    let run = runner
        .execute_async(WORKFLOW, context)
        .await
        .expect("start a run")
        .execution_id;
    wait_until("end of the run", async || {
        runner
            .get_execution_status(run)
            .await
            .expect("status")
            .is_terminal()
    })
    .await;
    let result = runner.get_execution_result(run).await.expect("result");
    assert_eq!(
        result.status,
        WorkflowStatus::Completed,
        "{:?}",
        result.error_message
    );
    result
        .final_context
        .get("second")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_package_version_opens_its_library_one_time() {
    let versions: usize = std::env::var("CLOACINA_TEST_PACKAGE_VERSIONS")
        .ok()
        .map_or(12, |n| n.parse().expect("a number of versions"));
    let built = build_fixture();
    let dir = tempfile::TempDir::new().unwrap();
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(false)
        .registry_reconcile_interval(Duration::from_millis(100))
        .registry_storage_backend("sqlite")
        .build()
        .expect("runner config");
    let runner = DefaultRunner::builder()
        .database_url(&format!(
            "sqlite://{}",
            dir.path().join("versions.db").display()
        ))
        .with_config(config)
        .build()
        .await
        .expect("runner");

    let (mut after_first, mut threads_of_first) = (0, 0);
    for number in 1..=versions {
        let version = version(number);
        load(&runner, &built, &version).await;
        let gate = dir.path().join(&version);
        assert_eq!(run(&runner, &gate).await.as_deref(), Some(version.as_str()));
        if number == 1 {
            after_first = open_libraries();
            threads_of_first = threads();
        }
        if number == 1 || number % 10 == 0 || number == versions {
            println!("{}", usage(number));
        }
    }
    // The system can open a library of its own on the way.
    let more = open_libraries() - after_first;
    assert!(
        more <= versions + 5,
        "{} more versions opened {more} libraries",
        versions - 1
    );
    // Each version that ran a task had one worker thread for each CPU.
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let more = threads().saturating_sub(threads_of_first);
    assert!(
        more <= 4 * workers + 8,
        "the versions that are not in use keep {more} threads"
    );
    runner.shutdown().await.expect("shutdown");
}
