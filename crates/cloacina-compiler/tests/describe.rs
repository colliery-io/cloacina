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

//! The describe child of the compiler (CLOACINA-T-1074).
//!
//! These tests run the built `cloacina-compiler` binary in describe mode:
//!
//! - The document of a Rust fixture and of Python fixtures equals, field by
//!   field, what the in-process load reads today.
//! - A build describes the package in a child. A library with load-time code
//!   that writes its process id shows that the compiler process (this test)
//!   never opens it.
//! - The environment of the child has no database URL.
//! - A describe past its time limit fails the build with the reason.
//! - A package built before the document existed gets one from its stored
//!   build. A package that the child cannot describe gets a mark with the
//!   reason.
//! - A package that names a path outside its folder fails before cargo reads
//!   the path.
//!
//! The registry tests use SQLite: run them with `--features sqlite`.

#![cfg(unix)]

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use cloacina::Runtime;
use cloacina::python_runtime::PythonRuntime;
use cloacina::registry::package_description::{
    PACKAGE_DESCRIPTION_VERSION, PackageDescription, python_load_view,
};
use cloacina::registry::{PackageLoader, TaskRegistrar};
use serial_test::serial;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

/// The built compiler: the program of the describe child.
fn compiler_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cloacina-compiler"))
}

/// One cargo target folder for all the fixtures that these tests build.
fn fixture_target_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("t1074-fixture-target")
}

fn library_extension() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    }
}

/// Copy a Rust fixture of `examples/fixtures` into a new folder. The path of
/// this repository goes in place of the `__WORKSPACE__` placeholder of a
/// template fixture. `extra_lib` goes at the end of `src/lib.rs`.
fn stage_rust_fixture(fixture: &str, extra_lib: &str) -> (tempfile::TempDir, PathBuf) {
    let root = workspace_root();
    let source = root.join("examples/fixtures").join(fixture);
    let stage = tempfile::TempDir::new().expect("tempdir");
    let pkg = stage.path().join(fixture);
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    let cargo = std::fs::read_to_string(source.join("Cargo.toml"))
        .unwrap()
        .replace("__WORKSPACE__", &root.display().to_string());
    std::fs::write(pkg.join("Cargo.toml"), cargo).unwrap();
    std::fs::copy(source.join("package.toml"), pkg.join("package.toml")).unwrap();
    let mut lib = std::fs::read_to_string(source.join("src/lib.rs")).unwrap();
    lib.push_str(extra_lib);
    std::fs::write(pkg.join("src/lib.rs"), lib).unwrap();
    (stage, pkg)
}

/// Build a Rust fixture of `examples/fixtures` and return its library.
fn fixture_library(fixture: &str) -> Vec<u8> {
    let in_place = workspace_root().join("examples/fixtures").join(fixture);
    let is_template = std::fs::read_to_string(in_place.join("Cargo.toml"))
        .expect("fixture Cargo.toml")
        .contains("__WORKSPACE__");
    // A template fixture is built from a copy with the placeholder replaced.
    let staged = is_template.then(|| stage_rust_fixture(fixture, ""));
    let dir = match &staged {
        Some((_keep, pkg)) => pkg.clone(),
        None => in_place,
    };
    let status = Command::new("cargo")
        .args(["build", "--lib"])
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", fixture_target_dir())
        .status()
        .expect("spawn cargo build for the fixture");
    assert!(status.success(), "build of fixture {fixture} failed");
    let path = fixture_target_dir().join("debug").join(format!(
        "lib{}.{}",
        fixture.replace('-', "_"),
        library_extension()
    ));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Pack a fixture of `examples/fixtures` and return the archive bytes.
fn fixture_archive(fixture: &str) -> Vec<u8> {
    let dir = workspace_root().join("examples/fixtures").join(fixture);
    pack_dir(&dir)
}

fn pack_dir(dir: &Path) -> Vec<u8> {
    let out = tempfile::TempDir::new().expect("tempdir");
    let archive = out.path().join("package.cloacina");
    fidius_core::package::pack_package(dir, Some(&archive)).expect("pack the package");
    std::fs::read(&archive).expect("read the archive")
}

/// Run the compiler in describe mode with a cleared environment, as the
/// compiler runs it, and return the document.
fn describe_in_child(input_flag: &str, input: &Path) -> PackageDescription {
    let out_dir = tempfile::TempDir::new().expect("tempdir");
    let out = out_dir.path().join("description.json");
    let mut cmd = Command::new(compiler_bin());
    cmd.env_clear();
    for key in ["PATH", "HOME", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let output = cmd
        .arg("describe")
        .arg(input_flag)
        .arg(input)
        .arg("--out")
        .arg(&out)
        .output()
        .expect("spawn the describe child");
    assert!(
        output.status.success(),
        "describe child failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(&out).expect("the child wrote the document");
    serde_json::from_slice(&bytes).expect("the document parses")
}

fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).expect("serialize")
}

/// Sort a list of wire entries by their `name`, as JSON.
fn by_name<T: serde::Serialize>(entries: &[T]) -> Vec<serde_json::Value> {
    let mut values: Vec<serde_json::Value> = entries.iter().map(json).collect();
    values.sort_by_key(|v| v["name"].as_str().unwrap_or_default().to_string());
    values
}

// ---------------------------------------------------------------------------
// The document equals today's in-process read
// ---------------------------------------------------------------------------

/// For a Rust library: each field of the document of the child equals what
/// the package loader and the task registrar read. They open the library in
/// this process, as the compiler and the reconciler do today.
#[tokio::test]
#[serial]
async fn rust_document_equals_the_in_process_read() {
    let mut documents = BTreeMap::new();
    for fixture in ["mixed-rust", "fleet-pools-rust"] {
        let library = fixture_library(fixture);
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(format!("package.{}", library_extension()));
        std::fs::write(&path, &library).unwrap();

        let doc = describe_in_child("--library", &path);
        assert_eq!(doc.format_version, PACKAGE_DESCRIPTION_VERSION);
        assert_eq!(doc.language, "rust");
        assert!(doc.python.is_none());

        // What the registry stores today (`extract_metadata`).
        let loader = PackageLoader::new().unwrap();
        let legacy = loader.extract_metadata(&library).await.unwrap();
        assert_eq!(doc.package_name, legacy.package_name);
        assert_eq!(doc.workflow_name, legacy.workflow_name);
        assert_eq!(doc.description, legacy.description);
        assert_eq!(doc.author, legacy.author);
        assert_eq!(doc.architecture, legacy.architecture);
        assert_eq!(doc.graph_data, legacy.graph_data);
        assert_eq!(doc.workflow_triggers, legacy.workflow_triggers);
        assert_eq!(doc.declared_params, legacy.declared_params);
        assert_eq!(doc.declared_surfaces, legacy.declared_surfaces);

        // What the reconciler's load steps read today.
        let triggers = loader.extract_trigger_metadata(&library).await.unwrap();
        let reactors = loader.extract_reactor_metadata(&library).await.unwrap();
        let graph = loader.extract_graph_metadata(&library).await.unwrap();
        let triggerless = loader
            .extract_triggerless_graph_metadata(&library)
            .await
            .unwrap();
        let constructors = loader.extract_constructor_metadata(&library).await.unwrap();
        assert_eq!(json(&doc.triggers), json(&triggers));
        assert_eq!(json(&doc.reactors), json(&reactors));
        assert_eq!(json(&doc.graph), json(&graph));
        assert_eq!(json(&doc.triggerless_graphs), json(&triggerless));
        assert_eq!(json(&doc.constructors), json(&constructors));

        // The tasks, as the task registrar loads them into a runtime: this is
        // where the scheduler and the fleet read trigger rules, the retry
        // policy, the time limit and the placement today.
        let runtime = Arc::new(Runtime::empty());
        let registrar = TaskRegistrar::new().unwrap();
        let namespaces = registrar
            .register_package_tasks("t1074", &library, &legacy, Some("public"), &runtime)
            .await
            .unwrap();
        assert_eq!(doc.tasks.len(), legacy.tasks.len());
        assert_eq!(doc.tasks.len(), namespaces.len());
        for (task, old) in doc.tasks.iter().zip(&legacy.tasks) {
            assert_eq!(task.index, old.index);
            assert_eq!(task.id, old.local_id);
            assert_eq!(task.namespaced_id_template, old.namespaced_id_template);
            assert_eq!(task.dependencies, old.dependencies);
            assert_eq!(task.description, old.description);
            assert_eq!(task.source_location, old.source_location);

            let ns = namespaces
                .iter()
                .find(|ns| ns.task_id == task.id)
                .expect("the registrar loaded the task");
            let loaded = runtime.get_task(ns).expect("task in the runtime");
            let loaded_deps: Vec<String> = loaded
                .dependencies()
                .iter()
                .map(|d| d.task_id.clone())
                .collect();
            assert_eq!(task.dependencies, loaded_deps, "{}", task.id);
            assert_eq!(task.trigger_rules, loaded.trigger_rules(), "{}", task.id);
            assert_eq!(task.retry_policy, loaded.retry_policy(), "{}", task.id);
            assert_eq!(
                task.timeout_seconds,
                loaded.timeout().map(|d| d.as_secs()),
                "{}",
                task.id
            );
            assert_eq!(
                task.requires_handle,
                loaded.requires_handle(),
                "{}",
                task.id
            );
            assert_eq!(task.placement(), loaded.placement(), "{}", task.id);
        }
        documents.insert(fixture, doc);
    }

    // The fixtures are not empty where the comparison above could pass on two
    // empty values.
    let mixed = &documents["mixed-rust"];
    assert_eq!(mixed.workflow_name, "mixed_workflow");
    assert_eq!(mixed.workflow_triggers, vec!["mixed_trigger"]);
    assert_eq!(mixed.triggers.len(), 1);
    assert_eq!(mixed.triggers[0].name, "mixed_trigger");
    assert_eq!(mixed.triggers[0].workflow_name, "mixed_workflow");
    assert_eq!(mixed.triggers[0].poll_interval, "5000ms");
    assert!(mixed.triggers[0].cron_expression.is_none());
    assert_eq!(mixed.reactors.len(), 1);
    assert_eq!(mixed.reactors[0].name, "mixed_reactor");
    assert_eq!(mixed.reactors[0].accumulators[0].name, "alpha");
    let graph = mixed.graph.as_ref().expect("the reactor-bound graph");
    assert_eq!(graph.trigger_reactor.as_deref(), Some("mixed_reactor"));
    let params: Vec<&str> = mixed
        .declared_params
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(params, vec!["signal_id", "window_ms"]);
    assert!(!mixed.declared_surfaces.is_empty());
    assert_eq!(mixed.tasks.len(), 1);
    assert!(mixed.graph_data.is_some());

    let pools = &documents["fleet-pools-rust"];
    let big = pools.tasks.iter().find(|t| t.id == "big").expect("big");
    assert_eq!(big.pool.as_deref(), Some("large"));
    assert_eq!(big.cpu.as_deref(), Some("1"));
    assert_eq!(big.memory.as_deref(), Some("24Gi"));
    assert_eq!(big.retry_policy.max_attempts, 0);
    let small = pools.tasks.iter().find(|t| t.id == "small").expect("small");
    assert!(small.placement().is_default());
}

/// CLOACINA-T-1209: each read of a library refuses a library of another
/// plugin interface version, with the error of the task read. The graph
/// reads do the same. A loader set to another version stands for a library
/// of another version.
#[tokio::test]
#[serial]
async fn every_library_read_refuses_another_plugin_interface() {
    use cloacina::fleet::PLUGIN_INTERFACE_VERSION;
    use cloacina::registry::error::LoaderError;
    use cloacina::registry::plugin_interface::interface_mismatch;

    let library = fixture_library("mixed-rust");
    let other = PLUGIN_INTERFACE_VERSION + 1;
    let expected = interface_mismatch(PLUGIN_INTERFACE_VERSION, other);
    let refused = |what: &str, result: Result<(), LoaderError>| match result {
        Err(LoaderError::LibraryLoad { error, .. }) => {
            assert_eq!(error, expected, "{what}");
        }
        Err(e) => panic!("{what}: another error than the mismatch: {e}"),
        Ok(()) => panic!("{what}: a library of another interface was read"),
    };
    let loader = || {
        PackageLoader::new()
            .unwrap()
            .loading_plugin_interface(other)
    };

    refused(
        "extract_metadata",
        loader().extract_metadata(&library).await.map(drop),
    );
    refused(
        "extract_graph_metadata",
        loader().extract_graph_metadata(&library).await.map(drop),
    );
    refused(
        "extract_triggerless_graph_metadata",
        loader()
            .extract_triggerless_graph_metadata(&library)
            .await
            .map(drop),
    );
    refused(
        "extract_reactor_metadata",
        loader().extract_reactor_metadata(&library).await.map(drop),
    );
    refused(
        "extract_trigger_metadata",
        loader().extract_trigger_metadata(&library).await.map(drop),
    );
    refused(
        "extract_constructor_metadata",
        loader()
            .extract_constructor_metadata(&library)
            .await
            .map(drop),
    );

    // The same library is read by a loader of its own version.
    let own = PackageLoader::new().unwrap();
    assert!(
        own.extract_graph_metadata(&library)
            .await
            .unwrap()
            .is_some()
    );
}

/// For Python packages: each field of the document of the child equals what
/// the reconciler reads today. The reconciler reads it after it imports the
/// package in its own process.
#[test]
#[serial]
fn python_document_equals_the_in_process_read() {
    let mut documents = BTreeMap::new();
    for fixture in ["demo-py-workflow", "demo-py-cron"] {
        let archive = fixture_archive(fixture);
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("package.cloacina");
        std::fs::write(&path, &archive).unwrap();

        let doc = describe_in_child("--python-archive", &path);
        assert_eq!(doc.format_version, PACKAGE_DESCRIPTION_VERSION);
        assert_eq!(doc.language, "python");
        assert_eq!(doc.package_name, fixture);

        // Today: the server imports the package into its runtime and reads
        // the runtime back.
        let source = cloacina_workflow_plugin::unpack_limit::unpack_package(
            &path,
            &dir.path().join("source"),
        )
        .unwrap();
        let manifest = cloacina_workflow_plugin::manifest::load_resolved_manifest(&source).unwrap();
        let runtime = Arc::new(Runtime::empty());
        let python = cloacina_python::CloacinaPythonRuntime;
        let loaded = python
            .load_workflow_package(
                &archive,
                None,
                &dir.path().join("staging"),
                "public",
                &runtime,
            )
            .unwrap();
        let none = HashSet::new();
        let view = python_load_view(
            &runtime,
            fixture,
            &none,
            &none,
            &none,
            &manifest.metadata.accumulators,
        );

        assert_eq!(doc.workflow_name, loaded.workflow_name);
        assert_eq!(doc.description, manifest.metadata.description);
        assert_eq!(doc.author, manifest.metadata.author);
        assert_eq!(by_name(&doc.triggers), by_name(&view.triggers));
        assert_eq!(by_name(&doc.reactors), by_name(&view.reactors));
        assert_eq!(json(&doc.graph), json(&view.graph));
        let python_part = doc.python.as_ref().expect("the Python part");
        assert_eq!(python_part.entry_module, manifest.metadata.entry_module);
        assert_eq!(
            python_part.requires_python,
            manifest.metadata.requires_python
        );
        assert_eq!(python_part.python_version, python.python_version());

        // The task list: what `persist_task_graph` writes at load today, and
        // what the scheduler and the fleet read from the loaded task.
        assert_eq!(doc.tasks.len(), loaded.tasks.len());
        assert_eq!(doc.tasks.len(), loaded.task_namespaces.len());
        for node in &loaded.tasks {
            let task = doc
                .tasks
                .iter()
                .find(|t| t.id == node.id)
                .unwrap_or_else(|| panic!("task {} is not in the document", node.id));
            assert_eq!(task.dependencies, node.dependencies, "{}", node.id);
            let ns = loaded
                .task_namespaces
                .iter()
                .find(|ns| ns.task_id == node.id)
                .unwrap();
            let in_process = runtime.get_task(ns).expect("task in the runtime");
            assert_eq!(
                task.trigger_rules,
                in_process.trigger_rules(),
                "{}",
                node.id
            );
            assert_eq!(task.retry_policy, in_process.retry_policy(), "{}", node.id);
            assert_eq!(
                task.timeout_seconds,
                in_process.timeout().map(|d| d.as_secs()),
                "{}",
                node.id
            );
            assert_eq!(
                task.requires_handle,
                in_process.requires_handle(),
                "{}",
                node.id
            );
            assert_eq!(task.placement(), in_process.placement(), "{}", node.id);
            assert_eq!(
                task.namespaced_id_template,
                format!(
                    "{{tenant}}::{}::{}::{}",
                    fixture, loaded.workflow_name, node.id
                )
            );
        }
        documents.insert(fixture, doc);
    }

    let workflow = &documents["demo-py-workflow"];
    assert_eq!(workflow.workflow_name, "demo_py_workflow");
    // The document lists a Python package's tasks by id, with the index in
    // that order: the import reports them in no fixed order.
    let ids: Vec<&str> = workflow.tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["finish", "prepare", "transform", "validate"]);
    let indexes: Vec<u32> = workflow.tasks.iter().map(|t| t.index).collect();
    assert_eq!(indexes, vec![0, 1, 2, 3]);
    let finish = workflow.tasks.iter().find(|t| t.id == "finish").unwrap();
    let mut deps = finish.dependencies.clone();
    deps.sort();
    assert_eq!(deps, vec!["transform", "validate"]);
    assert!(workflow.triggers.is_empty());
    assert!(workflow.graph_data.is_some());

    let cron = &documents["demo-py-cron"];
    assert_eq!(cron.triggers.len(), 1);
    assert_eq!(cron.triggers[0].name, "demo_py_cron_trigger");
    assert_eq!(cron.triggers[0].workflow_name, "demo_py_cron_workflow");
    assert_eq!(
        cron.triggers[0].cron_expression.as_deref(),
        Some("*/15 * * * * *")
    );
    let audit = cron.tasks.iter().find(|t| t.id == "py_audit").unwrap();
    assert_ne!(
        audit.trigger_rules,
        serde_json::json!({"type": "Always"}),
        "py_audit has a trigger rule"
    );
}

