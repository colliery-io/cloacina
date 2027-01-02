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

//! The one-shot modes of the compiler (CLOACINA-T-1408): `--build-id` and
//! `--maintenance`, as a build Job runs them.
//!
//! - The built binary, against a SQLite file. A claimed row ends `success` or
//!   `failed`. The compiler does not change a row that is not `building`. A
//!   run ends with exit 3 when the row ends `failed`, else with exit 0
//!   (CLOACINA-T-1503). The compiler refuses the two modes together.
//! - In process. A build past its time limit gets `failed` with the reason.
//!   The row gets a heartbeat while it builds. A row that the compiler cannot
//!   read gives an error. The maintenance run works until both passes find
//!   nothing.
//! - The fetch container and the build container of a build Job
//!   (CLOACINA-T-1484): the build after the fetch, and a failed fetch.
//! - The two containers of a maintenance build (CLOACINA-T-1496), and the
//!   tries of a failed maintenance fetch (CLOACINA-T-1499).
//!
//! Run with `--features sqlite`.

#![cfg(all(unix, feature = "sqlite"))]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina_compiler::{BuildIdEnd, BuildRlimits, CompilerConfig};
use serial_test::serial;

type Registry = WorkflowRegistryImpl<UnifiedRegistryStorage>;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn compiler_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cloacina-compiler"))
}

fn pack_dir(dir: &Path) -> Vec<u8> {
    let out = tempfile::TempDir::new().expect("tempdir");
    let archive = out.path().join("package.cloacina");
    fidius_core::package::pack_package(dir, Some(&archive)).expect("pack the package");
    std::fs::read(&archive).expect("read the archive")
}

fn fixture_archive(fixture: &str) -> Vec<u8> {
    pack_dir(&workspace_root().join("examples/fixtures").join(fixture))
}

/// The Rust fixture `compiler-happy-rust`. `change` edits its files before the
/// pack.
fn happy_rust_archive(change: impl FnOnce(&Path)) -> Vec<u8> {
    let root = workspace_root();
    let source = root.join("examples/fixtures/compiler-happy-rust");
    let stage = tempfile::TempDir::new().expect("tempdir");
    let pkg = stage.path().join("compiler-happy-rust");
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    let cargo = std::fs::read_to_string(source.join("Cargo.toml"))
        .unwrap()
        .replace("__WORKSPACE__", &root.display().to_string());
    std::fs::write(pkg.join("Cargo.toml"), cargo).unwrap();
    std::fs::copy(source.join("package.toml"), pkg.join("package.toml")).unwrap();
    std::fs::copy(source.join("src/lib.rs"), pkg.join("src/lib.rs")).unwrap();
    change(&pkg);
    pack_dir(&pkg)
}

/// The fixture with a build script that sleeps. Its cargo build never ends
/// before a short time limit.
fn slow_rust_archive() -> Vec<u8> {
    happy_rust_archive(|pkg| {
        std::fs::write(
            pkg.join("build.rs"),
            "fn main() { std::thread::sleep(std::time::Duration::from_secs(600)); }\n",
        )
        .unwrap();
    })
}

/// Version `version` of the fixture. Its library holds the text `text`.
fn marked_rust_archive(version: &str, text: &str) -> Vec<u8> {
    happy_rust_archive(|pkg| {
        let manifest = std::fs::read_to_string(pkg.join("package.toml")).unwrap();
        let changed = manifest.replace("version = \"0.1.0\"", &format!("version = \"{version}\""));
        assert_ne!(changed, manifest, "the version of the fixture");
        std::fs::write(pkg.join("package.toml"), changed).unwrap();
        let mut source = std::fs::read_to_string(pkg.join("src/lib.rs")).unwrap();
        source.push_str(&format!(
            "\n#[unsafe(no_mangle)]\npub static T1759_MARK: [u8; {}] = *b\"{text}\";\n",
            text.len()
        ));
        std::fs::write(pkg.join("src/lib.rs"), source).unwrap();
    })
}

fn test_config(home: &Path) -> CompilerConfig {
    CompilerConfig {
        home: home.to_path_buf(),
        bind: "127.0.0.1:0".parse().unwrap(),
        metrics_bind: None,
        database_url: "unused-in-this-test".to_string(),
        tenant_schema: None,
        build_target: None,
        build_target_package: None,
        verbose: false,
        poll_interval: Duration::from_secs(1),
        heartbeat_interval: Duration::from_secs(1),
        stale_threshold: Duration::from_secs(30),
        sweep_interval: Duration::from_secs(15),
        cargo_flags: vec!["build".to_string(), "--lib".to_string()],
        tmp_root: Some(home.join("build-tmp")),
        cargo_target_dir: Some(home.join("target")),
        build_timeout: Duration::from_secs(1200),
        vendor_dir: None,
        dev_workspace: None,
        allow_local_paths: vec![workspace_root(), home.to_path_buf()],
        build_rlimits: BuildRlimits {
            cpu_s: 1200,
            mem_bytes: 16 * 1024 * 1024 * 1024,
            files: 4096,
            procs: 4096,
        },
        compiler_instance_id: cloacina::UniversalUuid::new_v4(),
        log_retention_days: 7,
        python: Default::default(),
        describe_timeout: Duration::from_secs(120),
        describe_program: Some(compiler_bin()),
        sccache_env: Vec::new(),
        fetched: None,
        builder_key: None,
    }
}

