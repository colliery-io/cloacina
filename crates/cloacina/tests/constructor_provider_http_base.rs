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

//! CLOACINA-T-1334 — the shared HTTP base of the HTTP providers, in a
//! `wasm32-wasip3` member, against the local test server of
//! `cloacina-testing` (COLLIERY-I-0698, H2 to H6).
//!
//! `http-base-fixture` uses `cloacina_constructor_contract::http` and
//! `credentials`. The tests load it with grants and check:
//!   * a request with a method, headers and a body;
//!   * a body up to 1 MiB in the context, a larger body in a file under an
//!     `rw` grant;
//!   * a 429 names the wait; a 4xx or 5xx has the status and an excerpt, and
//!     is sent once;
//!   * a refused connection, a timeout and a host outside the grant fail
//!     clearly;
//!   * a credential is read only through the `env` grant.
//!
//! Feature-gated (`constructors-wasm`). Needs the `wasm32-wasip3` target.
#![cfg(feature = "constructors-wasm")]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cloacina::Context;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, WasmTarget, package_constructor_provider,
};
use cloacina::registry::loader::grants::{GrantSpec, ResolvedGrants, translate};
use cloacina::registry::loader::load_task_constructor;
use cloacina_testing::http_server::{Reply, TestServer, large_body_byte};
use serde::Serialize;
use serde_json::json;

