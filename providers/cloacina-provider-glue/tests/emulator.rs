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

//! CLOACINA-T-1341: the Glue Data Catalog calls of the members against the
//! AWS Emulator.
//!
//! Start the emulator and set its variables first:
//!
//! ```sh
//! angreal aws-emulator up
//! eval "$(angreal aws-emulator env)"
//! cargo test --test emulator
//! ```
//!
//! With no emulator, each test prints SKIP and passes; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails. Each test uses its own
//! database, named after the test and the process id, so runs do not meet.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use aws_sdk_glue::Client;
use cloacina_provider_glue::ops::{self, NewDatabase, NewTable};
use cloacina_provider_glue::spec::{self, Column, Format};

/// Why the tests cannot run, or `None` when the emulator answers.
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
    match std::env::var("SSL_CERT_FILE") {
        Ok(p) if std::path::Path::new(&p).exists() => None,
        _ => Some("SSL_CERT_FILE does not name the emulator's ca.pem".into()),
    }
}

/// A client and a new database `<name>_<pid>`, or `None` (after a SKIP
/// line) with no emulator.
async fn setup(name: &str) -> Option<(Client, String)> {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP glue emulator test: {why}");
        return None;
    }
    // The endpoint comes from AWS_ENDPOINT_URL through the default chain.
    let client = ops::new_client("", "").await;
    let db = format!("{name}_{}", std::process::id());
    let created = ops::create_database(
        &client,
        &NewDatabase {
            name: &db,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(created);
    Some((client, db))
}

fn cols(list: &[(&str, &str)]) -> Vec<Column> {
    list.iter().map(|(n, t)| Column::new(n, t)).collect()
}

async fn orders(client: &Client, db: &str, columns: &[Column]) -> (bool, ops::TableInfo) {
    ops::create_table(
        client,
        &NewTable {
            catalog_id: "",
            database: db,
            name: "orders",
            columns,
            partition_keys: &cols(&[("dt", "string")]),
            location: "s3://t1341/tables/orders/",
            format: Format::Parquet,
            description: "",
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn create_database_succeeds_when_the_same_database_is_there() {
    let Some((client, _)) = setup("t1341_db").await else {
        return;
    };
    let name = format!("t1341_db2_{}", std::process::id());
    let d = NewDatabase {
        catalog_id: "",
        name: &name,
        description: "orders of the shop",
        location_uri: "s3://t1341/warehouse/",
    };
    assert!(ops::create_database(&client, &d).await.unwrap());
    // Again, the same: no error, not created.
    assert!(!ops::create_database(&client, &d).await.unwrap());
    // A trailing slash is the same location.
    let same = NewDatabase {
        location_uri: "s3://t1341/warehouse",
        ..d.clone()
    };
    assert!(!ops::create_database(&client, &same).await.unwrap());
    let other = NewDatabase {
        description: "something else",
        ..d.clone()
    };
    let e = ops::create_database(&client, &other)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("exists with other settings"), "{e}");
    assert!(e.contains("description"), "{e}");
}

#[tokio::test]
async fn create_table_makes_columns_partition_keys_location_and_format() {
    let Some((client, db)) = setup("t1341_table").await else {
        return;
    };
    let columns = vec![
        Column {
            name: "id".into(),
            ty: "bigint".into(),
            comment: "the order".into(),
        },
        Column::new("items", "array<struct<sku:string,qty:int>>"),
    ];
    let (created, t) = orders(&client, &db, &columns).await;
    assert!(created);
    assert_eq!(t.columns, columns);
    assert_eq!(t.partition_keys, cols(&[("dt", "string")]));
    assert_eq!(t.location, "s3://t1341/tables/orders/");
    assert_eq!(t.format, Some(Format::Parquet));
    assert_eq!(t.table_type, "EXTERNAL_TABLE");
    assert!(!t.version_id.is_empty());
    let params = t.raw.parameters().unwrap();
    assert_eq!(
        params.get("classification").map(String::as_str),
        Some("parquet")
    );

    // Again, the same: no error, not created.
    let (created, again) = orders(&client, &db, &columns).await;
    assert!(!created);
    assert_eq!(again.version_id, t.version_id);

    // Other columns: refused, and the table stays.
    let e = ops::create_table(
        &client,
        &NewTable {
            catalog_id: "",
            database: &db,
            name: "orders",
            columns: &cols(&[("id", "string")]),
            partition_keys: &cols(&[("dt", "string")]),
            location: "s3://t1341/tables/orders/",
            format: Format::Csv,
            description: "",
        },
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("exists with other columns, format"), "{e}");

    // A CSV table gets the comma SerDe.
    let (_, csv) = ops::create_table(
        &client,
        &NewTable {
            catalog_id: "",
            database: &db,
            name: "lines",
            columns: &cols(&[("a", "string")]),
            partition_keys: &[],
            location: "s3://t1341/tables/lines/",
            format: Format::Csv,
            description: "lines",
        },
    )
    .await
    .unwrap();
    assert_eq!(csv.format, Some(Format::Csv));
    let serde = csv.raw.storage_descriptor().unwrap().serde_info().unwrap();
    assert_eq!(
        serde
            .parameters()
            .unwrap()
            .get("field.delim")
            .map(String::as_str),
        Some(",")
    );
}

#[tokio::test]
async fn update_table_schema_makes_a_new_version_and_keeps_the_rest() {
    let Some((client, db)) = setup("t1341_update").await else {
        return;
    };
    let (_, t) = orders(&client, &db, &cols(&[("id", "bigint")])).await;
    let wider = cols(&[("id", "bigint"), ("total", "decimal(10,2)")]);
    let up = ops::update_columns(&client, "", &db, "orders", &wider)
        .await
        .unwrap();
    assert!(up.changed);
    assert_eq!(up.before.version_id, t.version_id);
    assert_ne!(up.after.version_id, t.version_id);
    assert_eq!(up.after.columns, wider);
    // The rest stays.
    assert_eq!(up.after.partition_keys, t.partition_keys);
    assert_eq!(up.after.location, t.location);
    assert_eq!(up.after.format, Some(Format::Parquet));
    assert_eq!(
        up.after
            .raw
            .parameters()
            .unwrap()
            .get("classification")
            .map(String::as_str),
        Some("parquet")
    );
    // Glue keeps both versions.
    let versions = client
        .get_table_versions()
        .database_name(&db)
        .table_name("orders")
        .send()
        .await
        .unwrap();
    assert_eq!(versions.table_versions().len(), 2);

    // The same columns again: no new version.
    let same = ops::update_columns(&client, "", &db, "orders", &wider)
        .await
        .unwrap();
    assert!(!same.changed);
    assert_eq!(same.after.version_id, up.after.version_id);

    // A partition key is not a column.
    let e = ops::update_columns(&client, "", &db, "orders", &cols(&[("dt", "string")]))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("both a column and a partition key"), "{e}");

    // A table that is not there: Glue's reason.
    let e = ops::update_columns(&client, "", &db, "nosuch", &wider)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("get_table") && e.contains("EntityNotFound"),
        "{e}"
    );
}

#[tokio::test]
async fn partitions_are_added_once_and_listed_with_a_cap() {
    let Some((client, db)) = setup("t1341_parts").await else {
        return;
    };
    let (_, t) = orders(&client, &db, &cols(&[("id", "bigint")])).await;
    let days: Vec<Vec<String>> = ["2026-12-01", "2026-12-02", "2026-12-03"]
        .iter()
        .map(|d| vec![d.to_string()])
        .collect();
    let added = ops::add_partitions(&client, "", &t, &days).await.unwrap();
    assert_eq!(added.added, days);
    assert!(added.existing.is_empty());
    let again = ops::add_partitions(&client, "", &t, &days[..1])
        .await
        .unwrap();
    assert!(again.added.is_empty());
    assert_eq!(again.existing, days[..1].to_vec());

    let all = ops::list_partitions(&client, "", &db, "orders", "", 10)
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    let first = all.iter().find(|p| p.values == days[0]).unwrap();
    assert_eq!(first.location, "s3://t1341/tables/orders/dt=2026-12-01/");

    let late = ops::list_partitions(&client, "", &db, "orders", "dt > '2026-12-01'", 10)
        .await
        .unwrap();
    let mut got: Vec<_> = late.into_iter().map(|p| p.values).collect();
    got.sort();
    assert_eq!(got, days[1..].to_vec());

    let e = ops::list_partitions(&client, "", &db, "orders", "", 2)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("more than max_partitions (2)"), "{e}");
}