async fn registry_at(url: &str, migrate: bool) -> Registry {
    let db = cloacina::database::Database::new(url, "", 5);
    if migrate {
        db.run_migrations().await.expect("migrations");
    }
    let storage = UnifiedRegistryStorage::new(db.clone());
    WorkflowRegistryImpl::new(storage, db).expect("registry")
}

async fn memory_registry() -> Registry {
    let db = cloacina::database::test_database().await;
    WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db).expect("registry")
}

/// A SQLite file that the test and the compiler binary both open.
struct FileDb {
    _dir: tempfile::TempDir,
    url: String,
    home: PathBuf,
}

async fn file_db() -> (FileDb, Registry) {
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("cloacina.db").display());
    let home = dir.path().join("home");
    let registry = registry_at(&url, true).await;
    (
        FileDb {
            _dir: dir,
            url,
            home,
        },
        registry,
    )
}

/// Register an archive and claim its build, as the server does before it
/// starts a build Job. It returns the package id.
async fn register_and_claim(registry: &mut Registry, archive: Vec<u8>) -> uuid::Uuid {
    let id = registry
        .register_workflow_package(archive)
        .await
        .expect("register the package");
    let claim = registry
        .claim_next_build()
        .await
        .expect("claim")
        .expect("a pending build");
    assert_eq!(claim.id, id);
    id
}

/// Run the compiler binary in a one-shot mode against the SQLite file.
fn run_compiler(db: &FileDb, extra: &[&str]) -> Output {
    Command::new(compiler_bin())
        .arg("--database-url")
        .arg(&db.url)
        .arg("--home")
        .arg(&db.home)
        .arg("--cargo-target-dir")
        .arg(db.home.join("target"))
        .args(extra)
        .output()
        .expect("run the compiler")
}

fn status_of(output: &Output) -> String {
    format!(
        "{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    )
}

async fn build_status(registry: &Registry, id: uuid::Uuid) -> (String, Option<String>) {
    let row = registry
        .inspect_package_by_id(id)
        .await
        .unwrap()
        .expect("the row");
    (row.build_status, row.build_error)
}

/// `--build-id` builds the claimed row, writes `success`, and ends with
/// exit 0.
#[tokio::test]
#[serial]
async fn build_id_writes_success_and_exits_0() {
    let (db, mut registry) = file_db().await;
    let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;

    let output = run_compiler(&db, &["--build-id", &id.to_string()]);

    assert_eq!(output.status.code(), Some(0), "{}", status_of(&output));
    let (status, error) = build_status(&registry, id).await;
    assert_eq!(status, "success", "build_error: {error:?}");
}

/// CLOACINA-T-1759: a new version of a Rust package arrives while the version
/// before it builds. The two compilers use one target folder, as two build Jobs
/// do with `cache.kind=volume`. The new version gets the library of its own
/// source. The build of the version before it is refused, because that version
/// is no longer the newest. A later build uses the dependencies that are there.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_version_that_waits_for_another_build_stores_its_own_library() {
    let (db, mut registry) = file_db().await;
    let root = workspace_root().display().to_string();
    let run = |id: uuid::Uuid| {
        run_compiler(
            &db,
            &[
                "--build-id",
                &id.to_string(),
                "--cargo-flags-replace=build",
                "--cargo-flags-replace=--lib",
                "--allow-local-path",
                &root,
                "--build-timeout-s",
                "1200",
            ],
        )
    };
    let mark = |version: &str| format!("t1759 version {version}");
    let archive = |version: &str| marked_rust_archive(version, &mark(version));

    // The second version arrives when the first build has its source. A
    // compiler does not start to build a version that has a newer one.
    let first = register_and_claim(&mut registry, archive("0.1.1")).await;
    let work = db.home.join("build-tmp");
    let (output, second) = std::thread::scope(|scope| {
        let first = scope.spawn(move || run(first));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::fs::read_dir(&work).map_or(0, |entries| entries.count()) == 0 {
            assert!(std::time::Instant::now() < deadline, "no build started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let second = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current()
                .block_on(register_and_claim(&mut registry, archive("0.1.2")))
        });
        assert!(!first.is_finished(), "the two builds do not run together");
        let output = run(second);
        first.join().unwrap();
        (output, second)
    });
    let third = register_and_claim(&mut registry, archive("0.1.3")).await;
    let ids = [("0.1.2", second), ("0.1.3", third)];
    let started = std::time::Instant::now();
    let third = run(third);
    println!(
        "a build with the dependencies there: {:?}",
        started.elapsed()
    );

    for output in [&output, &third] {
        assert_eq!(output.status.code(), Some(0), "{}", status_of(output));
    }
    for (version, id) in ids {
        let library = registry.get_compiled_data_by_id(id).await.unwrap().unwrap();
        let text = mark(version);
        assert!(
            library.windows(text.len()).any(|w| w == text.as_bytes()),
            "version {version} has the library of another version"
        );
    }
}

