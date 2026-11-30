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

//! CLOACINA-T-1224: a packaged Python workflow declares its reactor
//! subscriptions with a module-level
//! `cloaca.workflow(triggers=[cloaca.reactor("pricing", when=...)])`. The
//! reconciler writes a `package` row for each when it loads the package.
//! SQLite, in memory.

#![cfg(feature = "sqlite")]

use std::path::Path;
use std::sync::Arc;

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::registry::package_description::PackageDescription;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::registry::{PackageLoadMode, ReconcilerConfig, RegistryReconciler};
use cloacina::runner::DalReactorSubscriptionRegistrar;

type Registry = WorkflowRegistryImpl<UnifiedRegistryStorage>;

const MODULE: &str = r#"import cloaca

@cloaca.task(id="count", dependencies=[])
def count(context):
    return context

cloaca.workflow(triggers=[cloaca.reactor("pricing", when="payload.price > 100")])
"#;

/// A Python package source folder whose module is `MODULE`.
fn write_package(dir: &Path) {
    std::fs::write(
        dir.join("package.toml"),
        r#"[package]
name = "t1224-py-sub"
version = "1.0.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "t1224_py_sub"
language = "python"
description = "A workflow subscribed to a reactor"
entry_module = "t1224_py_sub.tasks"
"#,
    )
    .unwrap();
    let module_dir = dir.join("workflow").join("t1224_py_sub");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(module_dir.join("__init__.py"), "").unwrap();
    std::fs::write(module_dir.join("tasks.py"), MODULE).unwrap();
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
}

fn pack(source: &Path, out: &Path) -> Vec<u8> {
    let archive = out.join("t1224-py-sub.cloacina");
    fidius_core::package::pack_package(source, Some(&archive)).unwrap();
    std::fs::read(&archive).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_packaged_python_subscription_gets_its_row_at_load() {
    pyo3::Python::initialize();
    cloacina::python_runtime::register_python_runtime(Arc::new(
        cloacina_python::CloacinaPythonRuntime,
    ));

    let tmp = tempfile::TempDir::new().unwrap();
    let source = tmp.path().join("t1224-py-sub");
    std::fs::create_dir_all(&source).unwrap();
    write_package(&source);
    let archive = pack(&source, tmp.path());

    let url = format!(
        "file:t1224_py_sub_{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let db = cloacina::database::Database::new(&url, "", 5);
    db.run_migrations().await.expect("migrations");
    let mut registry =
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
            .expect("registry");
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
    // A Python package has no library.
    registry
        .mark_build_success(id, Vec::new())
        .await
        .expect("record the build");
    let registry: Arc<Registry> = Arc::new(registry);

    let config = ReconcilerConfig {
        default_tenant_id: "public".to_string(),
        package_load_mode: PackageLoadMode::InProcess,
        ..ReconcilerConfig::default()
    };
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let runtime = Arc::new(cloacina::Runtime::empty());
    let reconciler = RegistryReconciler::new(registry, config, rx)
        .expect("reconciler")
        .with_runtime(runtime.clone())
        .with_subscription_registrar(Arc::new(DalReactorSubscriptionRegistrar::new(db.clone())));

    let result = reconciler.reconcile().await.expect("reconcile");
    assert_eq!(
        result.packages_loaded,
        vec![id],
        "{:?}",
        result.packages_failed
    );

    // The row the load wrote.
    let rows: Vec<(String, String, String, Option<String>)> = cloacina::dal::DAL::new(db.clone())
        .reactor_subscriptions()
        .list_subscriptions("public")
        .await
        .expect("list")
        .into_iter()
        .map(|r| {
            (
                r.reactor_name,
                r.workflow_name,
                r.source,
                r.predicate_expression,
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![(
            "pricing".to_string(),
            "t1224_py_sub".to_string(),
            "package".to_string(),
            Some("payload.price > 100".to_string()),
        )]
    );

    // The workflow the import registered carries the declaration: the
    // compiler's describe step builds the document from it.
    let workflow = runtime.get_workflow("t1224_py_sub").expect("the workflow");
    let declared = workflow.reactor_subscriptions();
    assert_eq!(declared.len(), 1);
    assert_eq!(declared[0].reactor, "pricing");
    assert_eq!(declared[0].when.as_deref(), Some("payload.price > 100"));
    let manifest =
        cloacina_workflow_plugin::manifest::load_resolved_manifest(&source).expect("the manifest");
    let document = PackageDescription::from_python_runtime(
        &runtime,
        "t1224-py-sub",
        "t1224_py_sub",
        &[],
        &manifest.metadata,
        None,
    );
    assert_eq!(document.workflow_reactor_subscriptions, declared.to_vec());
}