#[tokio::test]
async fn the_trigger_rule_follows_the_table_versions() {
    let Some((client, db)) = setup("t1341_trigger").await else {
        return;
    };
    let (_, t) = orders(&client, &db, &cols(&[("id", "bigint")])).await;
    // First poll: record, no fire.
    let d = spec::decide(None, &t.version_id, &t.schema_hash()).unwrap();
    assert!(!d.fire);
    let cursor = d.cursor.unwrap();

    // A new description: a new version, the same schema.
    let mut input = aws_sdk_glue::types::TableInput::builder()
        .name("orders")
        .description("now with a description")
        .table_type("EXTERNAL_TABLE")
        .set_storage_descriptor(t.raw.storage_descriptor().cloned())
        .set_partition_keys(Some(t.raw.partition_keys().to_vec()))
        .set_parameters(t.raw.parameters().cloned());
    input = input.retention(0);
    client
        .update_table()
        .database_name(&db)
        .table_input(input.build().unwrap())
        .send()
        .await
        .unwrap();
    let t2 = ops::get_table(&client, "", &db, "orders").await.unwrap();
    assert_ne!(t2.version_id, t.version_id);
    let d = spec::decide(Some(&cursor), &t2.version_id, &t2.schema_hash()).unwrap();
    assert!(!d.fire, "a description is not a schema change");
    let cursor = d.cursor.unwrap();

    // Same version again: nothing.
    let d = spec::decide(Some(&cursor), &t2.version_id, &t2.schema_hash()).unwrap();
    assert!(!d.fire && d.cursor.is_none());

    // A new column: fire, and the cursor moves to the new version.
    let up = ops::update_columns(
        &client,
        "",
        &db,
        "orders",
        &cols(&[("id", "bigint"), ("x", "int")]),
    )
    .await
    .unwrap();
    let d = spec::decide(Some(&cursor), &up.after.version_id, &up.after.schema_hash()).unwrap();
    assert!(d.fire);
    assert_eq!(
        d.previous_version_id.as_deref(),
        Some(t2.version_id.as_str())
    );
    assert_eq!(
        d.cursor,
        Some(spec::cursor(&up.after.version_id, &up.after.schema_hash()))
    );
}