/// A build that fails gets `failed` with the reason, and the run ends with
/// exit 3: the build Job is Failed, as the row is (CLOACINA-T-1503).
#[tokio::test]
#[serial]
async fn build_id_writes_failed_and_exits_3() {
    let (db, mut registry) = file_db().await;
    let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;

    // The archive unpacks to more than 1 byte: the build fails at unpack.
    let output = run_compiler(
        &db,
        &["--build-id", &id.to_string(), "--max-unpacked-bytes", "1"],
    );

    assert_eq!(output.status.code(), Some(3), "{}", status_of(&output));
    let (status, error) = build_status(&registry, id).await;
    assert_eq!(status, "failed");
    assert!(error.is_some_and(|e| !e.is_empty()));
}

/// The compiler does not change a row that is not `building`, because it does
/// not claim. The run ends with exit 0. An id with no row also ends with exit 0.
#[tokio::test]
#[serial]
async fn build_id_leaves_a_row_that_is_not_building() {
    let (db, mut registry) = file_db().await;
    let id = registry
        .register_workflow_package(fixture_archive("demo-py-workflow"))
        .await
        .expect("register the package");
    assert_eq!(build_status(&registry, id).await.0, "pending");

    let output = run_compiler(&db, &["--build-id", &id.to_string()]);
    assert_eq!(output.status.code(), Some(0), "{}", status_of(&output));
    assert_eq!(build_status(&registry, id).await.0, "pending");

    let output = run_compiler(&db, &["--build-id", &uuid::Uuid::new_v4().to_string()]);
    assert_eq!(output.status.code(), Some(0), "{}", status_of(&output));
}

/// `--maintenance` with nothing to do ends with exit 0.
#[tokio::test]
#[serial]
async fn maintenance_with_nothing_to_do_exits_0() {
    let (db, _registry) = file_db().await;
    let output = run_compiler(&db, &["--maintenance"]);
    assert_eq!(output.status.code(), Some(0), "{}", status_of(&output));
}

/// The compiler refuses `--build-id` and `--maintenance` together at start,
/// before it opens the database.
#[test]
fn both_modes_together_are_refused() {
    let output = Command::new(compiler_bin())
        .args([
            "--database-url",
            "sqlite:///nonexistent/cloacina.db",
            "--maintenance",
            "--build-id",
            &uuid::Uuid::new_v4().to_string(),
        ])
        .output()
        .expect("run the compiler");
    assert_eq!(output.status.code(), Some(2), "{}", status_of(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot be used with"),
        "{}",
        status_of(&output)
    );
}

/// A build past `--build-timeout-s` gets `failed` with "the build timed out
/// after N s", because a Job has no sweeper. While it builds, the row gets a
/// heartbeat, so the sweeper does not see it as stale.
#[tokio::test]
#[serial]
async fn a_build_past_its_time_limit_is_written_failed_and_is_heartbeated() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let id = register_and_claim(&mut registry, slow_rust_archive()).await;
    let registry = Arc::new(registry);
    let mut config = test_config(home.path());
    config.build_timeout = Duration::from_secs(6);
    config.heartbeat_interval = Duration::from_secs(1);

    let build = tokio::spawn({
        let registry = Arc::clone(&registry);
        async move { cloacina_compiler::run_build_id(registry, id, &config).await }
    });

    // Past the stale threshold of 2 s from the claim, the heartbeat keeps
    // the row fresh.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(
        !build.is_finished(),
        "the build ended before its time limit"
    );
    let reset = registry
        .sweep_stale_builds(Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(reset, 0, "the row was not heartbeated");
    assert_eq!(build_status(&registry, id).await.0, "building");

    let end = build.await.unwrap().expect("the result is written");
    assert_eq!(end, BuildIdEnd::Failed);
    assert_eq!(end.exit_code(), 3);
    let (status, error) = build_status(&registry, id).await;
    assert_eq!(status, "failed");
    let error = error.unwrap_or_default();
    assert!(
        error.starts_with("the build timed out after ") && error.ends_with(" s"),
        "{error}"
    );
}

