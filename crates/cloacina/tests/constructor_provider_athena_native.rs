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

//! CLOACINA-T-1340: `cloacina-provider-athena` loads as a native provider.
//! Its `run_query` member and its `query_returns_rows` trigger run through
//! the loader against the AWS Emulator, with credentials from the SDK's
//! default chain (the emulator's variables).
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

const PROVIDER: &str = "cloacina-provider-athena";
const BUCKET: &str = "t1340-loader";

/// The config of both members: the same fields, in the same order.
#[derive(Serialize)]
struct QueryConfig {
    region: String,
    endpoint: String,
    workgroup: String,
    database: String,
    output_location: String,
    query: String,
    timeout_secs: u64,
}

fn config(query: &str) -> QueryConfig {
    QueryConfig {
        region: String::new(),
        endpoint: String::new(),
        workgroup: String::new(),
        database: String::new(),
        output_location: format!("s3://{BUCKET}/athena/"),
        query: query.into(),
        timeout_secs: 60,
    }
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

#[tokio::test(flavor = "multi_thread")]
async fn athena_members_run_through_the_loader_with_credentials_from_the_chain() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }
    make_bucket();

    let provider = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../providers/cloacina-provider-athena");
    let work = tempfile::TempDir::new().unwrap();
    let archive = work.path().join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new_native(provider);
    opts.output = Some(archive.clone());
    opts.release = false;
    package_constructor_provider(&opts).expect("package the provider");
    let search_path = work.path().join("providers");
    unpack_provider_archive(&archive, &search_path, &[]).expect("unpack the provider");
    let grants = ResolvedGrants::default();

    // run_query: the query comes from the context when `query` is empty.
    let run = load_task_constructor(&search_path, PROVIDER, "run_query", &config(""), &grants)
        .expect("load run_query");
    let mut ctx = Context::new();
    ctx.insert("query_text", json!("SELECT 7 AS n")).unwrap();
    let out = run.execute(ctx).await.expect("run_query");
    let id = out
        .get("query_execution_id")
        .and_then(|v| v.as_str())
        .expect("query_execution_id")
        .to_string();
    assert_eq!(out.get("state"), Some(&json!("SUCCEEDED")));
    assert_eq!(
        out.get("result_location"),
        Some(&json!(format!("s3://{BUCKET}/athena/{id}.csv")))
    );
    assert_eq!(out.get("result_bucket"), Some(&json!(BUCKET)));
    assert_eq!(
        out.get("object_key"),
        Some(&json!(format!("athena/{id}.csv")))
    );
    assert!(out.get("data_scanned_bytes").is_some_and(|v| v.is_i64()));

    // A failed query fails the task with Athena's reason.
    let bad = load_task_constructor(
        &search_path,
        PROVIDER,
        "run_query",
        &config("SELECT * FROM no_such_table"),
        &grants,
    )
    .expect("load run_query");
    let e = bad.execute(Context::new()).await.unwrap_err().to_string();
    assert!(e.contains("TABLE_NOT_FOUND"), "{e}");

    // query_returns_rows: fires on rows, skips on none.
    let fires = load_trigger_constructor(
        &search_path,
        PROVIDER,
        "query_returns_rows",
        &config("SELECT 1 AS n"),
        TriggerBinding::default(),
        &grants,
    )
    .expect("load query_returns_rows");
    match fires.poll_with_cursor(None).await.expect("poll").0 {
        TriggerResult::Fire(Some(ctx)) => {
            assert_eq!(ctx.get("state"), Some(&json!("SUCCEEDED")));
            assert!(
                ctx.get("result_location")
                    .and_then(|v| v.as_str())
                    .is_some_and(|l| l.starts_with(&format!("s3://{BUCKET}/athena/")))
            );
        }
        other => panic!("expected a fire, got {other:?}"),
    }
    let skips = load_trigger_constructor(
        &search_path,
        PROVIDER,
        "query_returns_rows",
        &config("SELECT 1 AS n WHERE 1 = 0"),
        TriggerBinding::default(),
        &grants,
    )
    .expect("load query_returns_rows");
    let (result, _) = skips.poll_with_cursor(None).await.expect("poll");
    assert!(matches!(result, TriggerResult::Skip), "no row: skip");
}
