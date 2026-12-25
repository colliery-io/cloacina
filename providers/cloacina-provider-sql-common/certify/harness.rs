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

//! The shared part of the certify harnesses of the SQL providers (duckdb,
//! mysql and postgres; CLOACINA-T-1452). Each harness includes this file with
//! `#[path]` and defines its own workflows, which name the provider, its
//! config and its SQL. The workflows must be `setup`, `etl`, `raise_flag`,
//! `add_order`, `on_flag` and `on_new_orders`, with the triggers `FlagRaised`
//! and `NewOrders`; `on_flag` adds to [`FLAG_FIRES`] and `on_new_orders` to
//! [`NEW_ORDER_FIRES`].
//!
//! 1. Package the provider as a native provider and stage it.
//! 2. `setup`: `execute` members make the tables.
//! 3. `etl`: `execute` inserts rows, `query` reads them, `query_to_file`
//!    writes them to Parquet at an `output_path` from the context.
//! 4. `FlagRaised` (`rows_present`) fires `on_flag` when a flag row exists.
//! 5. `NewOrders` (`new_rows`) fires `on_new_orders` on a new order. The
//!    runner stops and a new runner starts on the same database; the next
//!    fire has only the order added after the restart.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use cloacina::Context;
use cloacina::packaging::constructor_provider::ProviderRuntime;
use cloacina::registry::loader::set_provider_search_path;
use cloacina::runner::DefaultRunner;
use serde_json::json;

// The steps that all the certify harnesses share (CLOACINA-T-1586).
#[path = "../../certify-shared/runner.rs"]
mod runner;
pub use runner::fail;
use runner::{
    certify_main, run, schedule_trigger, stage_provider, start_runner, stored_cursor, wait_for,
};

/// Each `on_new_orders` run's order ids, in order.
pub static NEW_ORDER_FIRES: Mutex<Vec<Vec<i64>>> = Mutex::new(Vec::new());
/// The count of `on_flag` runs.
pub static FLAG_FIRES: Mutex<u32> = Mutex::new(0);

/// Schedules both triggers (an upsert keeps a stored cursor). Gives the id of
/// the `NewOrders` schedule row.
async fn schedule_triggers(runner: &DefaultRunner) -> cloacina::database::UniversalUuid {
    let mut new_orders = None;
    for (trigger, wf) in [("FlagRaised", "on_flag"), ("NewOrders", "on_new_orders")] {
        let id = schedule_trigger(runner, trigger, wf).await;
        if trigger == "NewOrders" {
            new_orders = Some(id);
        }
    }
    new_orders.unwrap()
}

async fn add_order(runner: &DefaultRunner, id: i64, customer: &str) {
    let mut ctx = Context::new();
    ctx.insert("sql_params", json!([id, customer, "1.00"]))
        .unwrap();
    run(runner, "add_order", ctx).await;
}

async fn certify(provider: &str) {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers, provider, ProviderRuntime::Native);
    set_provider_search_path(&providers);
    let url = format!("sqlite://{}", work.path().join("runner.db").display());

    // ---- First runner ----
    let runner = start_runner(&url, true).await;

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
    let runner = start_runner(&url, true).await;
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

/// Runs the certify steps of `provider` on a new runtime, and prints
/// `CERTIFIED` when each step passes. A failed step exits with code 1.
pub fn certify_provider(provider: &str) {
    certify_main(provider, certify(provider));
}
