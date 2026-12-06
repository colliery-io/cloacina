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
//! `cloacina-provider-iceberg` (CLOACINA-T-1342).
//!
//! 1. Package the provider as a native provider and stage it.
//! 2. Make the table `certify_iceberg.orders` (the provider's
//!    `iceberg_fixture` binary drops a table of an earlier run) and commit a
//!    first snapshot.
//! 3. `NewSnapshots` (`new_snapshot`) starts: its first poll stores the
//!    current snapshot and does not fire.
//! 4. Two commits, one after the other: the trigger fires once for each.
//!    (Commits between two polls make one fire; the loader test in
//!    cloacina checks that.)
//! 5. `history`: `list_snapshots`, and a Rust task that checks the order.
//! 6. The runner stops and a second one starts on the same database: the
//!    stored cursor is the last snapshot, and the trigger does not fire
//!    again.
//! 7. `append` (`append_rows`, CLOACINA-T-1405) commits one more snapshot
//!    from the rows of its context. The trigger fires once on it. The same
//!    `append_key` again commits nothing.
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

const PROVIDER: &str = "cloacina-provider-iceberg";
const DATABASE: &str = "certify_iceberg";

/// The fire context of each `on_new_snapshot` run, in order.
static FIRES: Mutex<Vec<Value>> = Mutex::new(Vec::new());

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("CERTIFY FAILED: {msg}");
    std::process::exit(1);
}

#[workflow(name = "history", description = "List the snapshots of the table")]
pub mod history {
    use super::*;

    constructor!(
        id = "list_snapshots",
        from = "cloacina-provider-iceberg@0.2.0",
        constructor = "list_snapshots",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", warehouse = "",
            database = "certify_iceberg", table = "orders", max_snapshots = 100
        },
    );

    /// Checks that the snapshots come in commit order: each one's parent is
    /// the one before it, and the sequence numbers go up by one.
    #[task(id = "check_order", dependencies = ["list_snapshots"])]
    pub async fn check_order(context: &mut Context<Value>) -> Result<(), TaskError> {
        let snaps = context
            .get("snapshots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let in_order = snaps.windows(2).all(|w| {
            w[1]["parent_snapshot_id"] == w[0]["snapshot_id"]
                && w[1]["sequence_number"].as_i64()
                    == w[0]["sequence_number"].as_i64().map(|n| n + 1)
        });
        context.insert("in_order", json!(in_order))?;
        Ok(())
    }
}

#[workflow(name = "append", description = "Append the rows of the context")]
pub mod append {
    use super::*;

    constructor!(
        id = "append_rows",
        from = "cloacina-provider-iceberg@0.2.0",
        constructor = "append_rows",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", warehouse = "",
            database = "certify_iceberg", table = "orders"
        },
    );
}

#[workflow(name = "on_new_snapshot", description = "Fired by new_snapshot")]
pub mod on_new_snapshot {
    use super::*;

    #[task(id = "record_fire", dependencies = [])]
    pub async fn record_fire(context: &mut Context<Value>) -> Result<(), TaskError> {
        FIRES.lock().unwrap().push(json!({
            "snapshot_id": context.get("snapshot_id"),
            "previous_snapshot_id": context.get("previous_snapshot_id"),
            "new_snapshot_ids": context.get("new_snapshot_ids"),
            "operation": context.get("operation"),
        }));
        Ok(())
    }
}

// `endpoint` and `region` are set here (the `angreal aws-emulator` port), so
// the harness also runs the config endpoint.
#[trigger(
    on = "on_new_snapshot",
    poll_interval = "200ms",
    from = "cloacina-provider-iceberg@0.2.0",
    constructor = "new_snapshot",
    runtime = "native",
    config = {
        region = "us-east-1", endpoint = "https://127.0.0.1:9297", catalog_id = "",
        warehouse = "", database = "certify_iceberg", table = "orders"
    },
)]
pub struct NewSnapshots;

fn provider_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Package the provider as a native provider and unpack it into `providers`.
fn stage_provider(work: &Path, providers: &Path) {
    let archive = work.join(format!("{PROVIDER}.cloacina"));
    let mut opts = ProviderPackageOptions::new_native(provider_dir());
    opts.output = Some(archive.clone());
    opts.release = true;
    println!("==> Packaging {PROVIDER} as a native provider (release build)...");
    package_constructor_provider(&opts).unwrap_or_else(|e| fail(format!("package: {e}")));
    unpack_provider_archive(&archive, providers, &[])
        .unwrap_or_else(|e| fail(format!("unpack: {e}")));
}

