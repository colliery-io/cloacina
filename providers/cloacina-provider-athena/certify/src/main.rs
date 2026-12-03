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
//! `cloacina-provider-athena` (CLOACINA-T-1340).
//!
//! 1. Package the provider, and `cloacina-provider-s3` to read a result, as
//!    native providers and stage them.
//! 2. Make the bucket `certify-athena` on the AWS Emulator, with the CSV
//!    `data/orders/a.csv` (orders 1 and 2).
//! 3. `setup`: `run_query` makes the database `certify_athena` and the
//!    table `orders` over `data/orders/` (DDL).
//! 4. `report`: `run_query` selects the orders; `get_object` of the s3
//!    provider reads the result CSV from S3 by the path in the context.
//! 5. `bad_query`: a query over a table that does not exist fails the task
//!    with Athena's reason.
//! 6. `NewOrders` (`query_returns_rows`) polls `SELECT ... WHERE id > 2`: it
//!    skips while no order is over 2, and fires `on_new_orders` once the CSV
//!    `data/orders/b.csv` (order 3) is on S3.
//!
//! Needs the AWS Emulator and its variables:
//! `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! The credentials come from the SDK's default chain (here the variables of
//! the emulator). Exit 0 earns the compat claim.

// `#[workflow]` emits `cfg(feature = "packaged")` arms; this crate has none.
#![allow(unexpected_cfgs)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cloacina::models::schedule::NewSchedule;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, WorkflowExecutor, WorkflowStatus, task, trigger, workflow};
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-athena";
const BUCKET: &str = "certify-athena";

/// The fire context of each `on_new_orders` run, in order.
static FIRES: Mutex<Vec<Value>> = Mutex::new(Vec::new());

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("CERTIFY FAILED: {msg}");
    std::process::exit(1);
}

#[workflow(name = "setup", description = "Make the database and the table")]
pub mod setup {
    constructor!(
        id = "create_database",
        from = "cloacina-provider-athena@0.1.0",
        constructor = "run_query",
        runtime = "native",
        config = {
            region = "", endpoint = "", workgroup = "", database = "",
            output_location = "s3://certify-athena/athena/",
            query = "CREATE DATABASE IF NOT EXISTS certify_athena", timeout_secs = 60
        },
    );

    constructor!(
        id = "create_table",
        from = "cloacina-provider-athena@0.1.0",
        constructor = "run_query",
        runtime = "native",
        config = {
            region = "", endpoint = "", workgroup = "", database = "certify_athena",
            output_location = "s3://certify-athena/athena/",
            query = "CREATE EXTERNAL TABLE IF NOT EXISTS orders (id int, name string) ROW FORMAT DELIMITED FIELDS TERMINATED BY ',' LOCATION 's3://certify-athena/data/orders/'",
            timeout_secs = 60
        },
        dependencies = ["create_database"],
    );
}

#[workflow(
    name = "report",
    description = "Query the orders, then read the result from S3"
)]
pub mod report {
    use super::*;

    constructor!(
        id = "query_orders",
        from = "cloacina-provider-athena@0.1.0",
        constructor = "run_query",
        runtime = "native",
        config = {
            region = "", endpoint = "", workgroup = "", database = "certify_athena",
            output_location = "s3://certify-athena/athena/",
            query = "SELECT id, name FROM orders ORDER BY id", timeout_secs = 60
        },
    );

    /// Keep what `run_query` put in the context before `get_object` adds its
    /// own keys.
    #[task(id = "keep_query", dependencies = ["query_orders"])]
    pub async fn keep_query(context: &mut Context<Value>) -> Result<(), TaskError> {
        let query = json!({
            "query_execution_id": context.get("query_execution_id"),
            "state": context.get("state"),
            "data_scanned_bytes": context.get("data_scanned_bytes"),
            "result_location": context.get("result_location"),
            "result_bucket": context.get("result_bucket"),
            "result_key": context.get("result_key"),
        });
        context.insert("query", query)?;
        Ok(())
    }

