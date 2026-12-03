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

//! The certify harness and Rust consumer fixture of `cloacina-provider-glue`
//! (CLOACINA-T-1341).
//!
//! 1. Package the provider as a native provider and stage it.
//! 2. Drop the database `certify_glue` of an earlier run (Glue
//!    `DeleteDatabase` through curl; it drops its tables too).
//! 3. `catalog`: `create_database`, `create_table` (`orders`, parquet,
//!    partition key `dt`) and `get_table_schema`. A second run finds both
//!    and succeeds (`created` false).
//! 4. `SchemaChanges` (`schema_changed`) starts: its first poll stores the
//!    table's version and does not fire.
//! 5. `widen`: `get_table_schema`, a Rust task adds a column to the list,
//!    `update_table_schema` takes it from the context. The trigger fires
//!    once, on the new version.
//! 6. `partitions`: a Rust task picks three days, `add_partitions` adds
//!    them, `list_partitions` lists the two after the first.
//! 7. The runner stops and a second one starts on the same database: the
//!    stored cursor is the last version, and the trigger does not fire
//!    again. A second `widen` fires it once more.
//!
//! Needs the AWS Emulator and its variables:
//! `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! The credentials come from the SDK's default chain (here the variables of
//! the emulator). Exit 0 earns the compat claim.

// `#[workflow]` emits `cfg(feature = "packaged")` arms; this crate has none.
#![allow(unexpected_cfgs)]

use std::path::Path;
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

const PROVIDER: &str = "cloacina-provider-glue";
const DATABASE: &str = "certify_glue";

/// The fire context of each `on_schema_change` run, in order.
static FIRES: Mutex<Vec<Value>> = Mutex::new(Vec::new());

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("CERTIFY FAILED: {msg}");
    std::process::exit(1);
}

#[workflow(name = "catalog", description = "Make the database and the table")]
pub mod catalog {
    constructor!(
        id = "create_database",
        from = "cloacina-provider-glue@0.1.0",
        constructor = "create_database",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", database = "certify_glue",
            description = "certify harness", location_uri = "s3://certify-glue/"
        },
    );

    constructor!(
        id = "create_table",
        from = "cloacina-provider-glue@0.1.0",
        constructor = "create_table",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", database = "certify_glue",
            table = "orders",
            columns = r#"[{"name": "id", "type": "bigint", "comment": "order id"}, {"name": "name", "type": "string"}]"#,
            partition_keys = r#"[{"name": "dt", "type": "string"}]"#,
            location = "s3://certify-glue/orders/", format = "parquet", description = ""
        },
        dependencies = ["create_database"],
    );

    constructor!(
        id = "read_schema",
        from = "cloacina-provider-glue@0.1.0",
        constructor = "get_table_schema",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", database = "certify_glue",
            table = "orders"
        },
        dependencies = ["create_table"],
    );
}

#[workflow(
    name = "widen",
    description = "Add the column `add_column` of the context to the table"
)]
pub mod widen {
    use super::*;

    constructor!(
        id = "read_schema",
        from = "cloacina-provider-glue@0.1.0",
        constructor = "get_table_schema",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", database = "certify_glue",
            table = "orders"
        },
    );

    /// The columns of the table, and the column `add_column` after them.
    #[task(id = "add_column", dependencies = ["read_schema"])]
    pub async fn add_column(context: &mut Context<Value>) -> Result<(), TaskError> {
        let mut columns = context
            .get("columns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        columns.push(context.get("add_column").cloned().unwrap_or_default());
        context.insert("new_columns", Value::Array(columns))?;
        Ok(())
    }

    constructor!(
        id = "update_schema",
        from = "cloacina-provider-glue@0.1.0",
        constructor = "update_table_schema",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", database = "certify_glue",
            table = "orders", columns = ""
        },
        dependencies = ["add_column"],
    );
}

#[workflow(name = "partitions", description = "Add and list partitions")]
pub mod partitions {
    use super::*;

    #[task(id = "pick_days", dependencies = [])]
    pub async fn pick_days(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert(
            "partition_values",
            json!([["2026-12-01"], ["2026-12-02"], ["2026-12-03"]]),
        )?;
        Ok(())
    }

    constructor!(
        id = "add_days",
        from = "cloacina-provider-glue@0.1.0",
        constructor = "add_partitions",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", database = "certify_glue",
            table = "orders", partitions = ""
        },
        dependencies = ["pick_days"],
    );

    constructor!(
        id = "list_late_days",
        from = "cloacina-provider-glue@0.1.0",
        constructor = "list_partitions",
        runtime = "native",
        config = {
            region = "", endpoint = "", catalog_id = "", database = "certify_glue",
            table = "orders", expression = "dt >= '2026-12-02'", max_partitions = 10
        },
        dependencies = ["add_days"],
    );
}

