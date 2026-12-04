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

//! CLOACINA-T-1335 — the members of `providers/cloacina-provider-http`, built
//! for `wasm32-wasip3` and loaded with grants, against the local test server
//! of `cloacina-testing`:
//!   * `request` sends the method, URL, headers and body, and puts status,
//!     headers and body in the context; a body over 1 MiB goes to a file;
//!     a 4xx or 5xx fails unless it is accepted; the params replace the body
//!     and the path;
//!   * `url_matches` fires on a status, or on a JSON value, and skips
//!     otherwise; `once` fires once until a miss;
//!   * a `${KEY}` header comes from `HTTP_<CONNECTION>_<KEY>`; a missing one
//!     is named;
//!   * a host outside the `http` grant is refused.
//!
//! Feature-gated (`constructors-wasm`). Needs the `wasm32-wasip3` target.
#![cfg(feature = "constructors-wasm")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, WasmTarget, package_constructor_provider,
};
use cloacina::registry::loader::constructor_loader::{TriggerBinding, load_trigger_constructor};
use cloacina::registry::loader::grants::{GrantSpec, ResolvedGrants, translate};
use cloacina::registry::loader::load_task_constructor;
use cloacina::retry::RetryHint;
use cloacina::trigger::{Trigger, TriggerResult};
use cloacina::{Context, TaskError};
use cloacina_testing::http_server::{Reply, TestServer, large_body_byte};
use serde::Serialize;
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-http";
const MIB: u64 = 1 << 20;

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
            ProviderPackageOptions::new(repo_root().join("providers/cloacina-provider-http"));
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

/// The `#[config]` of `request`, in declaration order.
#[derive(Serialize, Clone)]
struct RequestConfig {
    connection: String,
    method: String,
    url: String,
    headers: String,
    body: String,
    accepted_statuses: String,
    timeout_ms: u64,
    output_dir: String,
    retry_on_429: bool,
}

impl RequestConfig {
    fn get(url: String) -> Self {
        Self {
            connection: "t1335".into(),
            method: "GET".into(),
            url,
            headers: String::new(),
            body: String::new(),
            accepted_statuses: String::new(),
            timeout_ms: 5_000,
            output_dir: String::new(),
            retry_on_429: false,
        }
    }
}

/// The `#[config]` of `url_matches`, in declaration order.
#[derive(Serialize, Clone)]
struct MatchConfig {
    connection: String,
    method: String,
    url: String,
    headers: String,
    body: String,
    timeout_ms: u64,
    status: u16,
    json_pointer: String,
    json_value: String,
    once: bool,
}

impl MatchConfig {
    fn get(url: String) -> Self {
        Self {
            connection: "t1335".into(),
            method: "GET".into(),
            url,
            headers: String::new(),
            body: String::new(),
            timeout_ms: 5_000,
            status: 0,
            json_pointer: String::new(),
            json_value: String::new(),
            once: false,
        }
    }
}

fn grants(spec: GrantSpec) -> ResolvedGrants {
    translate(&spec).expect("translate the grants")
}

/// An `http` grant on the test server.
fn http_grant(server: &TestServer) -> GrantSpec {
    GrantSpec {
        http: vec![server.addr().to_string()],
        ..GrantSpec::default()
    }
}

/// Run `request` with `config` and context `params` under `grants`.
async fn request(
    config: &RequestConfig,
    grants: &ResolvedGrants,
    params: Value,
) -> Result<Context<Value>, String> {
    let task = load_task_constructor(provider_root(), PROVIDER, "request", config, grants)
        .expect("load the request member");
    let mut ctx = Context::new();
    for (key, value) in params.as_object().unwrap() {
        ctx.insert(key, value.clone()).unwrap();
    }
    task.execute(ctx).await.map_err(|e| e.to_string())
}

/// Run `request` and give the task error of its failure (CLOACINA-T-1354).
async fn request_error(config: &RequestConfig, grants: &ResolvedGrants) -> TaskError {
    let task = load_task_constructor(provider_root(), PROVIDER, "request", config, grants)
        .expect("load the request member");
    task.execute(Context::new())
        .await
        .expect_err("the request fails")
}

fn url_matches(config: &MatchConfig, grants: &ResolvedGrants) -> Arc<dyn Trigger> {
    load_trigger_constructor(
        provider_root(),
        PROVIDER,
        "url_matches",
        config,
        TriggerBinding::default(),
        grants,
    )
    .expect("load the url_matches member")
}

