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

//! CLOACINA-T-1340 — the Python consumer package of
//! `cloacina-provider-athena` (`providers/cloacina-provider-athena/certify/python`).
//!
//! The package loader imports the package. Its `cloaca.constructor` nodes
//! (`run_query`) and its `@cloaca.trigger(from_=…)` (`query_returns_rows`)
//! load from the provider, packaged as a native provider. The test runs each
//! node in order, and polls the triggers, against the AWS Emulator.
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

/// Makes a bucket with a SigV4-signed curl call (the test has no AWS SDK).
fn make_bucket(bucket: &str) {
    let endpoint = std::env::var("AWS_ENDPOINT_URL").unwrap();
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let _ = std::process::Command::new("curl")
        .args(["-sS", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap_or_default())
        .args(["--aws-sigv4", "aws:amz:us-east-1:s3", "--user", &user])
        .args(["-X", "PUT", &format!("{endpoint}/{bucket}")])
        .output()
        .expect("run curl");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(python_import)]
async fn the_python_package_uses_run_query_and_query_returns_rows() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }
    let bucket = "t1340-py";
    make_bucket(bucket);
    // Python copies the environment into `os.environ` when it starts, so set
    // the variable first.
    // SAFETY: no other thread of this test reads it; the test runs alone
    // (serial).
    unsafe {
        std::env::set_var("ATHENA_CONSUMER_BUCKET", bucket);
    }
    pyo3::Python::initialize();
    let provider = workspace_root().join("providers/cloacina-provider-athena");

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
        "athena_consumer.tasks",
        "athena-consumer-py",
        "athena_consumer",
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
    for id in ["count_orders", "pick_query", "run_picked", "report"] {
        ctx = find(id)
            .execute(ctx)
            .await
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    }
    let results = ctx
        .get("results")
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap();
    assert_eq!(results.len(), 2);
    for r in &results {
        let r = r.as_str().unwrap_or_default();
        assert!(r.starts_with(&format!("s3://{bucket}/athena/")), "{r}");
        assert!(r.ends_with(".csv"), "{r}");
    }
    assert_ne!(results[0], results[1], "two queries, two results");
    assert_eq!(ctx.get("state"), Some(&json!("SUCCEEDED")));

    // The triggers: rows fire, no rows skip.
    let rows_ready = runtime
        .get_trigger("rows_ready")
        .expect("rows_ready is registered");
    match rows_ready.poll_with_cursor(None).await.expect("polls").0 {
        TriggerResult::Fire(Some(ctx)) => {
            assert_eq!(ctx.get("state"), Some(&json!("SUCCEEDED")));
            assert_eq!(ctx.get("result_bucket"), Some(&json!(bucket)));
        }
        other => panic!("expected a fire, got {other:?}"),
    }
    let no_rows = runtime
        .get_trigger("no_rows")
        .expect("no_rows is registered");
    let (result, _) = no_rows.poll_with_cursor(None).await.expect("polls");
    assert!(matches!(result, TriggerResult::Skip), "no row: skip");
}