/// A Rust package whose one dependency is a git repository at `url`.
fn git_dep_rust_archive(url: &str) -> Vec<u8> {
    let source = workspace_root().join("examples/fixtures/compiler-happy-rust");
    let stage = tempfile::TempDir::new().expect("tempdir");
    let pkg = stage.path().join("compiler-happy-rust");
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    std::fs::write(
        pkg.join("Cargo.toml"),
        format!(
            "[package]\nname = \"compiler-happy-rust\"\nversion = \"0.1.0\"\n\
             edition = \"2021\"\n\n[dependencies]\nprivate-dep = {{ git = \"{url}\" }}\n"
        ),
    )
    .unwrap();
    std::fs::copy(source.join("package.toml"), pkg.join("package.toml")).unwrap();
    std::fs::write(pkg.join("src/lib.rs"), "").unwrap();
    pack_dir(&pkg)
}

/// The folders of a fetch container under `home`: the operator's Secret
/// folder first, then the server's.
fn fetch_folders(home: &Path) -> cloacina_compiler::FetchOnly {
    cloacina_compiler::FetchOnly {
        sources: vec![
            home.join("sources/cloacina-package-sources-operator"),
            home.join("sources/cloacina-package-sources"),
        ],
        private_dir: home.join("private"),
        fetch_dir: home.join("fetch"),
    }
}

/// CLOACINA-T-1484: the fetch container, then the build container. The
/// fetch leaves the row `building` and writes the hand-off; the build builds
/// from it and writes `success`. No Secret holds files: a tenant with no
/// sources.
#[tokio::test]
#[serial]
async fn the_fetch_then_the_build_write_success() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
    let registry = Arc::new(registry);
    let config = test_config(home.path());
    let fetch = fetch_folders(home.path());

    let end = cloacina_compiler::run_fetch(&registry, id, &config, &fetch)
        .await
        .unwrap();
    assert_eq!(end, BuildIdEnd::Fetched);
    assert_eq!(build_status(&registry, id).await.0, "building");
    let handoff = cloacina_compiler::Handoff::read(&fetch.fetch_dir).unwrap();
    assert_eq!(handoff, cloacina_compiler::Handoff::default());

    let end =
        cloacina_compiler::run_build_fetched(Arc::clone(&registry), id, &config, &fetch.fetch_dir)
            .await
            .unwrap();
    assert_eq!(end, BuildIdEnd::Built);
    let (status, error) = build_status(&registry, id).await;
    assert_eq!(status, "success", "build_error: {error:?}");
}

/// CLOACINA-T-1484: a fetch that fails writes `failed`. The reason names
/// the Secret and the source, never the credential. The build container then
/// finds the row not `building` and builds nothing.
#[tokio::test]
#[serial]
async fn a_failed_fetch_names_the_source_and_never_the_credential() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    // Nothing listens on port 9.
    let url = "https://127.0.0.1:9/private-dep.git";
    let id = register_and_claim(&mut registry, git_dep_rust_archive(url)).await;
    let registry = Arc::new(registry);
    let config = test_config(home.path());
    let fetch = fetch_folders(home.path());
    let operator = &fetch.sources[0];
    std::fs::create_dir_all(operator).unwrap();
    std::fs::write(
        operator.join("git-credentials"),
        "https://x-access-token:hunter2-token@127.0.0.1:9\n",
    )
    .unwrap();

    let end = cloacina_compiler::run_fetch(&registry, id, &config, &fetch)
        .await
        .unwrap();
    assert_eq!(end, BuildIdEnd::FetchFailed);
    assert_eq!(end.exit_code(), cloacina_compiler::BUILD_FAILED_EXIT);
    let (status, error) = build_status(&registry, id).await;
    assert_eq!(status, "failed");
    let error = error.unwrap_or_default();
    assert!(
        error.contains("cloacina-package-sources-operator"),
        "{error}"
    );
    assert!(error.contains("127.0.0.1:9"), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
    // The cargo home of a fetch with credentials is its own, in the fetch
    // folder.
    assert!(fetch.fetch_dir.join("cargo-home").is_dir());

    let end = cloacina_compiler::run_build_fetched(registry, id, &config, &fetch.fetch_dir)
        .await
        .unwrap();
    assert_eq!(end, BuildIdEnd::NotBuilding("failed".to_string()));
}

