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
//! CLOACINA-T-1405: the write of `append_rows` (a data file and a commit
//! with no Athena), read back by `list_snapshots`' call and by the scan of
//! the `iceberg` crate; the `append_key`; and the commit conflict. The
//! Athena of the emulator does not read a snapshot of the `iceberg` crate:
//! two tests hold that fact.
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

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use cloacina_provider_iceberg::ops::{self, CatalogConfig};
use cloacina_provider_iceberg::{fixture, spec, write};
use iceberg::spec::{NestedField, PrimitiveType, Type};
use iceberg::table::Table;
use iceberg::{Catalog, Namespace, NamespaceIdent, TableCommit, TableCreation, TableIdent};
use iceberg_catalog_glue::GlueCatalog;
use serde_json::json;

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

/// Runs `sql` in Athena (in `database`, or in none when it is empty) and
/// gives the rows of the first page, with no header row. Each cell is its
/// text (`None` for null). A query that fails gives Athena's reason.
async fn try_athena(sql: &str, database: &str) -> Result<Vec<Vec<Option<String>>>, String> {
    use aws_sdk_athena::types::{QueryExecutionContext, QueryExecutionState, ResultConfiguration};
    let client = aws_sdk_athena::Client::new(&ops::sdk_config("", "").await);
    let id = client
        .start_query_execution()
        .query_string(sql)
        .set_query_execution_context(
            (!database.is_empty())
                .then(|| QueryExecutionContext::builder().database(database).build()),
        )
        .result_configuration(
            ResultConfiguration::builder()
                .output_location(format!("s3://{BUCKET}/athena-results/"))
                .build(),
        )
        .send()
        .await
        .unwrap_or_else(|e| panic!("athena start `{sql}`: {e:?}"))
        .query_execution_id
        .expect("a query id");
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let q = client
            .get_query_execution()
            .query_execution_id(&id)
            .send()
            .await
            .unwrap_or_else(|e| panic!("athena status: {e:?}"));
        let status = q.query_execution.and_then(|x| x.status);
        match status.as_ref().and_then(|s| s.state.clone()) {
            Some(QueryExecutionState::Succeeded) => break,
            Some(QueryExecutionState::Failed | QueryExecutionState::Cancelled) => {
                return Err(status
                    .and_then(|s| s.state_change_reason)
                    .unwrap_or_default());
            }
            _ => {}
        }
        assert!(
            std::time::Instant::now() < deadline,
            "athena `{sql}` did not end"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let out = client
        .get_query_results()
        .query_execution_id(&id)
        .send()
        .await
        .unwrap_or_else(|e| panic!("athena results: {e:?}"));
    Ok(out
        .result_set
        .map(|r| r.rows.unwrap_or_default())
        .unwrap_or_default()
        .into_iter()
        .skip(1)
        .map(|row| {
            row.data
                .unwrap_or_default()
                .into_iter()
                .map(|d| d.var_char_value)
                .collect()
        })
        .collect())
}

async fn athena(sql: &str, database: &str) -> Vec<Vec<Option<String>>> {
    try_athena(sql, database)
        .await
        .unwrap_or_else(|e| panic!("athena `{sql}`: {e}"))
}

/// The rows of the table's current snapshot, read with the scan of the
/// `iceberg` crate (manifest list, manifests, Parquet data files). Each
/// cell is its text (`NULL` for null). Sorted.
async fn scan(catalog: &GlueCatalog, database: &str, table: &str) -> Vec<Vec<String>> {
    use arrow_cast::display::{ArrayFormatter, FormatOptions};
    use futures::TryStreamExt;
    let t = catalog
        .load_table(&ops::ident(database, table).unwrap())
        .await
        .unwrap();
    let batches: Vec<arrow_array::RecordBatch> = t
        .scan()
        .select_all()
        .build()
        .unwrap()
        .to_arrow()
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let options = FormatOptions::default().with_null("NULL");
    let mut rows = Vec::new();
    for b in &batches {
        let columns: Vec<_> = b
            .columns()
            .iter()
            .map(|c| ArrayFormatter::try_new(c.as_ref(), &options).unwrap())
            .collect();
        for r in 0..b.num_rows() {
            rows.push(columns.iter().map(|c| c.value(r).to_string()).collect());
        }
    }
    rows.sort();
    rows
}

fn text(rows: &[Vec<Option<String>>]) -> Vec<Vec<&str>> {
    rows.iter()
        .map(|r| r.iter().map(|c| c.as_deref().unwrap_or("NULL")).collect())
        .collect()
}

#[tokio::test]
async fn append_rows_commits_one_snapshot_that_list_snapshots_reads() {
    let Some((cfg, catalog, db)) = setup("t1405_append").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/orders");
    fixture::create_orders_table(&catalog, &db, "orders", &location)
        .await
        .unwrap();

    // One append: one data file, one snapshot.
    let rows = [json!({"id": 1, "name": "Robin"}), json!({"id": 2})];
    let a = write::append(&catalog, &db, "orders", &rows, None)
        .await
        .unwrap();
    assert!(a.committed);
    assert_eq!(a.row_count, 2);
    assert_eq!(a.data_files.len(), 1, "{:?}", a.data_files);
    assert!(
        a.data_files[0].starts_with(&format!("{location}/data/cloacina-"))
            && a.data_files[0].ends_with(".parquet"),
        "{:?}",
        a.data_files
    );
    let got = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert_eq!(got.snapshots.len(), 1);
    let s = &got.snapshots[0];
    assert_eq!(Some(s.snapshot_id), a.snapshot_id);
    assert_eq!(s.operation, "append");
    assert_eq!(s.summary["added-records"], "2");
    assert_eq!(s.summary["added-data-files"], "1");
    assert_eq!(got.metadata_location, a.metadata_location);
    assert!(!s.summary.contains_key(write::APPEND_KEY_PROPERTY));

    // The data file is on S3.
    let sdk = ops::sdk_config("", "").await;
    let s3 = aws_sdk_s3::Client::new(&sdk);
    let key = a.data_files[0]
        .strip_prefix(&format!("s3://{BUCKET}/"))
        .unwrap();
    s3.head_object()
        .bucket(BUCKET)
        .key(key)
        .send()
        .await
        .unwrap();

    // A reader of the table gets the rows of the snapshot.
    assert_eq!(
        scan(&catalog, &db, "orders").await,
        [["1", "Robin"], ["2", "NULL"]]
    );

    // The Athena of the AWS Emulator (1.0.1031) does not read the manifest
    // list that the `iceberg` crate writes. When this fails, the emulator
    // reads it: compare the rows of the `SELECT` here, and change the note
    // in the provider's CHANGELOG.
    let e = try_athena("SELECT id, name FROM orders ORDER BY id", &db)
        .await
        .expect_err("the emulator's Athena reads the table now");
    assert!(
        e.contains("this emulator's query engine does not read"),
        "{e}"
    );

    // A second append: a second snapshot on the first; a reader gets both.
    let b = write::append(
        &catalog,
        &db,
        "orders",
        &[json!({"id": 3, "name": "Jamie"})],
        None,
    )
    .await
    .unwrap();
    let got = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert_eq!(got.snapshots.len(), 2);
    assert_eq!(got.snapshots[1].parent_snapshot_id, a.snapshot_id);
    assert_eq!(got.current.as_ref().map(|s| s.snapshot_id), b.snapshot_id);
    assert_eq!(got.snapshots[1].summary["total-records"], "3");
    assert_eq!(
        scan(&catalog, &db, "orders").await,
        [["1", "Robin"], ["2", "NULL"], ["3", "Jamie"]]
    );

    // No row: no data file, no snapshot.
    let none = write::append(&catalog, &db, "orders", &[], None)
        .await
        .unwrap();
    assert!(!none.committed && none.data_files.is_empty());
    assert_eq!(none.snapshot_id, b.snapshot_id);
    // Rows that do not match the table: no data file, no snapshot.
    let e = write::append(&catalog, &db, "orders", &[json!({"id": "x"})], None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains(&format!(
            "iceberg append to `{db}`.`orders`: the rows do not match the table"
        )) && e.contains("row 0, column `id`"),
        "{e}"
    );
    let got = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert_eq!(got.snapshots.len(), 2);
}

#[tokio::test]
async fn append_rows_writes_each_supported_type() {
    let Some((_, catalog, db)) = setup("t1405_types").await else {
        return;
    };
    let p = Type::Primitive;
    let fields = vec![
        NestedField::required(1, "id", p(PrimitiveType::Long)),
        NestedField::optional(2, "name", p(PrimitiveType::String)),
        NestedField::optional(3, "ok", p(PrimitiveType::Boolean)),
        NestedField::optional(4, "n", p(PrimitiveType::Int)),
        NestedField::optional(5, "f", p(PrimitiveType::Float)),
        NestedField::optional(6, "d", p(PrimitiveType::Double)),
        NestedField::optional(7, "day", p(PrimitiveType::Date)),
        NestedField::optional(8, "at", p(PrimitiveType::Timestamp)),
    ];
    let location = format!("s3://{BUCKET}/tables/{db}/typed");
    fixture::create_table(&catalog, &db, "typed", &location, fields)
        .await
        .unwrap();
    let rows = [
        json!({
            "id": 1, "name": "Robin", "ok": true, "n": 7, "f": 1.5, "d": 2.25,
            "day": "2026-12-06", "at": "2026-12-06T10:15:00.5"
        }),
        json!({"id": 2}),
    ];
    let a = write::append(&catalog, &db, "typed", &rows, None)
        .await
        .unwrap();
    assert!(a.committed);
    assert_eq!(
        scan(&catalog, &db, "typed").await,
        [
            vec![
                "1",
                "Robin",
                "true",
                "7",
                "1.5",
                "2.25",
                "2026-12-06",
                "2026-12-06T10:15:00.500"
            ],
            vec!["2", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL"],
        ]
    );

    // A table with a column type that the member does not write.
    let fields = vec![
        NestedField::required(1, "id", p(PrimitiveType::Long)),
        NestedField::optional(2, "raw", p(PrimitiveType::Binary)),
    ];
    let location = format!("s3://{BUCKET}/tables/{db}/raw");
    fixture::create_table(&catalog, &db, "raw", &location, fields)
        .await
        .unwrap();
    let e = write::append(&catalog, &db, "raw", &[json!({"id": 1})], None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("column `raw` has the type binary"), "{e}");
}

#[tokio::test]
async fn an_append_key_stops_a_second_append_of_the_same_run() {
    let Some((cfg, catalog, db)) = setup("t1405_key").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/orders");
    fixture::create_orders_table(&catalog, &db, "orders", &location)
        .await
        .unwrap();
    let rows = [json!({"id": 1, "name": "Robin"})];
    let first = write::append(&catalog, &db, "orders", &rows, Some("run-7"))
        .await
        .unwrap();
    assert!(first.committed);
    // The same key again (a second attempt of the task): no commit.
    let again = write::append(&catalog, &db, "orders", &rows, Some("run-7"))
        .await
        .unwrap();
    assert!(!again.committed && again.data_files.is_empty());
    assert_eq!(again.snapshot_id, first.snapshot_id);
    assert_eq!(again.row_count, 1);
    // A different key: a commit.
    let next = write::append(&catalog, &db, "orders", &rows, Some("run-8"))
        .await
        .unwrap();
    assert!(next.committed);
    let got = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert_eq!(got.snapshots.len(), 2);
    assert_eq!(
        got.snapshots[0].summary[write::APPEND_KEY_PROPERTY],
        "run-7"
    );
    assert_eq!(
        got.snapshots[1].summary[write::APPEND_KEY_PROPERTY],
        "run-8"
    );
    // With no key, the same rows are appended again.
    let dup = write::append(&catalog, &db, "orders", &rows, None)
        .await
        .unwrap();
    assert!(dup.committed);
    assert_eq!(scan(&catalog, &db, "orders").await.len(), 3);
}

/// A table like `lake` of the standing AWS workflow (CLOACINA-T-1396):
/// Athena makes it and inserts into it, and `append_rows` appends to it.
#[tokio::test]
async fn append_rows_appends_to_a_table_that_athena_made() {
    let Some((cfg, catalog, db)) = setup("t1405_athena_table").await else {
        return;
    };
    athena(&format!("CREATE DATABASE IF NOT EXISTS {db}"), "").await;
    athena(
        &format!(
            "CREATE TABLE IF NOT EXISTS lake (run string, slot bigint) \
             LOCATION 's3://{BUCKET}/tables/{db}/lake/' \
             TBLPROPERTIES ('table_type' = 'ICEBERG')"
        ),
        &db,
    )
    .await;
    athena("INSERT INTO lake VALUES ('athena-1', 1)", &db).await;
    let read = athena("SELECT run, slot FROM lake", &db).await;
    assert_eq!(text(&read), [["athena-1", "1"]]);

    let a = write::append(
        &catalog,
        &db,
        "lake",
        &[json!({"run": "member-1", "slot": 2})],
        Some("member-1"),
    )
    .await
    .unwrap();
    assert!(a.committed);
    let got = ops::read_snapshots(&cfg, &db, "lake").await.unwrap();
    assert_eq!(got.snapshots.len(), 2);
    assert_eq!(Some(got.snapshots[1].snapshot_id), a.snapshot_id);
    assert_eq!(
        got.snapshots[1].parent_snapshot_id,
        Some(got.snapshots[0].snapshot_id)
    );
    assert_eq!(got.snapshots[1].summary["total-records"], "2");
    assert_eq!(
        got.snapshots[1].summary[write::APPEND_KEY_PROPERTY],
        "member-1"
    );

    // After that commit, the Athena of the AWS Emulator (1.0.1031) can not
    // read the table and can not insert into it: it does not read the
    // manifest list that the `iceberg` crate writes. When one of these
    // fails, the emulator reads it: compare the rows here, and change the
    // note in the provider's CHANGELOG.
    for sql in [
        "SELECT run, slot FROM lake ORDER BY slot",
        "INSERT INTO lake VALUES ('athena-2', 3)",
    ] {
        let e = try_athena(sql, &db)
            .await
            .expect_err("the emulator's Athena uses the table now");
        assert!(
            e.contains("this emulator's query engine does not read"),
            "{sql}: {e}"
        );
    }
    let got = ops::read_snapshots(&cfg, &db, "lake").await.unwrap();
    assert_eq!(got.snapshots.len(), 2);
}

/// A Glue catalog where a different writer wins: before each of the first
/// `races` commits, a second writer appends the row `{"id": 900}` to the
/// same table. So the commit goes to Glue on a table state that is not the
/// newest any more.
#[derive(Debug)]
struct RacingCatalog {
    inner: GlueCatalog,
    other: GlueCatalog,
    races: AtomicUsize,
}

#[async_trait::async_trait]
impl Catalog for RacingCatalog {
    async fn list_namespaces(
        &self,
        parent: Option<&NamespaceIdent>,
    ) -> iceberg::Result<Vec<NamespaceIdent>> {
        self.inner.list_namespaces(parent).await
    }
    async fn create_namespace(
        &self,
        namespace: &NamespaceIdent,
        properties: HashMap<String, String>,
    ) -> iceberg::Result<Namespace> {
        self.inner.create_namespace(namespace, properties).await
    }
    async fn get_namespace(&self, namespace: &NamespaceIdent) -> iceberg::Result<Namespace> {
        self.inner.get_namespace(namespace).await
    }
    async fn namespace_exists(&self, namespace: &NamespaceIdent) -> iceberg::Result<bool> {
        self.inner.namespace_exists(namespace).await
    }
    async fn update_namespace(
        &self,
        namespace: &NamespaceIdent,
        properties: HashMap<String, String>,
    ) -> iceberg::Result<()> {
        self.inner.update_namespace(namespace, properties).await
    }
    async fn drop_namespace(&self, namespace: &NamespaceIdent) -> iceberg::Result<()> {
        self.inner.drop_namespace(namespace).await
    }
    async fn list_tables(&self, namespace: &NamespaceIdent) -> iceberg::Result<Vec<TableIdent>> {
        self.inner.list_tables(namespace).await
    }
    async fn create_table(
        &self,
        namespace: &NamespaceIdent,
        creation: TableCreation,
    ) -> iceberg::Result<Table> {
        self.inner.create_table(namespace, creation).await
    }
    async fn load_table(&self, table: &TableIdent) -> iceberg::Result<Table> {
        self.inner.load_table(table).await
    }
    async fn drop_table(&self, table: &TableIdent) -> iceberg::Result<()> {
        self.inner.drop_table(table).await
    }
    async fn purge_table(&self, table: &TableIdent) -> iceberg::Result<()> {
        self.inner.purge_table(table).await
    }
    async fn table_exists(&self, table: &TableIdent) -> iceberg::Result<bool> {
        self.inner.table_exists(table).await
    }
    async fn rename_table(&self, src: &TableIdent, dest: &TableIdent) -> iceberg::Result<()> {
        self.inner.rename_table(src, dest).await
    }
    async fn register_table(
        &self,
        table: &TableIdent,
        metadata_location: String,
    ) -> iceberg::Result<Table> {
        self.inner.register_table(table, metadata_location).await
    }
    async fn update_table(&self, commit: TableCommit) -> iceberg::Result<Table> {
        let race = self
            .races
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if race {
            let id = commit.identifier().clone();
            let db = id.namespace().to_url_string();
            write::append(&self.other, &db, id.name(), &[json!({"id": 900})], None)
                .await
                .expect("the other writer commits");
        }
        self.inner.update_table(commit).await
    }
}

async fn racing(cfg: &CatalogConfig, races: usize) -> RacingCatalog {
    RacingCatalog {
        inner: ops::new_catalog(cfg).await.unwrap(),
        other: ops::new_catalog(cfg).await.unwrap(),
        races: AtomicUsize::new(races),
    }
}

#[tokio::test]
async fn an_append_that_loses_one_race_commits_after_the_other_writer() {
    let Some((cfg, catalog, db)) = setup("t1405_race_once").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/orders");
    fixture::create_orders_table(&catalog, &db, "orders", &location)
        .await
        .unwrap();
    let racing = racing(&cfg, 1).await;
    let a = write::append(&racing, &db, "orders", &[json!({"id": 1})], Some("mine"))
        .await
        .unwrap();
    assert!(a.committed);
    // Two snapshots: the other writer's, then this run's on top of it.
    let got = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert_eq!(got.snapshots.len(), 2);
    let (other, mine) = (&got.snapshots[0], &got.snapshots[1]);
    assert!(!other.summary.contains_key(write::APPEND_KEY_PROPERTY));
    assert_eq!(mine.summary[write::APPEND_KEY_PROPERTY], "mine");
    assert_eq!(Some(mine.snapshot_id), a.snapshot_id);
    assert_eq!(mine.parent_snapshot_id, Some(other.snapshot_id));
    assert_eq!(mine.summary["total-records"], "2");
    assert_eq!(
        scan(&catalog, &db, "orders").await,
        [["1", "NULL"], ["900", "NULL"]]
    );
}

#[tokio::test]
async fn an_append_that_loses_each_race_fails_with_a_commit_conflict() {
    let Some((cfg, catalog, db)) = setup("t1405_race_always").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/orders");
    fixture::create_orders_table(&catalog, &db, "orders", &location)
        .await
        .unwrap();
    let racing = racing(&cfg, usize::MAX).await;
    let e = write::append(&racing, &db, "orders", &[json!({"id": 1})], Some("mine"))
        .await
        .unwrap_err()
        .to_string();
    eprintln!("conflict error: {e}");
    assert!(
        e.contains(&format!(
            "iceberg append to `{db}`.`orders`: commit conflict"
        )),
        "{e}"
    );
    assert!(e.contains("The table has no snapshot of this run"), "{e}");
    // The message names the data file that stays in S3.
    assert!(e.contains(&format!("{location}/data/cloacina-")), "{e}");

    // The table is whole: it loads, and each snapshot is the other
    // writer's (one for the first try and one for each of the 4 more).
    let got = ops::read_snapshots(&cfg, &db, "orders").await.unwrap();
    assert_eq!(got.snapshots.len(), 5, "{:?}", got.snapshots);
    assert!(
        got.snapshots
            .iter()
            .all(|s| !s.summary.contains_key(write::APPEND_KEY_PROPERTY)),
        "no snapshot of the run that lost: {:?}",
        got.snapshots
    );
    assert_eq!(
        scan(&catalog, &db, "orders").await,
        vec![["900", "NULL"]; 5]
    );

    // The same run again, with no other writer: it commits.
    let a = write::append(&catalog, &db, "orders", &[json!({"id": 1})], Some("mine"))
        .await
        .unwrap();
    assert!(a.committed);
}

/// The lock of a Glue commit: `UpdateTable` with the `VersionId` that the
/// writer read. Glue must refuse a `VersionId` that is not the newest
/// (`ConcurrentModificationException`); the `iceberg` crate makes a commit
/// conflict of it.
#[tokio::test]
async fn glue_refuses_an_update_with_a_version_id_that_is_not_the_newest() {
    let Some((_, catalog, db)) = setup("t1405_version").await else {
        return;
    };
    let location = format!("s3://{BUCKET}/tables/{db}/orders");
    fixture::create_orders_table(&catalog, &db, "orders", &location)
        .await
        .unwrap();
    let glue = aws_sdk_glue::Client::new(&ops::sdk_config("", "").await);
    let get = || async {
        glue.get_table()
            .database_name(&db)
            .name("orders")
            .send()
            .await
            .unwrap()
            .table
            .unwrap()
    };
    let before = get().await;
    write::append(&catalog, &db, "orders", &[json!({"id": 1})], None)
        .await
        .unwrap();
    let now = get().await;
    assert_ne!(before.version_id, now.version_id);
    // The table as it is now, sent with the version id from before.
    let input = aws_sdk_glue::types::TableInput::builder()
        .name("orders")
        .set_parameters(now.parameters.clone())
        .set_storage_descriptor(now.storage_descriptor.clone())
        .set_table_type(now.table_type.clone())
        .build()
        .unwrap();
    let stale = glue
        .update_table()
        .database_name(&db)
        .table_input(input)
        .set_version_id(before.version_id.clone())
        .send()
        .await;
    let e = format!("{:?}", stale.expect_err("Glue took a stale version id"));
    assert!(e.contains("ConcurrentModificationException"), "{e}");
}
