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

//! CLOACINA-T-1362: the DuckDB members read and write objects in S3, against
//! the AWS Emulator (`angreal aws-emulator up`, then
//! `eval "$(angreal aws-emulator env)"`). With no emulator the tests pass
//! with a SKIP line; with `CLOACINA_AWS_EMULATOR_REQUIRED` set (CI) they fail.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::ByteStream;
use cloacina_provider_duckdb::s3::S3Place;
use cloacina_provider_duckdb::{IN_MEMORY, run_execute, run_query, run_query_to_file};
use serde_json::json;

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

/// A client and a new bucket, or `None` (after a SKIP line) with no emulator.
async fn setup(bucket: &str) -> Option<Client> {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP duckdb s3 test: {why}");
        return None;
    }
    let conf = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .load()
        .await;
    let client = Client::from_conf(
        aws_sdk_s3::config::Builder::from(&conf)
            .force_path_style(true)
            .build(),
    );
    let _ = client.create_bucket().bucket(bucket).send().await;
    Some(client)
}

async fn put(client: &Client, bucket: &str, key: &str, body: Vec<u8>) {
    client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from(body))
        .send()
        .await
        .unwrap();
}

async fn get(client: &Client, bucket: &str, key: &str) -> Vec<u8> {
    client
        .get_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes()
        .to_vec()
}

/// The S3 place of the tests: the endpoint and region come from the
/// environment, as on an agent.
fn place() -> S3Place {
    S3Place::default()
}

/// A Parquet file of `n` rows (`id`, `name`), made by DuckDB on disk.
async fn parquet_bytes(db: &str, from: i64, n: i64) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.parquet");
    run_query_to_file(
        db,
        &S3Place::default(),
        &format!(
            "SELECT range AS id, 'row ' || range AS name FROM range({from}, {})",
            from + n
        ),
        &[],
        "parquet",
        &path,
    )
    .await
    .unwrap();
    std::fs::read(&path).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_reads_parquet_objects_with_a_glob() {
    let bucket = "t1362-read";
    let Some(client) = setup(bucket).await else {
        return;
    };
    put(
        &client,
        bucket,
        "part/a.parquet",
        parquet_bytes(IN_MEMORY, 0, 3).await,
    )
    .await;
    put(
        &client,
        bucket,
        "part/b.parquet",
        parquet_bytes(IN_MEMORY, 3, 2).await,
    )
    .await;

    let rows = run_query(
        IN_MEMORY,
        &place(),
        &format!(
            "SELECT count(*) AS n, max(id) AS top FROM read_parquet('s3://{bucket}/part/*.parquet')"
        ),
        &[],
        1,
    )
    .await
    .unwrap();
    assert_eq!(rows[0]["n"], 5);
    assert_eq!(rows[0]["top"], 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_reads_a_csv_object_with_params() {
    let bucket = "t1362-csv-read";
    let Some(client) = setup(bucket).await else {
        return;
    };
    put(
        &client,
        bucket,
        "in.csv",
        b"id,name\n1,robin\n2,sam\n3,jamie\n".to_vec(),
    )
    .await;
    let rows = run_query(
        IN_MEMORY,
        &place(),
        &format!("SELECT name FROM read_csv('s3://{bucket}/in.csv') WHERE id >= ? ORDER BY id"),
        &[json!(2)],
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::Value::Array(rows.into_iter().map(serde_json::Value::Object).collect()),
        json!([{ "name": "sam" }, { "name": "jamie" }])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn query_to_file_writes_parquet_and_csv_objects() {
    let bucket = "t1362-write";
    let Some(client) = setup(bucket).await else {
        return;
    };
    let sql = "SELECT 1 AS id, 'robin, \"sam\"' AS name, NULL::VARCHAR AS note, \
               TIMESTAMPTZ '2026-12-03 04:05:06+00' AS at";

    let w = run_query_to_file(
        IN_MEMORY,
        &place(),
        sql,
        &[],
        "parquet",
        std::path::Path::new(&format!("s3://{bucket}/out/rows.parquet")),
    )
    .await
    .unwrap();
    assert_eq!(w.rows, 1);
    // DuckDB reads the object back.
    let rows = run_query(
        IN_MEMORY,
        &place(),
        &format!("SELECT id, name FROM read_parquet('s3://{bucket}/out/rows.parquet')"),
        &[],
        1,
    )
    .await
    .unwrap();
    assert_eq!(rows[0]["name"], "robin, \"sam\"");

    let w = run_query_to_file(
        IN_MEMORY,
        &place(),
        sql,
        &[],
        "csv",
        std::path::Path::new(&format!("s3://{bucket}/out/rows.csv")),
    )
    .await
    .unwrap();
    assert_eq!(w.rows, 1);
    // The text forms of the local CSV (CLOACINA-T-1358) reach the object.
    let text = String::from_utf8(get(&client, bucket, "out/rows.csv").await).unwrap();
    assert_eq!(
        text,
        "id,name,note,at\n1,\"robin, \"\"sam\"\"\",,2026-12-03T04:05:06Z\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_object_fails_and_names_it() {
    let bucket = "t1362-missing";
    if setup(bucket).await.is_none() {
        return;
    }
    let err = run_query(
        IN_MEMORY,
        &place(),
        &format!("SELECT * FROM read_parquet('s3://{bucket}/no/such.parquet')"),
        &[],
        1,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        err.contains(bucket) && err.contains("no/such.parquet"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_keeps_one_s3_place() {
    if setup("t1362-place").await.is_none() {
        return;
    }
    let db = ":memory:";
    // The tests above use the environment's place on `:memory:`; another
    // region on the same database is refused before any S3 call.
    run_execute(db, &place(), "SELECT 1", &[]).await.unwrap();
    let other = S3Place {
        region: "eu-north-1".into(),
        endpoint: String::new(),
    };
    let _ = run_query(db, &place(), "SELECT 's3://' AS x", &[], 1).await;
    let err = run_query(db, &other, "SELECT 's3://' AS x", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("another `database`"), "{err}");
}