/// CLOACINA-T-1503: the two containers of a build Job, as the binary runs
/// them. The fetch fails: it writes `failed` and ends with exit 3, so the Job
/// is Failed. A build container that runs after it (a new pod) finds the row
/// `failed`, writes nothing and ends with exit 3 too.
#[tokio::test]
#[serial]
async fn a_failed_fetch_and_the_build_after_it_exit_3() {
    let (db, mut registry) = file_db().await;
    // Nothing listens on port 9.
    let id = register_and_claim(
        &mut registry,
        git_dep_rust_archive("https://127.0.0.1:9/private-dep.git"),
    )
    .await;
    let fetch = fetch_folders(&db.home);
    let operator = &fetch.sources[0];
    std::fs::create_dir_all(operator).unwrap();
    std::fs::write(
        operator.join("git-credentials"),
        "https://x-access-token:a-token@127.0.0.1:9\n",
    )
    .unwrap();
    let id_arg = id.to_string();
    let fetch_dir = fetch.fetch_dir.display().to_string();
    // Not the default flags, whose `--offline` turns the fetch off.
    let mut args = vec![
        "--cargo-flags-replace=build".to_string(),
        "--cargo-flags-replace=--lib".to_string(),
        "--build-id".to_string(),
        id_arg.clone(),
        "--fetch-only".to_string(),
        "--fetch-dir".to_string(),
        fetch_dir.clone(),
        "--fetch-private-dir".to_string(),
        fetch.private_dir.display().to_string(),
    ];
    for dir in &fetch.sources {
        args.push("--package-sources".to_string());
        args.push(dir.display().to_string());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    let output = run_compiler(&db, &args);
    assert_eq!(output.status.code(), Some(3), "{}", status_of(&output));
    let (status, error) = build_status(&registry, id).await;
    assert_eq!(status, "failed");
    let error = error.unwrap_or_default();
    assert!(error.contains("127.0.0.1:9"), "{error}");

    let output = run_compiler(&db, &["--build-id", &id_arg, "--fetch-dir", &fetch_dir]);
    assert_eq!(output.status.code(), Some(3), "{}", status_of(&output));
    assert_eq!(
        build_status(&registry, id).await,
        ("failed".to_string(), Some(error))
    );
}

/// A Rust package with no dependency, a cdylib, named `name`.
fn plain_rust_archive(name: &str) -> Vec<u8> {
    let source = workspace_root().join("examples/fixtures/compiler-happy-rust");
    let stage = tempfile::TempDir::new().expect("tempdir");
    let pkg = stage.path().join(name);
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    std::fs::write(
        pkg.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [lib]\ncrate-type = [\"cdylib\"]\n"
        ),
    )
    .unwrap();
    let manifest = std::fs::read_to_string(source.join("package.toml"))
        .unwrap()
        .replace("compiler-happy-rust", name);
    std::fs::write(pkg.join("package.toml"), manifest).unwrap();
    std::fs::write(pkg.join("src/lib.rs"), "").unwrap();
    pack_dir(&pkg)
}

/// A describe program that refuses each library as one of the plugin
/// interface before this one: each stored library is due for a rebuild, and
/// each rebuild still has the old interface.
fn old_interface_describer(dir: &Path) -> PathBuf {
    use cloacina::fleet::PLUGIN_INTERFACE_VERSION;
    use cloacina::registry::plugin_interface::interface_mismatch;
    use std::io::Write;
    let mismatch = interface_mismatch(PLUGIN_INTERFACE_VERSION - 1, PLUGIN_INTERFACE_VERSION);
    let path = dir.join("old-interface-describe");
    // A child process writes the script, so no write handle of it leaks into
    // a child of a parallel test (CLOACINA-T-1415).
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(&path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("#!/bin/sh\necho '{mismatch}' >&2\nexit 1\n").as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    path
}

/// CLOACINA-T-1496: the fetch container of a maintenance build fetches for
/// each package of the interface pass. One package's fetch fails: the reason
/// goes into the hand-off, names the Secret and the source and never the
/// credential, and the fetch goes on with the others. The build container
/// rebuilds the others offline. A Python package gets no fetch and no
/// rebuild. CLOACINA-T-1499: the package whose fetch failed is not marked:
/// it waits for its next try, and is not due until then.
#[tokio::test]
#[serial]
async fn a_maintenance_fetch_goes_on_after_a_failed_package_and_the_pass_puts_it_off() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let mut config = test_config(home.path());
    config.describe_program = Some(old_interface_describer(home.path()));

    // Oldest first, so the failed fetch comes before the others.
    let unreachable = register_and_claim(
        &mut registry,
        git_dep_rust_archive("https://127.0.0.1:9/private-dep.git"),
    )
    .await;
    registry
        .mark_build_success(unreachable, b"an old library".to_vec())
        .await
        .unwrap();
    let plain = register_and_claim(&mut registry, plain_rust_archive("t1496-plain")).await;
    registry
        .mark_build_success(plain, b"an old library".to_vec())
        .await
        .unwrap();
    let python = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
    registry
        .mark_build_success(python, Vec::new())
        .await
        .unwrap();

    let fetch = fetch_folders(home.path());
    let operator = &fetch.sources[0];
    std::fs::create_dir_all(operator).unwrap();
    std::fs::write(
        operator.join("git-credentials"),
        "https://x-access-token:hunter2-token@127.0.0.1:9\n",
    )
    .unwrap();

    let end = cloacina_compiler::run_maintenance_fetch(&registry, &config, &fetch)
        .await
        .expect("the hand-off is written");
    assert_eq!(
        end,
        cloacina_compiler::MaintenanceFetchEnd {
            fetched: 2,
            failed: 1
        }
    );
    let handoff = cloacina_compiler::Handoff::read(&fetch.fetch_dir).unwrap();
    assert_eq!(
        handoff.fetch_failed.keys().copied().collect::<Vec<_>>(),
        [unreachable]
    );
    let reason = &handoff.fetch_failed[&unreachable];
    assert!(
        reason.contains("cloacina-package-sources-operator"),
        "{reason}"
    );
    assert!(reason.contains("127.0.0.1:9"), "{reason}");
    assert!(!reason.contains("hunter2"), "{reason}");
    assert_eq!(
        handoff.cargo_home,
        Some(fetch.fetch_dir.join("cargo-home")),
        "a fetch with credentials has its own cargo home"
    );

    // The build container mounts no private folder.
    std::fs::remove_dir_all(&fetch.private_dir).unwrap();
    let end = cloacina_compiler::run_maintenance_fetched(&registry, &config, &fetch.fetch_dir)
        .await
        .expect("maintenance");
    assert_eq!(end.interface_checked, 3);

    let marked = registry.list_packages_needing_new_build().await.unwrap();
    assert!(marked.iter().all(|p| p.id != unreachable), "{marked:?}");
    // The other one was rebuilt offline; the describe program refused the
    // rebuild too, so it still has the old interface.
    let plain_reason = reason_of(&marked, plain);
    assert!(!plain_reason.contains("could not fetch"), "{plain_reason}");
    assert!(
        plain_reason.contains("resolves the crates of the old release"),
        "{plain_reason}"
    );
    assert!(marked.iter().all(|p| p.id != python), "{marked:?}");

    // CLOACINA-T-1499: the package waits for its next try. Nothing is due,
    // so the server starts no maintenance build.
    assert!(due(&registry).await.is_empty());
    assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 0);
    assert_eq!(after_the_wait(&registry, unreachable).await, 1);
}