/// Poll once: `Some(fire context)` on a fire, `None` on a skip.
async fn poll(trigger: &Arc<dyn Trigger>) -> Result<Option<Context<Value>>, String> {
    match trigger.poll().await.map_err(|e| e.to_string())? {
        TriggerResult::Fire(ctx) => Ok(Some(ctx.unwrap_or_default())),
        TriggerResult::Skip => Ok(None),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_sends_method_url_headers_and_body_and_sets_the_response() {
    let server = TestServer::start();
    server.on(
        "POST",
        "/hook",
        Reply::json(201, &json!({"ok": true})).header("x-request-id", "r-1"),
    );
    let mut config = RequestConfig::get(server.url("/hook?team=robin"));
    config.method = "post".into();
    config.headers = "Content-Type: application/json\nX-Trace: t-7".into();
    config.body = r#"{"text":"hello"}"#.into();

    let out = request(&config, &grants(http_grant(&server)), json!({}))
        .await
        .expect("request runs");
    assert_eq!(out.get("status"), Some(&json!(201)));
    assert_eq!(out.get("body"), Some(&json!(r#"{"ok":true}"#)));
    assert_eq!(out.get("json"), Some(&json!({"ok": true})));
    assert_eq!(out.get("body_len"), Some(&json!(11)));
    assert_eq!(out.get("headers").unwrap()["x-request-id"], json!("r-1"));

    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/hook?team=robin");
    assert_eq!(seen[0].header("content-type"), Some("application/json"));
    assert_eq!(seen[0].header("x-trace"), Some("t-7"));
    assert_eq!(seen[0].body_text(), r#"{"text":"hello"}"#);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_params_replace_the_body_and_the_path() {
    let server = TestServer::start();
    server.on("PUT", "/items/7", Reply::status(204));
    let mut config = RequestConfig::get(server.url("/unused?x=1"));
    config.method = "PUT".into();
    config.body = "config body".into();

    let out = request(
        &config,
        &grants(http_grant(&server)),
        json!({"request_body": {"name": "sam"}, "request_path": "/items/7"}),
    )
    .await
    .expect("request runs");
    assert_eq!(out.get("status"), Some(&json!(204)));
    assert_eq!(out.get("body"), Some(&json!("")));

    let seen = server.requests();
    assert_eq!(seen[0].path, "/items/7");
    assert_eq!(seen[0].body_text(), r#"{"name":"sam"}"#);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_puts_a_body_over_1_mib_in_a_file() {
    let server = TestServer::start();
    server.on("GET", "/big", Reply::large(200, MIB + 1));
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path().canonicalize().unwrap();
    let mut config = RequestConfig::get(server.url("/big"));
    config.output_dir = dir_path.display().to_string();
    let spec = GrantSpec {
        fs: vec![format!("rw:{}", dir_path.display())],
        ..http_grant(&server)
    };

    let out = request(&config, &grants(spec), json!({}))
        .await
        .expect("request runs");
    assert_eq!(out.get("body_len"), Some(&json!(MIB + 1)));
    assert!(out.get("body").is_none(), "no inline body");
    let path = PathBuf::from(out.get("body_path").unwrap().as_str().unwrap());
    assert!(path.starts_with(&dir_path), "{}", path.display());
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len() as u64, MIB + 1);
    assert!(
        bytes
            .iter()
            .enumerate()
            .all(|(i, b)| *b == large_body_byte(i as u64))
    );

    // At 1 MiB the body stays in the context.
    server.on("GET", "/exact", Reply::large(200, MIB));
    let config = RequestConfig::get(server.url("/exact"));
    let out = request(&config, &grants(http_grant(&server)), json!({}))
        .await
        .expect("request runs");
    assert_eq!(out.get("body_len"), Some(&json!(MIB)));
    assert!(out.get("body").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_fails_on_an_error_status_unless_it_is_accepted() {
    let server = TestServer::start();
    server.on(
        "GET",
        "/gone",
        Reply::json(404, &json!({"error": "no such item"})),
    );
    server.on("GET", "/down", Reply::text(503, "database is down"));
    let g = grants(http_grant(&server));

    let err = request(&RequestConfig::get(server.url("/gone")), &g, json!({}))
        .await
        .expect_err("a 404 fails");
    assert!(err.contains("HTTP 404"), "{err}");
    assert!(err.contains("no such item"), "{err}");

    let mut accepting = RequestConfig::get(server.url("/gone"));
    accepting.accepted_statuses = "404, 409".into();
    let out = request(&accepting, &g, json!({}))
        .await
        .expect("an accepted 404 passes");
    assert_eq!(out.get("status"), Some(&json!(404)));
    assert_eq!(out.get("json"), Some(&json!({"error": "no such item"})));

    let mut other = RequestConfig::get(server.url("/down"));
    other.accepted_statuses = "404".into();
    let err = request(&other, &g, json!({}))
        .await
        .expect_err("a 503 is not accepted");
    assert!(err.contains("HTTP 503"), "{err}");

    assert_eq!(server.requests().len(), 3, "each sent once");
}

/// CLOACINA-T-1354: a 429 fails with no retry by default; with
/// `retry_on_429`, the task asks for a retry after the `Retry-After` wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_429_is_not_retried_unless_retry_on_429_is_set() {
    let server = TestServer::start();
    server.on("GET", "/busy", Reply::rate_limited("30"));
    server.on("GET", "/down", Reply::text(503, "database is down"));
    let g = grants(http_grant(&server));

    let default = request_error(&RequestConfig::get(server.url("/busy")), &g).await;
    assert_eq!(default.retry_hint(), Some(RetryHint::Never));
    let text = default.to_string();
    assert!(text.contains("HTTP 429"), "{text}");
    assert!(text.contains("Retry-After: 30"), "{text}");

    let mut on = RequestConfig::get(server.url("/busy"));
    on.retry_on_429 = true;
    let hinted = request_error(&on, &g).await;
    assert_eq!(hinted.retry_hint(), Some(RetryHint::After { secs: 30 }));

    // Another error status keeps the retry policy, with the setting on or off.
    on.url = server.url("/down");
    assert_eq!(request_error(&on, &g).await.retry_hint(), None);
    assert_eq!(server.requests().len(), 3, "each sent once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_header_comes_from_the_credential_variable_and_a_missing_one_is_named() {
    // SAFETY: these names are used by this test only.
    unsafe {
        std::env::set_var("HTTP_T1335_TOKEN", "t-secret");
    }
    let server = TestServer::start();
    server.on("GET", "/me", Reply::json(200, &json!({"user": "robin"})));
    let spec = GrantSpec {
        env: vec!["HTTP_T1335_TOKEN".into(), "HTTP_T1335_MISSING".into()],
        ..http_grant(&server)
    };
    let g = grants(spec);

    let mut config = RequestConfig::get(server.url("/me"));
    config.headers = "Authorization: Bearer ${TOKEN}".into();
    request(&config, &g, json!({})).await.expect("request runs");
    assert_eq!(
        server.requests()[0].header("authorization"),
        Some("Bearer t-secret")
    );

    config.headers = "Authorization: Bearer ${MISSING}".into();
    let err = request(&config, &g, json!({}))
        .await
        .expect_err("a missing variable fails");
    assert!(err.contains("`HTTP_T1335_MISSING`"), "{err}");
    assert_eq!(server.requests().len(), 1, "nothing sent");

    // The same holds for the trigger.
    let mut config = MatchConfig::get(server.url("/me"));
    config.status = 200;
    config.headers = "Authorization: Bearer ${MISSING}".into();
    let err = poll(&url_matches(&config, &g))
        .await
        .expect_err("a missing variable fails the poll");
    assert!(err.contains("`HTTP_T1335_MISSING`"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_outside_the_http_grant_is_refused() {
    let server = TestServer::start();
    server.on("GET", "/x", Reply::status(200));
    let g = grants(GrantSpec {
        http: vec!["api.example.com".into()],
        ..GrantSpec::default()
    });

    let err = request(&RequestConfig::get(server.url("/x")), &g, json!({}))
        .await
        .expect_err("refused");
    assert!(
        err.contains("`http` grant does not name this host"),
        "{err}"
    );

    let mut config = MatchConfig::get(server.url("/x"));
    config.status = 200;
    let err = poll(&url_matches(&config, &g)).await.expect_err("refused");
    assert!(
        err.contains("`http` grant does not name this host"),
        "{err}"
    );
    assert!(server.requests().is_empty(), "nothing sent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_matches_fires_when_the_status_equals_the_configured_code() {
    let server = TestServer::start();
    server.on("GET", "/health", Reply::text(503, "starting"));
    let mut config = MatchConfig::get(server.url("/health"));
    config.status = 200;
    let trigger = url_matches(&config, &grants(http_grant(&server)));

    assert!(poll(&trigger).await.unwrap().is_none(), "503: skip");
    server.on("GET", "/health", Reply::text(200, "ok"));
    let fired = poll(&trigger).await.unwrap().expect("200: fire");
    assert_eq!(fired.get("status"), Some(&json!(200)));
    assert_eq!(fired.get("body"), Some(&json!("ok")));

    // A 4xx can be the match.
    server.on("GET", "/old", Reply::status(404));
    let mut gone = MatchConfig::get(server.url("/old"));
    gone.status = 404;
    let trigger = url_matches(&gone, &grants(http_grant(&server)));
    assert!(poll(&trigger).await.unwrap().is_some(), "404: fire");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_matches_fires_when_a_json_value_equals_the_configured_value() {
    let server = TestServer::start();
    server.on(
        "GET",
        "/job",
        Reply::json(200, &json!({"job": {"state": "running"}})),
    );
    let mut config = MatchConfig::get(server.url("/job"));
    config.json_pointer = "/job/state".into();
    config.json_value = "done".into();
    let trigger = url_matches(&config, &grants(http_grant(&server)));

    assert!(poll(&trigger).await.unwrap().is_none(), "running: skip");
    server.on("GET", "/job", Reply::text(200, "<html>maintenance</html>"));
    assert!(poll(&trigger).await.unwrap().is_none(), "not JSON: skip");
    server.on(
        "GET",
        "/job",
        Reply::json(200, &json!({"job": {"state": "done"}})),
    );
    let fired = poll(&trigger).await.unwrap().expect("done: fire");
    assert_eq!(fired.get("value"), Some(&json!("done")));

    // With no `status`, a 5xx fails the poll.
    server.on("GET", "/job", Reply::text(500, "boom"));
    let err = poll(&trigger).await.expect_err("a 500 fails the poll");
    assert!(err.contains("HTTP 500"), "{err}");

    // A JSON value that is not a string.
    server.on("GET", "/count", Reply::json(200, &json!({"count": 3})));
    let mut count = MatchConfig::get(server.url("/count"));
    count.json_pointer = "/count".into();
    count.json_value = "3".into();
    let trigger = url_matches(&count, &grants(http_grant(&server)));
    assert!(poll(&trigger).await.unwrap().is_some(), "3: fire");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_matches_with_once_fires_once_until_a_miss() {
    let server = TestServer::start();
    server.on("GET", "/ready", Reply::status(200));
    let mut config = MatchConfig::get(server.url("/ready"));
    config.status = 200;
    config.once = true;
    let trigger = url_matches(&config, &grants(http_grant(&server)));

    let poll_cursor = |cursor: Option<Value>| {
        let trigger = trigger.clone();
        async move {
            let (result, cursor) = trigger.poll_with_cursor(cursor).await.expect("polls");
            (matches!(result, TriggerResult::Fire(_)), cursor)
        }
    };
    let (fired, cursor) = poll_cursor(None).await;
    assert!(fired, "first match fires");
    assert_eq!(cursor, Some(json!({"matched": true})));
    let (fired, cursor) = poll_cursor(cursor).await;
    assert!(!fired, "still matching: no second fire");
    server.on("GET", "/ready", Reply::status(503));
    let (fired, cursor) = poll_cursor(cursor).await;
    assert!(!fired);
    assert_eq!(cursor, Some(json!({"matched": false})));
    server.on("GET", "/ready", Reply::status(200));
    let (fired, _) = poll_cursor(cursor).await;
    assert!(fired, "a match after a miss fires again");

    // Without `once`, each matching poll fires.
    config.once = false;
    let level = url_matches(&config, &grants(http_grant(&server)));
    assert!(poll(&level).await.unwrap().is_some());
    assert!(poll(&level).await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_matches_with_no_condition_fails_the_poll() {
    let server = TestServer::start();
    server.on("GET", "/x", Reply::status(200));
    let trigger = url_matches(
        &MatchConfig::get(server.url("/x")),
        &grants(http_grant(&server)),
    );
    let err = poll(&trigger).await.expect_err("no condition");
    assert!(
        err.contains("set `status`, `json_pointer`, or both"),
        "{err}"
    );
}