    // The bucket of the result is the bucket of `output_location`; the key
    // comes from `object_key`, which `run_query` set.
    constructor!(
        id = "read_result",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "get_object",
        runtime = "native",
        config = {
            region = "", bucket = "certify-athena", prefix = "", endpoint = "",
            key = "", output_dir = ""
        },
        dependencies = ["keep_query"],
    );
}

#[workflow(
    name = "bad_query",
    description = "A query over a table that does not exist"
)]
pub mod bad_query {
    constructor!(
        id = "query_missing",
        from = "cloacina-provider-athena@0.1.0",
        constructor = "run_query",
        runtime = "native",
        config = {
            region = "", endpoint = "", workgroup = "", database = "certify_athena",
            output_location = "s3://certify-athena/athena/",
            query = "SELECT * FROM no_such_table", timeout_secs = 60
        },
    );
}

#[workflow(name = "on_new_orders", description = "Fired by query_returns_rows")]
pub mod on_new_orders {
    use super::*;

    #[task(id = "record_fire", dependencies = [])]
    pub async fn record_fire(context: &mut Context<Value>) -> Result<(), TaskError> {
        FIRES.lock().unwrap().push(json!({
            "query_execution_id": context.get("query_execution_id"),
            "result_location": context.get("result_location"),
            "state": context.get("state"),
        }));
        Ok(())
    }
}

// `endpoint` is set here (the `angreal aws-emulator` port), so the harness
// also runs the config endpoint.
#[trigger(
    on = "on_new_orders",
    poll_interval = "300ms",
    from = "cloacina-provider-athena@0.1.0",
    constructor = "query_returns_rows",
    runtime = "native",
    config = {
        region = "us-east-1", endpoint = "https://127.0.0.1:9297", workgroup = "",
        database = "certify_athena", output_location = "s3://certify-athena/trigger/",
        query = "SELECT id FROM orders WHERE id > 2", timeout_secs = 60
    },
)]
pub struct NewOrders;

/// Package a provider as a native provider and unpack it into `providers`.
fn stage_provider(work: &Path, providers: &Path, name: &str) {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name);
    let archive = work.join(format!("{name}.cloacina"));
    let mut opts = ProviderPackageOptions::new_native(crate_dir);
    opts.output = Some(archive.clone());
    opts.release = true;
    println!("==> Packaging {name} as a native provider (release build)...");
    package_constructor_provider(&opts).unwrap_or_else(|e| fail(format!("package {name}: {e}")));
    unpack_provider_archive(&archive, providers, &[])
        .unwrap_or_else(|e| fail(format!("unpack {name}: {e}")));
}