/// The reason of a marked package.
fn reason_of(
    marked: &[cloacina::registry::workflow_registry::PackageNeedingNewBuild],
    id: uuid::Uuid,
) -> String {
    marked
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.reason.clone())
        .unwrap_or_else(|| panic!("{id} is not marked: {marked:?}"))
}

/// The packages due for an interface check, with their failed fetches.
async fn due(registry: &Registry) -> Vec<(uuid::Uuid, u32)> {
    registry
        .list_packages_to_check_interface(100)
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.id, p.fetch_failures))
        .collect()
}

/// CLOACINA-T-1499: end the wait of a package for its next fetch try, as
/// time does. It is due again; returns its failed fetches.
async fn after_the_wait(registry: &Registry, id: uuid::Uuid) -> u32 {
    assert!(
        !due(registry).await.iter().any(|(p, _)| *p == id),
        "{id} is due before its next try"
    );
    assert!(
        registry
            .defer_interface_check(id, Duration::ZERO)
            .await
            .unwrap()
    );
    due(registry)
        .await
        .into_iter()
        .find(|(p, _)| *p == id)
        .unwrap_or_else(|| panic!("{id} is not due after its wait"))
        .1
}

/// The two containers of a maintenance build, in process.
async fn maintenance_build(
    registry: &Registry,
    config: &CompilerConfig,
    fetch: &cloacina_compiler::FetchOnly,
) -> cloacina_compiler::Handoff {
    let _ = std::fs::remove_dir_all(&fetch.fetch_dir);
    cloacina_compiler::run_maintenance_fetch(registry, config, fetch)
        .await
        .expect("the hand-off is written");
    let handoff = cloacina_compiler::Handoff::read(&fetch.fetch_dir).unwrap();
    cloacina_compiler::run_maintenance_fetched(registry, config, &fetch.fetch_dir)
        .await
        .expect("maintenance");
    handoff
}

/// A Rust package in service with a git dependency on `url`, and a stored
/// library that the describe program refuses as one of the interface before
/// this one: due for a rebuild from kept source.
async fn due_with_git_dep(registry: &mut Registry, url: &str) -> uuid::Uuid {
    let id = register_and_claim(registry, git_dep_rust_archive(url)).await;
    registry
        .mark_build_success(id, b"an old library".to_vec())
        .await
        .unwrap();
    id
}

/// A git repository at `dir` with the crate `private-dep`, in one commit.
fn private_dep_repo(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"private-dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), "").unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Robin",
                "-c",
                "user.email=robin@example.com",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "private-dep"]);
}

