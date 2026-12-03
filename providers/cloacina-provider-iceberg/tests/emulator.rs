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

//! CLOACINA-T-1342: an Iceberg table in the Glue catalog of the AWS
//! Emulator, with Parquet data files on its S3, read by the members' calls.
//!
//! Start the emulator and set its variables first:
//!
//! ```sh
//! angreal aws-emulator up
//! eval "$(angreal aws-emulator env)"
//! cargo test --features fixture --test emulator
//! ```
//!
//! With no emulator, each test prints SKIP and passes; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails. Each test uses its own
//! database, named after the test and the process id.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use cloacina_provider_iceberg::ops::{self, CatalogConfig};
use cloacina_provider_iceberg::{fixture, spec};
use iceberg_catalog_glue::GlueCatalog;

const BUCKET: &str = "t1342-lake";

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

/// The bucket, a catalog, and the database `<name>_<pid>`, or `None`
/// (after a SKIP line) with no emulator.
async fn setup(name: &str) -> Option<(CatalogConfig, GlueCatalog, String)> {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP iceberg emulator test: {why}");
        return None;
    }
    // The endpoint comes from AWS_ENDPOINT_URL through the default chain.
    let sdk = ops::sdk_config("", "").await;
    let s3 = aws_sdk_s3::Client::new(&sdk);
    if let Err(e) = s3.create_bucket().bucket(BUCKET).send().await {
        let text = format!("{e:?}");
        assert!(
            text.contains("BucketAlreadyOwnedByYou") || text.contains("BucketAlreadyExists"),
            "create bucket: {text}"
        );
    }
    let cfg = CatalogConfig {
        warehouse: format!("s3://{BUCKET}/warehouse"),
        ..Default::default()
    };
    let catalog = ops::new_catalog(&cfg).await.unwrap();
    Some((cfg, catalog, format!("{name}_{}", std::process::id())))
}

#[tokio::test]
async fn snapshots_of_a_glue_iceberg_table_are_listed_in_commit_order() {
    let Some((cfg, catalog, db)) = setup("t1342_list").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/orders");
    let t = fixture::create_orders_table(&catalog, &db, "orders", &location)
        .await
        .unwrap();
    assert_eq!(t.metadata().snapshots().len(), 0);

    // No snapshot yet: an empty list, no current snapshot.
    let empty = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert!(empty.snapshots.is_empty() && empty.current.is_none());
    assert!(
        empty.metadata_location.starts_with(&location),
        "{}",
        empty.metadata_location
    );

    fixture::append_rows(&catalog, &db, "orders", &[(1, "Robin"), (2, "Sam")])
        .await
        .unwrap();
    fixture::append_rows(&catalog, &db, "orders", &[(3, "Jamie")])
        .await
        .unwrap();

    let got = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert_eq!(got.snapshots.len(), 2);
    let (a, b) = (&got.snapshots[0], &got.snapshots[1]);
    assert_eq!((a.sequence_number, b.sequence_number), (1, 2));
    assert_eq!(b.parent_snapshot_id, Some(a.snapshot_id));
    assert_eq!(a.operation, "append");
    assert_eq!(a.summary["added-records"], "2");
    assert_eq!(b.summary["added-records"], "1");
    assert_eq!(b.summary["total-records"], "3");
    assert_eq!(b.summary["added-data-files"], "1");
    assert!(b.timestamp.ends_with('Z'), "{}", b.timestamp);
    assert_eq!(got.current.as_ref(), Some(b));
    eprintln!(
        "snapshots: {}",
        serde_json::to_string(&got.snapshots).unwrap()
    );

    // The data files are on the emulator's S3.
    let sdk = ops::sdk_config("", "").await;
    let s3 = aws_sdk_s3::Client::new(&sdk);
    let objects = s3
        .list_objects_v2()
        .bucket(BUCKET)
        .prefix(format!("tables/{db}/orders/data/"))
        .send()
        .await
        .unwrap();
    let parquet: Vec<_> = objects
        .contents()
        .iter()
        .filter_map(|o| o.key())
        .filter(|k| k.ends_with(".parquet"))
        .collect();
    assert_eq!(parquet.len(), 2, "{parquet:?}");

    // The cap: two snapshots over a cap of one fail.
    let e = spec::check_cap(got.snapshots.len(), 1, &format!("{db}.orders"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("has 2 snapshots"), "{e}");
}

#[tokio::test]
async fn the_trigger_rule_follows_the_commits_of_the_table() {
    let Some((cfg, catalog, db)) = setup("t1342_trigger").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/events");
    fixture::create_orders_table(&catalog, &db, "events", &location)
        .await
        .unwrap();
    fixture::append_rows(&catalog, &db, "events", &[(1, "Robin")])
        .await
        .unwrap();

    // First poll: store the current snapshot, no fire.
    let t = ops::read_snapshots(&cfg, &db, "events").await.unwrap();
    let first = spec::decide(None, &t.snapshots, t.current.as_ref()).unwrap();
    assert!(!first.fire);
    let cursor = first.cursor.unwrap();
    assert_eq!(
        cursor["snapshot_id"],
        t.current.as_ref().unwrap().snapshot_id
    );

    // Same table: no fire, no write.
    let same = spec::decide(Some(&cursor), &t.snapshots, t.current.as_ref()).unwrap();
    assert!(!same.fire && same.cursor.is_none());

    // Two commits: one fire, both new snapshots listed.
    fixture::append_rows(&catalog, &db, "events", &[(2, "Sam")])
        .await
        .unwrap();
    fixture::append_rows(&catalog, &db, "events", &[(3, "Jamie")])
        .await
        .unwrap();
    let t2 = ops::read_snapshots(&cfg, &db, "events").await.unwrap();
    let d = spec::decide(Some(&cursor), &t2.snapshots, t2.current.as_ref()).unwrap();
    assert!(d.fire);
    assert_eq!(d.new_snapshots.len(), 2);
    assert_eq!(
        d.previous_snapshot_id,
        Some(t.current.as_ref().unwrap().snapshot_id)
    );
    let moved = d.cursor.unwrap();
    assert_eq!(
        moved["snapshot_id"],
        t2.current.as_ref().unwrap().snapshot_id
    );
    assert_eq!(moved["sequence_number"], 3);
    let again = spec::decide(Some(&moved), &t2.snapshots, t2.current.as_ref()).unwrap();
    assert!(!again.fire);
}

#[tokio::test]
async fn a_missing_table_names_the_database_and_table() {
    let Some((cfg, catalog, db)) = setup("t1342_missing").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/present");
    fixture::create_orders_table(&catalog, &db, "present", &location)
        .await
        .unwrap();
    let e = ops::read_snapshots(&cfg, &db, "absent")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains(&format!("`{db}`.`absent` is not in the Glue catalog")),
        "{e}"
    );
    let e = ops::read_snapshots(&cfg, "no_such_db_t1342", "orders")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("`no_such_db_t1342`.`orders` is not in the Glue catalog"),
        "{e}"
    );
}