const PROVIDER: &str = "http-base-fixture";
const MIB: u64 = 1 << 20;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The fixture, packaged once per test binary with the packaging step of
/// `cloacinactl constructor package`, unpacked into a search path.
fn provider_root() -> &'static Path {
    static P: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    let (_, root) = P.get_or_init(|| {
        let out = tempfile::tempdir().unwrap();
        let archive = out.path().join("provider.cloacina");
        let mut opts = ProviderPackageOptions::new(
            repo_root().join("examples/constructor-contract/http-base-fixture"),
        );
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

#[derive(Serialize)]
struct NoConfig {}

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

/// Run `call` with `params` under `grants`.
async fn call(
    grants: &ResolvedGrants,
    params: serde_json::Value,
) -> Result<Context<serde_json::Value>, String> {
    let task = load_task_constructor(provider_root(), PROVIDER, "call", &NoConfig {}, grants)
        .expect("load the call member");
    let mut ctx = Context::new();
    for (key, value) in params.as_object().unwrap() {
        ctx.insert(key, value.clone()).unwrap();
    }
    task.execute(ctx).await.map_err(|e| e.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_carries_its_method_headers_and_body() {
    let server = TestServer::start();
    server.on(
        "POST",
        "/hook",
        Reply::json(201, &json!({"ok": true})).header("x-request-id", "r-1"),
    );
    let out = call(
        &grants(http_grant(&server)),
        json!({
            "method": "POST",
            "url": server.url("/hook?team=robin"),
            "headers": {"content-type": "application/json", "x-trace": "t-7"},
            "body": "{\"text\":\"hello\"}",
        }),
    )
    .await
    .expect("call runs");

    assert_eq!(out.get("status"), Some(&json!(201)));
    assert_eq!(out.get("body"), Some(&json!("{\"ok\":true}")));
    assert_eq!(out.get("headers").unwrap()["x-request-id"], json!("r-1"));

    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/hook?team=robin");
    assert_eq!(seen[0].header("content-type"), Some("application/json"));
    assert_eq!(seen[0].header("x-trace"), Some("t-7"));
    assert_eq!(seen[0].body_text(), "{\"text\":\"hello\"}");
}

/// A body of 1 MiB goes into the context. A body of 1 MiB and one byte goes
/// to a file in the directory of the member's `rw` grant, and the context
/// holds its path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_over_1_mib_goes_to_a_file_under_an_rw_grant() {
    let server = TestServer::start();
    server.on("GET", "/exact", Reply::large(200, MIB));
    server.on("GET", "/over", Reply::large(200, MIB + 1));
    server.on("GET", "/big", Reply::large(200, 5 * MIB + 3));
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path().canonicalize().unwrap();
    let mut spec = http_grant(&server);
    spec.fs = vec![format!("rw:{}", dir_path.display())];
    let grants = grants(spec);

    let exact = call(
        &grants,
        json!({"method": "GET", "url": server.url("/exact"), "large_body_dir": dir_path}),
    )
    .await
    .expect("exact runs");
    assert_eq!(exact.get("body_len"), Some(&json!(MIB)));
    assert!(exact.get("body").is_some(), "1 MiB stays in the context");
    assert!(exact.get("body_path").is_none());

    for (route, len) in [("/over", MIB + 1), ("/big", 5 * MIB + 3)] {
        let out = call(
            &grants,
            json!({"method": "GET", "url": server.url(route), "large_body_dir": dir_path}),
        )
        .await
        .unwrap_or_else(|e| panic!("{route}: {e}"));
        assert_eq!(out.get("body_len"), Some(&json!(len)), "{route}");
        assert!(out.get("body").is_none(), "{route}: no body in the context");
        let path = PathBuf::from(out.get("body_path").unwrap().as_str().unwrap());
        assert_eq!(path.parent(), Some(dir_path.as_path()), "{route}");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len() as u64, len, "{route}");
        assert!(
            bytes
                .iter()
                .enumerate()
                .all(|(i, b)| *b == large_body_byte(i as u64)),
            "{route}: the file holds the body"
        );
    }
    let left: Vec<_> = std::fs::read_dir(&dir_path)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left.len(), 2, "two body files, no `.part` file: {left:?}");
    assert!(
        left.iter()
            .all(|n| n.starts_with("http-") && n.ends_with(".body"))
    );
}

/// With no `fs` grant on the directory, a large body fails, and the message
/// names the grant. With no directory, it fails too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_body_with_no_grant_or_no_directory_fails() {
    let server = TestServer::start();
    server.on("GET", "/over", Reply::large(200, MIB + 1));
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path().canonicalize().unwrap();
    let grants = grants(http_grant(&server));

    let err = call(
        &grants,
        json!({"method": "GET", "url": server.url("/over"), "large_body_dir": dir_path}),
    )
    .await
    .expect_err("no fs grant");
    eprintln!("no fs grant: {err}");
    assert!(err.contains("large-body file"), "{err}");
    assert!(err.contains("`fs` grant"), "{err}");

    let err = call(
        &grants,
        json!({"method": "GET", "url": server.url("/over")}),
    )
    .await
    .expect_err("no directory");
    eprintln!("no directory: {err}");
    assert!(err.contains("larger than 1048576 bytes"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_429_fails_with_the_wait_and_is_sent_once() {
    let server = TestServer::start();
    server.on("GET", "/busy", Reply::rate_limited("30"));
    let err = call(
        &grants(http_grant(&server)),
        json!({"method": "GET", "url": server.url("/busy")}),
    )
    .await
    .expect_err("a 429 fails");
    eprintln!("429: {err}");
    assert!(err.contains("HTTP 429"), "{err}");
    assert!(err.contains("wait 30 seconds"), "{err}");
    assert_eq!(server.requests().len(), 1, "not retried");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_4xx_or_5xx_fails_with_the_status_and_an_excerpt_and_is_sent_once() {
    let server = TestServer::start();
    server.on(
        "GET",
        "/missing",
        Reply::json(404, &json!({"error": "no such item"})),
    );
    server.on("POST", "/broken", Reply::text(500, "database is down"));
    server.on("GET", "/huge-error", Reply::large(503, 3 * MIB));
    let grants = grants(http_grant(&server));

    let err = call(
        &grants,
        json!({"method": "GET", "url": server.url("/missing?token=secret")}),
    )
    .await
    .expect_err("a 404 fails");
    eprintln!("404: {err}");
    assert!(err.contains("HTTP 404"), "{err}");
    assert!(err.contains("no such item"), "{err}");
    assert!(!err.contains("secret"), "the message holds no query: {err}");

    let err = call(
        &grants,
        json!({"method": "POST", "url": server.url("/broken"), "body": "x"}),
    )
    .await
    .expect_err("a 500 fails");
    assert!(err.contains("HTTP 500: database is down"), "{err}");

    // An error body is never written to a file, and only its start is read.
    let err = call(
        &grants,
        json!({"method": "GET", "url": server.url("/huge-error")}),
    )
    .await
    .expect_err("a 503 fails");
    assert!(err.contains("HTTP 503"), "{err}");

    assert_eq!(
        server.requests().len(),
        3,
        "each one sent once, not retried"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_connection_fails_clearly() {
    // A port that nothing listens on.
    let addr = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let grants = grants(GrantSpec {
        http: vec![addr.to_string()],
        ..GrantSpec::default()
    });
    let err = call(
        &grants,
        json!({"method": "GET", "url": format!("http://{addr}/x")}),
    )
    .await
    .expect_err("refused");
    eprintln!("refused: {err}");
    assert!(err.contains("connection was refused"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_fails_clearly() {
    let server = TestServer::start();
    server.on(
        "GET",
        "/slow",
        Reply::status(200).delay(Duration::from_secs(5)),
    );
    let task = load_task_constructor(
        provider_root(),
        PROVIDER,
        "call",
        &NoConfig {},
        &grants(http_grant(&server)),
    )
    .expect("load the call member");
    let mut ctx = Context::new();
    ctx.insert("method", json!("GET")).unwrap();
    ctx.insert("url", json!(server.url("/slow"))).unwrap();
    ctx.insert("timeout_ms", json!(300)).unwrap();
    let start = Instant::now();
    let err = task.execute(ctx).await.expect_err("timed out").to_string();
    let elapsed = start.elapsed();
    eprintln!("timeout after {elapsed:?}: {err}");
    assert!(err.contains("timed out"), "{err}");
    assert!(
        elapsed < Duration::from_secs(3),
        "ended at the timeout: {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_outside_the_http_grant_is_denied() {
    let server = TestServer::start();
    server.on("GET", "/x", Reply::status(200));
    let grants = grants(GrantSpec {
        http: vec!["api.example.com".into()],
        ..GrantSpec::default()
    });
    let err = call(&grants, json!({"method": "GET", "url": server.url("/x")}))
        .await
        .expect_err("denied");
    eprintln!("denied: {err}");
    assert!(err.contains("`http` grant"), "{err}");
    assert!(server.requests().is_empty(), "nothing left the process");
}

/// A credential is read through the `env` grant only: a variable set in the
/// host but not granted is not seen, and the message names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_credential_is_read_only_through_the_env_grant() {
    // SAFETY: these names are used by this test only; no other thread reads
    // them.
    unsafe {
        std::env::set_var("T1334_GRANTED_TOKEN", "granted-value");
        std::env::set_var("T1334_OTHER_TOKEN", "other-value");
    }
    // Every member of a provider that uses the HTTP base needs an `http`
    // grant: the component imports `wasi:http`, and the host links it only
    // with the grant.
    let grants = grants(GrantSpec {
        http: vec!["api.example.com".into()],
        env: vec!["T1334_GRANTED_TOKEN".into()],
        ..GrantSpec::default()
    });
    let task = load_task_constructor(
        provider_root(),
        PROVIDER,
        "credential",
        &NoConfig {},
        &grants,
    )
    .expect("load the credential member");
    let read = |connection: &str| {
        let mut ctx = Context::new();
        ctx.insert("provider", json!("t1334")).unwrap();
        ctx.insert("connection", json!(connection)).unwrap();
        ctx.insert("key", json!("token")).unwrap();
        task.execute(ctx)
    };

    let out = read("granted").await.expect("the granted variable");
    assert_eq!(out.get("value"), Some(&json!("granted-value")));

    let err = read("other").await.expect_err("not granted").to_string();
    eprintln!("not granted: {err}");
    assert!(err.contains("`T1334_OTHER_TOKEN`"), "{err}");
    assert!(!err.contains("other-value"), "no value in the message");

    let err = read("missing").await.expect_err("not set").to_string();
    assert!(err.contains("`T1334_MISSING_TOKEN`"), "{err}");
}

/// Manual: HTTPS from a wasip3 member to the URL in
/// `CLOACINA_HTTPS_PROBE_URL`. Prints the result.
///
/// `cargo test -p cloacina --features constructors-wasm --test
/// constructor_provider_http_base -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "manual: needs CLOACINA_HTTPS_PROBE_URL"]
async fn https_to_the_probe_url() {
    let url = std::env::var("CLOACINA_HTTPS_PROBE_URL").expect("set CLOACINA_HTTPS_PROBE_URL");
    let host = url
        .trim_start_matches("https://")
        .split(['/', '?'])
        .next()
        .unwrap()
        .to_string();
    let grants = grants(GrantSpec {
        http: vec![host],
        ..GrantSpec::default()
    });
    match call(
        &grants,
        json!({"method": "GET", "url": url, "timeout_ms": 10_000}),
    )
    .await
    {
        Ok(out) => eprintln!(
            "HTTPS probe: status {} body_len {}",
            out.get("status").unwrap(),
            out.get("body_len").unwrap()
        ),
        Err(err) => eprintln!("HTTPS probe failed: {err}"),
    }
}