/// CLOACINA-T-1499: the source of a git dependency is down for the first
/// maintenance build and up for the next. The first build puts the package
/// off with one failed fetch and no mark. After the wait, the next build
/// fetches, rebuilds the package offline and clears the count: the row ends
/// with the result of its rebuild, not with a fetch reason.
#[tokio::test]
#[serial]
async fn a_maintenance_fetch_that_fails_once_then_succeeds_rebuilds_the_package() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let mut config = test_config(home.path());
    config.describe_program = Some(old_interface_describer(home.path()));
    let repo = home.path().join("private-dep");
    let id = due_with_git_dep(&mut registry, &format!("file://{}", repo.display())).await;
    let fetch = fetch_folders(home.path());

    let handoff = maintenance_build(&registry, &config, &fetch).await;
    assert!(handoff.fetch_failed.contains_key(&id), "{handoff:?}");
    assert!(
        registry
            .list_packages_needing_new_build()
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(after_the_wait(&registry, id).await, 1);

    // The source is up.
    private_dep_repo(&repo);
    let handoff = maintenance_build(&registry, &config, &fetch).await;
    assert!(handoff.fetch_failed.is_empty(), "{handoff:?}");
    assert!(due(&registry).await.is_empty());
    // The describe program refuses the rebuild too: the mark is the
    // rebuild's own, so the fetch and the offline rebuild ran.
    let marked = registry.list_packages_needing_new_build().await.unwrap();
    let reason = reason_of(&marked, id);
    assert!(
        reason.contains("resolves the crates of the old release"),
        "{reason}"
    );
    assert!(!reason.contains("could not fetch"), "{reason}");
}

/// CLOACINA-T-1499: a source that stays down. Each maintenance build counts
/// one failed fetch, and the package is not due until its wait ends. The
/// last try marks it as needing a new publish, with the fetch reason and
/// the step to fix the source, not the step to change the `cloacina` pin.
#[tokio::test]
#[serial]
async fn a_maintenance_fetch_that_keeps_failing_marks_the_package_after_the_last_try() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let mut config = test_config(home.path());
    config.describe_program = Some(old_interface_describer(home.path()));
    let id = due_with_git_dep(&mut registry, "https://127.0.0.1:9/private-dep.git").await;
    let fetch = fetch_folders(home.path());

    for tries in 1..cloacina_compiler::MAX_FETCH_TRIES {
        maintenance_build(&registry, &config, &fetch).await;
        assert!(
            registry
                .list_packages_needing_new_build()
                .await
                .unwrap()
                .is_empty(),
            "marked after {tries} tries"
        );
        assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 0);
        assert_eq!(after_the_wait(&registry, id).await, tries);
    }
    maintenance_build(&registry, &config, &fetch).await;

    let marked = registry.list_packages_needing_new_build().await.unwrap();
    let reason = reason_of(&marked, id);
    assert!(
        reason.contains(&format!(
            "could not fetch its dependencies ({} tries)",
            cloacina_compiler::MAX_FETCH_TRIES
        )),
        "{reason}"
    );
    assert!(reason.contains("127.0.0.1:9"), "{reason}");
    assert!(
        reason.contains("Make that source reachable from the build"),
        "{reason}"
    );
    assert!(!reason.contains("Change the `cloacina` pin"), "{reason}");
    assert!(due(&registry).await.is_empty());
}

/// CLOACINA-T-1499: when the fetch cannot read the sources Secret, it
/// fetches for no package and the hand-off says why. The build container
/// marks no package and counts no failed fetch: each package that needs a
/// rebuild waits for its next try. A Python package is checked as before.
#[tokio::test]
#[serial]
async fn an_unreadable_sources_secret_marks_no_package() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let mut config = test_config(home.path());
    config.describe_program = Some(old_interface_describer(home.path()));
    let git = due_with_git_dep(&mut registry, "https://127.0.0.1:9/private-dep.git").await;
    let plain = register_and_claim(&mut registry, plain_rust_archive("t1499-plain")).await;
    registry
        .mark_build_success(plain, b"an old library".to_vec())
        .await
        .unwrap();
    let python = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
    registry
        .mark_build_success(python, Vec::new())
        .await
        .unwrap();

    let fetch = fetch_folders(home.path());
    let operator = &fetch.sources[0];
    std::fs::create_dir_all(operator).unwrap();
    std::fs::write(operator.join("cargo-config.toml"), "not [ toml").unwrap();

    let handoff = maintenance_build(&registry, &config, &fetch).await;
    let reason = handoff.sources_failed.as_deref().expect("why");
    assert!(
        reason.contains("cloacina-package-sources-operator"),
        "{reason}"
    );
    assert!(handoff.fetch_failed.is_empty(), "{handoff:?}");
    assert!(
        registry
            .list_packages_needing_new_build()
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 0);
    assert_eq!(after_the_wait(&registry, git).await, 0);
    assert_eq!(after_the_wait(&registry, plain).await, 0);
    let python_due = due(&registry).await.iter().any(|(p, _)| *p == python);
    assert!(!python_due, "the Python package was checked");
}

