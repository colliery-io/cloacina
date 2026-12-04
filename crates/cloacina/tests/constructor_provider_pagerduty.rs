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

//! CLOACINA-T-1337 — the `trigger_incident` and `resolve_incident` members of
//! `providers/cloacina-provider-pagerduty`, built for `wasm32-wasip3` and
//! loaded with grants, against the local test server of `cloacina-testing`
//! (in place of the PagerDuty Events API v2):
//!   * `trigger_incident` sends summary, source, severity and a dedup key;
//!   * `resolve_incident` sends a resolve event for a dedup key;
//!   * the routing key comes from `PAGERDUTY_<CONNECTION>_ROUTING_KEY`; a
//!     missing one is named, and nothing is sent;
//!   * the context gets the dedup key that PagerDuty returns;
//!   * a rejected event fails with PagerDuty's message; a 429 names the
//!     wait; each call is sent once;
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

const PROVIDER: &str = "cloacina-provider-pagerduty";
const PATH: &str = "/v2/enqueue";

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
            ProviderPackageOptions::new(repo_root().join("providers/cloacina-provider-pagerduty"));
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

/// The `#[config]` of `trigger_incident`, in declaration order.
#[derive(Serialize, Clone)]
struct TriggerConfig {
    connection: String,
    events_url: String,
    summary: String,
    source: String,
    severity: String,
    dedup_key: String,
    timeout_ms: u64,
    retry_on_429: bool,
}

impl TriggerConfig {
    fn new(server: &TestServer, connection: &str) -> Self {
        Self {
            connection: connection.into(),
            events_url: server.url(PATH),
            summary: "Disk full on db-1".into(),
            source: "db-1".into(),
            severity: "critical".into(),
            dedup_key: String::new(),
            timeout_ms: 5_000,
            retry_on_429: false,
        }
    }
}

/// The `#[config]` of `resolve_incident`, in declaration order.
#[derive(Serialize, Clone)]
struct ResolveConfig {
    connection: String,
    events_url: String,
    dedup_key: String,
    timeout_ms: u64,
    retry_on_429: bool,
}