/// For a Python computation graph package: the reactor and graph of the
/// document equal what the reconciler reads today. That is the runtime walk,
/// and the graph declaration that it gives its scheduler.
#[test]
#[serial]
fn python_graph_document_equals_the_in_process_read() {
    for fixture in ["demo-py-graph", "demo-py-state"] {
        python_graph_document_equals_the_in_process_read_of(fixture);
    }
}

fn python_graph_document_equals_the_in_process_read_of(fixture: &str) {
    let archive = fixture_archive(fixture);
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("package.cloacina");
    std::fs::write(&path, &archive).unwrap();

    let doc = describe_in_child("--python-archive", &path);
    assert_eq!(doc.language, "python");
    assert!(doc.tasks.is_empty());
    assert!(doc.workflow_name.is_empty());

    let source =
        cloacina_workflow_plugin::unpack_limit::unpack_package(&path, &dir.path().join("source"))
            .unwrap();
    let manifest = cloacina_workflow_plugin::manifest::load_resolved_manifest(&source).unwrap();
    let runtime = Arc::new(Runtime::empty());
    let python = cloacina_python::CloacinaPythonRuntime;
    let declaration = python
        .load_cg_package(
            &archive,
            None,
            &dir.path().join("staging"),
            "public",
            manifest.metadata.graph_name.as_deref().unwrap(),
            manifest.metadata.entry_module.as_deref().unwrap(),
            &manifest.metadata.accumulators,
            &runtime,
        )
        .unwrap()
        .expect("the graph declaration");
    let none = HashSet::new();
    let view = python_load_view(
        &runtime,
        fixture,
        &none,
        &none,
        &none,
        &manifest.metadata.accumulators,
    );

    let (graph_name, reactor_name, accumulator, kind) = match fixture {
        "demo-py-graph" => (
            "demo_py_graph",
            "demo_py_graph_rx",
            "py_alpha",
            "passthrough",
        ),
        _ => ("demo_py_state", "demo_py_state_rx", "py_window", "state"),
    };
    assert_eq!(doc.format_version, PACKAGE_DESCRIPTION_VERSION);
    assert_eq!(by_name(&doc.reactors), by_name(&view.reactors));
    assert_eq!(by_name(&doc.triggers), by_name(&view.triggers));
    assert_eq!(doc.reactors.len(), 1);
    assert_eq!(doc.reactors[0].name, reactor_name);
    assert_eq!(doc.reactors[0].reaction_mode, "when_any");
    assert_eq!(doc.reactors[0].accumulators[0].name, accumulator);
    assert_eq!(doc.reactors[0].accumulators[0].accumulator_type, kind);

    assert!(doc.constructors.is_empty());
    let graph = doc.graph.as_ref().expect("the graph");
    assert_graph_entry(
        fixture,
        graph,
        &declaration,
        &view,
        graph_name,
        reactor_name,
        kind,
    );
}

/// The graph entry of the document of `fixture` agrees with its in-process
/// load: the name, the reactor, the input strategy, the accumulators and the
/// topology of the declaration, and the graph of the runtime walk.
fn assert_graph_entry(
    fixture: &str,
    graph: &cloacina_workflow_plugin::GraphPackageMetadata,
    declaration: &cloacina::computation_graph::scheduler::ComputationGraphDeclaration,
    view: &cloacina::registry::package_description::PythonLoadView,
    graph_name: &str,
    reactor_name: &str,
    kind: &str,
) {
    assert_eq!(graph.graph_name, declaration.name);
    assert_eq!(graph.graph_name, graph_name);
    assert_eq!(graph.trigger_reactor, declaration.reactor_name);
    assert_eq!(graph.trigger_reactor.as_deref(), Some(reactor_name));
    // CLOACINA-T-1078: the strategy the declaration runs with, and each
    // accumulator with the kind and config the in-process load spawns for
    // the graph's reactor.
    let strategy = match declaration.reactor.strategy {
        cloacina::reactor::runtime::InputStrategy::Sequential => "sequential",
        cloacina::reactor::runtime::InputStrategy::Latest => "latest",
    };
    assert_eq!(graph.input_strategy, strategy);
    assert_eq!(
        json(&graph.accumulators),
        json(&view.reactors[0].accumulators),
        "{fixture}: the graph's accumulators are its reactor's"
    );
    assert_eq!(graph.accumulators[0].accumulator_type, kind);
    let declared: Vec<&str> = declaration
        .accumulators
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    let described: Vec<&str> = graph.accumulators.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(described, declared);
    // The topology of the declaration, as JSON (key order aside).
    let topology = |text: &Option<String>| -> serde_json::Value {
        serde_json::from_str(text.as_deref().expect("a topology")).expect("topology JSON")
    };
    assert_eq!(
        topology(&graph.graph_data_json),
        topology(&declaration.topology)
    );
    // Where the runtime walk has the graph, the rest of the entry is its.
    if let Some(walked) = &view.graph {
        assert_eq!(graph.graph_name, walked.graph_name);
        assert_eq!(graph.reaction_mode, walked.reaction_mode);
        assert_eq!(json(&graph.accumulators), json(&walked.accumulators));
        assert_eq!(graph.trigger_reactor, walked.trigger_reactor);
    }
}

// ---------------------------------------------------------------------------
// Through the compiler's build and registry (SQLite)
// ---------------------------------------------------------------------------

#[cfg(feature = "sqlite")]
mod through_the_compiler {
    use super::*;
    use cloacina::dal::PackageBlobStore;
    use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
    use cloacina_compiler::{BuildOutcome, BuildRlimits, CompilerConfig, describe_pass};
    use std::time::Duration;

