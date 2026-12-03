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

//! CLOACINA-T-1341: `cloacina-provider-glue` loads as a native provider.
//! Its Data Catalog members and its `schema_changed` trigger run through the
//! loader against the AWS Emulator, with credentials from the SDK's default
//! chain (the emulator's variables).
//!
//! Needs `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! With no emulator, the test passes with a SKIP line; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails.
#![cfg(feature = "constructors-wasm")]

use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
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
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-glue";

// The configs of the members: the same fields, in the same order, as the
// provider declares them.

#[derive(Serialize)]
struct DatabaseConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    database: String,
    description: String,
    location_uri: String,
}

#[derive(Serialize)]
struct CreateTableConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    database: String,
    table: String,
    columns: String,
    partition_keys: String,
    location: String,
    format: String,
    description: String,
}

#[derive(Serialize)]
struct UpdateConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    database: String,
    table: String,
    columns: String,
}

/// `get_table_schema` and `schema_changed`.
#[derive(Serialize)]
struct TableConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    database: String,
    table: String,
}

#[derive(Serialize)]
struct AddPartitionsConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    database: String,
    table: String,
    partitions: String,
}

#[derive(Serialize)]
struct ListPartitionsConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    database: String,
    table: String,
    expression: String,
    max_partitions: u64,
}

