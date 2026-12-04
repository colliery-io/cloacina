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

//! The certify harness and Rust consumer fixture of `cloacina-provider-http`
//! (CLOACINA-T-1335).
//!
//! 1. Package the provider (wasm32-wasip3) and stage it.
//! 2. Start the local HTTP test server on `127.0.0.1:18735`. The
//!    `constructor!` and `#[trigger]` config and grants are literals, so the
//!    port is fixed.
//! 3. `call_api`: `request` posts a body with a header from the credential
//!    `HTTP_CERTIFY_TOKEN`; a task reads the response from the context.
//! 4. `fetch_big`: `request` gets a body over 1 MiB; the context holds the
//!    path of the file under the `rw` grant.
//! 5. `denied`: `request` to a host outside the `http` grant fails.
//! 5a. `busy_default`: a 429 fails the task with no retry (CLOACINA-T-1354).
//! 5b. `busy_retry` (`retry_on_429 = true`): after a 429 with
//!     `Retry-After: 3`, the task runs again no sooner than 3 seconds later.
//! 6. `ServiceReady` (`url_matches`, `status = 200`, `once = true`) fires
//!    `on_ready` once when `/ready` turns from 503 to 200.
//! 7. `JobDone` (`url_matches`, `json_pointer = "/job/state"`) fires
//!    `on_job_done` on each poll while the value is `"done"`.
//!
//! Exit 0 earns the compat claim. The harness sets `HTTP_CERTIFY_TOKEN`
//! itself. Plain HTTP only: the host trusts public CAs only, so a test HTTPS
//! server with its own CA cannot be used.

// `#[workflow]` emits `cfg(feature = "packaged")` arms; this crate has none.
#![allow(unexpected_cfgs)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cloacina::models::schedule::NewSchedule;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, ProviderRuntime, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, WorkflowExecutor, WorkflowStatus, task, trigger, workflow};
use cloacina_testing::http_server::{Reply, TestServer};
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-http";
const PORT: u16 = 18735;
const DATA_DIR: &str = "/tmp/cloacina-certify-http";
const TOKEN: &str = "certify-token-value";
const MIB: u64 = 1 << 20;

/// The `status` of each `on_ready` run.
static READY_FIRES: Mutex<Vec<Value>> = Mutex::new(Vec::new());
/// The `value` of each `on_job_done` run.
static JOB_FIRES: Mutex<Vec<Value>> = Mutex::new(Vec::new());

#[workflow(name = "call_api", description = "POST with a credential header")]
pub mod call_api {
    use super::*;