/// CLOACINA-T-1496: with no Secret and no package to check, the two
/// containers of a maintenance build end as one did before.
#[tokio::test]
#[serial]
async fn a_maintenance_build_with_no_sources_and_nothing_due_ends_as_before() {
    let (db, _registry) = file_db().await;
    let fetch = fetch_folders(&db.home);
    let mut args = vec![
        "--maintenance".to_string(),
        "--fetch-only".to_string(),
        "--fetch-dir".to_string(),
        fetch.fetch_dir.display().to_string(),
        "--fetch-private-dir".to_string(),
        fetch.private_dir.display().to_string(),
    ];
    for dir in &fetch.sources {
        args.push("--package-sources".to_string());
        args.push(dir.display().to_string());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run_compiler(&db, &args);
    assert_eq!(output.status.code(), Some(0), "{}", status_of(&output));
    assert_eq!(
        cloacina_compiler::Handoff::read(&fetch.fetch_dir).unwrap(),
        cloacina_compiler::Handoff::default()
    );

    let fetch_dir = fetch.fetch_dir.display().to_string();
    let output = run_compiler(&db, &["--maintenance", "--fetch-dir", &fetch_dir]);
    assert_eq!(output.status.code(), Some(0), "{}", status_of(&output));
}

/// In process: a row that is not `building` gives `NotBuilding`, and an
/// unknown id gives `Gone`. The compiler writes nothing.
#[tokio::test]
#[serial]
async fn run_build_id_writes_nothing_on_a_row_that_is_not_building() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let id = registry
        .register_workflow_package(fixture_archive("demo-py-workflow"))
        .await
        .unwrap();
    let registry = Arc::new(registry);
    let config = test_config(home.path());

    let end = cloacina_compiler::run_build_id(Arc::clone(&registry), id, &config)
        .await
        .unwrap();
    assert_eq!(end, BuildIdEnd::NotBuilding("pending".to_string()));
    assert_eq!(build_status(&registry, id).await.0, "pending");

    let end = cloacina_compiler::run_build_id(registry, uuid::Uuid::new_v4(), &config)
        .await
        .unwrap();
    assert_eq!(end, BuildIdEnd::Gone);
}

/// A row that the compiler cannot read gives an error, and the binary ends
/// with exit 1.
#[tokio::test]
#[serial]
async fn a_row_that_cannot_be_read_is_an_error() {
    let home = tempfile::TempDir::new().unwrap();
    let (_dir, url) = cloacina::database::test_database_file();
    // No migration: the table is not there.
    let registry = Arc::new(registry_at(&url, false).await);
    let config = test_config(home.path());
    let result = cloacina_compiler::run_build_id(registry, uuid::Uuid::new_v4(), &config).await;
    assert!(result.is_err(), "{result:?}");

    let registry = registry_at(&url, false).await;
    assert!(
        cloacina_compiler::run_maintenance(&registry, &config)
            .await
            .is_err()
    );
}

/// `--maintenance` runs the describe pass and the interface pass until both
/// find nothing. Seven rows need both passes. One round of a pass takes five
/// rows at most, so the run takes more than one round. `BuildQueueStats`
/// counts the rows of the interface pass as `interface_due`.
#[tokio::test]
#[serial]
async fn maintenance_runs_both_passes_until_they_find_nothing() {
    let home = tempfile::TempDir::new().unwrap();
    let mut registry = memory_registry().await;
    let config = test_config(home.path());

    // Rust packages whose stored library is not a library, recorded the way
    // a compiler before the document recorded them: no document, no
    // interface. The describe pass marks each with the reason; the interface
    // pass records each as checked.
    let fixtures = [
        "acme-billing-rust",
        "acme-fulfillment-rust",
        "acme-payroll-rust",
        "async-tasks-rust",
        "demo-branch-rust",
        "demo-cron-rust",
        "fleet-pools-rust",
    ];
    for fixture in fixtures {
        let id = register_and_claim(&mut registry, fixture_archive(fixture)).await;
        registry
            .mark_build_success(id, b"this is not a library".to_vec())
            .await
            .unwrap();
    }
    let stats = registry.build_queue_stats().await.unwrap();
    assert_eq!(stats.undescribed, fixtures.len() as u64);
    assert_eq!(stats.interface_due, fixtures.len() as u64);
    assert_eq!(
        registry
            .list_packages_to_check_interface(100)
            .await
            .unwrap()
            .len() as u64,
        stats.interface_due
    );

    let end = cloacina_compiler::run_maintenance(&registry, &config)
        .await
        .expect("maintenance");
    assert_eq!(end.described, fixtures.len());
    assert_eq!(end.interface_checked, fixtures.len());

    let stats = registry.build_queue_stats().await.unwrap();
    assert_eq!(stats.undescribed, 0);
    assert_eq!(stats.interface_due, 0);
}
