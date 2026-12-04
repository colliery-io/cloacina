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

//! The certify harness and Rust consumer fixture of
//! `cloacina-provider-pagerduty` (CLOACINA-T-1337).
//!
//! 1. Package the provider (wasm32-wasip3) and stage it.
//! 2. Start the local HTTP test server on `127.0.0.1:18737`, in place of the
//!    PagerDuty Events API v2. The `constructor!` config and grants are
//!    literals, so the port is fixed.
//! 3. `page_and_resolve`: `trigger_incident` with no dedup key; PagerDuty's
//!    key goes into the context; a task copies it to `incident_dedup_key`;
//!    `resolve_incident` resolves it.
//! 4. `page_fixed`: `trigger_incident` with a dedup key in the config.
//! 5. `page_fixed` with a rejected event fails with PagerDuty's message.
//! 6. `page_fixed` with a 429 fails with the wait, with no retry
//!    (`retry_on_429 = false`, CLOACINA-T-1354).
//! 6a. `page_retry` (`retry_on_429 = true`): after a 429 with
//!    `Retry-After: 3`, the task runs again no sooner than 3 seconds later.
//! 7. `no_key`: a connection with no routing key variable fails with its
//!    name.
//!
//! Exit 0 earns the compat claim. The harness sets
//! `PAGERDUTY_CERTIFY_ROUTING_KEY` itself. No PagerDuty account is used.

// `#[workflow]` emits `cfg(feature = "packaged")` arms; this crate has none.
#![allow(unexpected_cfgs)]

use std::path::PathBuf;
use std::sync::Arc;

use cloacina::database::universal_types::UniversalUuid;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, ProviderRuntime, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, WorkflowExecutor, WorkflowStatus, task, workflow};
use cloacina_testing::http_server::{Reply, TestServer};
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-pagerduty";
const PORT: u16 = 18737;
const PATH: &str = "/v2/enqueue";
const ROUTING_KEY: &str = "rk-certify-00000000000000000000";

#[workflow(name = "page_and_resolve", description = "Trigger, then resolve")]
pub mod page_and_resolve {
    use super::*;

