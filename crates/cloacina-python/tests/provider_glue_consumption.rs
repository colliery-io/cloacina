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

//! CLOACINA-T-1341 — the Python consumer package of
//! `cloacina-provider-glue` (`providers/cloacina-provider-glue/certify/python`).
//!
//! The package loader imports the package. Its `cloaca.constructor` nodes
//! (each Data Catalog member) and its `@cloaca.trigger(from_=…)`
//! (`schema_changed`) load from the provider, packaged as a native provider.
//! The test runs each node in order against the AWS Emulator, and polls the
//! trigger before and after the schema change.
//!
//! Needs `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! With no emulator, the test passes with a SKIP line; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails.

use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::trigger::TriggerResult;
use cloacina_python::loader::import_and_register_python_workflow_named;
use serde_json::json;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Why the test cannot run, or `None` when the emulator answers.
fn skip_reason() -> Option<String> {
    let Ok(endpoint) = std::env::var("AWS_ENDPOINT_URL") else {
        return Some("AWS_ENDPOINT_URL is not set; run `angreal aws-emulator up`".into());
    };
    let authority = endpoint
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or_default()
        .to_string();
    let Some(addr) = authority.to_socket_addrs().ok().and_then(|mut a| a.next()) else {
        return Some(format!("cannot read host and port of {endpoint}"));
    };
    if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_err() {
        return Some(format!("no emulator answers at {endpoint}"));
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(python_import)]
async fn the_python_package_uses_each_glue_member_and_schema_changed() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }
    let database = format!("t1341_py_{}", std::process::id());
    // Python copies the environment into `os.environ` when it starts, so set
    // the variable first.
    // SAFETY: no other thread of this test reads it; the test runs alone
    // (serial).
    unsafe {
        std::env::set_var("GLUE_CONSUMER_DATABASE", &database);
    }
    pyo3::Python::initialize();
    let provider = workspace_root().join("providers/cloacina-provider-glue");

    // Package and stage the provider.
    let work = tempfile::TempDir::new().unwrap();
    let archive = work.path().join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new_native(provider.clone());
    opts.output = Some(archive.clone());
    opts.release = false;
    package_constructor_provider(&opts).expect("package the provider");
    let providers = work.path().join("providers");
    unpack_provider_archive(&archive, &providers, &[]).expect("unpack the provider");
    set_provider_search_path(&providers);

    let runtime = Arc::new(cloacina::Runtime::empty());
    let package = provider.join("certify/python");
    let namespaces = import_and_register_python_workflow_named(
        &package.join("workflow"),
        &package.join("vendor"),
        "glue_consumer.tasks",
        "glue-consumer-py",
        "glue_consumer",
        "public",
        runtime.clone(),
    )
    .expect("import the Python package");

    let find = |id: &str| {
        let ns = namespaces
            .iter()
            .find(|n| n.task_id == id)
            .unwrap_or_else(|| panic!("{id} not registered; have {namespaces:?}"));
        runtime.get_task(ns).expect("the task")
    };

    let mut ctx = cloacina::Context::new();
    for id in ["make_db", "make_table"] {
        ctx = find(id)
            .execute(ctx)
            .await
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    }
    assert_eq!(ctx.get("created"), Some(&json!(true)));
    assert_eq!(ctx.get("format"), Some(&json!("json")));

    // The first poll stores the version and does not fire.
    let trigger = runtime
        .get_trigger("table_changed")
        .expect("table_changed is registered");
    let (result, cursor) = trigger.poll_with_cursor(None).await.expect("polls");
    assert!(matches!(result, TriggerResult::Skip), "first poll: skip");
    let cursor = cursor.expect("the first poll stores a cursor");

    for id in [
        "read_schema",
        "add_column",
        "widen",
        "pick_days",
        "add_days",
        "list_days",
        "report",
    ] {
        ctx = find(id)
            .execute(ctx)
            .await
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    }
    let report = ctx.get("report").cloned().expect("report");
    assert_eq!(report["columns"], json!(["id", "kind"]));
    assert_eq!(report["days"], json!(["2026-12-01", "2026-12-02"]));
    let versions = report["versions"].as_array().cloned().unwrap();
    assert_ne!(
        versions[0], versions[1],
        "update_table_schema made a version"
    );
    assert_eq!(ctx.get("changed"), Some(&json!(true)));

    // The schema changed: the trigger fires on the new version.
    match trigger
        .poll_with_cursor(Some(cursor))
        .await
        .expect("polls")
        .0
    {
        TriggerResult::Fire(Some(fired)) => {
            assert_eq!(fired.get("version_id"), Some(&versions[1]));
            assert_eq!(fired.get("previous_version_id"), Some(&versions[0]));
        }
        other => panic!("expected a fire, got {other:?}"),
    }
}