/// Sends one SigV4-signed S3 request with curl and the emulator's CA.
fn s3(args: &[&str], path: &str) -> Result<String, String> {
    let endpoint = std::env::var("AWS_ENDPOINT_URL")
        .unwrap_or_else(|_| fail("AWS_ENDPOINT_URL is not set: run `angreal aws-emulator up` and `eval \"$(angreal aws-emulator env)\"`"));
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let out = std::process::Command::new("curl")
        .args(["-sS", "--fail", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap_or_default())
        .args(["--aws-sigv4", "aws:amz:us-east-1:s3", "--user", &user])
        .args(args)
        .arg(format!("{endpoint}/{BUCKET}{path}"))
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Make the bucket, empty it of an earlier run, and write the first orders.
fn make_bucket() {
    // A second PUT of the bucket answers 409 on an earlier run; ignore it.
    let _ = s3(&["-X", "PUT"], "");
    let listing = s3(&[], "").unwrap_or_else(|e| fail(format!("list the bucket {BUCKET}: {e}")));
    for part in listing.split("<Key>").skip(1) {
        let key = part.split("</Key>").next().unwrap_or_default();
        s3(&["-X", "DELETE"], &format!("/{key}"))
            .unwrap_or_else(|e| fail(format!("delete {key} of an earlier run: {e}")));
    }
    put_orders("a.csv", "1,alpha\n2,beta\n");
}

fn put_orders(name: &str, csv: &str) {
    s3(
        &["-X", "PUT", "--data-binary", csv],
        &format!("/data/orders/{name}"),
    )
    .unwrap_or_else(|e| fail(format!("put data/orders/{name}: {e}")));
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

async fn certify() {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers, PROVIDER);
    stage_provider(work.path(), &providers, "cloacina-provider-s3");
    set_provider_search_path(&providers);
    make_bucket();
    let url = format!("sqlite://{}", work.path().join("runner.db").display());
    let runner = start_runner(&url).await;

    let out = run(&runner, "setup").await;
    if out.get("state") != Some(&json!("SUCCEEDED")) {
        fail(format!("setup: state {:?}", out.get("state")));
    }
    println!("ok   setup: run_query made the database and the table (DDL)");

    let out = run(&runner, "report").await;
    let q = out.get("query").cloned().unwrap_or_default();
    let id = q["query_execution_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let location = format!("s3://{BUCKET}/athena/{id}.csv");
    if id.is_empty()
        || q["state"] != json!("SUCCEEDED")
        || q["result_location"] != json!(location)
        || q["result_bucket"] != json!(BUCKET)
        || q["result_key"] != json!(format!("athena/{id}.csv"))
        || !q["data_scanned_bytes"].is_i64()
    {
        fail(format!("report: run_query put {q}"));
    }
    let csv = "\"id\",\"name\"\n\"1\",\"alpha\"\n\"2\",\"beta\"\n";
    if out.get("body") != Some(&json!(csv)) {
        fail(format!("report: get_object read {:?}", out.get("body")));
    }
    println!(
        "ok   report: run_query put {location} (scanned {} bytes); get_object read the result: {csv:?}",
        q["data_scanned_bytes"]
    );

    match runner.execute("bad_query", Context::new()).await {
        Ok(r) if r.status == WorkflowStatus::Failed => {
            // The task's error is in `last_error` of its execution row; the
            // embedded result does not carry it.
            let msg = runner
                .dal()
                .task_execution()
                .get_all_tasks_for_workflow(cloacina::database::UniversalUuid(r.execution_id))
                .await
                .unwrap_or_else(|e| fail(format!("bad_query: task rows: {e}")))
                .into_iter()
                .filter_map(|t| t.last_error)
                .collect::<Vec<_>>()
                .join("; ");
            if !msg.contains("TABLE_NOT_FOUND") {
                fail(format!(
                    "bad_query: the error does not give the reason: {msg}"
                ));
            }
            println!("ok   bad_query: the task failed with Athena's reason: {msg}");
        }
        Ok(r) => fail(format!("bad_query: {:?}, want Failed", r.status)),
        Err(e) => {
            let msg = e.to_string();
            if !msg.contains("TABLE_NOT_FOUND") {
                fail(format!("bad_query: {msg}"));
            }
            println!("ok   bad_query: the task failed with Athena's reason: {msg}");
        }
    }

    // ---- query_returns_rows ----
    runner
        .dal()
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            "NewOrders",
            "on_new_orders",
            Duration::from_millis(300),
        ))
        .await
        .unwrap_or_else(|e| fail(format!("schedule NewOrders: {e}")));
    // Several polls with no order over 2: no fire.
    tokio::time::sleep(Duration::from_secs(4)).await;
    if !FIRES.lock().unwrap().is_empty() {
        fail(format!(
            "query_returns_rows fired with no row: {:?}",
            FIRES.lock().unwrap()
        ));
    }
    println!("ok   query_returns_rows skipped while the query returned no row");
    put_orders("b.csv", "3,gamma\n");
    wait_for("query_returns_rows to fire on order 3", || {
        !FIRES.lock().unwrap().is_empty()
    })
    .await;
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    let fire = FIRES.lock().unwrap()[0].clone();
    if fire["state"] != json!("SUCCEEDED")
        || !fire["result_location"]
            .as_str()
            .is_some_and(|l| l.starts_with("s3://certify-athena/trigger/"))
    {
        fail(format!("query_returns_rows fire context: {fire}"));
    }
    println!("ok   query_returns_rows fired once order 3 was on S3: {fire}");
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "cloacina=warn".into()))
        .init();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(certify());
    println!("CERTIFIED: {PROVIDER}");
}