#[workflow(name = "on_schema_change", description = "Fired by schema_changed")]
pub mod on_schema_change {
    use super::*;

    #[task(id = "record_fire", dependencies = [])]
    pub async fn record_fire(context: &mut Context<Value>) -> Result<(), TaskError> {
        let names: Vec<Value> = context
            .get("columns")
            .and_then(Value::as_array)
            .map(|c| c.iter().map(|c| c["name"].clone()).collect())
            .unwrap_or_default();
        FIRES.lock().unwrap().push(json!({
            "version_id": context.get("version_id"),
            "previous_version_id": context.get("previous_version_id"),
            "columns": names,
        }));
        Ok(())
    }
}

// `endpoint` and `region` are set here (the `angreal aws-emulator` port), so
// the harness also runs the config endpoint.
#[trigger(
    on = "on_schema_change",
    poll_interval = "200ms",
    from = "cloacina-provider-glue@0.1.0",
    constructor = "schema_changed",
    runtime = "native",
    config = {
        region = "us-east-1", endpoint = "https://127.0.0.1:9297", catalog_id = "",
        database = "certify_glue", table = "orders"
    },
)]
pub struct SchemaChanges;

/// Package the provider as a native provider and unpack it into `providers`.
fn stage_provider(work: &Path, providers: &Path) {
    let crate_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let archive = work.join(format!("{PROVIDER}.cloacina"));
    let mut opts = ProviderPackageOptions::new_native(crate_dir);
    opts.output = Some(archive.clone());
    opts.release = true;
    println!("==> Packaging {PROVIDER} as a native provider (release build)...");
    package_constructor_provider(&opts).unwrap_or_else(|e| fail(format!("package: {e}")));
    unpack_provider_archive(&archive, providers, &[])
        .unwrap_or_else(|e| fail(format!("unpack: {e}")));
}

/// Sends one SigV4-signed Glue call with curl and the emulator's CA.
fn glue(action: &str, body: &str) -> String {
    let endpoint = std::env::var("AWS_ENDPOINT_URL")
        .unwrap_or_else(|_| fail("AWS_ENDPOINT_URL is not set: run `angreal aws-emulator up` and `eval \"$(angreal aws-emulator env)\"`"));
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let out = std::process::Command::new("curl")
        .args(["-sS", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap_or_default())
        .args(["--aws-sigv4", "aws:amz:us-east-1:glue", "--user", &user])
        .args(["-H", "Content-Type: application/x-amz-json-1.1"])
        .args(["-H", &format!("X-Amz-Target: AWSGlue.{action}")])
        .args(["-X", "POST", "--data-binary", body, &endpoint])
        .output()
        .unwrap_or_else(|e| fail(format!("curl: {e}")));
    String::from_utf8_lossy(&out.stdout).into_owned()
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

/// Schedules `SchemaChanges` (an upsert keeps a stored cursor). Gives the id
/// of its schedule row.
async fn schedule_trigger(runner: &DefaultRunner) -> cloacina::database::UniversalUuid {
    runner
        .dal()
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            "SchemaChanges",
            "on_schema_change",
            Duration::from_millis(200),
        ))
        .await
        .unwrap_or_else(|e| fail(format!("schedule SchemaChanges: {e}")))
        .id
}

/// The `version_id` of the cursor stored on the schedule row.
async fn stored_version(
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
        .map(|c| c["version_id"].clone())
}

