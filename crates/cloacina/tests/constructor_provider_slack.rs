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

//! CLOACINA-T-1336 — the `post_message` member of
//! `providers/cloacina-provider-slack`, built for `wasm32-wasip3` and loaded
//! with grants, against the local test server of `cloacina-testing` (in
//! place of the Slack Web API):
//!   * it posts text, and optional blocks, to the configured channel, with
//!     the token of `SLACK_<CONNECTION>_TOKEN`, and puts `channel` and `ts`
//!     in the context;
//!   * a missing token variable is named, and nothing is sent;
//!   * an `ok: false` answer fails with Slack's error code;
//!   * a 429 fails with the `Retry-After` wait, and is sent once;
//!   * a host outside the `http` grant is refused.
//!
//! Feature-gated (`constructors-wasm`). Needs the `wasm32-wasip3` target.
#![cfg(feature = "constructors-wasm")]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use cloacina::Context;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, WasmTarget, package_constructor_provider,
};
use cloacina::registry::loader::grants::{GrantSpec, ResolvedGrants, translate};
use cloacina::registry::loader::load_task_constructor;
use cloacina::retry::RetryHint;
use cloacina_testing::http_server::{Reply, TestServer};
use serde::Serialize;
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-slack";
const PATH: &str = "/api/chat.postMessage";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The provider, packaged once per test binary and unpacked into a search
/// path.
fn provider_root() -> &'static Path {
    static P: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    let (_, root) = P.get_or_init(|| {
        let out = tempfile::tempdir().unwrap();
        let archive = out.path().join("provider.cloacina");
        let mut opts =
            ProviderPackageOptions::new(repo_root().join("providers/cloacina-provider-slack"));
        opts.output = Some(archive.clone());
        opts.release = false;
        let result = package_constructor_provider(&opts).expect("package the provider");
        assert_eq!(result.wasm_target, Some(WasmTarget::Wasip3));
        let root = out.path().join("providers");
        cloacina_workflow_plugin::unpack_limit::unpack_package(&archive, &root)
            .expect("unpack the provider");
        (out, root)
    });
    root
}

/// The `#[config]` of `post_message`, in declaration order.
#[derive(Serialize, Clone)]
struct PostConfig {
    connection: String,
    api_url: String,
    channel: String,
    text: String,
    timeout_ms: u64,
    retry_on_429: bool,
}

impl PostConfig {
    /// `connection` reads `SLACK_<CONNECTION>_TOKEN`.
    fn new(server: &TestServer, connection: &str) -> Self {
        Self {
            connection: connection.into(),
            api_url: server.url("/api"),
            channel: "C0123456789".into(),
            text: "deploy finished".into(),
            timeout_ms: 5_000,
            retry_on_429: false,
        }
    }
}

/// The `http` grant on the test server and the `env` grant on `vars`.
fn grants(server: &TestServer, vars: &[&str]) -> ResolvedGrants {
    translate(&GrantSpec {
        http: vec![server.addr().to_string()],
        env: vars.iter().map(|v| v.to_string()).collect(),
        ..GrantSpec::default()
    })
    .expect("translate the grants")
}

fn set_token(var: &str, value: &str) {
    // SAFETY: each test uses its own variable names.
    unsafe {
        std::env::set_var(var, value);
    }
}

/// Run `post_message` with `config` and context `params` under `grants`.
async fn post(
    config: &PostConfig,
    grants: &ResolvedGrants,
    params: Value,
) -> Result<Context<Value>, String> {
    let task = load_task_constructor(provider_root(), PROVIDER, "post_message", config, grants)
        .expect("load the post_message member");
    let mut ctx = Context::new();
    for (key, value) in params.as_object().unwrap() {
        ctx.insert(key, value.clone()).unwrap();
    }
    task.execute(ctx).await.map_err(|e| e.to_string())
}

