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

//! CLOACINA-T-1342 — the Python consumer package of
//! `cloacina-provider-iceberg`
//! (`providers/cloacina-provider-iceberg/certify/python`).
//!
//! The package loader imports the package. Its `cloaca.constructor` node
//! (`list_snapshots`) and its `@cloaca.trigger(from_=…)` (`new_snapshot`)
//! load from the provider, packaged as a native provider. The test makes a
//! table with the provider's `iceberg_fixture` binary, polls the trigger,
//! commits a snapshot, runs the nodes, and polls again.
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
use serde_json::{Value, json};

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

/// Runs the provider's `iceberg_fixture` binary; gives the table's current
/// snapshot id.
fn fixture(provider: &std::path::Path, args: &[&str]) -> Value {
    let out = std::process::Command::new(env!("CARGO"))
        .current_dir(provider)
        .args([
            "run",
            "-q",
            "--features",
            "fixture",
            "--bin",
            "iceberg_fixture",
            "--",
        ])
        .args(args)
        .output()
        .expect("run iceberg_fixture");
    assert!(
        out.status.success(),
        "iceberg_fixture {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).expect("fixture output");
    v["snapshot_id"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(python_import)]
async fn the_python_package_uses_list_snapshots_and_new_snapshot() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }
    let database = format!("t1342_py_{}", std::process::id());
    // Python copies the environment into `os.environ` when it starts, so set
    // the variable first.
    // SAFETY: no other thread of this test reads it; the test runs alone
    // (serial).
    unsafe {
        std::env::set_var("ICEBERG_CONSUMER_DATABASE", &database);
    }
    pyo3::Python::initialize();
    let provider = workspace_root().join("providers/cloacina-provider-iceberg");
    let s1 = fixture(
        &provider,
        &["create", &database, "orders", "s3://t1342-py/orders"],
    );
    assert_eq!(s1, Value::Null);
    let s1 = fixture(
        &provider,
        &["append", &database, "orders", "1=Robin", "2=Sam"],
    );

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
        "iceberg_consumer.tasks",
        "iceberg-consumer-py",
        "iceberg_consumer",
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

    // The first poll stores the current snapshot and does not fire.
    let trigger = runtime
        .get_trigger("table_committed")
        .expect("table_committed is registered");
    let (result, cursor) = trigger.poll_with_cursor(None).await.expect("polls");
    assert!(matches!(result, TriggerResult::Skip), "first poll: skip");
    let cursor = cursor.expect("the first poll stores a cursor");
    assert_eq!(cursor["snapshot_id"], s1);

    let s2 = fixture(&provider, &["append", &database, "orders", "3=Jamie"]);

    let mut ctx = cloacina::Context::new();
    for id in ["snapshots", "report"] {
        ctx = find(id)
            .execute(ctx)
            .await
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    }
    let report = ctx.get("report").cloned().expect("report");
    assert_eq!(report["count"], json!(2));
    assert_eq!(report["current"], s2);
    assert_eq!(report["records"], json!([2, 1]));
    assert_eq!(report["sequence"], json!([1, 2]));

    // A new snapshot: the trigger fires on it.
    match trigger
        .poll_with_cursor(Some(cursor))
        .await
        .expect("polls")
        .0
    {
        TriggerResult::Fire(Some(fired)) => {
            assert_eq!(fired.get("snapshot_id"), Some(&s2));
            assert_eq!(fired.get("previous_snapshot_id"), Some(&s1));
            assert_eq!(fired.get("new_snapshot_ids"), Some(&json!([s2])));
        }
        other => panic!("expected a fire, got {other:?}"),
    }
}