async fn wait_for_version(
    runner: &DefaultRunner,
    id: cloacina::database::UniversalUuid,
    want: &Value,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let got = stored_version(runner, id).await;
        if got.as_ref() == Some(want) {
            return;
        }
        if Instant::now() > deadline {
            fail(format!(
                "schema_changed stored version {got:?}, want {want}"
            ));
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

async fn widen(runner: &DefaultRunner, column: Value) -> Context<Value> {
    let mut ctx = Context::new();
    ctx.insert("add_column", column).unwrap();
    run(runner, "widen", ctx).await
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

fn names(columns: Option<&Value>) -> Vec<String> {
    columns
        .and_then(Value::as_array)
        .map(|c| {
            c.iter()
                .map(|c| c["name"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

async fn certify() {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers);
    set_provider_search_path(&providers);
    glue("DeleteDatabase", &format!(r#"{{"Name":"{DATABASE}"}}"#));
    let url = format!("sqlite://{}", work.path().join("runner.db").display());
    let runner = start_runner(&url).await;

    // ---- catalog, twice ----
    let out = run(&runner, "catalog", Context::new()).await;
    let v0 = out.get("version_id").cloned().unwrap_or_default();
    if out.get("created") != Some(&json!(true))
        || v0.as_str().is_none_or(str::is_empty)
        || names(out.get("columns")) != ["id", "name"]
        || names(out.get("partition_keys")) != ["dt"]
        || out.get("location") != Some(&json!("s3://certify-glue/orders/"))
        || out.get("format") != Some(&json!("parquet"))
    {
        fail(format!("catalog: {:?}", out));
    }
    println!(
        "ok   catalog: create_database, create_table and get_table_schema: version {v0}, columns {}, partition keys {}",
        out.get("columns").cloned().unwrap_or_default(),
        out.get("partition_keys").cloned().unwrap_or_default()
    );
    let out = run(&runner, "catalog", Context::new()).await;
    if out.get("created") != Some(&json!(false)) || out.get("version_id") != Some(&v0) {
        fail(format!(
            "catalog again: created {:?}, version {:?}",
            out.get("created"),
            out.get("version_id")
        ));
    }
    println!(
        "ok   catalog again: the database and the table were there; created false, version {v0}"
    );

    // ---- schema_changed: the first poll ----
    let id = schedule_trigger(&runner).await;
    wait_for_version(&runner, id, &v0).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    if !FIRES.lock().unwrap().is_empty() {
        fail(format!(
            "schema_changed fired at its first poll: {:?}",
            FIRES.lock().unwrap()
        ));
    }
    println!("ok   schema_changed stored version {v0} at its first poll and did not fire");

    // ---- widen: a new version ----
    let out = widen(&runner, json!({"name": "total", "type": "double"})).await;
    let v1 = out.get("version_id").cloned().unwrap_or_default();
    if out.get("changed") != Some(&json!(true))
        || out.get("previous_version_id") != Some(&v0)
        || v1 == v0
        || names(out.get("columns")) != ["id", "name", "total"]
    {
        fail(format!("widen: {:?}", out));
    }
    println!(
        "ok   widen: update_table_schema took new_columns from the context; version {v0} -> {v1}"
    );
    wait_for("schema_changed to fire on the new version", || {
        !FIRES.lock().unwrap().is_empty()
    })
    .await;
    wait_for_version(&runner, id, &v1).await;
    let fire = FIRES.lock().unwrap()[0].clone();
    if fire["version_id"] != v1 || fire["previous_version_id"] != v0 {
        fail(format!("schema_changed fire context: {fire}"));
    }
    println!("ok   schema_changed fired once: {fire}");

    // ---- partitions ----
    let out = run(&runner, "partitions", Context::new()).await;
    let listed: Vec<Value> = out
        .get("partitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut values: Vec<Value> = listed.iter().map(|p| p["values"].clone()).collect();
    values.sort_by_key(|v| v.to_string());
    if out.get("added_count") != Some(&json!(3))
        || out.get("partition_count") != Some(&json!(2))
        || values != [json!(["2026-12-02"]), json!(["2026-12-03"])]
        || !listed
            .iter()
            .any(|p| p["location"] == json!("s3://certify-glue/orders/dt=2026-12-02/"))
    {
        fail(format!(
            "partitions: added {:?}, listed {:?}",
            out.get("added"),
            out.get("partitions")
        ));
    }
    println!(
        "ok   partitions: add_partitions added 3, list_partitions (dt >= '2026-12-02') gave {}",
        json!(listed)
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
    if stored_version(&runner, id).await.as_ref() != Some(&v1) {
        fail(format!(
            "the stored version after the restart is {:?}, want {v1}",
            stored_version(&runner, id).await
        ));
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    if FIRES.lock().unwrap().len() != 1 {
        fail(format!(
            "schema_changed fired again after the restart: {:?}",
            FIRES.lock().unwrap()
        ));
    }
    println!(
        "ok   after the restart the stored version is {v1}; schema_changed did not fire again"
    );
    let out = widen(&runner, json!({"name": "note", "type": "string"})).await;
    let v2 = out.get("version_id").cloned().unwrap_or_default();
    wait_for("schema_changed to fire on the second change", || {
        FIRES.lock().unwrap().len() >= 2
    })
    .await;
    // A few more polls: nothing fires again.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    let fires = FIRES.lock().unwrap().clone();
    if fires.len() != 2
        || fires[1]["version_id"] != v2
        || fires[1]["previous_version_id"] != v1
        || fires[1]["columns"] != json!(["id", "name", "total", "note"])
    {
        fail(format!("schema_changed fires: {fires:?}"));
    }
    println!(
        "ok   schema_changed fired once on the next change ({v1} -> {v2}); fires: {}",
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