    constructor!(
        id = "post_event",
        from = "cloacina-provider-http@0.1.0",
        constructor = "request",
        config = {
            connection = "certify",
            method = "POST",
            url = "http://127.0.0.1:18735/events?source=certify",
            headers = "Content-Type: application/json\nAuthorization: Bearer ${TOKEN}",
            body = "{\"event\":\"deploy\"}",
            accepted_statuses = "",
            timeout_ms = 5000,
            output_dir = "",
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18735"], env = ["HTTP_CERTIFY_TOKEN"] },
    );

    #[task(id = "read_answer", dependencies = ["post_event"])]
    pub async fn read_answer(context: &mut Context<Value>) -> Result<(), TaskError> {
        let id = context
            .get("json")
            .and_then(|j| j.get("id"))
            .cloned()
            .unwrap_or(Value::Null);
        context.insert("event_id", id)?;
        Ok(())
    }
}

#[workflow(name = "fetch_big", description = "GET a body over 1 MiB")]
pub mod fetch_big {
    constructor!(
        id = "download",
        from = "cloacina-provider-http@0.1.0",
        constructor = "request",
        config = {
            connection = "certify",
            method = "GET",
            url = "http://127.0.0.1:18735/big",
            headers = "",
            body = "",
            accepted_statuses = "",
            timeout_ms = 10000,
            output_dir = "/tmp/cloacina-certify-http",
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18735"], fs = ["rw:/tmp/cloacina-certify-http"] },
    );
}

#[workflow(name = "denied", description = "A host outside the http grant")]
pub mod denied {
    constructor!(
        id = "outside",
        from = "cloacina-provider-http@0.1.0",
        constructor = "request",
        config = {
            connection = "certify",
            method = "GET",
            url = "http://127.0.0.1:18735/events",
            headers = "",
            body = "",
            accepted_statuses = "",
            timeout_ms = 5000,
            output_dir = "",
            retry_on_429 = false
        },
        grants = { http = ["api.example.com"] },
    );
}

#[workflow(name = "busy_default", description = "A 429, with no retry")]
pub mod busy_default {
    constructor!(
        id = "busy",
        from = "cloacina-provider-http@0.1.0",
        constructor = "request",
        config = {
            connection = "certify",
            method = "GET",
            url = "http://127.0.0.1:18735/busy",
            headers = "",
            body = "",
            accepted_statuses = "",
            timeout_ms = 5000,
            output_dir = "",
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18735"] },
    );
}

#[workflow(name = "busy_retry", description = "A 429, retried after Retry-After")]
pub mod busy_retry {
    constructor!(
        id = "later",
        from = "cloacina-provider-http@0.1.0",
        constructor = "request",
        config = {
            connection = "certify",
            method = "GET",
            url = "http://127.0.0.1:18735/later",
            headers = "",
            body = "",
            accepted_statuses = "",
            timeout_ms = 5000,
            output_dir = "",
            retry_on_429 = true
        },
        grants = { http = ["127.0.0.1:18735"] },
    );
}

#[workflow(name = "on_ready", description = "Fired by ServiceReady")]
pub mod on_ready {
    use super::*;

    #[task(id = "record_ready", dependencies = [])]
    pub async fn record_ready(context: &mut Context<Value>) -> Result<(), TaskError> {
        let status = context.get("status").cloned().unwrap_or(Value::Null);
        READY_FIRES.lock().unwrap().push(status);
        Ok(())
    }
}

#[workflow(name = "on_job_done", description = "Fired by JobDone")]
pub mod on_job_done {
    use super::*;

    #[task(id = "record_job", dependencies = [])]
    pub async fn record_job(context: &mut Context<Value>) -> Result<(), TaskError> {
        let value = context.get("value").cloned().unwrap_or(Value::Null);
        JOB_FIRES.lock().unwrap().push(value);
        Ok(())
    }
}

#[trigger(
    on = "on_ready",
    poll_interval = "200ms",
    from = "cloacina-provider-http@0.1.0",
    constructor = "url_matches",
    config = {
        connection = "certify",
        method = "GET",
        url = "http://127.0.0.1:18735/ready",
        headers = "",
        body = "",
        timeout_ms = 2000,
        status = 200,
        json_pointer = "",
        json_value = "",
        once = true
    },
    grants = { http = ["127.0.0.1:18735"] },
)]
pub struct ServiceReady;

#[trigger(
    on = "on_job_done",
    poll_interval = "200ms",
    from = "cloacina-provider-http@0.1.0",
    constructor = "url_matches",
    config = {
        connection = "certify",
        method = "GET",
        url = "http://127.0.0.1:18735/job",
        headers = "Accept: application/json",
        body = "",
        timeout_ms = 2000,
        status = 0,
        json_pointer = "/job/state",
        json_value = "done",
        once = false
    },
    grants = { http = ["127.0.0.1:18735"] },
)]
pub struct JobDone;

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("CERTIFY FAILED: {msg}");
    std::process::exit(1);
}