impl ResolveConfig {
    fn new(server: &TestServer, connection: &str) -> Self {
        Self {
            connection: connection.into(),
            events_url: server.url(PATH),
            dedup_key: String::new(),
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

fn set_var(var: &str, value: &str) {
    // SAFETY: each test uses its own variable names.
    unsafe {
        std::env::set_var(var, value);
    }
}

/// Run `member` with `config` and context `params` under `grants`.
async fn run<C: Serialize>(
    member: &str,
    config: &C,
    grants: &ResolvedGrants,
    params: Value,
) -> Result<Context<Value>, String> {
    let task = load_task_constructor(provider_root(), PROVIDER, member, config, grants)
        .unwrap_or_else(|e| panic!("load {member}: {e}"));
    let mut ctx = Context::new();
    for (key, value) in params.as_object().unwrap() {
        ctx.insert(key, value.clone()).unwrap();
    }
    task.execute(ctx).await.map_err(|e| e.to_string())
}

fn accepted(dedup_key: &str) -> Reply {
    Reply::json(
        202,
        &json!({"status": "success", "message": "Event processed", "dedup_key": dedup_key}),
    )
}

fn sent_json(server: &TestServer, i: usize) -> Value {
    serde_json::from_str(&server.requests()[i].body_text()).expect("a JSON body")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trigger_incident_sends_the_event_and_sets_the_dedup_key() {
    set_var("PAGERDUTY_T1337_TRIG_ROUTING_KEY", "rk-trig-0000");
    let server = TestServer::start();
    server.on("POST", PATH, accepted("pd-generated-1"));
    let g = grants(&server, &["PAGERDUTY_T1337_TRIG_ROUTING_KEY"]);
    let config = TriggerConfig::new(&server, "t1337-trig");

    // No dedup key: PagerDuty makes one, and the context gets it.
    let out = run("trigger_incident", &config, &g, json!({}))
        .await
        .expect("trigger_incident runs");
    assert_eq!(out.get("dedup_key"), Some(&json!("pd-generated-1")));
    let seen = server.requests();
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, PATH);
    assert_eq!(seen[0].header("content-type"), Some("application/json"));
    assert_eq!(
        sent_json(&server, 0),
        json!({
            "routing_key": "rk-trig-0000",
            "event_action": "trigger",
            "payload": {"summary": "Disk full on db-1", "source": "db-1", "severity": "critical"}
        })
    );

    // The config dedup key, then the params.
    let mut config = config;
    config.dedup_key = "disk-db-1".into();
    run("trigger_incident", &config, &g, json!({}))
        .await
        .expect("trigger_incident runs");
    assert_eq!(sent_json(&server, 1)["dedup_key"], json!("disk-db-1"));
    run(
        "trigger_incident",
        &config,
        &g,
        json!({
            "incident_summary": "Disk 99% on db-2",
            "incident_dedup_key": "disk-db-2",
            "incident_details": {"free_gb": 1}
        }),
    )
    .await
    .expect("trigger_incident runs");
    let third = sent_json(&server, 2);
    assert_eq!(third["dedup_key"], json!("disk-db-2"));
    assert_eq!(third["payload"]["summary"], json!("Disk 99% on db-2"));
    assert_eq!(third["payload"]["custom_details"], json!({"free_gb": 1}));
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolve_incident_sends_a_resolve_event_for_the_dedup_key() {
    set_var("PAGERDUTY_T1337_RES_ROUTING_KEY", "rk-res-0000");
    let server = TestServer::start();
    server.on("POST", PATH, accepted("disk-db-1"));
    let g = grants(&server, &["PAGERDUTY_T1337_RES_ROUTING_KEY"]);
    let mut config = ResolveConfig::new(&server, "t1337-res");

    // From the param.
    let out = run(
        "resolve_incident",
        &config,
        &g,
        json!({"incident_dedup_key": "disk-db-1"}),
    )
    .await
    .expect("resolve_incident runs");
    assert_eq!(out.get("dedup_key"), Some(&json!("disk-db-1")));
    assert_eq!(
        sent_json(&server, 0),
        json!({"routing_key": "rk-res-0000", "dedup_key": "disk-db-1", "event_action": "resolve"})
    );

    // From the config.
    config.dedup_key = "disk-db-1".into();
    run("resolve_incident", &config, &g, json!({}))
        .await
        .expect("resolve_incident runs");
    assert_eq!(sent_json(&server, 1)["dedup_key"], json!("disk-db-1"));

    // Neither: fails before a request.
    config.dedup_key = String::new();
    let err = run("resolve_incident", &config, &g, json!({}))
        .await
        .expect_err("no dedup key");
    assert!(err.contains("no dedup key"), "{err}");
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_routing_key_is_named_and_nothing_is_sent() {
    let server = TestServer::start();
    server.on("POST", PATH, accepted("k"));
    let g = grants(&server, &["PAGERDUTY_T1337_MISSING_ROUTING_KEY"]);

    let err = run(
        "trigger_incident",
        &TriggerConfig::new(&server, "t1337-missing"),
        &g,
        json!({}),
    )
    .await
    .expect_err("a missing routing key fails");
    assert!(
        err.contains("`PAGERDUTY_T1337_MISSING_ROUTING_KEY`"),
        "{err}"
    );

    let mut config = ResolveConfig::new(&server, "t1337-missing");
    config.dedup_key = "k".into();
    let err = run("resolve_incident", &config, &g, json!({}))
        .await
        .expect_err("a missing routing key fails");
    assert!(
        err.contains("`PAGERDUTY_T1337_MISSING_ROUTING_KEY`"),
        "{err}"
    );

    // Set in the host, but not in the `env` grant.
    set_var("PAGERDUTY_T1337_HIDDEN_ROUTING_KEY", "rk-hidden");
    let err = run(
        "trigger_incident",
        &TriggerConfig::new(&server, "t1337-hidden"),
        &grants(&server, &[]),
        json!({}),
    )
    .await
    .expect_err("an ungranted routing key is not seen");
    assert!(
        err.contains("`PAGERDUTY_T1337_HIDDEN_ROUTING_KEY`"),
        "{err}"
    );
    assert!(!err.contains("rk-hidden"), "{err}");

    assert!(server.requests().is_empty(), "nothing sent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_event_fails_with_the_message_of_pagerduty() {
    set_var("PAGERDUTY_T1337_BAD_ROUTING_KEY", "rk-bad-0000");
    let server = TestServer::start();
    server.on(
        "POST",
        PATH,
        Reply::json(
            400,
            &json!({
                "status": "invalid event",
                "message": "Event object is invalid",
                "errors": ["Length of 'routing_key' is incorrect (should be 32 characters)"]
            }),
        ),
    );
    let g = grants(&server, &["PAGERDUTY_T1337_BAD_ROUTING_KEY"]);

    let err = run(
        "trigger_incident",
        &TriggerConfig::new(&server, "t1337-bad"),
        &g,
        json!({}),
    )
    .await
    .expect_err("a rejected event fails");
    assert!(
        err.contains(
            "PagerDuty rejected the event (HTTP 400): Event object is invalid: \
             Length of 'routing_key' is incorrect"
        ),
        "{err}"
    );
    assert!(!err.contains("rk-bad-0000"), "{err}");
    assert_eq!(server.requests().len(), 1, "sent once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_429_names_the_wait_and_is_not_retried() {
    set_var("PAGERDUTY_T1337_RATE_ROUTING_KEY", "rk-rate-0000");
    let server = TestServer::start();
    server.on("POST", PATH, Reply::rate_limited("45"));
    let g = grants(&server, &["PAGERDUTY_T1337_RATE_ROUTING_KEY"]);

    let err = run(
        "trigger_incident",
        &TriggerConfig::new(&server, "t1337-rate"),
        &g,
        json!({}),
    )
    .await
    .expect_err("a 429 fails");
    assert!(err.contains("wait 45 seconds (Retry-After: 45)"), "{err}");

    let mut config = ResolveConfig::new(&server, "t1337-rate");
    config.dedup_key = "k".into();
    let err = run("resolve_incident", &config, &g, json!({}))
        .await
        .expect_err("a 429 fails");
    assert!(err.contains("Retry-After: 45"), "{err}");
    assert_eq!(server.requests().len(), 2, "one request each");

    // CLOACINA-T-1354: no retry by default; with `retry_on_429`, a retry
    // after the `Retry-After` wait. For both members.
    async fn hint<C: Serialize>(member: &str, config: &C, g: &ResolvedGrants) -> Option<RetryHint> {
        load_task_constructor(provider_root(), PROVIDER, member, config, g)
            .unwrap_or_else(|e| panic!("load {member}: {e}"))
            .execute(Context::new())
            .await
            .expect_err("a 429 fails")
            .retry_hint()
    }
    let mut trigger = TriggerConfig::new(&server, "t1337-rate");
    assert_eq!(
        hint("trigger_incident", &trigger, &g).await,
        Some(RetryHint::Never)
    );
    trigger.retry_on_429 = true;
    assert_eq!(
        hint("trigger_incident", &trigger, &g).await,
        Some(RetryHint::After { secs: 45 })
    );
    assert_eq!(
        hint("resolve_incident", &config, &g).await,
        Some(RetryHint::Never)
    );
    config.retry_on_429 = true;
    assert_eq!(
        hint("resolve_incident", &config, &g).await,
        Some(RetryHint::After { secs: 45 })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_outside_the_http_grant_is_refused() {
    set_var("PAGERDUTY_T1337_DENY_ROUTING_KEY", "rk-deny-0000");
    let server = TestServer::start();
    server.on("POST", PATH, accepted("k"));
    let g = translate(&GrantSpec {
        http: vec!["events.pagerduty.com".into()],
        env: vec!["PAGERDUTY_T1337_DENY_ROUTING_KEY".into()],
        ..GrantSpec::default()
    })
    .unwrap();

    let err = run(
        "trigger_incident",
        &TriggerConfig::new(&server, "t1337-deny"),
        &g,
        json!({}),
    )
    .await
    .expect_err("refused");
    assert!(
        err.contains("`http` grant does not name this host"),
        "{err}"
    );
    assert!(server.requests().is_empty(), "nothing sent");
}
