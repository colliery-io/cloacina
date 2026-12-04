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

//! The certify harness and Rust consumer fixture of `cloacina-provider-slack`
//! (CLOACINA-T-1336).
//!
//! 1. Package the provider (wasm32-wasip3) and stage it.
//! 2. Start the local HTTP test server on `127.0.0.1:18736`, in place of the
//!    Slack Web API. The `constructor!` config and grants are literals, so
//!    the port is fixed.
//! 3. `notify`: `post_message` posts the config text with the token of
//!    `SLACK_CERTIFY_TOKEN`; a task reads `channel` and `ts`.
//! 4. `notify_blocks`: a task sets `message_text` and `message_blocks`;
//!    `post_message` posts them.
//! 5. `notify` with an `ok: false` answer fails with Slack's error code.
//! 6. `notify` with a 429 fails with the wait, with no retry
//!    (`retry_on_429 = false`, CLOACINA-T-1354).
//! 6a. `notify_retry` (`retry_on_429 = true`): after a 429 with
//!    `Retry-After: 3`, the task runs again no sooner than 3 seconds later.
//! 7. `no_token`: a connection with no token variable fails with its name.
//!
//! Exit 0 earns the compat claim. The harness sets `SLACK_CERTIFY_TOKEN`
//! itself. No Slack account is used.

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

const PROVIDER: &str = "cloacina-provider-slack";
const PORT: u16 = 18736;
const PATH: &str = "/api/chat.postMessage";
const TOKEN: &str = "xoxb-certify-token";

#[workflow(name = "notify", description = "Post the config text")]
pub mod notify {
    use super::*;

    constructor!(
        id = "post",
        from = "cloacina-provider-slack@0.1.0",
        constructor = "post_message",
        config = {
            connection = "certify",
            api_url = "http://127.0.0.1:18736/api",
            channel = "C0CERTIFY01",
            text = "deploy finished",
            timeout_ms = 5000,
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18736"], env = ["SLACK_CERTIFY_TOKEN"] },
    );

    #[task(id = "read_post", dependencies = ["post"])]
    pub async fn read_post(context: &mut Context<Value>) -> Result<(), TaskError> {
        let ts = context.get("ts").cloned().unwrap_or(Value::Null);
        context.insert("posted_ts", ts)?;
        Ok(())
    }
}

#[workflow(
    name = "notify_blocks",
    description = "Post text and blocks from a task"
)]
pub mod notify_blocks {
    use super::*;

    #[task(id = "build_message", dependencies = [])]
    pub async fn build_message(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert("message_text", json!("3 jobs failed"))?;
        context.insert(
            "message_blocks",
            json!([
                {"type": "section", "text": {"type": "mrkdwn", "text": "*3* jobs failed"}}
            ]),
        )?;
        Ok(())
    }

    constructor!(
        id = "post_blocks",
        from = "cloacina-provider-slack@0.1.0",
        constructor = "post_message",
        config = {
            connection = "certify",
            api_url = "http://127.0.0.1:18736/api",
            channel = "C0CERTIFY01",
            text = "",
            timeout_ms = 5000,
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18736"], env = ["SLACK_CERTIFY_TOKEN"] },
        dependencies = ["build_message"],
    );
}

#[workflow(
    name = "notify_retry",
    description = "A 429, retried after Retry-After"
)]
pub mod notify_retry {
    constructor!(
        id = "post_retry",
        from = "cloacina-provider-slack@0.1.0",
        constructor = "post_message",
        config = {
            connection = "certify",
            api_url = "http://127.0.0.1:18736/api",
            channel = "C0CERTIFY01",
            text = "deploy finished",
            timeout_ms = 5000,
            retry_on_429 = true
        },
        grants = { http = ["127.0.0.1:18736"], env = ["SLACK_CERTIFY_TOKEN"] },
    );
}