    constructor!(
        id = "page",
        from = "cloacina-provider-pagerduty@0.1.0",
        constructor = "trigger_incident",
        config = {
            connection = "certify",
            events_url = "http://127.0.0.1:18737/v2/enqueue",
            summary = "Nightly load failed",
            source = "certify-host",
            severity = "critical",
            dedup_key = "",
            timeout_ms = 5000,
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18737"], env = ["PAGERDUTY_CERTIFY_ROUTING_KEY"] },
    );

    #[task(id = "carry_key", dependencies = ["page"])]
    pub async fn carry_key(context: &mut Context<Value>) -> Result<(), TaskError> {
        let key = context.get("dedup_key").cloned().unwrap_or(Value::Null);
        context.insert("incident_dedup_key", key)?;
        Ok(())
    }

    constructor!(
        id = "resolve",
        from = "cloacina-provider-pagerduty@0.1.0",
        constructor = "resolve_incident",
        config = {
            connection = "certify",
            events_url = "http://127.0.0.1:18737/v2/enqueue",
            dedup_key = "",
            timeout_ms = 5000,
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18737"], env = ["PAGERDUTY_CERTIFY_ROUTING_KEY"] },
        dependencies = ["carry_key"],
    );
}

#[workflow(name = "page_fixed", description = "Trigger with a fixed dedup key")]
pub mod page_fixed {
    constructor!(
        id = "page_fixed_key",
        from = "cloacina-provider-pagerduty@0.1.0",
        constructor = "trigger_incident",
        config = {
            connection = "certify",
            events_url = "http://127.0.0.1:18737/v2/enqueue",
            summary = "Disk 90% on db-1",
            source = "db-1",
            severity = "warning",
            dedup_key = "certify-disk-db-1",
            timeout_ms = 5000,
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18737"], env = ["PAGERDUTY_CERTIFY_ROUTING_KEY"] },
    );
}

#[workflow(name = "page_retry", description = "A 429, retried after Retry-After")]
pub mod page_retry {
    constructor!(
        id = "page_retry_key",
        from = "cloacina-provider-pagerduty@0.1.0",
        constructor = "trigger_incident",
        config = {
            connection = "certify",
            events_url = "http://127.0.0.1:18737/v2/enqueue",
            summary = "Disk 90% on db-1",
            source = "db-1",
            severity = "warning",
            dedup_key = "certify-retry",
            timeout_ms = 5000,
            retry_on_429 = true
        },
        grants = { http = ["127.0.0.1:18737"], env = ["PAGERDUTY_CERTIFY_ROUTING_KEY"] },
    );
}

#[workflow(name = "no_key", description = "A connection with no routing key")]
pub mod no_key {
    constructor!(
        id = "page_no_key",
        from = "cloacina-provider-pagerduty@0.1.0",
        constructor = "trigger_incident",
        config = {
            connection = "certify-none",
            events_url = "http://127.0.0.1:18737/v2/enqueue",
            summary = "never sent",
            source = "certify-host",
            severity = "info",
            dedup_key = "",
            timeout_ms = 5000,
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18737"], env = ["PAGERDUTY_CERTIFY_NONE_ROUTING_KEY"] },
    );
}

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
        .enable_trigger_scheduling(false)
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

async fn run(runner: &DefaultRunner, name: &str) -> Context<Value> {
    match runner.execute(name, Context::new()).await {
        Ok(r) if r.status == WorkflowStatus::Completed => r.final_context,
        Ok(r) => fail(format!("{name}: {:?} {:?}", r.status, r.error_message)),
        Err(e) => fail(format!("{name}: {e}")),
    }
}

/// Run `name` and expect it to fail. Gives the last error of the failed
/// task and its number of attempts. The engine retries a failed task by its
/// retry policy (H4): the member itself sends one request per attempt.
async fn run_fails(runner: &DefaultRunner, name: &str) -> (String, i32) {
    let result = match runner.execute(name, Context::new()).await {
        Ok(r) if r.status == WorkflowStatus::Completed => fail(format!("{name}: passed")),
        Ok(r) => r,
        Err(e) => fail(format!("{name}: {e}")),
    };
    let tasks = runner
        .dal()
        .task_execution()
        .get_all_tasks_for_workflow(UniversalUuid::from(result.execution_id))
        .await
        .unwrap_or_else(|e| fail(format!("{name}: task executions: {e}")));
    let failed = tasks
        .iter()
        .find(|t| t.last_error.is_some() || t.error_details.is_some())
        .unwrap_or_else(|| fail(format!("{name}: no task error in {tasks:?}")));
    let error = failed
        .last_error
        .clone()
        .or_else(|| failed.error_details.clone())
        .unwrap_or_default();
    (error, failed.attempt)
}

/// The member sent one request for each attempt of the engine: it does not
/// retry.
fn one_request_per_attempt(server: &TestServer, before: usize, attempts: i32, what: &str) {
    let sent = server.requests().len() - before;
    if sent != attempts as usize {
        fail(format!("{what}: {sent} requests for {attempts} attempts"));
    }
}

/// The JSON body of request `i`, checked for the method and the path.
fn sent_body(server: &TestServer, i: usize) -> Value {
    let seen = server.requests();
    let sent = seen
        .get(i)
        .unwrap_or_else(|| fail(format!("request {i} was not sent")));
    if sent.method != "POST" || sent.path != PATH {
        fail(format!("request {i}: {sent:?}"));
    }
    serde_json::from_str(&sent.body_text())
        .unwrap_or_else(|e| fail(format!("request {i}: body is not JSON: {e}")))
}

fn accepted(dedup_key: &str) -> Reply {
    Reply::json(
        202,
        &json!({"status": "success", "message": "Event processed", "dedup_key": dedup_key}),
    )
}

async fn certify(server: &TestServer) {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers);
    let url = format!("sqlite://{}", work.path().join("runner.db").display());
    let runner = start_runner(&url).await;

    // ---- trigger, then resolve the key that PagerDuty returns ----
    server.on("POST", PATH, accepted("pd-certify-1"));
    let out = run(&runner, "page_and_resolve").await;
    if out.get("dedup_key") != Some(&json!("pd-certify-1")) {
        fail(format!(
            "page_and_resolve: dedup_key {:?}",
            out.get("dedup_key")
        ));
    }
    let trigger = sent_body(server, 0);
    let want = json!({
        "routing_key": ROUTING_KEY,
        "event_action": "trigger",
        "payload": {"summary": "Nightly load failed", "source": "certify-host", "severity": "critical"}
    });
    if trigger != want {
        fail(format!("page_and_resolve: trigger sent {trigger}"));
    }
    let resolve = sent_body(server, 1);
    let want =
        json!({"routing_key": ROUTING_KEY, "dedup_key": "pd-certify-1", "event_action": "resolve"});
    if resolve != want {
        fail(format!("page_and_resolve: resolve sent {resolve}"));
    }
    println!(
        "ok   trigger_incident then resolve_incident: key pd-certify-1 from PagerDuty, resolved"
    );

    // ---- a dedup key in the config ----
    server.on("POST", PATH, accepted("certify-disk-db-1"));
    let out = run(&runner, "page_fixed").await;
    let sent = sent_body(server, 2);
    if sent["dedup_key"] != json!("certify-disk-db-1")
        || sent["payload"]["severity"] != json!("warning")
        || out.get("dedup_key") != Some(&json!("certify-disk-db-1"))
    {
        fail(format!("page_fixed sent {sent}"));
    }
    println!("ok   trigger_incident: dedup key from the config");

    // ---- a rejected event ----
    server.on(
        "POST",
        PATH,
        Reply::json(
            400,
            &json!({
                "status": "invalid event",
                "message": "Event object is invalid",
                "errors": ["'payload.severity' is invalid"]
            }),
        ),
    );
    let before = server.requests().len();
    let (err, attempts) = run_fails(&runner, "page_fixed").await;
    if !err.contains("PagerDuty rejected the event (HTTP 400): Event object is invalid")
        || err.contains(ROUTING_KEY)
    {
        fail(format!("page_fixed rejected: {err}"));
    }
    one_request_per_attempt(server, before, attempts, "rejected");
    println!("ok   trigger_incident: a rejected event fails: {err}");

    // ---- 429 ----
    server.on("POST", PATH, Reply::rate_limited("40"));
    let before = server.requests().len();
    let (err, attempts) = run_fails(&runner, "page_fixed").await;
    if !err.contains("wait 40 seconds (Retry-After: 40)") {
        fail(format!("page_fixed with a 429: {err}"));
    }
    if attempts != 1 {
        fail(format!(
            "page_fixed with a 429: {attempts} attempts, want 1 (no retry)"
        ));
    }
    one_request_per_attempt(server, before, attempts, "429");
    println!("ok   trigger_incident: a 429 fails with no retry: {err}");

    // ---- 429 with retry_on_429 (CLOACINA-T-1354) ----
    server.on_sequence(
        "POST",
        PATH,
        vec![Reply::rate_limited("3"), accepted("certify-retry")],
    );
    let before = server.requests().len();
    let out = run(&runner, "page_retry").await;
    if out.get("dedup_key") != Some(&json!("certify-retry")) {
        fail(format!("page_retry: dedup_key {:?}", out.get("dedup_key")));
    }
    let sent: Vec<_> = server.requests().into_iter().skip(before).collect();
    if sent.len() != 2 {
        fail(format!("page_retry: {} requests, want 2", sent.len()));
    }
    let waited = sent[1].received_at - sent[0].received_at;
    if waited < std::time::Duration::from_secs(3) {
        fail(format!(
            "page_retry: retried after {waited:?}, before Retry-After: 3"
        ));
    }
    println!("ok   trigger_incident (retry_on_429): retried after {waited:?} (Retry-After: 3)");

    // ---- no routing key ----
    let before = server.requests().len();
    let (err, _) = run_fails(&runner, "no_key").await;
    if !err.contains("`PAGERDUTY_CERTIFY_NONE_ROUTING_KEY`") {
        fail(format!("no_key: {err}"));
    }
    if server.requests().len() != before {
        fail("no_key: a request was sent");
    }
    println!("ok   trigger_incident: a missing routing key is named: {err}");

    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
}

fn main() {
    // Set the credential before any thread starts.
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("PAGERDUTY_CERTIFY_ROUTING_KEY", ROUTING_KEY);
    }
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "cloacina=warn".into()))
        .init();
    let server = TestServer::start_on(PORT);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(certify(&server));
    println!("CERTIFIED: {PROVIDER}");
}