    type Registry = WorkflowRegistryImpl<PackageBlobStore>;

    async fn sqlite_registry() -> Registry {
        sqlite_registry_and_dal().await.0
    }

    async fn sqlite_registry_and_dal() -> (Registry, cloacina::dal::DAL) {
        let db = cloacina::database::test_database().await;
        let storage = PackageBlobStore::new(db.clone());
        let dal = cloacina::dal::DAL::new(db.clone());
        (
            WorkflowRegistryImpl::new(storage, db).expect("registry"),
            dal,
        )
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
            heartbeat_interval: Duration::from_secs(5),
            stale_threshold: Duration::from_secs(30),
            sweep_interval: Duration::from_secs(15),
            cargo_flags: vec!["build".to_string(), "--lib".to_string()],
            tmp_root: Some(home.join("build-tmp")),
            cargo_target_dir: Some(fixture_target_dir()),
            build_timeout: Duration::from_secs(1200),
            vendor_dir: None,
            dev_workspace: None,
            allow_local_paths: vec![workspace_root()],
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
            builder_key: Default::default(),
            authors: Default::default(),
        }
    }

    /// A stand-in for the describe program: a shell script. A child process
    /// writes it, so that no write handle of it leaks into a child that a
    /// parallel test thread forks. Else Linux refuses to run it with "Text file
    /// busy" (CLOACINA-T-1415).
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::io::Write;
        use std::process::Stdio;
        let path = dir.join(name);
        let mut child = Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success(), "write {}", path.display());
        path
    }

    /// Register an archive and claim its build. It returns the package id.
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

    /// The compiler fixture, with load-time code that appends to `mark` the id
    /// of the process that opens the library.
    fn marking_package(mark: &Path) -> Vec<u8> {
        let load_time_code = format!(
            r#"
// Load-time code: runs in each process that opens this library.
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".init_array"))]
static T1074_MARK: extern "C" fn() = {{
    extern "C" fn mark() {{
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open({mark:?})
        {{
            let _ = writeln!(file, "{{}}", std::process::id());
        }}
    }}
    mark
}};
"#,
            mark = mark.display().to_string()
        );
        let (_stage, pkg) = stage_rust_fixture("compiler-happy-rust", &load_time_code);
        pack_dir(&pkg)
    }

    /// A build describes the package in a child process and stores the
    /// document. The load-time code of the library writes the id of each process
    /// that opens it. This process, which is the compiler here, is not one.
    #[tokio::test]
    #[serial]
    async fn build_describes_in_a_child_and_stores_the_document() {
        let home = tempfile::TempDir::new().unwrap();
        let mark = home.path().join("opened-by.txt");
        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, marking_package(&mark)).await;
        let config = test_config(home.path());

        let outcome = cloacina_compiler::execute_build(&registry, id, &config).await;
        let BuildOutcome::Success {
            artifact,
            task_docs,
            declared_params,
            declared_surfaces,
            document,
        } = outcome
        else {
            match outcome {
                BuildOutcome::Failed(reason) => panic!("the build failed: {reason}"),
                BuildOutcome::TimedOut { elapsed } => panic!("the build timed out: {elapsed:?}"),
                BuildOutcome::Success { .. } => unreachable!(),
            }
        };
        let document = document.expect("the build gives a document");
        assert!(!artifact.is_empty());
        assert_eq!(document.language, "rust");
        assert_eq!(document.workflow_name, "compiler_happy_workflow");
        assert_eq!(document.tasks.len(), 1);
        assert_eq!(document.tasks[0].id, "noop");
        assert_eq!(document.tasks[0].retry_policy.max_attempts, 0);

        registry
            .mark_build_success_described(
                id,
                artifact,
                &document,
                task_docs,
                declared_params,
                declared_surfaces,
            )
            .await
            .expect("record the build");

        // A process opened the library, and it was not this one.
        let opened_by = std::fs::read_to_string(&mark).expect("the library was opened");
        let pids: Vec<u32> = opened_by
            .lines()
            .map(|l| l.trim().parse().expect("a process id"))
            .collect();
        assert!(!pids.is_empty(), "no process opened the library");
        assert!(
            !pids.contains(&std::process::id()),
            "the compiler process ({}) opened the built library: {pids:?}",
            std::process::id()
        );

        // The document is stored, and the row's old metadata was filled from
        // it without opening the library.
        let stored = registry
            .get_package_description(id)
            .await
            .unwrap()
            .expect("the row");
        assert_eq!(stored.version, Some(PACKAGE_DESCRIPTION_VERSION));
        assert!(stored.describe_error.is_none());
        let stored_doc = stored.document.expect("the stored document");
        assert_eq!(json(&stored_doc), json(&document));

        let inspected = registry
            .inspect_package_by_id(id)
            .await
            .unwrap()
            .expect("the row");
        assert_eq!(inspected.build_status, "success");
        assert_eq!(inspected.metadata.workflow_name, "compiler_happy_workflow");
        assert_eq!(inspected.metadata.tasks, vec!["noop"]);
        assert!(inspected.describe_error.is_none());
        assert!(
            registry
                .list_undescribed_packages(10)
                .await
                .unwrap()
                .is_empty()
        );

        let after = std::fs::read_to_string(&mark).unwrap();
        assert!(
            !after
                .lines()
                .any(|l| l.trim() == std::process::id().to_string()),
            "recording the build opened the library in the compiler process"
        );
    }

    /// The child-process helper starts the describe child, so its environment
    /// is clear. The stand-in prints the environment that it got.
    #[tokio::test]
    #[serial]
    async fn describe_child_has_no_database_url() {
        use cloacina::packaging::build_child::CHILD_ENV_ALLOWLIST;

        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        let mut config = test_config(home.path());
        config.describe_program = Some(script(home.path(), "print-env", "env >&2\nexit 1"));

        let secrets = [
            (
                "DATABASE_URL",
                "postgres://user:secret@db.example.invalid/app",
            ),
            (
                "CLOACINA_DATABASE_URL",
                "postgres://user:secret@db.example.invalid/app",
            ),
            ("CLOACINA_SECRET_KEK", "kek"),
            ("CLOACINA_BUILDER_KEY", "builder"),
            ("CLOACINA_BOOTSTRAP_KEY", "bootstrap"),
            ("CLOACINA_T_1074_MARKER", "parent-only"),
        ];
        for (key, value) in secrets {
            // SAFETY: serial test; no other thread of this test reads the env.
            unsafe { std::env::set_var(key, value) };
        }
        let outcome = cloacina_compiler::execute_build(&registry, id, &config).await;
        for (key, _) in secrets {
            // SAFETY: as above.
            unsafe { std::env::remove_var(key) };
        }

        let BuildOutcome::Failed(reason) = outcome else {
            panic!("the stand-in exits 1, so the build must fail");
        };
        assert!(reason.contains("could not be described"), "{reason}");
        let printed: Vec<(&str, &str)> = reason
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            .collect();
        assert!(
            printed.iter().any(|(name, _)| *name == "PATH"),
            "the child's environment was not printed: {reason}"
        );
        // What the shell of the stand-in sets itself.
        let shell_own = ["PWD", "OLDPWD", "SHLVL", "_"];
        for (name, value) in &printed {
            assert!(
                !name.contains("DATABASE") && !value.contains("secret@"),
                "a database URL reached the describe child: {name}"
            );
            assert!(
                CHILD_ENV_ALLOWLIST.contains(name)
                    || shell_own.contains(name)
                    || *name == cloacina_workflow_plugin::unpack_limit::MAX_UNPACKED_BYTES_ENV,
                "{name} is in the describe child and on no list:\n{reason}"
            );
        }
        for (key, _) in secrets {
            assert!(
                !printed.iter().any(|(name, _)| name == &key),
                "{key} reached the describe child"
            );
        }
    }

    /// CLOACINA-T-1662, CLOACINA-T-1728: a relative path that leaves the
    /// package folder names a file of the compiler, and so does an absolute
    /// path. Cargo quotes a file that it cannot parse. The build fails before
    /// cargo reads the path, so the reason that the tenant reads holds nothing
    /// of the file. The operator can allow the folder of an absolute path: the
    /// build then reads it.
    #[tokio::test]
    #[serial]
    async fn a_package_cannot_name_a_file_of_the_compiler() {
        let home = tempfile::TempDir::new().unwrap();
        let private = home.path().canonicalize().unwrap().join("private");
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("Cargo.toml"), "password = marker-1662\n").unwrap();
        let config = test_config(home.path());
        let mut allows = test_config(home.path());
        allows.allow_local_paths.push(home.path().to_path_buf());
        let absolute = private.display().to_string();
        let relative = format!("{}{absolute}", "../".repeat(40));
        for (outside, config, read) in [
            (&relative, &allows, false),
            (&absolute, &config, false),
            (&absolute, &allows, true),
        ] {
            cannot_read_private(outside, config, read).await;
        }
    }

    /// Build a package whose provider, and one whose dependency, has the path
    /// `outside`. Both builds fail. `read`: the reason has the text of the
    /// `Cargo.toml` there.
    async fn cannot_read_private(outside: &str, config: &CompilerConfig, read: bool) {
        for (name, metadata, cargo) in [
            (
                "t1662-provider",
                format!(
                    "language = \"python\"\nentry_module = \"t.tasks\"\n\
                     [metadata.providers]\nprivate = {{ path = \"{outside}\" }}\n"
                ),
                None,
            ),
            (
                "t1662-dependency",
                "language = \"rust\"\n".to_string(),
                Some(format!(
                    "[package]\nname = \"t1662\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                     [dependencies]\nprivate = {{ path = \"{outside}\" }}\n"
                )),
            ),
        ] {
            let source = tempfile::TempDir::new().unwrap();
            let pkg = source.path().join(name);
            for folder in ["src", "workflow/t"] {
                std::fs::create_dir_all(pkg.join(folder)).unwrap();
            }
            std::fs::write(
                pkg.join("package.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\
                     interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
                     extension = \"cloacina\"\n\n[metadata]\nworkflow_name = \"t1662\"\n{metadata}"
                ),
            )
            .unwrap();
            std::fs::write(pkg.join("src/lib.rs"), "").unwrap();
            std::fs::write(
                pkg.join("workflow/t/tasks.py"),
                "import cloaca\n\n@cloaca.task(id=\"t\")\ndef t(context):\n    return context\n",
            )
            .unwrap();
            if let Some(cargo) = cargo {
                std::fs::write(pkg.join("Cargo.toml"), cargo).unwrap();
            }

            let mut registry = sqlite_registry().await;
            let id = register_and_claim(&mut registry, pack_dir(&pkg)).await;
            let outcome = cloacina_compiler::execute_build(&registry, id, config).await;
            let BuildOutcome::Failed(reason) = outcome else {
                panic!("{name}: the build must fail");
            };
            assert_eq!(reason.contains("marker-1662"), read, "{name}: {reason}");
            assert_eq!(
                reason.contains("`private` has the"),
                !read,
                "{name}: {reason}"
            );
        }
    }

    /// CLOACINA-T-1733: the hard limits of the compiler are lower than the
    /// limits of a build child. The describe child starts with the hard limits.
    ///
    /// A hard limit cannot go up again, so the test runs itself in a process of
    /// its own with low limits: the `ulimit` of a shell sets them.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial]
    async fn a_describe_child_starts_with_the_low_hard_limits_of_the_compiler() {
        const INNER: &str = "CLOACINA_T_1733_INNER";
        if std::env::var_os(INNER).is_none() {
            let name = "through_the_compiler::\
                        a_describe_child_starts_with_the_low_hard_limits_of_the_compiler";
            // Below the limits of `test_config`: 4096 open files, 16 GiB.
            let script =
                "ulimit -n 2048 && ulimit -d 8388608 && exec \"$0\" --exact \"$1\" --nocapture";
            let out = Command::new("bash")
                .args(["-c", script])
                .arg(std::env::current_exe().unwrap())
                .arg(name)
                .env(INNER, "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && text.contains("1 passed"),
                "{text}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        let outcome =
            cloacina_compiler::execute_build(&registry, id, &test_config(home.path())).await;
        if let BuildOutcome::Failed(reason) = outcome {
            panic!("the build failed: {reason}");
        }
    }

    /// The compiler kills a describe that passes its time limit, and the build
    /// fails with that reason. The row then reads `failed` with the error text.
    #[tokio::test]
    #[serial]
    async fn describe_past_its_time_limit_fails_the_build() {
        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        let mut config = test_config(home.path());
        config.describe_program = Some(script(home.path(), "sleeper", "sleep 60"));
        config.describe_timeout = Duration::from_secs(1);

        let started = std::time::Instant::now();
        let outcome = cloacina_compiler::execute_build(&registry, id, &config).await;
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(30),
            "the describe was not killed at its limit ({elapsed:?})"
        );
        let BuildOutcome::Failed(reason) = outcome else {
            panic!("a describe past its limit must fail the build, not leave it for a retry");
        };
        assert!(reason.contains("timed out"), "{reason}");
        assert!(reason.contains("--describe-timeout-s"), "{reason}");

        registry.mark_build_failed(id, &reason).await.unwrap();
        let inspected = registry
            .inspect_package_by_id(id)
            .await
            .unwrap()
            .expect("the row");
        assert_eq!(inspected.build_status, "failed");
        assert!(
            inspected
                .build_error
                .as_deref()
                .unwrap_or_default()
                .contains("timed out")
        );
    }

    /// A Python package goes through the build with the real describe child.
    /// The document has its task list at build time, and holds the source parse
    /// (params, docs).
    #[tokio::test]
    #[serial]
    async fn python_build_stores_the_document_with_the_task_list() {
        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        let config = test_config(home.path());

        let outcome = cloacina_compiler::execute_build(&registry, id, &config).await;
        let BuildOutcome::Success {
            artifact,
            task_docs,
            declared_params,
            declared_surfaces,
            document,
        } = outcome
        else {
            match outcome {
                BuildOutcome::Failed(reason) => panic!("the build failed: {reason}"),
                _ => panic!("the build did not finish"),
            }
        };
        assert!(artifact.is_empty(), "a Python package has no library");
        let document = document.expect("the build gives a document");
        assert_eq!(document.language, "python");
        assert_eq!(document.tasks.len(), 4);
        let params: Vec<&str> = document
            .declared_params
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(params, vec!["source_id", "batch_size"]);
        let prepare = document.tasks.iter().find(|t| t.id == "prepare").unwrap();
        assert!(
            prepare.doc_what.is_some(),
            "the docstring is in the document"
        );

        registry
            .mark_build_success_described(
                id,
                artifact,
                &document,
                task_docs,
                declared_params,
                declared_surfaces,
            )
            .await
            .unwrap();
        let stored = registry.get_package_description(id).await.unwrap().unwrap();
        assert_eq!(stored.document.expect("stored").tasks.len(), 4);
    }

    /// The pass describes packages built before the document existed from
    /// their stored build, with no publish and no build. They stay in service.
    /// A package that the child cannot describe gets a mark with the reason, and
    /// the pass does not try it again.
    #[tokio::test]
    #[serial]
    async fn packages_built_before_are_described_by_the_pass() {
        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let config = test_config(home.path());

        // A Python package, a Rust package and a package whose stored library
        // is not a library. Each is recorded the way a compiler before this
        // change recorded it: no document.
        let python_id =
            register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        registry
            .mark_build_success(python_id, Vec::new())
            .await
            .unwrap();

        let rust_library = fixture_library("mixed-rust");
        let rust_id = register_and_claim(&mut registry, fixture_archive("mixed-rust")).await;
        registry
            .mark_build_success(rust_id, rust_library)
            .await
            .unwrap();

        let broken_id =
            register_and_claim(&mut registry, fixture_archive("fleet-pools-rust")).await;
        registry
            .mark_build_success(broken_id, b"this is not a library".to_vec())
            .await
            .unwrap();

        let undescribed = registry.list_undescribed_packages(10).await.unwrap();
        assert_eq!(undescribed.len(), 3);
        assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 3);
        for id in [python_id, rust_id, broken_id] {
            let stored = registry.get_package_description(id).await.unwrap().unwrap();
            assert!(stored.document.is_none() && stored.version.is_none());
        }

        assert_eq!(describe_pass(&registry, &config).await, 3);

        let python = registry
            .get_package_description(python_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            python.describe_error.is_none(),
            "{:?}",
            python.describe_error
        );
        let python_doc = python.document.expect("the Python document");
        assert_eq!(python_doc.tasks.len(), 4);
        assert_eq!(python_doc.declared_params.len(), 2);

        let rust = registry
            .get_package_description(rust_id)
            .await
            .unwrap()
            .unwrap();
        assert!(rust.describe_error.is_none(), "{:?}", rust.describe_error);
        let rust_doc = rust.document.expect("the Rust document");
        assert_eq!(rust_doc.workflow_name, "mixed_workflow");
        assert_eq!(rust_doc.triggers.len(), 1);
        assert_eq!(rust_doc.reactors.len(), 1);

        let broken = registry
            .get_package_description(broken_id)
            .await
            .unwrap()
            .unwrap();
        assert!(broken.document.is_none());
        assert_eq!(broken.version, Some(PACKAGE_DESCRIPTION_VERSION));
        let reason = broken.describe_error.expect("the reason");
        assert!(reason.contains("could not be described"), "{reason}");

        // Nothing left service, and the mark is where the API reads it.
        for id in [python_id, rust_id, broken_id] {
            let inspected = registry.inspect_package_by_id(id).await.unwrap().unwrap();
            assert_eq!(inspected.build_status, "success");
            assert_eq!(inspected.describe_error.is_some(), id == broken_id);
        }
        let versions = registry
            .list_package_versions("fleet-pools-rust")
            .await
            .unwrap();
        assert_eq!(versions.len(), 1);
        assert!(versions[0].active);
        assert!(versions[0].describe_error.is_some());

        // The failed one is not tried again by the same compiler version.
        assert!(
            registry
                .list_undescribed_packages(10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 0);
        assert_eq!(describe_pass(&registry, &config).await, 0);
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1085: packages across a plugin interface change
    // -----------------------------------------------------------------------

    use cloacina::fleet::PLUGIN_INTERFACE_VERSION;
    use cloacina::registry::plugin_interface::interface_mismatch;
    use cloacina_compiler::interface_pass;

    /// Build the compiler fixture and record it in service, as a compiler from
    /// before the interface column did: with no interface.
    async fn built_with_no_interface(
        registry: &mut Registry,
        config: &CompilerConfig,
    ) -> uuid::Uuid {
        let (_stage, pkg) = stage_rust_fixture("compiler-happy-rust", "");
        let id = register_and_claim(registry, pack_dir(&pkg)).await;
        let outcome = cloacina_compiler::execute_build(registry, id, config).await;
        let BuildOutcome::Success { artifact, .. } = outcome else {
            panic!("the first build of the fixture failed");
        };
        registry.mark_build_success(id, artifact).await.unwrap();
        let status = registry.interface_status(id).await.unwrap().unwrap();
        assert_eq!(status.plugin_interface_version, None);
        id
    }

    /// A describe program that refuses each library as one of the interface
    /// before the interface of this build. When the caller gives `then`, the
    /// program runs it from the second call on.
    fn old_interface_describer(dir: &Path, then: Option<&Path>) -> PathBuf {
        let mismatch = interface_mismatch(PLUGIN_INTERFACE_VERSION - 1, PLUGIN_INTERFACE_VERSION);
        let refuse = format!("echo '{mismatch}' >&2\nexit 1");
        let body = match then {
            None => refuse,
            Some(program) => {
                let flag = dir.join("described-once");
                format!(
                    "if [ -f {flag} ]; then exec {program} \"$@\"; fi\n: > {flag}\n{refuse}",
                    flag = flag.display(),
                    program = program.display()
                )
            }
        };
        script(dir, "old-interface-describe", &body)
    }

    /// A Rust package built for another plugin interface can have a rebuild
    /// from kept source with that interface again. Here the describe child
    /// refuses both libraries as interface N-1, as for a package pinned to the
    /// old minor. The pass lists the package as needing a new build, with both
    /// versions and the step. It stays in service, and gets no second rebuild.
    #[tokio::test]
    #[serial]
    async fn a_rust_package_built_for_another_plugin_interface_is_listed_as_needing_a_new_build() {
        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let mut config = test_config(home.path());
        let id = built_with_no_interface(&mut registry, &config).await;

        config.describe_program = Some(old_interface_describer(home.path(), None));
        assert_eq!(interface_pass(&registry, &config).await, 1);

        let listed = registry.list_packages_needing_new_build().await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        let entry = &listed[0];
        assert_eq!(entry.id, id);
        assert_eq!(entry.package_name, "compiler-happy-rust");
        assert_eq!(entry.built_for, Some(PLUGIN_INTERFACE_VERSION - 1));
        let old = format!(
            "built for plugin interface {}",
            PLUGIN_INTERFACE_VERSION - 1
        );
        let new = format!("loads plugin interface {PLUGIN_INTERFACE_VERSION}");
        assert!(entry.reason.contains(&old), "{}", entry.reason);
        assert!(entry.reason.contains(&new), "{}", entry.reason);
        assert!(
            entry.reason.contains("publish the package again"),
            "{}",
            entry.reason
        );

        // In service, with the interface it was built for: dispatch sends it
        // to agents of that interface during a roll.
        let inspected = registry.inspect_package_by_id(id).await.unwrap().unwrap();
        assert_eq!(inspected.build_status, "success");
        let status = registry.interface_status(id).await.unwrap().unwrap();
        assert_eq!(
            status.plugin_interface_version,
            Some(PLUGIN_INTERFACE_VERSION - 1)
        );
        assert!(status.needs_new_build.is_some());

        // One try per interface version: the next pass does nothing.
        assert_eq!(interface_pass(&registry, &config).await, 0);
    }

    /// A Rust package with a stored library of another interface can have a
    /// rebuild from kept source with the interface of this build. The pass
    /// rebuilds it in place, and it runs with no publish. It is not on the
    /// list.
    #[tokio::test]
    #[serial]
    async fn a_rust_package_whose_rebuild_has_this_interface_runs_with_no_publish() {
        let home = tempfile::TempDir::new().unwrap();
        let (mut registry, dal) = sqlite_registry_and_dal().await;
        let mut config = test_config(home.path());
        let id = built_with_no_interface(&mut registry, &config).await;
        // The build of another target has the old interface too.
        let (name, version, target) = ("compiler-happy-rust", "0.1.0", "other-target");
        let packages = dal.workflow_packages();
        store_old_provider(&registry, name, Some(target)).await;
        assert!(
            registry
                .store_target_build(id, target, vec![1])
                .await
                .unwrap()
        );

        // The stored library is refused; the rebuilt one is described by the
        // real describe child.
        config.describe_program = Some(old_interface_describer(home.path(), Some(&compiler_bin())));
        assert_eq!(interface_pass(&registry, &config).await, 1);

        assert!(
            registry
                .list_packages_needing_new_build()
                .await
                .unwrap()
                .is_empty()
        );
        let status = registry.interface_status(id).await.unwrap().unwrap();
        assert_eq!(
            status.plugin_interface_version,
            Some(PLUGIN_INTERFACE_VERSION)
        );
        assert_eq!(status.needs_new_build, None);
        let inspected = registry.inspect_package_by_id(id).await.unwrap().unwrap();
        assert_eq!(inspected.build_status, "success");
        let stored = registry.get_package_description(id).await.unwrap().unwrap();
        assert!(stored.document.is_some());
        assert_eq!(interface_pass(&registry, &config).await, 0);

        // CLOACINA-T-1734: the compiler of the other target finds the package
        // again, because the build with the old interface is gone.
        let missing = packages
            .find_packages_missing_target_artifact(target, None, None)
            .await
            .unwrap();
        assert_eq!(missing.len(), 1);
        assert!(
            packages
                .get_providers_for_package(name, version, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A C library with the fidius registry of one plugin of ABI 600, as the
    /// library of a provider built with fidius 0.6.
    const OLD_PROVIDER_C: &str = r#"
#include <stdint.h>
struct descriptor {
    uint32_t size, abi;
    const char *interface;
    uint64_t hash;
    uint32_t version;
    uint64_t rest[64];
};
struct registry {
    char magic[8];
    uint32_t version, count;
    const struct descriptor *const *plugins;
};
static const struct descriptor plugin = {sizeof(struct descriptor), 600, "TaskConstructor", 1, 2, {0}};
static const struct descriptor *const plugins[] = {&plugin};
static const struct registry registry = {{'F', 'I', 'D', 'I', 'U', 'S', 0, 0}, 1, 1, plugins};
const struct registry *fidius_get_registry(void) { return &registry; }
"#;

    /// The archive of a native provider that was built with fidius 0.6.
    fn old_provider_archive() -> Vec<u8> {
        let dir = tempfile::TempDir::new().unwrap();
        let source = dir.path().join("old.c");
        std::fs::write(&source, OLD_PROVIDER_C).unwrap();
        let package = dir.path().join("package");
        std::fs::create_dir(&package).unwrap();
        let library = format!("libold_provider.{}", library_extension());
        let status = Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(package.join(&library))
            .arg(&source)
            .status()
            .expect("run cc");
        assert!(status.success(), "compile the old provider");
        std::fs::write(
            package.join("package.toml"),
            "[package]\nname = \"old-provider\"\nversion = \"0.1.0\"\n\
             interface = \"task-constructor\"\ninterface_version = 2\n\
             extension = \"cloacina\"\n\n[metadata]\n",
        )
        .unwrap();
        std::fs::write(
            package.join("provider.json"),
            serde_json::json!({
                "name": "old-provider",
                "version": "0.1.0",
                "component": library,
                "runtime": "native",
                "constructors": [],
            })
            .to_string(),
        )
        .unwrap();
        // The library is almost all zeros. A file with no pattern keeps the
        // archive under the limit of the unpack for compressed data.
        let filler: Vec<u8> = (0..4096)
            .flat_map(|_| *uuid::Uuid::new_v4().as_bytes())
            .collect();
        std::fs::write(package.join("filler"), filler).unwrap();
        pack_dir(&package)
    }

    /// Store the provider of [`old_provider_archive`] as a bundled provider of
    /// version 0.1.0 of `package`.
    async fn store_old_provider(registry: &Registry, package: &str, target: Option<&str>) {
        let row = (
            "old-provider".to_string(),
            "0.1.0".to_string(),
            "native".to_string(),
            old_provider_archive(),
        );
        registry
            .store_package_providers(package, "0.1.0", target, vec![row])
            .await
            .unwrap();
    }

    /// CLOACINA-T-1734: a rebuild of a package in service that fails its
    /// describe step does not change the providers that its agents load.
    #[tokio::test]
    #[serial]
    async fn a_build_that_fails_its_describe_stores_no_provider() {
        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let mut config = test_config(home.path());
        // The fixture is a template: put the path of this repository in it.
        let provider = stage_dir_with(
            &workspace_root()
                .join("examples/constructor-contract/native-reactive-provider-fixture"),
            "src/lib.rs",
            "",
        );
        let provider = provider.path();
        let manifest = provider.join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        let text = text.replace("__WORKSPACE__", &workspace_root().display().to_string());
        std::fs::write(&manifest, text).unwrap();
        config.allow_local_paths.push(provider.to_path_buf());
        let stage = stage_fixture_with(
            "demo-py-workflow",
            "package.toml",
            &format!(
                "\n[metadata.providers]\nnative-reactive-provider-fixture = {{ path = {:?} }}\n",
                provider.display().to_string()
            ),
        );
        let id = register_and_claim(&mut registry, pack_dir(stage.path())).await;

        config.describe_program = Some(old_interface_describer(home.path(), None));
        let outcome = cloacina_compiler::execute_build(&registry, id, &config).await;
        let BuildOutcome::Failed(reason) = outcome else {
            panic!("the describe step refuses the build");
        };
        assert!(reason.contains("plugin interface mismatch"), "{reason}");
        assert!(!registry.has_native_provider(id).await.unwrap());

        config.describe_program = Some(compiler_bin());
        let outcome = cloacina_compiler::execute_build(&registry, id, &config).await;
        assert!(matches!(outcome, BuildOutcome::Success { .. }));
        assert!(registry.has_native_provider(id).await.unwrap());
    }

    /// CLOACINA-T-1734: a Python package has no library, but the library of a
    /// native provider that it bundles has the fidius ABI of its build. The
    /// pass lists the package, with the provider and the step. Dispatch sends
    /// it only to agents of the old interface.
    #[tokio::test]
    #[serial]
    async fn a_python_package_with_an_old_native_provider_is_listed_as_needing_a_new_build() {
        let home = tempfile::TempDir::new().unwrap();
        let (mut registry, dal) = sqlite_registry_and_dal().await;
        let config = test_config(home.path());
        let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        registry.mark_build_success(id, Vec::new()).await.unwrap();
        store_old_provider(&registry, "demo-py-workflow", None).await;

        assert_eq!(interface_pass(&registry, &config).await, 1);

        let listed = registry.list_packages_needing_new_build().await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!((listed[0].id, listed[0].built_for), (id, Some(9)));
        let reason = &listed[0].reason;
        for part in [
            "built for plugin interface 9",
            "native provider 'old-provider' 0.1.0",
            "got 600, expected 700",
            "publish the package again",
        ] {
            assert!(reason.contains(part), "{part}: {reason}");
        }
        let inspected = registry.inspect_package_by_id(id).await.unwrap().unwrap();
        assert_eq!(inspected.build_status, "success");
        let dispatch = dal
            .workflow_packages()
            .get_active_dispatch("demo-py-workflow", None)
            .await
            .unwrap()
            .expect("in service");
        assert_eq!(dispatch.plugin_interface_version, Some(9));
        assert_eq!(dispatch.needs_new_build.as_ref(), Some(reason));
        assert_eq!(interface_pass(&registry, &config).await, 0);
    }

    /// When the stored library of a package opens with the interface of this
    /// build, the pass records the interface, with no rebuild. It records a
    /// Python package as checked. Neither one is on the list.
    #[tokio::test]
    #[serial]
    async fn a_package_of_this_interface_and_a_python_package_are_not_listed() {
        let home = tempfile::TempDir::new().unwrap();
        let mut registry = sqlite_registry().await;
        let config = test_config(home.path());
        let rust_id = built_with_no_interface(&mut registry, &config).await;
        let python_id =
            register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        registry
            .mark_build_success(python_id, Vec::new())
            .await
            .unwrap();

        assert_eq!(interface_pass(&registry, &config).await, 2);
        assert!(
            registry
                .list_packages_needing_new_build()
                .await
                .unwrap()
                .is_empty()
        );
        let rust = registry.interface_status(rust_id).await.unwrap().unwrap();
        assert_eq!(
            rust.plugin_interface_version,
            Some(PLUGIN_INTERFACE_VERSION)
        );
        let python = registry.interface_status(python_id).await.unwrap().unwrap();
        assert_eq!(python.plugin_interface_version, None);
        assert_eq!(interface_pass(&registry, &config).await, 0);
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1075: the server loads from the document only
    // -----------------------------------------------------------------------

    use cloacina::registry::{
        CronWorkflowRegistrar, PackageLoadMode, ReconcilerConfig, RegistryReconciler,
    };

    /// A cron registrar that records each schedule.
    #[derive(Default)]
    struct RecordedSchedules {
        cron: std::sync::Mutex<Vec<(String, String)>>,
        /// CLOACINA-T-1077: poll rows, as (trigger, workflow, interval ms).
        poll: std::sync::Mutex<Vec<(String, String, i32)>>,
    }

    #[async_trait::async_trait]
    impl CronWorkflowRegistrar for RecordedSchedules {
        async fn register_cron_workflow(
            &self,
            workflow_name: &str,
            cron_expression: &str,
            _timezone: &str,
        ) -> Result<String, String> {
            let mut cron = self.cron.lock().unwrap();
            cron.push((workflow_name.to_string(), cron_expression.to_string()));
            Ok(format!("schedule-{}", cron.len()))
        }
        async fn unregister_cron_workflow(&self, _schedule_id: &str) -> Result<(), String> {
            Ok(())
        }
        async fn register_poll_trigger(
            &self,
            trigger_name: &str,
            workflow_name: &str,
            poll_interval_ms: i32,
            _allow_concurrent: bool,
        ) -> Result<String, String> {
            let mut poll = self.poll.lock().unwrap();
            poll.push((
                trigger_name.to_string(),
                workflow_name.to_string(),
                poll_interval_ms,
            ));
            Ok(format!("poll-{}", poll.len()))
        }
    }

    /// A reconciler of the tenant `public` over `registry`, in `mode`, with its
    /// own empty runtime.
    fn reconciler(
        registry: Arc<Registry>,
        mode: PackageLoadMode,
        schedules: Arc<RecordedSchedules>,
    ) -> (RegistryReconciler, Arc<Runtime>) {
        reconciler_with_polls(
            registry,
            mode,
            schedules,
            cloacina::trigger::empty_poll_dispatcher_slot(),
        )
    }

    /// [`reconciler`], with the slot that gets the polls of its poll
    /// triggers.
    fn reconciler_with_polls(
        registry: Arc<Registry>,
        mode: PackageLoadMode,
        schedules: Arc<RecordedSchedules>,
        polls: cloacina::trigger::PollDispatcherSlot,
    ) -> (RegistryReconciler, Arc<Runtime>) {
        let config = ReconcilerConfig {
            default_tenant_id: "public".to_string(),
            package_load_mode: mode,
            ..ReconcilerConfig::default()
        };
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let runtime = Arc::new(Runtime::empty());
        let mut reconciler = RegistryReconciler::new(registry, config, rx)
            .expect("create the reconciler")
            .with_runtime(runtime.clone())
            .with_cron_registrar(schedules);
        reconciler.set_poll_dispatcher_slot(polls);
        (reconciler, runtime)
    }

    /// The process ids in a mark file. A file that is not there has none.
    fn marks(path: &Path) -> Vec<u32> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().parse().expect("a process id"))
            .collect()
    }

    /// Build `archive` through the compiler (the describe child), and record
    /// the build with its document.
    async fn build_and_record(
        registry: &mut Registry,
        archive: Vec<u8>,
        config: &CompilerConfig,
    ) -> uuid::Uuid {
        let id = register_and_claim(registry, archive).await;
        let outcome = cloacina_compiler::execute_build(registry, id, config).await;
        let BuildOutcome::Success {
            artifact,
            task_docs,
            declared_params,
            declared_surfaces,
            document,
        } = outcome
        else {
            match outcome {
                BuildOutcome::Failed(reason) => panic!("the build failed: {reason}"),
                _ => panic!("the build did not finish"),
            }
        };
        let document = document.expect("the build gives a document");
        registry
            .mark_build_success_described(
                id,
                artifact,
                &document,
                task_docs,
                declared_params,
                declared_surfaces,
            )
            .await
            .expect("record the build");
        id
    }

    /// Copy a fixture folder of `examples/fixtures`, with `extra` added to the
    /// end of the file `module` (a path in the fixture).
    fn stage_fixture_with(fixture: &str, module: &str, extra: &str) -> tempfile::TempDir {
        let source = workspace_root().join("examples/fixtures").join(fixture);
        stage_dir_with(&source, module, extra)
    }

    /// Copy the folder `source`, with `extra` at the end of its file `module`.
    fn stage_dir_with(source: &Path, module: &str, extra: &str) -> tempfile::TempDir {
        fn copy_dir(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy_dir(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), &target).unwrap();
                }
            }
        }
        let stage = tempfile::TempDir::new().unwrap();
        copy_dir(source, stage.path());
        let file = stage.path().join(module);
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(extra);
        std::fs::write(&file, text).unwrap();
        stage
    }

    /// CLOACINA-T-1645: the triggers of a Python graph module are in the document
    /// of its package, beside the graph.
    #[test]
    #[serial]
    fn a_python_graph_document_has_the_triggers_of_its_module() {
        let stage = stage_fixture_with(
            "demo-py-graph",
            "workflow/demo_py_graph/graph.py",
            "\n\n@cloaca.trigger(on=\"report\", cron=\"0 * * * *\")\n\
         def t1645_cron():\n    pass\n\n\n\
         @cloaca.trigger(on=\"report\", poll_interval=\"9s\")\n\
         def t1645_poll():\n    return cloaca.TriggerResult.skip()\n",
        );
        let archive = stage.path().join("package.cloacina");
        std::fs::write(&archive, pack_dir(stage.path())).unwrap();

        let doc = describe_in_child("--python-archive", &archive);
        let mut triggers: Vec<(&str, &str, Option<&str>)> = doc
            .triggers
            .iter()
            .map(|t| {
                (
                    t.name.as_str(),
                    t.workflow_name.as_str(),
                    t.cron_expression.as_deref(),
                )
            })
            .collect();
        triggers.sort_unstable();
        assert_eq!(
            triggers,
            vec![
                ("t1645_cron", "report", Some("0 * * * *")),
                ("t1645_poll", "report", None),
            ]
        );
        assert_eq!(doc.graph.expect("the graph").graph_name, "demo_py_graph");
    }

    /// CLOACINA-T-1731: the build of an upload refuses a Python module that
    /// uses `cloaca.WorkflowBuilder`, and says what to write. A version that is
    /// in service already gets its document from the pass, with the workflow of
    /// its manifest only.
    #[tokio::test]
    #[serial]
    async fn a_new_version_with_a_workflow_builder_is_refused() {
        let home = tempfile::TempDir::new().unwrap();
        let config = test_config(home.path());
        let stage = stage_fixture_with(
            "demo-py-workflow",
            "workflow/demo_py_workflow/tasks.py",
            "\n\nwith cloaca.WorkflowBuilder(\"t1731_more\"):\n\n    \
             @cloaca.task(id=\"extra\", dependencies=[])\n    \
             def extra(context):\n        return context\n",
        );
        let archive = pack_dir(stage.path());

        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, archive.clone()).await;
        let outcome = cloacina_compiler::execute_build(&registry, id, &config).await;
        let BuildOutcome::Failed(reason) = outcome else {
            panic!("the build accepts the builder");
        };
        for text in ["'t1731_more'", "workflow_name", "@cloaca.task"] {
            assert!(reason.contains(text), "no {text}: {reason}");
        }

        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, archive).await;
        registry.mark_build_success(id, Vec::new()).await.unwrap();
        assert_eq!(describe_pass(&registry, &config).await, 1);
        let stored = registry.get_package_description(id).await.unwrap().unwrap();
        assert!(
            stored.describe_error.is_none(),
            "{:?}",
            stored.describe_error
        );
        let document = stored.document.expect("the document");
        assert_eq!(document.tasks.len(), 4);
        assert!(document.tasks.iter().all(|task| task.id != "extra"));
    }

    /// CLOACINA-T-1732: a graph that the load drops does not fail the build. The
    /// stored version has the warning, and so has a version in service that the
    /// pass describes. The package loads from its document.
    #[tokio::test]
    #[serial]
    async fn a_dropped_python_graph_is_a_warning_of_the_version() {
        let graph = "\n\nwith cloaca.ComputationGraphBuilder(\n    \
             \"t1732_second\", reactor=_DemoReactor, graph={\"seen\": {\"inputs\": [\"py_alpha\"]}}\n\
             ):\n\n    @cloaca.node\n    def seen(py_alpha):\n        return {}\n";
        let two_graphs =
            stage_fixture_with("demo-py-graph", "workflow/demo_py_graph/graph.py", graph);
        // In a workflow package, the graph is in a module of its own: `package
        // pack` refuses it in the entry module.
        let with_workflow = stage_fixture_with(
            "demo-py-workflow",
            "workflow/demo_py_workflow/tasks.py",
            "\n\nfrom demo_py_workflow import graphs\n",
        );
        std::fs::copy(
            two_graphs.path().join("workflow/demo_py_graph/graph.py"),
            with_workflow
                .path()
                .join("workflow/demo_py_workflow/graphs.py"),
        )
        .unwrap();

        let home = tempfile::TempDir::new().unwrap();
        let config = test_config(home.path());
        for (stage, package, dropped) in [
            (&two_graphs, "demo-py-graph", &["t1732_second"][..]),
            (
                &with_workflow,
                "demo-py-workflow",
                &["demo_py_graph", "t1732_second"][..],
            ),
        ] {
            let archive = pack_dir(stage.path());
            let mut registry = sqlite_registry().await;
            build_and_record(&mut registry, archive.clone(), &config).await;
            assert_warnings(&registry, package, dropped).await;

            let mut registry = sqlite_registry().await;
            let id = register_and_claim(&mut registry, archive).await;
            registry.mark_build_success(id, Vec::new()).await.unwrap();
            assert_warnings(&registry, package, &[]).await;
            assert_eq!(describe_pass(&registry, &config).await, 1);
            assert_warnings(&registry, package, dropped).await;

            let (reconciler, _given, scheduler) =
                reconciler_with_graphs(Arc::new(registry), PackageLoadMode::MetadataOnly);
            let loaded = reconciler.reconcile().await.expect("reconcile");
            assert_eq!(loaded.packages_loaded, vec![id], "{loaded:?}");
            scheduler.shutdown_all().await;
        }
    }

    /// The one version of `package` has a warning for each graph of `dropped`,
    /// and no other one.
    async fn assert_warnings(registry: &Registry, package: &str, dropped: &[&str]) {
        let versions = registry.list_package_versions(package).await.unwrap();
        let warnings = &versions[0].warnings;
        assert_eq!(warnings.len(), dropped.len(), "{warnings:?}");
        for graph in dropped {
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(&format!("graph '{graph}' does not run"))),
                "{graph}: {warnings:?}"
            );
        }
    }

    /// With the metadata-only load, the reconciler in this process never opens
    /// the library of a tenant. The load-time code of the library appends the
    /// process id to a file. The file holds the id of the describe child, and
    /// never the id of this process. The reconciler registers the tasks and the
    /// workflow from the document. With the in-process load (single trust), this
    /// process opens the same package, as today.
    #[tokio::test]
    #[serial]
    async fn metadata_only_load_never_opens_the_library() {
        let home = tempfile::TempDir::new().unwrap();
        let mark = home.path().join("opened-by.txt");
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let id = build_and_record(&mut registry, marking_package(&mark), &config).await;
        let described_by = marks(&mark);
        assert!(!described_by.is_empty(), "the describe child opened it");
        assert!(!described_by.contains(&std::process::id()));
        let registry = Arc::new(registry);

        let (metadata_only, runtime) = reconciler(
            registry.clone(),
            PackageLoadMode::MetadataOnly,
            Arc::default(),
        );
        let result = metadata_only.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "{:?}",
            result.packages_failed
        );
        assert!(
            !marks(&mark).contains(&std::process::id()),
            "the server process opened the tenant's library"
        );
        let ns = cloacina::TaskNamespace::new(
            "public",
            "compiler-happy-rust",
            "compiler_happy_workflow",
            "noop",
        );
        let task = runtime.get_task(&ns).expect("the task, from the document");
        assert_eq!(task.retry_policy().max_attempts, 0);
        assert!(runtime.get_workflow("compiler_happy_workflow").is_some());

        // Single trust: today's in-process load opens it in this process.
        let (in_process, runtime) =
            reconciler(registry.clone(), PackageLoadMode::InProcess, Arc::default());
        let result = in_process.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "{:?}",
            result.packages_failed
        );
        assert!(
            marks(&mark).contains(&std::process::id()),
            "the in-process load opens the library here"
        );
        assert!(runtime.get_task(&ns).is_some());
    }

    /// With the metadata-only load, the reconciler never imports the Python
    /// package of a tenant, also with a Python runtime in the process. The
    /// import of the module appends the process id to a file. The file holds
    /// only the id of the describe child. The tasks, the workflow and the cron
    /// schedule come from the document. With the in-process load, this process
    /// imports the module.
    #[tokio::test]
    #[serial]
    async fn metadata_only_load_never_imports_the_python_package() {
        let home = tempfile::TempDir::new().unwrap();
        let mark = home.path().join("imported-by.txt");
        let import_mark = format!(
            "\n\nimport os as _t1075_os\nwith open({:?}, \"a\") as _t1075_f:\n    \
             _t1075_f.write(f\"{{_t1075_os.getpid()}}\\n\")\n",
            mark.display().to_string()
        );
        let stage = stage_fixture_with(
            "demo-py-cron",
            "workflow/demo_py_cron/tasks.py",
            &import_mark,
        );
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let id = build_and_record(&mut registry, pack_dir(stage.path()), &config).await;
        let described_by = marks(&mark);
        assert!(!described_by.is_empty(), "the describe child imported it");
        assert!(!described_by.contains(&std::process::id()));
        let registry = Arc::new(registry);
        cloacina::python_runtime::register_python_runtime(Arc::new(
            cloacina_python::CloacinaPythonRuntime,
        ));

        let schedules = Arc::new(RecordedSchedules::default());
        let (metadata_only, runtime) = reconciler(
            registry.clone(),
            PackageLoadMode::MetadataOnly,
            schedules.clone(),
        );
        let result = metadata_only.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "{:?}",
            result.packages_failed
        );
        assert!(
            !marks(&mark).contains(&std::process::id()),
            "the server process imported the tenant's package"
        );
        let workflow = runtime
            .get_workflow("demo_py_cron_workflow")
            .expect("the workflow, from the document");
        assert_eq!(workflow.get_task_ids().len(), 4);
        let audit = runtime
            .get_task(&cloacina::TaskNamespace::new(
                "public",
                "demo-py-cron",
                "demo_py_cron_workflow",
                "py_audit",
            ))
            .expect("py_audit");
        assert_ne!(audit.trigger_rules(), serde_json::json!({"type": "Always"}));
        assert_eq!(
            schedules.cron.lock().unwrap().as_slice(),
            &[(
                "demo_py_cron_workflow".to_string(),
                "*/15 * * * * *".to_string()
            )]
        );

        // Single trust: today's in-process load imports it in this process.
        let (in_process, _runtime) =
            reconciler(registry.clone(), PackageLoadMode::InProcess, Arc::default());
        let result = in_process.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "{:?}",
            result.packages_failed
        );
        assert!(
            marks(&mark).contains(&std::process::id()),
            "the in-process load imports the package here"
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1078: Python reactors and graphs from the document
    // -----------------------------------------------------------------------

    use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
    use cloacina::reactor::endpoints::EndpointRegistry;

    /// The parts that a reactor host got, in place of the graph runner of the
    /// server (CLOACINA-A-0024).
    #[derive(Default)]
    struct GivenToTheRunner(std::sync::Mutex<Vec<cloacina::reactor::host::HostedReactorPart>>);

    #[async_trait::async_trait]
    impl cloacina::reactor::host::ReactorHost for GivenToTheRunner {
        async fn assign(
            &self,
            _tenant: &str,
            part: cloacina::reactor::host::HostedReactorPart,
        ) -> Result<(), String> {
            self.0.lock().unwrap().push(part);
            Ok(())
        }

        async fn remove_package(&self, _tenant: &str, _package_name: &str) -> Result<(), String> {
            Ok(())
        }
    }

    /// `reconciler` with a graph scheduler of its own, and a reactor host in
    /// place of the graph runner.
    fn reconciler_with_graphs(
        registry: Arc<Registry>,
        mode: PackageLoadMode,
    ) -> (
        RegistryReconciler,
        Arc<GivenToTheRunner>,
        Arc<ComputationGraphScheduler>,
    ) {
        let (reconciler, _runtime) = reconciler(registry, mode, Arc::default());
        let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
        let host = Arc::new(GivenToTheRunner::default());
        let mut reconciler = reconciler.with_graph_scheduler(scheduler.clone());
        reconciler.set_reactor_host(Some(host.clone()));
        (reconciler, host, scheduler)
    }

    /// The Python code that appends the id of the importing process to
    /// `mark`.
    fn import_mark(mark: &Path) -> String {
        format!(
            "\n\nimport os as _t1078_os\nwith open({:?}, \"a\") as _t1078_f:\n    \
             _t1078_f.write(f\"{{_t1078_os.getpid()}}\\n\")\n",
            mark.display().to_string()
        )
    }

    async fn stored_document(registry: &Registry, id: uuid::Uuid) -> PackageDescription {
        registry
            .get_package_description(id)
            .await
            .unwrap()
            .expect("the row")
            .document
            .expect("a document")
    }

    /// A Python graph package loads on a metadata-only server, and the server
    /// process never imports its module. The mark holds only the id of the
    /// describe child. The reactor and the graph go to the graph runner. The
    /// scheduler of this process holds no part of them.
    #[tokio::test]
    #[serial]
    async fn metadata_only_load_never_imports_the_python_graph_package() {
        let home = tempfile::TempDir::new().unwrap();
        let mark = home.path().join("imported-by.txt");
        let stage = stage_fixture_with(
            "demo-py-graph",
            "workflow/demo_py_graph/graph.py",
            &import_mark(&mark),
        );
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let id = build_and_record(&mut registry, pack_dir(stage.path()), &config).await;
        let described_by = marks(&mark);
        assert!(!described_by.is_empty(), "the describe child imported it");
        assert!(!described_by.contains(&std::process::id()));

        let document = stored_document(&registry, id).await;
        assert_eq!(document.format_version, PACKAGE_DESCRIPTION_VERSION);
        let graph = document.graph.as_ref().expect("the graph");
        assert_eq!(graph.accumulators[0].name, "py_alpha");
        assert_eq!(graph.accumulators[0].accumulator_type, "passthrough");

        let registry = Arc::new(registry);
        cloacina::python_runtime::register_python_runtime(Arc::new(
            cloacina_python::CloacinaPythonRuntime,
        ));

        let (metadata_only, given, scheduler) =
            reconciler_with_graphs(registry.clone(), PackageLoadMode::MetadataOnly);
        let result = metadata_only.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "{:?}",
            result.packages_failed
        );
        assert!(
            !marks(&mark).contains(&std::process::id()),
            "the server process imported the tenant's package"
        );
        assert!(scheduler.list_graphs().await.is_empty());
        let given = given.0.lock().unwrap().clone();
        let graph = given
            .iter()
            .find_map(|part| part.graph.as_ref())
            .expect("the graph, from the document");
        assert_eq!(graph.graph_name, "demo_py_graph");
        let accumulators: Vec<&str> = graph.accumulators.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(accumulators, vec!["py_alpha"]);
        scheduler.shutdown_all().await;
        // No in-process load here: an import in this process would leave the
        // module in `sys.modules`, and the read of the same fixture by
        // `python_graph_document_equals_the_in_process_read` would then
        // register nothing. The describe child's mark above shows the import
        // writes the mark; `metadata_only_load_never_imports_the_python_package`
        // shows the in-process load makes it here.
    }

    /// A row can have a document of an older format. The pass of the compiler
    /// gives it a document of this format, in place, with no publish. The
    /// package then loads.
    #[tokio::test]
    #[serial]
    async fn the_pass_describes_a_document_of_an_older_format_again() {
        let home = tempfile::TempDir::new().unwrap();
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let as_format_1 = |mut document: PackageDescription| {
            document.format_version = 1;
            document
        };

        let described =
            build_and_record(&mut registry, fixture_archive("demo-py-state"), &config).await;
        let document = as_format_1(stored_document(&registry, described).await);
        assert!(
            registry
                .store_package_description(described, &document)
                .await
                .unwrap()
        );
        assert_eq!(describe_pass(&registry, &config).await, 1);
        let again = stored_document(&registry, described).await;
        assert_eq!(again.format_version, PACKAGE_DESCRIPTION_VERSION);
        assert_eq!(
            again.graph.as_ref().unwrap().accumulators[0].accumulator_type,
            "state"
        );

        let registry = Arc::new(registry);
        let (metadata_only, given, scheduler) =
            reconciler_with_graphs(registry.clone(), PackageLoadMode::MetadataOnly);
        let result = metadata_only.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![described],
            "{:?}",
            result.packages_failed
        );
        assert!(given.0.lock().unwrap().iter().any(|part| {
            part.graph
                .as_ref()
                .is_some_and(|g| g.graph_name == "demo_py_state")
        }));
        scheduler.shutdown_all().await;
    }

    /// CLOACINA-T-1531: a build reads the docs of each level from the source:
    /// the workflow doc, the task docs, the graph doc, and the docs of the
    /// reactor and the accumulators. A Rust package, a Python workflow
    /// package and a Python graph package.
    #[tokio::test]
    #[serial]
    async fn the_build_stores_the_docs_of_each_level() {
        use cloacina_api_types::GraphNodeKind;

        let home = tempfile::TempDir::new().unwrap();
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let nodes = |docs: &[cloacina_api_types::GraphNodeDoc]| {
            docs.iter()
                .map(|d| (d.kind, d.name.clone()))
                .collect::<Vec<_>>()
        };

        // Rust: a workflow module, its tasks, a graph module, a reactor and a
        // state accumulator.
        let (_stage, pkg) = stage_rust_fixture("docs-rust", "");
        let rust_id = build_and_record(&mut registry, pack_dir(&pkg), &config).await;
        let rust = stored_document(&registry, rust_id).await;
        assert_eq!(
            rust.workflow_doc.as_deref(),
            Some(
                "# Docs workflow\n\nExtracts a batch, then loads it.\n\n\
                 ```mermaid\ngraph LR\n  extract --> load\n```"
            )
        );
        let extract = rust.tasks.iter().find(|t| t.id == "extract").unwrap();
        assert_eq!(
            extract.doc_what.as_deref(),
            Some("stages the batch.\n\n- reads the source\n- marks the context")
        );
        assert_eq!(
            extract.doc_why.as_deref(),
            Some("the load reads only a staged batch.")
        );
        let load = rust.tasks.iter().find(|t| t.id == "load").unwrap();
        assert_eq!(load.doc_what.as_deref(), Some("Loads the staged batch."));
        assert!(load.doc_why.is_none());
        let graph_doc = rust.graph_docs.get("docs_graph").expect("the graph doc");
        assert!(graph_doc.starts_with("# Doubler\n"), "{graph_doc}");
        assert!(graph_doc.contains("```mermaid\ngraph LR\n  alpha --> compute --> output\n```"));
        assert_eq!(
            nodes(&rust.node_docs),
            vec![
                (GraphNodeKind::Reactor, "docs_reactor".to_string()),
                (GraphNodeKind::Accumulator, "history".to_string()),
            ]
        );
        assert_eq!(
            rust.node_docs[1].doc_what.as_deref(),
            Some("the last five readings.")
        );

        // Python workflow: the module docstring of the entry module.
        let python_id =
            build_and_record(&mut registry, fixture_archive("demo-py-workflow"), &config).await;
        let python = stored_document(&registry, python_id).await;
        let workflow_doc = python.workflow_doc.expect("the Python workflow doc");
        assert!(
            workflow_doc.starts_with("Demo Python task workflow"),
            "{workflow_doc}"
        );
        assert!(python.graph_docs.is_empty());
        let prepare = python.tasks.iter().find(|t| t.id == "prepare").unwrap();
        assert!(prepare.doc_why.is_some());

        // Python graph: the module docstring is the graph doc; the reactor
        // class and the accumulator function have docstrings.
        let graph_id =
            build_and_record(&mut registry, fixture_archive("demo-py-graph"), &config).await;
        let graph = stored_document(&registry, graph_id).await;
        assert!(graph.workflow_doc.is_none());
        assert!(
            graph.graph_docs["demo_py_graph"].starts_with("Demo Python computation graph"),
            "{:?}",
            graph.graph_docs
        );
        assert_eq!(
            nodes(&graph.node_docs),
            vec![
                (GraphNodeKind::Reactor, "demo_py_graph_rx".to_string()),
                (GraphNodeKind::Accumulator, "py_alpha".to_string()),
            ]
        );
        assert_eq!(
            graph.node_docs[1].doc_why.as_deref(),
            Some("the decision node trades only on a narrow spread.")
        );

        // The registry gives the docs of one graph, with the nodes it names.
        let (doc, graph_nodes) = registry
            .graph_docs(
                "docs_graph",
                Some("docs_reactor"),
                &["alpha".to_string(), "history".to_string()],
            )
            .await
            .unwrap();
        assert_eq!(doc.as_ref(), Some(graph_doc));
        assert_eq!(nodes(&graph_nodes), nodes(&rust.node_docs));
        let (doc, graph_nodes) = registry
            .graph_docs("demo_py_graph", Some("demo_py_graph_rx"), &[])
            .await
            .unwrap();
        assert!(doc.is_some());
        assert_eq!(
            nodes(&graph_nodes),
            vec![(GraphNodeKind::Reactor, "demo_py_graph_rx".to_string())]
        );
    }

    /// CLOACINA-T-1531: a document written before format 3 has no docs. It
    /// loads, with empty docs. The pass of the compiler describes it again,
    /// and the docs are then in it.
    #[tokio::test]
    #[serial]
    async fn a_document_from_before_the_docs_loads_and_the_pass_adds_them() {
        let home = tempfile::TempDir::new().unwrap();
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let id = build_and_record(&mut registry, fixture_archive("demo-py-graph"), &config).await;

        // The document as a compiler before format 3 wrote it.
        let mut value = serde_json::to_value(stored_document(&registry, id).await).unwrap();
        value["format_version"] = serde_json::json!(2);
        for key in ["workflow_doc", "graph_docs", "node_docs"] {
            value.as_object_mut().unwrap().remove(key);
        }
        let old: PackageDescription = serde_json::from_value(value).unwrap();
        assert!(registry.store_package_description(id, &old).await.unwrap());

        let loaded = stored_document(&registry, id).await;
        assert_eq!(loaded.format_version, 2);
        assert!(loaded.workflow_doc.is_none());
        assert!(loaded.graph_docs.is_empty());
        assert!(loaded.node_docs.is_empty());
        let (doc, nodes) = registry
            .graph_docs("demo_py_graph", Some("demo_py_graph_rx"), &[])
            .await
            .unwrap();
        assert!(doc.is_none() && nodes.is_empty());

        assert_eq!(describe_pass(&registry, &config).await, 1);
        let again = stored_document(&registry, id).await;
        assert_eq!(again.format_version, PACKAGE_DESCRIPTION_VERSION);
        assert!(again.graph_docs.contains_key("demo_py_graph"));
        assert_eq!(again.node_docs.len(), 2);
    }

    /// A built package with no document (from a compiler before the document)
    /// does not load in the metadata-only mode. Its row does not change. The
    /// in-process load still loads it.
    #[tokio::test]
    #[serial]
    async fn a_package_with_no_document_does_not_load_from_metadata() {
        let mut registry = sqlite_registry().await;
        let id = register_and_claim(&mut registry, fixture_archive("demo-py-workflow")).await;
        registry.mark_build_success(id, Vec::new()).await.unwrap();
        let registry = Arc::new(registry);

        let (metadata_only, runtime) = reconciler(
            registry.clone(),
            PackageLoadMode::MetadataOnly,
            Arc::default(),
        );
        let result = metadata_only.reconcile().await.expect("reconcile");
        assert!(result.packages_loaded.is_empty());
        assert_eq!(result.packages_failed.len(), 1);
        assert!(
            result.packages_failed[0]
                .1
                .contains("no metadata document yet"),
            "{:?}",
            result.packages_failed
        );
        assert!(runtime.task_namespaces().is_empty());
        let inspected = registry.inspect_package_by_id(id).await.unwrap().unwrap();
        assert_eq!(inspected.build_status, "success");
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1077: a poll trigger's code runs on the agent
    // -----------------------------------------------------------------------

    use cloacina::cloacina_workflow::{TriggerError, TriggerResult};
    use cloacina::trigger::{PollDispatcher, PollRequest};

    /// A stand-in for the agent fleet. It records each poll and answers fire
    /// with `{"from": "agent"}`. It runs no trigger code.
    #[derive(Default)]
    struct FleetStandIn {
        polls: std::sync::Mutex<Vec<PollRequest>>,
    }

    #[async_trait::async_trait]
    impl PollDispatcher for FleetStandIn {
        async fn poll(&self, request: &PollRequest) -> Result<TriggerResult, TriggerError> {
            self.polls.lock().unwrap().push(request.clone());
            let mut ctx = cloacina::Context::new();
            ctx.insert("from", serde_json::json!("agent")).unwrap();
            Ok(TriggerResult::Fire(Some(ctx)))
        }
        fn wait(&self) -> Duration {
            Duration::from_secs(40)
        }
    }

    /// What an agent does with the answer of a poll: the outcome that it
    /// reports, and that the server reads.
    fn answer_as_the_server_reads_it(result: Result<TriggerResult, TriggerError>) -> TriggerResult {
        cloacina::fleet::poll_result_from_outcome(cloacina::fleet::poll_outcome(result))
            .expect("a poll answer")
    }

    /// A Rust package with a poll trigger loads on a server that loads from
    /// metadata only. The scheduler of the server polls the trigger through the
    /// dispatcher. The code of the trigger never runs in this process. The poll
    /// appends the process id to a file, and after the server poll the file is
    /// empty.
    /// The agent path then opens the build and polls it. The code runs there,
    /// and the answer is fire with the context of the trigger.
    #[tokio::test]
    #[serial]
    async fn a_rust_poll_trigger_runs_on_the_agent_never_in_the_server() {
        let home = tempfile::TempDir::new().unwrap();
        let mark = home.path().join("polled-by.txt");
        let poll_code = format!(
            r#"
// CLOACINA-T-1077: a poll trigger that leaves the id of the process it runs in.
#[cloacina_macros::trigger(on = "compiler_happy_workflow", poll_interval = "7s", poll_timeout = "90s")]
pub async fn t1077_marking_poll() -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {{
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open({mark:?}) {{
        let _ = writeln!(file, "{{}}", std::process::id());
    }}
    let mut ctx = cloacina_workflow::Context::new();
    ctx.insert("polled_by", serde_json::json!(std::process::id()))
        .map_err(cloacina_workflow::TriggerError::from)?;
    Ok(cloacina_workflow::TriggerResult::Fire(Some(ctx)))
}}
"#,
            mark = mark.display().to_string()
        );
        let (_stage, pkg) = stage_rust_fixture("compiler-happy-rust", &poll_code);
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let id = build_and_record(&mut registry, pack_dir(&pkg), &config).await;
        // The build this test just made; copied before another test builds.
        let built = fixture_target_dir()
            .join("debug")
            .join(format!("libcompiler_happy_rust.{}", library_extension()));
        let library = home
            .path()
            .join(format!("agent-copy.{}", library_extension()));
        std::fs::copy(&built, &library).expect("copy the built library");
        assert!(marks(&mark).is_empty(), "the describe child does not poll");
        let registry = Arc::new(registry);

        let slot = cloacina::trigger::empty_poll_dispatcher_slot();
        let stand_in = Arc::new(FleetStandIn::default());
        *slot.write().unwrap() = Some(stand_in.clone());
        let schedules = Arc::new(RecordedSchedules::default());
        let (metadata_only, runtime) = reconciler_with_polls(
            registry.clone(),
            PackageLoadMode::MetadataOnly,
            schedules.clone(),
            slot,
        );
        let result = metadata_only.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "the refusal of a poll trigger is gone: {:?}",
            result.packages_failed
        );
        // The interval comes from the stored document.
        assert_eq!(
            schedules.poll.lock().unwrap().as_slice(),
            &[(
                "t1077_marking_poll".to_string(),
                "compiler_happy_workflow".to_string(),
                7_000
            )]
        );

        // The scheduler's poll, on the server: it goes to the fleet.
        let trigger = runtime
            .get_trigger("t1077_marking_poll")
            .expect("the trigger, from the document");
        for _ in 0..3 {
            let answer = trigger.poll().await.expect("an answer");
            let ctx = answer.into_context().expect("fire with a context");
            assert_eq!(ctx.get("from"), Some(&serde_json::json!("agent")));
        }
        assert_eq!(stand_in.polls.lock().unwrap().len(), 3);
        assert_eq!(
            stand_in.polls.lock().unwrap()[0].package_name,
            "compiler-happy-rust"
        );
        // CLOACINA-T-1495: the `poll_timeout` of the source goes with the poll.
        assert_eq!(
            stand_in.polls.lock().unwrap()[0].poll_timeout,
            Some(Duration::from_secs(90))
        );
        assert!(
            !marks(&mark).contains(&std::process::id()),
            "the server process ran the poll trigger's code"
        );
        assert!(marks(&mark).is_empty());

        // The agent's path: open the build, poll the trigger.
        let on_agent = cloacina::registry::loader::ffi_trigger::FfiTriggerImpl::open(
            &library,
            "t1077_marking_poll",
            Duration::from_secs(7),
            false,
        )
        .expect("open the build as the agent does");
        let ctx = answer_as_the_server_reads_it(
            cloacina::cloacina_workflow::Trigger::poll(&on_agent).await,
        )
        .into_context()
        .expect("fire with the trigger's context");
        assert_eq!(
            ctx.get("polled_by"),
            Some(&serde_json::json!(std::process::id()))
        );
        assert_eq!(marks(&mark), vec![std::process::id()]);
    }

    /// CLOACINA-T-1633: a build is of the source of its own archive. The
    /// builds share one cargo target folder. A package of the same name and
    /// version as an earlier build, with other source whose files are older
    /// than that build, gets its own library: the document has the trigger
    /// that only the second source declares. Before the fix cargo read the
    /// second source as built already and the compiler stored the library of
    /// the first.
    #[tokio::test]
    #[serial]
    async fn a_package_of_the_same_name_and_version_gets_its_own_build() {
        fn make_older(dir: &Path, time: std::time::SystemTime) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    make_older(&path, time);
                } else {
                    std::fs::File::options()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(time)
                        .unwrap();
                }
            }
        }
        let home = tempfile::TempDir::new().unwrap();
        let config = test_config(home.path());

        let (_first_stage, first) = stage_rust_fixture("compiler-happy-rust", "");
        let mut first_registry = sqlite_registry().await;
        let first_id = build_and_record(&mut first_registry, pack_dir(&first), &config).await;
        let first_document = stored_document(&first_registry, first_id).await;
        assert!(first_document.triggers.is_empty());

        let later_trigger = r#"
