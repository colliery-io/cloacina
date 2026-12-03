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

//! Feature `fixture`: makes an Iceberg table in the Glue catalog and commits
//! snapshots, for the loader test in cloacina and the certify harness. The
//! region, endpoint and credentials come from the default chain.
//!
//! ```sh
//! iceberg_fixture create <database> <table> s3://bucket/path
//! iceberg_fixture append <database> <table> 1=Robin 2=Sam
//! ```
//!
//! `create` drops a table of that name first. Each command prints the
//! table's current snapshot id (`null` for none) as one JSON line.

use cloacina_provider_iceberg::{fixture, ops};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: iceberg_fixture create <db> <table> <s3-location> | append <db> <table> <id>=<name>...";
    if args.len() < 3 {
        eprintln!("{usage}");
        std::process::exit(2);
    }
    let (db, table) = (&args[1], &args[2]);
    let warehouse = if args[0] == "create" {
        args.get(3).cloned().unwrap_or_default()
    } else {
        String::new()
    };
    let cfg = ops::CatalogConfig {
        warehouse,
        ..Default::default()
    };
    let catalog = ops::new_catalog(&cfg).await.unwrap_or_else(|e| {
        eprintln!("catalog: {e}");
        std::process::exit(1)
    });
    let result = match args[0].as_str() {
        "create" => {
            let location = &cfg.warehouse;
            match fixture::ensure_bucket(location).await {
                Ok(()) => fixture::create_orders_table(&catalog, db, table, location).await,
                Err(e) => Err(e),
            }
        }
        "append" => {
            let rows: Vec<(i64, String)> = args[3..]
                .iter()
                .filter_map(|a| a.split_once('='))
                .filter_map(|(i, n)| Some((i.parse().ok()?, n.to_string())))
                .collect();
            let rows: Vec<(i64, &str)> = rows.iter().map(|(i, n)| (*i, n.as_str())).collect();
            fixture::append_rows(&catalog, db, table, &rows).await
        }
        _ => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };
    match result {
        Ok(t) => println!(
            "{}",
            serde_json::json!({ "snapshot_id": t.metadata().current_snapshot_id() })
        ),
        Err(e) => {
            eprintln!("{}: {e}", args[0]);
            std::process::exit(1);
        }
    }
}