/// Runs the provider's `iceberg_fixture` binary; gives the table's current
/// snapshot id.
fn fixture(args: &[&str]) -> Value {
    if std::env::var("AWS_ENDPOINT_URL").is_err() {
        fail(
            "AWS_ENDPOINT_URL is not set: run `angreal aws-emulator up` and `eval \"$(angreal aws-emulator env)\"`",
        );
    }
    let out = std::process::Command::new("cargo")
        .current_dir(provider_dir())
        .args([
            "run",
            "-q",
            "--features",
            "fixture",
            "--bin",
            "iceberg_fixture",
            "--",
        ])
        .args(args)
        .output()
        .unwrap_or_else(|e| fail(format!("cargo run iceberg_fixture: {e}")));
    if !out.status.success() {
        fail(format!(
            "iceberg_fixture {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let v: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim())
        .unwrap_or_else(|e| fail(format!("iceberg_fixture output: {e}")));
    v["snapshot_id"].clone()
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

/// Schedules `NewSnapshots` (an upsert keeps a stored cursor). Gives the id
/// of its schedule row.
async fn schedule_trigger(runner: &DefaultRunner) -> cloacina::database::UniversalUuid {
    runner
        .dal()
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            "NewSnapshots",
            "on_new_snapshot",
            Duration::from_millis(200),
        ))
        .await
        .unwrap_or_else(|e| fail(format!("schedule NewSnapshots: {e}")))
        .id
}

/// The `snapshot_id` of the cursor stored on the schedule row.
async fn stored_snapshot(
    runner: &DefaultRunner,
    id: cloacina::database::UniversalUuid,
) -> Option<Value> {
    let row = runner
        .dal()
        .schedule()
        .get_by_id(id)
        .await
        .unwrap_or_else(|e| fail(format!("schedule row: {e}")));
    row.trigger_cursor_value()
        .unwrap_or_else(|e| fail(format!("cursor: {e}")))
        .map(|c| c["snapshot_id"].clone())
}

async fn wait_for_snapshot(
    runner: &DefaultRunner,
    id: cloacina::database::UniversalUuid,
    want: &Value,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let got = stored_snapshot(runner, id).await;
        if got.as_ref() == Some(want) {
            return;
        }
        if Instant::now() > deadline {
            fail(format!("new_snapshot stored snapshot {got:?}, want {want}"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn run(runner: &DefaultRunner, name: &str, ctx: Context<Value>) -> Context<Value> {
    match runner.execute(name, ctx).await {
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
    stage_provider(work.path(), &providers);
    set_provider_search_path(&providers);

    // ---- the table and a first snapshot ----
    fixture(&["create", DATABASE, "orders", "s3://certify-iceberg/orders"]);
    let s1 = fixture(&["append", DATABASE, "orders", "1=Robin"]);
    println!("ok   table {DATABASE}.orders made with snapshot {s1}");

    let url = format!("sqlite://{}", work.path().join("runner.db").display());
    let runner = start_runner(&url).await;

    // ---- new_snapshot: the first poll ----
    let id = schedule_trigger(&runner).await;
    wait_for_snapshot(&runner, id, &s1).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    if !FIRES.lock().unwrap().is_empty() {
        fail(format!(
            "new_snapshot fired at its first poll: {:?}",
            FIRES.lock().unwrap()
        ));
    }
    println!("ok   new_snapshot stored snapshot {s1} at its first poll and did not fire");

    // ---- two commits: one fire each ----
    let s2 = fixture(&["append", DATABASE, "orders", "2=Sam"]);
    wait_for("new_snapshot to fire on the second snapshot", || {
        !FIRES.lock().unwrap().is_empty()
    })
    .await;
    wait_for_snapshot(&runner, id, &s2).await;
    let s3 = fixture(&["append", DATABASE, "orders", "3=Jamie", "4=Robin"]);
    wait_for("new_snapshot to fire on the third snapshot", || {
        FIRES.lock().unwrap().len() >= 2
    })
    .await;
    wait_for_snapshot(&runner, id, &s3).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let fires = FIRES.lock().unwrap().clone();
    if fires.len() != 2
        || fires[0]["snapshot_id"] != s2
        || fires[0]["previous_snapshot_id"] != s1
        || fires[0]["new_snapshot_ids"] != json!([s2])
        || fires[1]["snapshot_id"] != s3
        || fires[1]["previous_snapshot_id"] != s2
        || fires[1]["operation"] != json!("append")
    {
        fail(format!("new_snapshot fires after two commits: {fires:?}"));
    }
    println!(
        "ok   two commits; new_snapshot fired once for each: {}",
        json!(fires)
    );

    // ---- history: list_snapshots ----
    let out = run(&runner, "history", Context::new()).await;
    let ids: Vec<Value> = out
        .get("snapshots")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|s| s["snapshot_id"].clone()).collect())
        .unwrap_or_default();
    if out.get("snapshot_count") != Some(&json!(3))
        || ids != [s1.clone(), s2.clone(), s3.clone()]
        || out.get("current_snapshot_id") != Some(&s3)
        || out.get("in_order") != Some(&json!(true))
    {
        fail(format!("history: {out:?}"));
    }
    println!(
        "ok   history: list_snapshots gave 3 snapshots in commit order {}",
        json!(ids)
    );
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    // Close its database connections before the second runner opens them.
    drop(runner);

    // ---- Second runner, same database ----
    let runner = start_runner(&url).await;
    let id = schedule_trigger(&runner).await;
    if stored_snapshot(&runner, id).await.as_ref() != Some(&s3) {
        fail(format!(
            "the stored snapshot after the restart is {:?}, want {s3}",
            stored_snapshot(&runner, id).await
        ));
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    if FIRES.lock().unwrap().len() != 2 {
        fail(format!(
            "new_snapshot fired again after the restart: {:?}",
            FIRES.lock().unwrap()
        ));
    }
    println!("ok   after the restart the stored snapshot is {s3}; new_snapshot did not fire again");
    // ---- append_rows: a commit by the member; the trigger fires on it ----
    let append_ctx = || {
        let mut ctx = Context::new();
        ctx.insert("rows", json!([{"id": 5, "name": "Sam"}, {"id": 6}]))
            .unwrap();
        ctx.insert("append_key", json!("certify-run-1")).unwrap();
        ctx
    };
    let out = run(&runner, "append", append_ctx()).await;
    let s4 = out.get("snapshot_id").cloned().unwrap_or(Value::Null);
    if !s4.is_i64()
        || s4 == s3
        || out.get("committed") != Some(&json!(true))
        || out.get("row_count") != Some(&json!(2))
        || out
            .get("data_files")
            .and_then(Value::as_array)
            .map(Vec::len)
            != Some(1)
    {
        fail(format!("append: {out:?}"));
    }
    println!("ok   append_rows committed snapshot {s4} with 2 rows in one data file");
    wait_for("new_snapshot to fire on the commit of append_rows", || {
        FIRES.lock().unwrap().len() >= 3
    })
    .await;
    // The same `append_key` again: no commit, the same snapshot.
    let out = run(&runner, "append", append_ctx()).await;
    if out.get("committed") != Some(&json!(false)) || out.get("snapshot_id") != Some(&s4) {
        fail(format!("append with the same append_key: {out:?}"));
    }
    println!("ok   append_rows with the same append_key committed nothing");
    let out = run(&runner, "history", Context::new()).await;
    let last = out
        .get("snapshots")
        .and_then(Value::as_array)
        .and_then(|a| a.last().cloned())
        .unwrap_or(Value::Null);
    if out.get("snapshot_count") != Some(&json!(4))
        || last["snapshot_id"] != s4
        || last["summary"]["added-records"] != json!("2")
        || last["summary"]["total-records"] != json!("6")
        || last["summary"]["cloacina.append-key"] != json!("certify-run-1")
    {
        fail(format!("history after append_rows: {out:?}"));
    }
    println!("ok   list_snapshots gave the snapshot of append_rows: {last}");
    // A few more polls: nothing fires again.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    let fires = FIRES.lock().unwrap().clone();
    if fires.len() != 3
        || fires[2]["snapshot_id"] != s4
        || fires[2]["previous_snapshot_id"] != s3
        || fires[2]["new_snapshot_ids"] != json!([s4])
    {
        fail(format!("new_snapshot fires: {fires:?}"));
    }
    println!(
        "ok   new_snapshot fired once on the commit of append_rows ({s3} -> {s4}); fires: {}",
        json!(fires)
    );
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
