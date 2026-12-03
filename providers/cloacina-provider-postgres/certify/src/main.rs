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

//! The certify harness and consumer fixture of `cloacina-provider-postgres`
//! (CLOACINA-T-1331).
//!
//! 1. Package the provider as a native provider and stage it.
//! 2. `setup`: `execute` members make the tables.
//! 3. `etl`: `execute` inserts rows, `query` reads them, `query_to_file`
//!    writes them to Parquet at an `output_path` from the context.
//! 4. `FlagRaised` (`rows_present`) fires `on_flag` when a flag row exists.
//! 5. `NewOrders` (`new_rows`) fires `on_new_orders` on a new order. The
//!    runner stops and a new runner starts on the same database; the next
//!    fire has only the order added after the restart.
//!
//! Needs a Postgres: `PG_TEST_HOST` and `PG_TEST_PORT`, by default the
//! `angreal services` database on localhost:15432. The harness sets the
//! `POSTGRES_CERTIFY_*` variables itself. Exit 0 earns the compat claim.

// `#[workflow]` emits `cfg(feature = "packaged")` arms; this crate has none.
#![allow(unexpected_cfgs)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cloacina::models::schedule::NewSchedule;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, ProviderRuntime, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, WorkflowExecutor, WorkflowStatus, task, trigger, workflow};
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-postgres";

/// Each `on_new_orders` run's order ids, in order.
static NEW_ORDER_FIRES: Mutex<Vec<Vec<i64>>> = Mutex::new(Vec::new());
/// The count of `on_flag` runs.
static FLAG_FIRES: Mutex<u32> = Mutex::new(0);

#[workflow(name = "setup", description = "Make the tables")]
pub mod setup {
    use super::*;

    constructor!(
        id = "drop_orders",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "DROP TABLE IF EXISTS certify_pg_orders" },
    );
    constructor!(
        id = "drop_flags",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "DROP TABLE IF EXISTS certify_pg_flags" },
        dependencies = ["drop_orders"],
    );
    constructor!(
        id = "create_orders",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "CREATE TABLE certify_pg_orders (id int8 PRIMARY KEY, customer text, total numeric)"
        },
        dependencies = ["drop_flags"],
    );
    constructor!(
        id = "create_flags",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "CREATE TABLE certify_pg_flags (id int8 PRIMARY KEY)" },
        dependencies = ["create_orders"],
    );
}

#[workflow(name = "etl", description = "Insert, read back and write to a file")]
pub mod etl {
    use super::*;

    #[task(id = "seed", dependencies = [])]
    pub async fn seed(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert(
            "sql_params",
            json!([1, "robin", "10.50", 2, "sam", "20.00", 3, "jamie", "30.25"]),
        )?;
        Ok(())
    }

    constructor!(
        id = "insert_orders",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "INSERT INTO certify_pg_orders VALUES ($1, $2, $3), ($4, $5, $6), ($7, $8, $9)"
        },
        dependencies = ["seed"],
    );

    /// The next members take one parameter, the smallest id to read.
    #[task(id = "params_for_reads", dependencies = ["insert_orders"])]
    pub async fn params_for_reads(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("sql_params", json!([2]))?;
        Ok(())
    }

    constructor!(
        id = "read_orders",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "query",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "SELECT id, customer, total FROM certify_pg_orders WHERE id >= $1 ORDER BY id",
            max_rows = 100
        },
        dependencies = ["params_for_reads"],
    );

    constructor!(
        id = "export_orders",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "query_to_file",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "SELECT id, customer, total FROM certify_pg_orders WHERE id >= $1 ORDER BY id",
            format = "parquet",
            path = "/tmp/cloacina-certify-postgres-unused.parquet"
        },
        dependencies = ["read_orders"],
    );
}

#[workflow(name = "add_order", description = "Insert one order from the context")]
pub mod add_order {
    use super::*;

    constructor!(
        id = "insert_one",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "INSERT INTO certify_pg_orders VALUES ($1, $2, $3)"
        },
    );
}

#[workflow(name = "raise_flag", description = "Insert a flag row")]
pub mod raise_flag {
    use super::*;

    constructor!(
        id = "insert_flag",
        from = "cloacina-provider-postgres@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "INSERT INTO certify_pg_flags VALUES (1)" },
    );
}

#[workflow(name = "on_flag", description = "Fired by rows_present")]
pub mod on_flag {
    use super::*;