/// Package the provider and unpack it into `providers`.
fn stage_provider(work: &std::path::Path, providers: &PathBuf) {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let archive = work.join(format!("{PROVIDER}.cloacina"));
    let mut opts = ProviderPackageOptions::new(crate_dir);
    opts.output = Some(archive.clone());
    opts.release = true;
    opts.runtime = ProviderRuntime::Wasm;
    println!("==> Packaging {PROVIDER} (wasm32-wasip3, release build)...");
    package_constructor_provider(&opts).unwrap_or_else(|e| fail(format!("package: {e}")));
    unpack_provider_archive(&archive, providers, &[])
        .unwrap_or_else(|e| fail(format!("unpack: {e}")));
    set_provider_search_path(providers);
}

async fn start_runner(url: &str) -> DefaultRunner {
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(true)
        .trigger_base_poll_interval(Duration::from_millis(100))
        .enable_registry_reconciler(false)
        .build()
        .unwrap_or_else(|e| fail(format!("runner config: {e}")));
    DefaultRunner::builder()
        .database_url(url)
        .with_config(config)
        .runtime_arc(Arc::new(cloacina::Runtime::new()))
        .build()
        .await
        .unwrap_or_else(|e| fail(format!("runner: {e}")))
}

async fn schedule_triggers(runner: &DefaultRunner) {
    for (trigger, wf) in [("ServiceReady", "on_ready"), ("JobDone", "on_job_done")] {
        runner
            .dal()
            .schedule()
            .upsert_trigger(NewSchedule::trigger(
                trigger,
                wf,
                Duration::from_millis(200),
            ))
            .await
            .unwrap_or_else(|e| fail(format!("schedule {trigger}: {e}")));
    }
}

async fn run(runner: &DefaultRunner, name: &str) -> Context<Value> {
    match runner.execute(name, Context::new()).await {
        Ok(r) if r.status == WorkflowStatus::Completed => r.final_context,
        Ok(r) => fail(format!("{name}: {:?} {:?}", r.status, r.error_message)),
        Err(e) => fail(format!("{name}: {e}")),
    }
}

