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

//! CLOACINA-T-1339: `cloacina-provider-s3` loads as a native provider. Its
//! `put_object` and `get_object` members and its `new_objects` trigger run
//! through the loader against the AWS Emulator, with credentials from the
//! SDK's default chain (the emulator's variables).
//!
//! Needs `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! With no emulator, the test passes with a SKIP line; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails.
#![cfg(feature = "constructors-wasm")]

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use cloacina::Context;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider,
};
use cloacina::registry::loader::constructor_loader::{TriggerBinding, load_trigger_constructor};
use cloacina::registry::loader::grants::ResolvedGrants;
use cloacina::registry::loader::{load_task_constructor, unpack_provider_archive};
use cloacina::trigger::TriggerResult;
use serde::Serialize;
use serde_json::json;

const PROVIDER: &str = "cloacina-provider-s3";
const BUCKET: &str = "t1339-loader";

#[derive(Serialize)]
struct PutConfig {
    region: String,
    bucket: String,
    prefix: String,
    endpoint: String,
    key: String,
    content_type: String,
}

#[derive(Serialize)]
struct GetConfig {
    region: String,
    bucket: String,
    prefix: String,
    endpoint: String,
    key: String,
    output_dir: String,
}

#[derive(Serialize)]
struct NewObjectsConfig {
    region: String,
    bucket: String,
    prefix: String,
    endpoint: String,
    start_after: String,
    fire_on_existing: bool,
    max_keys: u64,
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

/// Makes the bucket with a SigV4-signed curl call (the test has no AWS SDK).
fn make_bucket() {
    let endpoint = std::env::var("AWS_ENDPOINT_URL").unwrap();
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let _ = std::process::Command::new("curl")
        .args(["-sS", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap_or_default())
        .args(["--aws-sigv4", "aws:amz:us-east-1:s3", "--user", &user])
        .args(["-X", "PUT", &format!("{endpoint}/{BUCKET}")])
        .output()
        .expect("run curl");
}

fn cfg<T>(f: impl FnOnce(String, String, String, String) -> T) -> T {
    f(
        String::new(),
        BUCKET.into(),
        "loader/".into(),
        String::new(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn s3_members_run_through_the_loader_with_credentials_from_the_chain() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }
    make_bucket();

    let provider = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../providers/cloacina-provider-s3");
    let work = tempfile::TempDir::new().unwrap();
    let archive = work.path().join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new_native(provider);
    opts.output = Some(archive.clone());
    opts.release = false;
    package_constructor_provider(&opts).expect("package the provider");
    let search_path = work.path().join("providers");
    unpack_provider_archive(&archive, &search_path, &[]).expect("unpack the provider");
    let grants = ResolvedGrants::default();

    // A unique key per run, so that the trigger sees a new key.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let key = format!("{stamp}.txt");

    let put = load_task_constructor(
        &search_path,
        PROVIDER,
        "put_object",
        &cfg(|region, bucket, prefix, endpoint| PutConfig {
            region,
            bucket,
            prefix,
            endpoint,
            key: String::new(),
            content_type: "text/plain".into(),
        }),
        &grants,
    )
    .expect("load put_object");
    let mut ctx = Context::new();
    ctx.insert("object_key", json!(key)).unwrap();
    ctx.insert("body", json!("through the loader")).unwrap();
    let out = put.execute(ctx).await.expect("put_object");
    assert_eq!(out.get("size"), Some(&json!(18)));

    let get = load_task_constructor(
        &search_path,
        PROVIDER,
        "get_object",
        &cfg(|region, bucket, prefix, endpoint| GetConfig {
            region,
            bucket,
            prefix,
            endpoint,
            key: key.clone(),
            output_dir: String::new(),
        }),
        &grants,
    )
    .expect("load get_object");
    let out = get.execute(Context::new()).await.expect("get_object");
    assert_eq!(out.get("body"), Some(&json!("through the loader")));

    // The trigger: after the key before ours, it fires on ours and moves its
    // cursor; the next poll skips.
    let trigger = load_trigger_constructor(
        &search_path,
        PROVIDER,
        "new_objects",
        &cfg(|region, bucket, prefix, endpoint| NewObjectsConfig {
            region,
            bucket,
            prefix,
            endpoint,
            start_after: format!("{}", stamp - 1),
            fire_on_existing: false,
            max_keys: 10,
        }),
        TriggerBinding::default(),
        &grants,
    )
    .expect("load new_objects");
    let (result, cursor) = trigger.poll_with_cursor(None).await.expect("poll");
    match result {
        TriggerResult::Fire(Some(ctx)) => {
            assert_eq!(ctx.get("keys"), Some(&json!([key])));
        }
        other => panic!("expected a fire, got {other:?}"),
    }
    assert_eq!(cursor, Some(json!({ "last_key": format!("loader/{key}") })));
    let (result, _) = trigger.poll_with_cursor(cursor).await.expect("poll");
    assert!(matches!(result, TriggerResult::Skip), "no new key: skip");

    // With `start_after` empty and `fire_on_existing` false, the first poll
    // does not fire on the keys already there: it stores the newest one.
    let first = load_trigger_constructor(
        &search_path,
        PROVIDER,
        "new_objects",
        &cfg(|region, bucket, prefix, endpoint| NewObjectsConfig {
            region,
            bucket,
            prefix,
            endpoint,
            start_after: String::new(),
            fire_on_existing: false,
            max_keys: 10,
        }),
        TriggerBinding::default(),
        &grants,
    )
    .expect("load new_objects");
    let (result, cursor) = first.poll_with_cursor(None).await.expect("poll");
    assert!(
        matches!(result, TriggerResult::Skip),
        "the keys already there do not fire, got {result:?}"
    );
    assert_eq!(cursor, Some(json!({ "last_key": format!("loader/{key}") })));
}