    #[task(id = "count_flag", dependencies = [])]
    pub async fn count_flag(context: &mut Context<Value>) -> Result<(), TaskError> {
        if context.get("row_count") == Some(&json!(1)) {
            *FLAG_FIRES.lock().unwrap() += 1;
        }
        Ok(())
    }
}

#[workflow(name = "on_new_orders", description = "Fired by new_rows")]
pub mod on_new_orders {
    use super::*;

    #[task(id = "record_orders", dependencies = [])]
    pub async fn record_orders(context: &mut Context<Value>) -> Result<(), TaskError> {
        let ids: Vec<i64> = context
            .get("rows")
            .and_then(|r| r.as_array())
            .map(|rows| rows.iter().filter_map(|r| r["id"].as_i64()).collect())
            .unwrap_or_default();
        NEW_ORDER_FIRES.lock().unwrap().push(ids);
        Ok(())
    }
}

#[trigger(
    on = "on_flag",
    poll_interval = "200ms",
    from = "cloacina-provider-postgres@0.1.0",
    constructor = "rows_present",
    runtime = "native",
    config = { connection = "certify", sql = "SELECT id FROM certify_pg_flags", max_rows = 10 },
)]
pub struct FlagRaised;

// `filter`, `start` and `max_rows` take their defaults (CLOACINA-T-1355).
#[trigger(
    on = "on_new_orders",
    poll_interval = "200ms",
    from = "cloacina-provider-postgres@0.1.0",
    constructor = "new_rows",
    runtime = "native",
    config = {
        connection = "certify",
        table = "certify_pg_orders",
        column = "id",
        select = "id, customer, total"
    },
)]
pub struct NewOrders;

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("CERTIFY FAILED: {msg}");
    std::process::exit(1);
}

/// Package the provider as a native provider and unpack it into `providers`.
fn stage_provider(work: &std::path::Path, providers: &PathBuf) {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let archive = work.join(format!("{PROVIDER}.cloacina"));
    let opts = ProviderPackageOptions {
        crate_dir,
        output: Some(archive.clone()),
        sign_key: None,
        manifest_bin: "emit_manifest".to_string(),
        release: true,
        runtime: ProviderRuntime::Native,
    };
    println!("==> Packaging {PROVIDER} as a native provider (release build)...");
    package_constructor_provider(&opts).unwrap_or_else(|e| fail(format!("package: {e}")));
    unpack_provider_archive(&archive, providers, &[])
        .unwrap_or_else(|e| fail(format!("unpack: {e}")));
    set_provider_search_path(providers);
}

async fn start_runner(url: &str) -> DefaultRunner {
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(true)
        .trigger_base_poll_interval(Duration::from_millis(100))
        .enable_registry_reconciler(false)
        .build()
        .unwrap_or_else(|e| fail(format!("runner config: {e}")));
    // A runner that just shut down can still hold the SQLite file for a
    // moment ("database is locked"): retry for a few seconds.
    let mut attempt = 0;
    loop {
        match DefaultRunner::builder()
            .database_url(url)
            .with_config(config.clone())
            .runtime_arc(Arc::new(cloacina::Runtime::new()))
            .build()
            .await
        {
            Ok(r) => return r,
            Err(e) if attempt < 50 && e.to_string().contains("database is locked") => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => fail(format!("runner: {e}")),
        }
    }
}

/// Schedules both triggers (an upsert keeps a stored cursor). Gives the id of
/// the `NewOrders` schedule row.
async fn schedule_triggers(runner: &DefaultRunner) -> cloacina::database::UniversalUuid {
    let mut new_orders = None;
    for (trigger, wf) in [("FlagRaised", "on_flag"), ("NewOrders", "on_new_orders")] {
        let row = runner
            .dal()
            .schedule()
            .upsert_trigger(NewSchedule::trigger(
                trigger,
                wf,
                Duration::from_millis(200),
            ))
            .await
            .unwrap_or_else(|e| fail(format!("schedule {trigger}: {e}")));
        if trigger == "NewOrders" {
            new_orders = Some(row.id);
        }
    }
    new_orders.unwrap()
}

