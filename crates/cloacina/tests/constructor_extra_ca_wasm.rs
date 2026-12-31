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

//! CLOACINA-T-1398 — the extra CA bundle reaches a WASM task member's
//! `wasi:http`.
//!
//! A local HTTPS server has a certificate that a test CA signed. The
//! `http-base-fixture` member (`wasm32-wasip3`) calls it under an `http`
//! grant. With no bundle installed the call fails: the public roots do not
//! hold the test CA. With the test CA installed as the process's bundle, a
//! member loaded after it reaches the server. A task member gets a new
//! instance for each run, so this checks the per-run instance path
//! (`from_component_bytes_with_egress` and `set_tls_roots`).
//!
//! One test: the bundle is a setting of the process.
//!
//! Feature-gated (`constructors-wasm`). Needs the `wasm32-wasip3` target.
#![cfg(feature = "constructors-wasm")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use cloacina::Context;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, WasmTarget, package_constructor_provider,
};
use cloacina::registry::loader::extra_ca;
use cloacina::registry::loader::grants::{GrantSpec, translate};
use cloacina::registry::loader::load_task_constructor;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::Serialize;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const PROVIDER: &str = "http-base-fixture";

/// A test CA, made for the agent's TLS tests (`cloacina-agent` `tls.rs`);
/// valid until 2126.
const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBnjCCAUOgAwIBAgIUfkN4aMUrFO/E3cPa88tW88sGLOowCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTAgFw0yNjExMjcyMjE0NTJaGA8y
MTI2MTEwMzIyMTQ1MlowGzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABHHbKpLz77G7Cjfz7F1sBYKpuCOPB/5fNK7C
bVQqSW6+g1Ouo2wGounO4qQEq/rqOgNZrag/e0nwHgjeBO7nOSWjYzBhMB0GA1Ud
DgQWBBQPVObDqyll4COcSgfZmwPmdwW1CTAfBgNVHSMEGDAWgBQPVObDqyll4COc
SgfZmwPmdwW1CTAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggq
hkjOPQQDAgNJADBGAiEA4lKn+iviOItlhJz8LxsxoJQIbtikQP40kSpjCiaUu28C
IQC0jrq7JYgeR4eO19kvpDf+Yo4jlOqxrdgy91fR5Z/v1w==
-----END CERTIFICATE-----
";

/// A certificate for `localhost` that the test CA signed.
const TEST_SERVER_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBrzCCAVSgAwIBAgIUf3+oqTLa5aTqg/KWojfIxzeZ90AwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTAgFw0yNjExMjcyMjE0NTlaGA8y
MTI2MTEwMzIyMTQ1OVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0C
AQYIKoZIzj0DAQcDQgAE/wv8AY1EZ0On5rrvn9UuOuzUS75+Afe367vEQdXTqFUu
Byd0krwmJtRVLhhcd9EYoMtUqdnxiJjTj6f1cYLz9KN7MHkwFAYDVR0RBA0wC4IJ
bG9jYWxob3N0MAwGA1UdEwEB/wQCMAAwEwYDVR0lBAwwCgYIKwYBBQUHAwEwHQYD
VR0OBBYEFHQJ9hfZQdy9wDZ1jenIV8ZkhGvBMB8GA1UdIwQYMBaAFA9U5sOrKWXg
I5xKB9mbA+Z3BbUJMAoGCCqGSM49BAMCA0kAMEYCIQCcXkOh2e4AQg5urOwOix0v
1PG4iuAs6sefQdP2zntnuAIhAIYbgvVsGegbyBNtmg7tPGCzWKk7Q1+x5pTvBvOY
WKZK
-----END CERTIFICATE-----
";

/// The PKCS#8 key of the test server certificate, as base64 of its DER
/// bytes. It was made for these tests and protects nothing.
const TEST_SERVER_KEY_PKCS8_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgDp1V/MdBStrbxHDE\
mR9BjiliUHKUXy1Sb0J30JGnr7KhRANCAAT/C/wBjURnQ6fmuu+f1S467NRLvn4B\
97fru8RB1dOoVS4HJ3SSvCYm1FUuGFx30Rigy1Sp2fGImNOPp/VxgvP0";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The fixture, packaged with the packaging step of `cloacinactl
/// constructor package` and unpacked into a search path.
fn provider_root(out: &Path) -> PathBuf {
    let archive = out.join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new(
        repo_root().join("examples/constructor-contract/http-base-fixture"),
    );
    opts.output = Some(archive.clone());
    opts.release = false;
    let result = package_constructor_provider(&opts).expect("package the provider");
    assert_eq!(result.wasm_target, Some(WasmTarget::Wasip3));
    let root = out.join("providers");
    cloacina_workflow_plugin::unpack_limit::unpack_package(&archive, &root)
        .expect("unpack the provider");
    root
}

/// An HTTPS server on 127.0.0.1 with the test server certificate. Answers
/// each request with one `200 OK` and the body `trusted`.
async fn https_server() -> u16 {
    let cert = CertificateDer::from_pem_slice(TEST_SERVER_PEM.as_bytes()).unwrap();
    let key_der = base64::engine::general_purpose::STANDARD
        .decode(TEST_SERVER_KEY_PKCS8_B64)
        .unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(socket).await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let _ = tls
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 7\r\nconnection: close\r\n\r\ntrusted",
                    )
                    .await;
                let _ = tls.shutdown().await;
            });
        }
    });
    port
}

#[derive(Serialize)]
struct NoConfig {}

/// Load the `call` member and run one GET of `url`.
async fn get(root: &Path, port: u16, url: &str) -> Result<Context<serde_json::Value>, String> {
    let grants = translate(&GrantSpec {
        http: vec![format!("localhost:{port}")],
        ..GrantSpec::default()
    })
    .expect("translate the grants");
    let task = load_task_constructor(root, PROVIDER, "call", &NoConfig {}, &grants)
        .expect("load the call member");
    let mut ctx = Context::new();
    ctx.insert("method", json!("GET")).unwrap();
    ctx.insert("url", json!(url)).unwrap();
    task.execute(ctx).await.map_err(|e| e.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_trusts_the_extra_ca_bundle_only_when_it_is_installed() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let out = tempfile::tempdir().unwrap();
    let root = provider_root(out.path());
    let port = https_server().await;
    let url = format!("https://localhost:{port}/ping");

    // No bundle: the public roots only.
    assert!(extra_ca::installed().is_none());
    let err = get(&root, port, &url)
        .await
        .expect_err("a server of the test CA is refused without the bundle");
    assert!(!err.is_empty());

    // The test CA as the process's bundle.
    let bundle_path = out.path().join("extra-ca.pem");
    std::fs::write(&bundle_path, TEST_CA_PEM).unwrap();
    let bundle = extra_ca::install_from_path(Some(&bundle_path))
        .expect("the bundle is read")
        .expect("a bundle is installed");
    assert_eq!(bundle.len(), 1);
    assert_eq!(extra_ca::child_env_value(), Some(bundle_path.clone()));

    let ok = get(&root, port, &url)
        .await
        .expect("a member loaded after the bundle reaches the server");
    assert_eq!(ok.get("status"), Some(&json!(200)));
    assert_eq!(ok.get("body"), Some(&json!("trusted")));
}
