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

//! CLOACINA-T-1342: `cloacina-provider-iceberg` loads as a native provider.
//! `list_snapshots` and the `new_snapshot` trigger run through the loader
//! against an Iceberg table in the AWS Emulator's Glue catalog, with
//! credentials from the SDK's default chain (the emulator's variables).
//!
//! The table and its snapshots are made by the provider's `iceberg_fixture`
//! binary (feature `fixture`), run with cargo.
//!
//! Needs `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! With no emulator, the test passes with a SKIP line; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails.
#![cfg(feature = "constructors-wasm")]

use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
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

const PROVIDER: &str = "cloacina-provider-iceberg";

// The configs of the members: the same fields, in the same order, as the
// provider declares them.

#[derive(Serialize)]
struct ListConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    warehouse: String,
    database: String,
    table: String,
    max_snapshots: u64,
}

#[derive(Serialize)]
struct TriggerConfig {
    region: String,
    endpoint: String,
    catalog_id: String,
    warehouse: String,
    database: String,
    table: String,
}

fn list_config(db: &str, table: &str, max: u64) -> ListConfig {
    ListConfig {
        region: String::new(),
        endpoint: String::new(),
        catalog_id: String::new(),
        warehouse: String::new(),
        database: db.into(),
        table: table.into(),
        max_snapshots: max,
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

fn provider_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../providers/cloacina-provider-iceberg")
}

/// Runs the provider's `iceberg_fixture` binary; gives the current
/// snapshot id it prints.
fn fixture(args: &[&str]) -> Value {
    let out = std::process::Command::new(env!("CARGO"))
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
        .expect("run iceberg_fixture");
    assert!(
        out.status.success(),
        "iceberg_fixture {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(line.trim()).expect("fixture output");
    v["snapshot_id"].clone()
}

async fn run_task(search_path: &Path, config: &ListConfig) -> Result<Context<Value>, String> {
    let task = load_task_constructor(
        search_path,
        PROVIDER,
        "list_snapshots",
        config,
        &ResolvedGrants::default(),
    )
    .unwrap_or_else(|e| panic!("load list_snapshots: {e}"));
    task.execute(Context::new())
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn iceberg_members_run_through_the_loader_with_credentials_from_the_chain() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }

    let work = tempfile::TempDir::new().unwrap();
    let archive = work.path().join("provider.cloacina");
    let mut opts = ProviderPackageOptions::new_native(provider_dir());
    opts.output = Some(archive.clone());
    opts.release = false;
    package_constructor_provider(&opts).expect("package the provider");
    let sp = work.path().join("providers");
    unpack_provider_archive(&archive, &sp, &[]).expect("unpack the provider");

    let db = format!("t1342_loader_{}", std::process::id());
    let created = fixture(&["create", &db, "orders", "s3://t1342-loader/orders"]);
    assert_eq!(created, Value::Null, "a new table has no snapshot");

    // list_snapshots on the new table: none.
    let out = run_task(&sp, &list_config(&db, "orders", 10))
        .await
        .expect("list_snapshots");
    assert_eq!(out.get("snapshot_count"), Some(&json!(0)));
    assert_eq!(out.get("current_snapshot_id"), Some(&Value::Null));

    // new_snapshot: the first poll stores "no snapshot" and skips.
    let trigger = load_trigger_constructor(
        &sp,
        PROVIDER,
        "new_snapshot",
        &TriggerConfig {
            region: String::new(),
            endpoint: String::new(),
            catalog_id: String::new(),
            warehouse: String::new(),
            database: db.clone(),
            table: "orders".into(),
        },
        TriggerBinding::default(),
        &ResolvedGrants::default(),
    )
    .expect("load new_snapshot");
    let (result, cursor) = trigger.poll_with_cursor(None).await.expect("poll");
    assert!(matches!(result, TriggerResult::Skip), "first poll: skip");
    let cursor = cursor.expect("the first poll stores a cursor");
    assert_eq!(cursor["snapshot_id"], Value::Null);

    // Two commits.
    let s1 = fixture(&["append", &db, "orders", "1=Robin", "2=Sam"]);
    let s2 = fixture(&["append", &db, "orders", "3=Jamie"]);

    // new_snapshot fires once, for both, then skips.
    let (result, cursor) = trigger.poll_with_cursor(Some(cursor)).await.expect("poll");
    match result {
        TriggerResult::Fire(Some(ctx)) => {
            assert_eq!(ctx.get("snapshot_id"), Some(&s2));
            assert_eq!(ctx.get("previous_snapshot_id"), Some(&Value::Null));
            assert_eq!(ctx.get("new_snapshot_ids"), Some(&json!([s1, s2])));
            assert_eq!(ctx.get("operation"), Some(&json!("append")));
            assert_eq!(ctx.get("sequence_number"), Some(&json!(2)));
            assert_eq!(ctx.get("summary").unwrap()["total-records"], json!("3"));
        }
        other => panic!("expected a fire, got {other:?}"),
    }
    let cursor = cursor.expect("the fire stores a cursor");
    assert_eq!(cursor["snapshot_id"], s2);
    let (result, _) = trigger
        .poll_with_cursor(Some(cursor.clone()))
        .await
        .expect("poll");
    assert!(matches!(result, TriggerResult::Skip), "same snapshot: skip");

    // list_snapshots: both, in commit order; over the cap it fails.
    let out = run_task(&sp, &list_config(&db, "orders", 10))
        .await
        .expect("list_snapshots");
    assert_eq!(out.get("snapshot_count"), Some(&json!(2)));
    assert_eq!(out.get("current_snapshot_id"), Some(&s2));
    let snaps = out.get("snapshots").unwrap().as_array().unwrap().clone();
    assert_eq!(snaps[0]["snapshot_id"], s1);
    assert_eq!(snaps[1]["snapshot_id"], s2);
    assert_eq!(snaps[1]["parent_snapshot_id"], s1);
    assert_eq!(snaps[0]["summary"]["added-records"], json!("2"));
    let e = run_task(&sp, &list_config(&db, "orders", 1))
        .await
        .unwrap_err();
    assert!(
        e.contains("has 2 snapshots, more than `max_snapshots` (1)"),
        "{e}"
    );

    // A missing table names the database and the table.
    let e = run_task(&sp, &list_config(&db, "absent", 10))
        .await
        .unwrap_err();
    assert!(
        e.contains(&format!("`{db}`.`absent` is not in the Glue catalog")),
        "{e}"
    );
}
