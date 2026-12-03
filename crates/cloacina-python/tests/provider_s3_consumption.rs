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

//! CLOACINA-T-1339 — the Python consumer package of `cloacina-provider-s3`
//! (`providers/cloacina-provider-s3/certify/python`).
//!
//! The package loader imports the package. Its `cloaca.constructor` nodes
//! and its `@cloaca.trigger(from_=…)` (`new_objects`) load from the provider,
//! packaged as a native provider. The test runs each node in order, and polls
//! the trigger, against the AWS Emulator.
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

/// Sends a SigV4-signed request with curl (the test has no AWS SDK).
fn signed_curl(method: &str, path: &str) -> String {
    let endpoint = std::env::var("AWS_ENDPOINT_URL").unwrap();
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let out = std::process::Command::new("curl")
        .args(["-sS", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap_or_default())
        .args(["--aws-sigv4", "aws:amz:us-east-1:s3", "--user", &user])
        .args(["-X", method, &format!("{endpoint}{path}")])
        .output()
        .expect("run curl");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(python_import)]
async fn the_python_package_uses_each_s3_member_and_new_objects() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }
    // A new bucket per run, so the trigger starts on an empty prefix.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let bucket = format!("t1339-py-{stamp}");
    signed_curl("PUT", &format!("/{bucket}"));
    // Python copies the environment into `os.environ` when it starts, so set
    // the variable first.
    // SAFETY: no other thread of this test reads it; the test runs alone
    // (serial).
    unsafe {
        std::env::set_var("S3_CONSUMER_BUCKET", &bucket);
    }
    pyo3::Python::initialize();
    let provider = workspace_root().join("providers/cloacina-provider-s3");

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
        "s3_consumer.tasks",
        "s3-consumer-py",
        "s3_consumer",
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
    ctx.insert("body", json!("rows: 3")).unwrap();
    for id in [
        "put_report",
        "get_report",
        "read_report",
        "copy_report",
        "list_reports",
    ] {
        ctx = find(id)
            .execute(ctx)
            .await
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    }
    assert_eq!(ctx.get("report_text"), Some(&json!("rows: 3")));
    assert_eq!(
        ctx.get("keys"),
        Some(&json!(["archive/daily.txt", "daily.txt"]))
    );

    ctx = find("share_report")
        .execute(ctx)
        .await
        .expect("presign_get");
    let url = ctx.get("url").and_then(|u| u.as_str()).unwrap().to_string();
    let got = std::process::Command::new("curl")
        .args(["-sS", "--fail", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap_or_default())
        .arg(&url)
        .output()
        .expect("run curl");
    assert_eq!(String::from_utf8_lossy(&got.stdout), "rows: 3");

    ctx = find("presign_upload")
        .execute(ctx)
        .await
        .expect("presign_put");
    assert_eq!(ctx.get("method"), Some(&json!("PUT")));
    ctx = find("delete_copy").execute(ctx).await.expect("delete");
    assert_eq!(ctx.get("deleted"), Some(&json!(["archive/daily.txt"])));

    // The trigger (`fire_on_existing` true): the key already under reports/
    // fires at the first poll, then it skips.
    let trigger = runtime
        .get_trigger("new_reports")
        .expect("the trigger is registered");
    let (result, cursor) = trigger.poll_with_cursor(None).await.expect("polls");
    match result {
        TriggerResult::Fire(Some(ctx)) => {
            assert_eq!(ctx.get("keys"), Some(&json!(["daily.txt"])));
            assert_eq!(ctx.get("bucket"), Some(&json!(bucket)));
        }
        other => panic!("expected a fire, got {other:?}"),
    }
    assert_eq!(cursor, Some(json!({ "last_key": "reports/daily.txt" })));
    let (result, _) = trigger.poll_with_cursor(cursor).await.expect("polls");
    assert!(matches!(result, TriggerResult::Skip), "no new key: skip");
}