fn table_config(db: &str) -> TableConfig {
    TableConfig {
        region: String::new(),
        endpoint: String::new(),
        catalog_id: String::new(),
        database: db.into(),
        table: "orders".into(),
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

async fn run_task<C: Serialize>(
    search_path: &Path,
    member: &str,
    config: &C,
    ctx: Context<Value>,
) -> Result<Context<Value>, String> {
    let task = load_task_constructor(
        search_path,
        PROVIDER,
        member,
        config,
        &ResolvedGrants::default(),
    )
    .unwrap_or_else(|e| panic!("load {member}: {e}"));
    task.execute(ctx).await.map_err(|e| e.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn glue_members_run_through_the_loader_with_credentials_from_the_chain() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }

    let provider = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../providers/cloacina-provider-glue");
    let work = tempfile::TempDir::new().unwrap();
    let archive = work.path().join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new_native(provider);
    opts.output = Some(archive.clone());
    opts.release = false;
    package_constructor_provider(&opts).expect("package the provider");
    let sp = work.path().join("providers");
    unpack_provider_archive(&archive, &sp, &[]).expect("unpack the provider");

    let db = format!("t1341_loader_{}", std::process::id());

    // create_database, twice: the second finds it.
    let dbc = DatabaseConfig {
        region: String::new(),
        endpoint: String::new(),
        catalog_id: String::new(),
        database: db.clone(),
        description: "loader test".into(),
        location_uri: String::new(),
    };
    let out = run_task(&sp, "create_database", &dbc, Context::new())
        .await
        .expect("create_database");
    assert_eq!(out.get("created"), Some(&json!(true)));
    let out = run_task(&sp, "create_database", &dbc, Context::new())
        .await
        .expect("create_database again");
    assert_eq!(out.get("created"), Some(&json!(false)));

    // create_table: columns from the context (`new_columns`).
    let ctc = CreateTableConfig {
        region: String::new(),
        endpoint: String::new(),
        catalog_id: String::new(),
        database: db.clone(),
        table: "orders".into(),
        columns: String::new(),
        partition_keys: r#"[{"name": "dt", "type": "string"}]"#.into(),
        location: "s3://t1341-loader/orders/".into(),
        format: "parquet".into(),
        description: String::new(),
    };
    let mut ctx = Context::new();
    ctx.insert("new_columns", json!([{"name": "id", "type": "bigint"}]))
        .unwrap();
    let out = run_task(&sp, "create_table", &ctc, ctx)
        .await
        .expect("create_table");
    assert_eq!(out.get("created"), Some(&json!(true)));
    assert_eq!(out.get("format"), Some(&json!("parquet")));
    assert_eq!(
        out.get("partition_keys"),
        Some(&json!([{"name": "dt", "type": "string"}]))
    );
    let v0 = out.get("version_id").cloned().expect("version_id");

    // schema_changed: the first poll records the version and skips.
    let trigger = load_trigger_constructor(
        &sp,
        PROVIDER,
        "schema_changed",
        &table_config(&db),
        TriggerBinding::default(),
        &ResolvedGrants::default(),
    )
    .expect("load schema_changed");
    let (result, cursor) = trigger.poll_with_cursor(None).await.expect("poll");
    assert!(matches!(result, TriggerResult::Skip), "first poll: skip");
    let cursor = cursor.expect("the first poll stores a cursor");
    assert_eq!(cursor["version_id"], v0);

    // update_table_schema: the new version in the context.
    let upc = UpdateConfig {
        region: String::new(),
        endpoint: String::new(),
        catalog_id: String::new(),
        database: db.clone(),
        table: "orders".into(),
        columns: r#"[{"name": "id", "type": "bigint"}, {"name": "total", "type": "double"}]"#
            .into(),
    };
    let out = run_task(&sp, "update_table_schema", &upc, Context::new())
        .await
        .expect("update_table_schema");
    assert_eq!(out.get("changed"), Some(&json!(true)));
    assert_eq!(out.get("previous_version_id"), Some(&v0));
    let v1 = out.get("version_id").cloned().expect("version_id");
    assert_ne!(v1, v0);

    // get_table_schema reads it back.
    let out = run_task(&sp, "get_table_schema", &table_config(&db), Context::new())
        .await
        .expect("get_table_schema");
    assert_eq!(out.get("version_id"), Some(&v1));
    assert_eq!(
        out.get("columns"),
        Some(&json!([
            {"name": "id", "type": "bigint"},
            {"name": "total", "type": "double"}
        ]))
    );
    assert_eq!(
        out.get("location"),
        Some(&json!("s3://t1341-loader/orders/"))
    );

    // schema_changed fires on the new version, then skips.
    let (result, cursor) = trigger.poll_with_cursor(Some(cursor)).await.expect("poll");
    match result {
        TriggerResult::Fire(Some(ctx)) => {
            assert_eq!(ctx.get("version_id"), Some(&v1));
            assert_eq!(ctx.get("previous_version_id"), Some(&v0));
        }
        other => panic!("expected a fire, got {other:?}"),
    }
    let cursor = cursor.expect("the fire stores a cursor");
    assert_eq!(cursor["version_id"], v1);
    let (result, _) = trigger.poll_with_cursor(Some(cursor)).await.expect("poll");
    assert!(matches!(result, TriggerResult::Skip), "same version: skip");

    // add_partitions from the context, then list_partitions with a cap.
    let apc = AddPartitionsConfig {
        region: String::new(),
        endpoint: String::new(),
        catalog_id: String::new(),
        database: db.clone(),
        table: "orders".into(),
        partitions: String::new(),
    };
    let mut ctx = Context::new();
    ctx.insert("partition_values", json!([["2026-12-01"], ["2026-12-02"]]))
        .unwrap();
    let out = run_task(&sp, "add_partitions", &apc, ctx)
        .await
        .expect("add_partitions");
    assert_eq!(out.get("added_count"), Some(&json!(2)));
    let lpc = |max| ListPartitionsConfig {
        region: String::new(),
        endpoint: String::new(),
        catalog_id: String::new(),
        database: db.clone(),
        table: "orders".into(),
        expression: String::new(),
        max_partitions: max,
    };
    let out = run_task(&sp, "list_partitions", &lpc(10), Context::new())
        .await
        .expect("list_partitions");
    assert_eq!(out.get("partition_count"), Some(&json!(2)));
    let e = run_task(&sp, "list_partitions", &lpc(1), Context::new())
        .await
        .unwrap_err();
    assert!(e.contains("more than max_partitions (1)"), "{e}");
}