#[cloacina_macros::trigger(on = "compiler_happy_workflow", poll_interval = "11s")]
pub async fn t1633_only_in_the_second_source() -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
    Ok(cloacina_workflow::TriggerResult::Skip)
}
"#;
        let (_second_stage, second) = stage_rust_fixture("compiler-happy-rust", later_trigger);
        make_older(
            &second,
            std::time::SystemTime::now() - Duration::from_secs(3600),
        );
        let mut second_registry = sqlite_registry().await;
        let second_id = build_and_record(&mut second_registry, pack_dir(&second), &config).await;
        let second_document = stored_document(&second_registry, second_id).await;
        let names: Vec<&str> = second_document
            .triggers
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names, ["t1633_only_in_the_second_source"]);
    }

    /// The same for a Python package. The poll trigger loads from the document.
    /// The poll of the server goes to the fleet, and this process never imports
    /// the module. The agent path imports the package into a runtime and polls
    /// it. The answer is fire with the context of the trigger.
    #[tokio::test]
    #[serial]
    async fn a_python_poll_trigger_runs_on_the_agent_never_in_the_server() {
        let home = tempfile::TempDir::new().unwrap();
        let mark = home.path().join("polled-by.txt");
        let poll_code = format!(
            "\n\nimport os as _t1077_os\n\n\
             @cloaca.trigger(on=\"demo_py_cron_workflow\", poll_interval=\"9s\", poll_timeout=\"45s\")\n\
             def t1077_marking_poll():\n    \
             with open({mark:?}, \"a\") as _t1077_f:\n        \
             _t1077_f.write(f\"{{_t1077_os.getpid()}}\\n\")\n    \
             return cloaca.TriggerResult.fire(cloaca.Context({{\"polled_by\": _t1077_os.getpid()}}))\n",
            mark = mark.display().to_string()
        );
        let stage =
            stage_fixture_with("demo-py-cron", "workflow/demo_py_cron/tasks.py", &poll_code);
        let archive = pack_dir(stage.path());
        let config = test_config(home.path());
        let mut registry = sqlite_registry().await;
        let id = build_and_record(&mut registry, archive.clone(), &config).await;
        assert!(marks(&mark).is_empty(), "the describe child does not poll");
        let registry = Arc::new(registry);
        cloacina::python_runtime::register_python_runtime(Arc::new(
            cloacina_python::CloacinaPythonRuntime,
        ));

        let slot = cloacina::trigger::empty_poll_dispatcher_slot();
        let stand_in = Arc::new(FleetStandIn::default());
        *slot.write().unwrap() = Some(stand_in.clone());
        let schedules = Arc::new(RecordedSchedules::default());
        let (metadata_only, runtime) = reconciler_with_polls(
            registry.clone(),
            PackageLoadMode::MetadataOnly,
            schedules.clone(),
            slot,
        );
        let result = metadata_only.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "the refusal of a poll trigger is gone: {:?}",
            result.packages_failed
        );
        assert_eq!(
            schedules.poll.lock().unwrap().as_slice(),
            &[(
                "t1077_marking_poll".to_string(),
                "demo_py_cron_workflow".to_string(),
                9_000
            )]
        );
        let trigger = runtime
            .get_trigger("t1077_marking_poll")
            .expect("the trigger, from the document");
        assert!(trigger.poll().await.expect("an answer").should_fire());
        assert_eq!(stand_in.polls.lock().unwrap().len(), 1);
        assert_eq!(
            stand_in.polls.lock().unwrap()[0].poll_timeout,
            Some(Duration::from_secs(45))
        );
        assert!(
            marks(&mark).is_empty(),
            "the server process ran the poll trigger's code"
        );

        // The agent's path: import into a runtime of the build, poll.
        let py = cloacina::python_runtime::python_runtime().expect("a Python runtime");
        let agent_runtime = Arc::new(Runtime::new());
        let staging = home.path().join("agent-pysrc");
        std::fs::create_dir_all(&staging).unwrap();
        let load_runtime = agent_runtime.clone();
        tokio::task::spawn_blocking(move || {
            py.load_workflow_package(&archive, None, &staging, "public", &load_runtime)
                .map(|_| ())
        })
        .await
        .unwrap()
        .expect("import the package as the agent does");
        let on_agent = agent_runtime
            .get_trigger("t1077_marking_poll")
            .expect("the import registers the trigger");
        let ctx = answer_as_the_server_reads_it(on_agent.poll().await)
            .into_context()
            .expect("fire with the trigger's context");
        assert_eq!(
            ctx.get("polled_by"),
            Some(&serde_json::json!(std::process::id()))
        );
        assert_eq!(marks(&mark), vec![std::process::id()]);
    }
}
