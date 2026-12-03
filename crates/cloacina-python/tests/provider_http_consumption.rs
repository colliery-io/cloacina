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

//! CLOACINA-T-1335 — the Python consumer package of `cloacina-provider-http`
//! (`providers/cloacina-provider-http/certify/python`).
//!
//! The package loader imports the package. Its `cloaca.constructor` node
//! (`request`) and its `@cloaca.trigger(from_=…)` (`url_matches`) load from
//! the provider, packaged for `wasm32-wasip3`. The test runs the `request`
//! node and the Python task after it, and polls the trigger, against the local
//! test server of `cloacina-testing`.

use std::path::PathBuf;
use std::sync::Arc;

use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::trigger::TriggerResult;
use cloacina_python::loader::import_and_register_python_workflow_named;
use cloacina_testing::http_server::{Reply, TestServer};
use serde_json::json;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(python_import)]
async fn the_python_package_uses_request_and_url_matches() {
    let server = TestServer::start();
    // Python copies the environment into `os.environ` when it starts, so set
    // the variables first.
    // SAFETY: no other thread of this test reads them; the test runs alone
    // (serial).
    unsafe {
        std::env::set_var("HTTP_CONSUMER_ADDR", server.addr().to_string());
        std::env::set_var("HTTP_CONSUMER_TOKEN", "consumer-token");
    }
    pyo3::Python::initialize();
    let provider = workspace_root().join("providers/cloacina-provider-http");

    // Package and stage the provider.
    let work = tempfile::TempDir::new().unwrap();
    let archive = work.path().join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new(provider.clone());
    opts.output = Some(archive.clone());
    opts.release = false;
    package_constructor_provider(&opts).expect("package the provider");
    let providers = work.path().join("providers");
    unpack_provider_archive(&archive, &providers, &[]).expect("unpack the provider");
    set_provider_search_path(&providers);

    server.on("POST", "/events", Reply::json(201, &json!({"id": 7})));
    server.on("GET", "/ready", Reply::status(503));

    let runtime = Arc::new(cloacina::Runtime::empty());
    let package = provider.join("certify/python");
    let namespaces = import_and_register_python_workflow_named(
        &package.join("workflow"),
        &package.join("vendor"),
        "http_consumer.tasks",
        "http-consumer-py",
        "http_consumer",
        "public",
        runtime.clone(),
    )
    .expect("import the Python package");

    // The request node, then the Python task after it.
    let find = |id: &str| {
        let ns = namespaces
            .iter()
            .find(|n| n.task_id == id)
            .unwrap_or_else(|| panic!("{id} not registered; have {namespaces:?}"));
        runtime.get_task(ns).expect("the task")
    };
    let ctx = find("post_event")
        .execute(cloacina::Context::new())
        .await
        .expect("request runs");
    assert_eq!(ctx.get("status"), Some(&json!(201)));
    let ctx = find("read_answer")
        .execute(ctx)
        .await
        .expect("the Python task runs");
    assert_eq!(ctx.get("event_id"), Some(&json!(7)));

    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/events");
    assert_eq!(
        seen[0].header("authorization"),
        Some("Bearer consumer-token")
    );
    assert_eq!(seen[0].body_text(), r#"{"event": "deploy"}"#);

    // The trigger: 503 skips, 200 fires once.
    let trigger = runtime
        .get_trigger("service_ready")
        .expect("the trigger is registered");
    let (result, cursor) = trigger.poll_with_cursor(None).await.expect("polls");
    assert!(matches!(result, TriggerResult::Skip), "503: skip");
    server.on("GET", "/ready", Reply::status(200));
    let (result, cursor) = trigger.poll_with_cursor(cursor).await.expect("polls");
    match result {
        TriggerResult::Fire(Some(ctx)) => assert_eq!(ctx.get("status"), Some(&json!(200))),
        other => panic!("200: expected a fire, got {other:?}"),
    }
    let (result, _) = trigger.poll_with_cursor(cursor).await.expect("polls");
    assert!(
        matches!(result, TriggerResult::Skip),
        "once: no second fire"
    );
}