#[workflow(name = "no_token", description = "A connection with no token variable")]
pub mod no_token {
    constructor!(
        id = "post_no_token",
        from = "cloacina-provider-slack@0.1.0",
        constructor = "post_message",
        config = {
            connection = "certify-none",
            api_url = "http://127.0.0.1:18736/api",
            channel = "C0CERTIFY01",
            text = "never sent",
            timeout_ms = 5000,
            retry_on_429 = false
        },
        grants = { http = ["127.0.0.1:18736"], env = ["SLACK_CERTIFY_NONE_TOKEN"] },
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

/// The JSON body of request `i`, checked for the method, path and token.
fn sent_body(server: &TestServer, i: usize) -> Value {
    let seen = server.requests();
    let sent = seen
        .get(i)
        .unwrap_or_else(|| fail(format!("request {i} was not sent")));
    if sent.method != "POST"
        || sent.path != PATH
        || sent.header("authorization") != Some(&format!("Bearer {TOKEN}"))
    {
        fail(format!("request {i}: {sent:?}"));
    }
    serde_json::from_str(&sent.body_text())
        .unwrap_or_else(|e| fail(format!("request {i}: body is not JSON: {e}")))
}

async fn certify(server: &TestServer) {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers);
    let url = format!("sqlite://{}", work.path().join("runner.db").display());
    let runner = start_runner(&url).await;

    // ---- post the config text ----
    server.on(
        "POST",
        PATH,
        Reply::json(
            200,
            &json!({"ok": true, "channel": "C0CERTIFY01", "ts": "1700000000.000100"}),
        ),
    );
    let out = run(&runner, "notify").await;
    if out.get("channel") != Some(&json!("C0CERTIFY01"))
        || out.get("posted_ts") != Some(&json!("1700000000.000100"))
    {
        fail(format!(
            "notify: channel {:?} posted_ts {:?}",
            out.get("channel"),
            out.get("posted_ts")
        ));
    }
    let body = sent_body(server, 0);
    if body != json!({"channel": "C0CERTIFY01", "text": "deploy finished"}) {
        fail(format!("notify sent {body}"));
    }
    println!("ok   post_message: text posted with the token; channel and ts in the context");

    // ---- text and blocks from a task ----
    let out = run(&runner, "notify_blocks").await;
    let body = sent_body(server, 1);
    if body["text"] != json!("3 jobs failed")
        || body["blocks"][0]["text"]["text"] != json!("*3* jobs failed")
        || out.get("ts") != Some(&json!("1700000000.000100"))
    {
        fail(format!("notify_blocks sent {body}"));
    }
    println!("ok   post_message: message_text and message_blocks from a task");

    // ---- ok: false ----
    server.on(
        "POST",
        PATH,
        Reply::json(200, &json!({"ok": false, "error": "not_in_channel"})),
    );
    let before = server.requests().len();
    let (err, attempts) = run_fails(&runner, "notify").await;
    if !err.contains("Slack error `not_in_channel`") || err.contains(TOKEN) {
        fail(format!("notify with ok: false: {err}"));
    }
    one_request_per_attempt(server, before, attempts, "ok: false");
    println!("ok   post_message: ok: false fails: {err}");

    // ---- 429 ----
    server.on("POST", PATH, Reply::rate_limited("20"));
    let before = server.requests().len();
    let (err, attempts) = run_fails(&runner, "notify").await;
    if !err.contains("wait 20 seconds (Retry-After: 20)") {
        fail(format!("notify with a 429: {err}"));
    }
    if attempts != 1 {
        fail(format!(
            "notify with a 429: {attempts} attempts, want 1 (no retry)"
        ));
    }
    one_request_per_attempt(server, before, attempts, "429");
    println!("ok   post_message: a 429 fails with no retry: {err}");

    // ---- 429 with retry_on_429 (CLOACINA-T-1354) ----
    server.on_sequence(
        "POST",
        PATH,
        vec![
            Reply::rate_limited("3"),
            Reply::json(
                200,
                &json!({"ok": true, "channel": "C0CERTIFY01", "ts": "1700000000.000300"}),
            ),
        ],
    );
    let before = server.requests().len();
    let out = run(&runner, "notify_retry").await;
    if out.get("ts") != Some(&json!("1700000000.000300")) {
        fail(format!("notify_retry: ts {:?}", out.get("ts")));
    }
    let sent: Vec<_> = server.requests().into_iter().skip(before).collect();
    if sent.len() != 2 {
        fail(format!("notify_retry: {} requests, want 2", sent.len()));
    }
    let waited = sent[1].received_at - sent[0].received_at;
    if waited < std::time::Duration::from_secs(3) {
        fail(format!(
            "notify_retry: retried after {waited:?}, before Retry-After: 3"
        ));
    }
    println!("ok   post_message (retry_on_429): retried after {waited:?} (Retry-After: 3)");

    // ---- no token ----
    let before = server.requests().len();
    let (err, _) = run_fails(&runner, "no_token").await;
    if !err.contains("`SLACK_CERTIFY_NONE_TOKEN`") {
        fail(format!("no_token: {err}"));
    }
    if server.requests().len() != before {
        fail("no_token: a request was sent");
    }
    println!("ok   post_message: a missing token is named: {err}");

    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
}

fn main() {
    // Set the credential before any thread starts.
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("SLACK_CERTIFY_TOKEN", TOKEN);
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