fn slack_ok(channel: &str, ts: &str) -> Reply {
    Reply::json(
        200,
        &json!({"ok": true, "channel": channel, "ts": ts, "message": {"text": "x"}}),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_message_posts_the_text_with_the_token_and_sets_channel_and_ts() {
    set_token("SLACK_T1336_POST_TOKEN", "xoxb-t1336");
    let server = TestServer::start();
    server.on("POST", PATH, slack_ok("C0123456789", "1700000000.000100"));
    let config = PostConfig::new(&server, "t1336-post");

    let out = post(
        &config,
        &grants(&server, &["SLACK_T1336_POST_TOKEN"]),
        json!({}),
    )
    .await
    .expect("post_message runs");
    assert_eq!(out.get("channel"), Some(&json!("C0123456789")));
    assert_eq!(out.get("ts"), Some(&json!("1700000000.000100")));

    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, PATH);
    assert_eq!(seen[0].header("authorization"), Some("Bearer xoxb-t1336"));
    assert_eq!(
        seen[0].header("content-type"),
        Some("application/json; charset=utf-8")
    );
    let body: Value = serde_json::from_str(&seen[0].body_text()).unwrap();
    assert_eq!(
        body,
        json!({"channel": "C0123456789", "text": "deploy finished"})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_params_replace_the_text_and_add_blocks() {
    set_token("SLACK_T1336_BLOCKS_TOKEN", "xoxb-blocks");
    let server = TestServer::start();
    server.on("POST", PATH, slack_ok("C0123456789", "1700000000.000200"));
    let config = PostConfig::new(&server, "t1336-blocks");
    let g = grants(&server, &["SLACK_T1336_BLOCKS_TOKEN"]);
    let blocks = json!([
        {"type": "section", "text": {"type": "mrkdwn", "text": "*deploy* finished"}},
        {"type": "divider"}
    ]);

    // Blocks as a JSON array.
    post(
        &config,
        &g,
        json!({"message_text": "from a task", "message_blocks": blocks}),
    )
    .await
    .expect("post_message runs");
    // Blocks as a string that holds the array.
    post(&config, &g, json!({"message_blocks": blocks.to_string()}))
        .await
        .expect("post_message runs");

    let seen = server.requests();
    assert_eq!(seen.len(), 2);
    let first: Value = serde_json::from_str(&seen[0].body_text()).unwrap();
    assert_eq!(
        first,
        json!({"channel": "C0123456789", "text": "from a task", "blocks": blocks})
    );
    let second: Value = serde_json::from_str(&seen[1].body_text()).unwrap();
    assert_eq!(second["text"], json!("deploy finished"));
    assert_eq!(second["blocks"], blocks);

    // Blocks that are not an array fail before a request.
    let err = post(&config, &g, json!({"message_blocks": {"type": "divider"}}))
        .await
        .expect_err("blocks must be an array");
    assert!(err.contains("message_blocks"), "{err}");
    assert_eq!(server.requests().len(), 2, "nothing sent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_token_variable_is_named_and_nothing_is_sent() {
    let server = TestServer::start();
    server.on("POST", PATH, slack_ok("C1", "1.2"));
    let config = PostConfig::new(&server, "t1336-missing");

    // Granted but not set.
    let err = post(
        &config,
        &grants(&server, &["SLACK_T1336_MISSING_TOKEN"]),
        json!({}),
    )
    .await
    .expect_err("a missing token fails");
    assert!(err.contains("`SLACK_T1336_MISSING_TOKEN`"), "{err}");

    // Set in the host, but not in the `env` grant.
    set_token("SLACK_T1336_UNGRANTED_TOKEN", "xoxb-hidden");
    let config = PostConfig::new(&server, "t1336-ungranted");
    let err = post(&config, &grants(&server, &[]), json!({}))
        .await
        .expect_err("an ungranted token is not seen");
    assert!(err.contains("`SLACK_T1336_UNGRANTED_TOKEN`"), "{err}");
    assert!(!err.contains("xoxb-hidden"), "{err}");

    assert!(server.requests().is_empty(), "nothing sent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ok_false_answer_fails_with_the_slack_error_code() {
    set_token("SLACK_T1336_ERR_TOKEN", "xoxb-err");
    let server = TestServer::start();
    server.on(
        "POST",
        PATH,
        Reply::json(200, &json!({"ok": false, "error": "channel_not_found"})),
    );
    let config = PostConfig::new(&server, "t1336-err");

    let err = post(
        &config,
        &grants(&server, &["SLACK_T1336_ERR_TOKEN"]),
        json!({}),
    )
    .await
    .expect_err("ok: false fails");
    assert!(err.contains("Slack error `channel_not_found`"), "{err}");
    assert!(!err.contains("xoxb-err"), "{err}");
    assert_eq!(server.requests().len(), 1, "sent once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_429_names_the_wait_and_is_not_retried() {
    set_token("SLACK_T1336_RATE_TOKEN", "xoxb-rate");
    let server = TestServer::start();
    server.on("POST", PATH, Reply::rate_limited("30"));
    let config = PostConfig::new(&server, "t1336-rate");

    let err = post(
        &config,
        &grants(&server, &["SLACK_T1336_RATE_TOKEN"]),
        json!({}),
    )
    .await
    .expect_err("a 429 fails");
    assert!(err.contains("wait 30 seconds (Retry-After: 30)"), "{err}");
    assert_eq!(server.requests().len(), 1, "not retried");

    // CLOACINA-T-1354: no retry by default; with `retry_on_429`, a retry
    // after the `Retry-After` wait.
    async fn hint(config: &PostConfig, g: &ResolvedGrants) -> Option<RetryHint> {
        load_task_constructor(provider_root(), PROVIDER, "post_message", config, g)
            .expect("load the post_message member")
            .execute(Context::new())
            .await
            .expect_err("a 429 fails")
            .retry_hint()
    }
    let g = grants(&server, &["SLACK_T1336_RATE_TOKEN"]);
    assert_eq!(hint(&config, &g).await, Some(RetryHint::Never));
    let mut on = config;
    on.retry_on_429 = true;
    assert_eq!(hint(&on, &g).await, Some(RetryHint::After { secs: 30 }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_outside_the_http_grant_is_refused() {
    set_token("SLACK_T1336_DENY_TOKEN", "xoxb-deny");
    let server = TestServer::start();
    server.on("POST", PATH, slack_ok("C1", "1.2"));
    let config = PostConfig::new(&server, "t1336-deny");
    let g = translate(&GrantSpec {
        http: vec!["slack.com".into()],
        env: vec!["SLACK_T1336_DENY_TOKEN".into()],
        ..GrantSpec::default()
    })
    .unwrap();

    let err = post(&config, &g, json!({})).await.expect_err("refused");
    assert!(
        err.contains("`http` grant does not name this host"),
        "{err}"
    );
    assert!(server.requests().is_empty(), "nothing sent");
}