async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        if Instant::now() > deadline {
            fail(format!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn certify(server: &TestServer) {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers);
    let url = format!("sqlite://{}", work.path().join("runner.db").display());
    let runner = start_runner(&url).await;

    // ---- request: method, URL, headers from a credential, body ----
    server.on("POST", "/events", Reply::json(201, &json!({"id": 42})));
    let out = run(&runner, "call_api").await;
    if out.get("status") != Some(&json!(201)) || out.get("event_id") != Some(&json!(42)) {
        fail(format!(
            "call_api: status {:?} event_id {:?}",
            out.get("status"),
            out.get("event_id")
        ));
    }
    let seen = server.requests();
    let sent = seen
        .iter()
        .find(|r| r.method == "POST")
        .unwrap_or_else(|| fail("call_api sent no POST"));
    if sent.path != "/events?source=certify"
        || sent.header("authorization") != Some(&format!("Bearer {TOKEN}"))
        || sent.header("content-type") != Some("application/json")
        || sent.body_text() != r#"{"event":"deploy"}"#
    {
        fail(format!("call_api sent {sent:?}"));
    }
    println!("ok   request: POST with a credential header; status 201, id 42 in the context");

    // ---- request: a body over 1 MiB goes to a file ----
    server.on("GET", "/big", Reply::large(200, 2 * MIB));
    let out = run(&runner, "fetch_big").await;
    let path = out
        .get("body_path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            fail(format!(
                "fetch_big: no body_path in {:?}",
                out.get("body_len")
            ))
        });
    let len = std::fs::metadata(&path)
        .unwrap_or_else(|e| fail(format!("fetch_big: {}: {e}", path.display())))
        .len();
    if len != 2 * MIB || out.get("body").is_some() {
        fail(format!("fetch_big: file of {len} bytes"));
    }
    let _ = std::fs::remove_file(&path);
    println!("ok   request: a 2 MiB body went to {}", path.display());

    // ---- request: a host outside the grant ----
    let before = server.requests().len();
    match runner.execute("denied", Context::new()).await {
        Ok(r) if r.status == WorkflowStatus::Completed => {
            fail("denied: a request outside the http grant passed")
        }
        Ok(r) => println!(
            "ok   request: outside the http grant: {:?} {}",
            r.status,
            r.error_message.unwrap_or_default()
        ),
        Err(e) => println!("ok   request: outside the http grant: {e}"),
    }
    if server.requests().len() != before {
        fail("denied: the request reached the server");
    }

    // ---- request: a 429 (CLOACINA-T-1354) ----
    server.on("GET", "/busy", Reply::rate_limited("3"));
    match runner.execute("busy_default", Context::new()).await {
        Ok(r) if r.status == WorkflowStatus::Completed => fail("busy_default: a 429 passed"),
        Ok(_) | Err(_) => {}
    }
    let busy = server
        .requests()
        .iter()
        .filter(|r| r.path == "/busy")
        .count();
    if busy != 1 {
        fail(format!("busy_default: {busy} requests, want 1 (no retry)"));
    }
    println!("ok   request: a 429 failed the task with no retry");

    server.on_sequence(
        "GET",
        "/later",
        vec![
            Reply::rate_limited("3"),
            Reply::json(200, &json!({"ok": true})),
        ],
    );
    let out = run(&runner, "busy_retry").await;
    if out.get("status") != Some(&json!(200)) {
        fail(format!("busy_retry: status {:?}", out.get("status")));
    }
    let later: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.path == "/later")
        .collect();
    if later.len() != 2 {
        fail(format!("busy_retry: {} requests, want 2", later.len()));
    }
    let waited = later[1].received_at - later[0].received_at;
    if waited < Duration::from_secs(3) {
        fail(format!(
            "busy_retry: retried after {waited:?}, before Retry-After: 3"
        ));
    }
    println!("ok   request (retry_on_429): retried after {waited:?} (Retry-After: 3)");

    // ---- url_matches: status, once ----
    server.on("GET", "/ready", Reply::text(503, "starting"));
    server.on(
        "GET",
        "/job",
        Reply::json(200, &json!({"job": {"state": "running"}})),
    );
    schedule_triggers(&runner).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    if !READY_FIRES.lock().unwrap().is_empty() || !JOB_FIRES.lock().unwrap().is_empty() {
        fail("a trigger fired before its URL matched");
    }
    server.on("GET", "/ready", Reply::text(200, "ok"));
    wait_for("ServiceReady to fire", || {
        !READY_FIRES.lock().unwrap().is_empty()
    })
    .await;
    // More polls while it still matches: no second fire.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let ready = READY_FIRES.lock().unwrap().clone();
    if ready != vec![json!(200)] {
        fail(format!("ServiceReady fired {ready:?}, want [200]"));
    }
    println!("ok   url_matches (status 200, once): fired once when /ready turned to 200");

    // ---- url_matches: JSON Pointer, each poll ----
    server.on(
        "GET",
        "/job",
        Reply::json(200, &json!({"job": {"state": "done"}})),
    );
    wait_for("JobDone to fire twice", || {
        JOB_FIRES.lock().unwrap().len() >= 2
    })
    .await;
    server.on(
        "GET",
        "/job",
        Reply::json(200, &json!({"job": {"state": "running"}})),
    );
    let jobs = JOB_FIRES.lock().unwrap().clone();
    if jobs.iter().any(|v| v != &json!("done")) {
        fail(format!("JobDone fired with {jobs:?}"));
    }
    println!(
        "ok   url_matches (json_pointer /job/state = done): fired on each poll ({} fires)",
        jobs.len()
    );

    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
}

fn main() {
    // Set the credential before any thread starts.
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HTTP_CERTIFY_TOKEN", TOKEN);
    }
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "cloacina=warn".into()))
        .init();
    std::fs::create_dir_all(DATA_DIR).unwrap_or_else(|e| fail(format!("{DATA_DIR}: {e}")));
    let server = TestServer::start_on(PORT);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(certify(&server));
    println!("CERTIFIED: {PROVIDER}");
}