/// The cursor stored on the schedule row.
async fn stored_cursor(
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

async fn add_order(runner: &DefaultRunner, id: i64, customer: &str) {
    let mut ctx = Context::new();
    ctx.insert("sql_params", json!([id, customer, "1.00"]))
        .unwrap();
    run(runner, "add_order", ctx).await;
}

async fn certify() {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers);
    let url = format!("sqlite://{}", work.path().join("runner.db").display());

    // ---- First runner ----
    let runner = start_runner(&url).await;

    run(&runner, "setup", Context::new()).await;
    println!("ok   setup: execute made the tables");

    let parquet = work.path().join("orders.parquet");
    let mut ctx = Context::new();
    ctx.insert("output_path", json!(parquet.display().to_string()))
        .unwrap();
    let out = run(&runner, "etl", ctx).await;
    if out.get("rows_affected") != Some(&json!(3)) {
        fail(format!(
            "execute: rows_affected {:?}",
            out.get("rows_affected")
        ));
    }
    let want_rows = json!([
        { "id": 2, "customer": "sam", "total": "20.00" },
        { "id": 3, "customer": "jamie", "total": "30.25" }
    ]);
    if out.get("rows") != Some(&want_rows) {
        fail(format!("query: rows {:?}", out.get("rows")));
    }
    if out.get("file_path") != Some(&json!(parquet.display().to_string()))
        || out.get("row_count") != Some(&json!(2))
        || !parquet.exists()
    {
        fail(format!(
            "query_to_file: file_path {:?} row_count {:?}",
            out.get("file_path"),
            out.get("row_count")
        ));
    }
    println!(
        "ok   etl: execute inserted 3, query read 2, query_to_file wrote {}",
        parquet.display()
    );

    // The triggers start to poll now, after the rows of `etl` are there.
    let new_orders = schedule_triggers(&runner).await;
    run(&runner, "raise_flag", Context::new()).await;
    wait_for("rows_present to fire", || *FLAG_FIRES.lock().unwrap() > 0).await;
    println!("ok   rows_present fired on_flag");

    // new_rows: its first poll after `etl` stores id 3 and does not fire.
    // Wait for that cursor on the schedule row, then add order 4.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if stored_cursor(&runner, new_orders).await == Some(json!({ "last": 3 })) {
            break;
        }
        if Instant::now() > deadline {
            fail(format!(
                "new_rows stored {:?}, want {{\"last\": 3}}",
                stored_cursor(&runner, new_orders).await
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !NEW_ORDER_FIRES.lock().unwrap().is_empty() {
        fail("new_rows fired on the rows that were there at its first poll");
    }
    add_order(&runner, 4, "robin").await;
    wait_for("new_rows to fire on order 4", || {
        !NEW_ORDER_FIRES.lock().unwrap().is_empty()
    })
    .await;
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    println!("ok   new_rows fired on order 4; the runner stopped");

    // ---- Second runner, same database ----
    let runner = start_runner(&url).await;
    let new_orders = schedule_triggers(&runner).await;
    let cursor = stored_cursor(&runner, new_orders).await;
    if cursor != Some(json!({ "last": 4 })) {
        fail(format!("the stored cursor after the restart is {cursor:?}"));
    }
    add_order(&runner, 5, "sam").await;
    wait_for("new_rows to fire on order 5", || {
        NEW_ORDER_FIRES.lock().unwrap().len() >= 2
    })
    .await;
    // A few more polls: nothing fires again.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    let fires = NEW_ORDER_FIRES.lock().unwrap().clone();
    if fires != vec![vec![4], vec![5]] {
        fail(format!("new_rows fires {fires:?}, want [[4], [5]]"));
    }
    println!("ok   after the restart new_rows fired on order 5 only: {fires:?}");
}

fn main() {
    // Set the connection variables before any thread starts.
    let host = std::env::var("PG_TEST_HOST").unwrap_or_else(|_| "localhost".into());
    let port = std::env::var("PG_TEST_PORT").unwrap_or_else(|_| "15432".into());
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("POSTGRES_CERTIFY_HOST", host);
        std::env::set_var("POSTGRES_CERTIFY_PORT", port);
        std::env::set_var("POSTGRES_CERTIFY_USER", "cloacina");
        std::env::set_var("POSTGRES_CERTIFY_PASSWORD", "cloacina");
        std::env::set_var("POSTGRES_CERTIFY_DATABASE", "cloacina");
        std::env::set_var("POSTGRES_CERTIFY_SSLMODE", "disable");
    }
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
