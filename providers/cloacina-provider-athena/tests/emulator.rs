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

//! CLOACINA-T-1340: the Athena calls of the members against the AWS
//! Emulator.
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
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use aws_sdk_athena::Client;
use cloacina_provider_athena::ops::{self, Executions, Query};
use cloacina_provider_athena::spec::{self, State};

const WAIT: Duration = Duration::from_secs(60);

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

/// Sends a SigV4-signed S3 request with curl. Gives the body.
fn s3(method: &str, path: &str, body: Option<&str>) -> String {
    let endpoint = std::env::var("AWS_ENDPOINT_URL").unwrap();
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let mut cmd = std::process::Command::new("curl");
    cmd.args(["-sS", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap())
        .args(["--aws-sigv4", "aws:amz:us-east-1:s3", "--user", &user])
        .args(["-X", method]);
    if let Some(b) = body {
        cmd.args(["--data-binary", b]);
    }
    let out = cmd
        .arg(format!("{endpoint}{path}"))
        .output()
        .expect("run curl");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A client and a new bucket with the CSV `orders/a.csv`, or `None` (after
/// a SKIP line) with no emulator.
async fn setup(bucket: &str) -> Option<Client> {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP athena emulator test: {why}");
        return None;
    }
    s3("PUT", &format!("/{bucket}"), None);
    s3(
        "PUT",
        &format!("/{bucket}/data/orders/a.csv"),
        Some("1,alpha\n2,beta\n"),
    );
    // The endpoint comes from AWS_ENDPOINT_URL through the default chain.
    Some(ops::new_client("", "").await)
}

fn query<'a>(sql: &'a str, database: &'a str, out: &'a str) -> Query<'a> {
    Query {
        sql,
        workgroup: "",
        database,
        output_location: out,
    }
}

/// Makes the database `db` and its table `orders` over `data/orders/`.
async fn make_table(client: &Client, bucket: &str, db: &str, out: &str) {
    let create_db = format!("CREATE DATABASE IF NOT EXISTS {db}");
    ops::run(client, &query(&create_db, "", out), WAIT)
        .await
        .unwrap();
    let create_table = format!(
        "CREATE EXTERNAL TABLE IF NOT EXISTS orders (id int, name string) \
         ROW FORMAT DELIMITED FIELDS TERMINATED BY ',' \
         LOCATION 's3://{bucket}/data/orders/'"
    );
    ops::run(client, &query(&create_table, db, out), WAIT)
        .await
        .unwrap();
}

#[tokio::test]
async fn run_query_waits_and_gives_the_s3_path_of_the_result() {
    let bucket = "t1340-run";
    let Some(client) = setup(bucket).await else {
        return;
    };
    let out = format!("s3://{bucket}/athena/");
    make_table(&client, bucket, "t1340_run", &out).await;
    let done = ops::run(
        &client,
        &query(
            "SELECT id, name FROM orders WHERE id > 1",
            "t1340_run",
            &out,
        ),
        WAIT,
    )
    .await
    .unwrap();
    assert_eq!(done.state, "SUCCEEDED");
    assert_eq!(done.result_bucket, bucket);
    assert_eq!(done.result_key, format!("athena/{}.csv", done.id));
    assert_eq!(
        done.result_location,
        format!("s3://{bucket}/athena/{}.csv", done.id)
    );
    assert!(done.data_scanned_bytes >= 0);
    // The result is on S3.
    let csv = s3("GET", &format!("/{bucket}/{}", done.result_key), None);
    assert_eq!(csv, "\"id\",\"name\"\n\"2\",\"beta\"\n");
}

#[tokio::test]
async fn a_failed_query_fails_with_athenas_reason() {
    let bucket = "t1340-fail";
    let Some(client) = setup(bucket).await else {
        return;
    };
    let out = format!("s3://{bucket}/athena/");
    let e = ops::run(
        &client,
        &query("SELECT * FROM no_such_table", "", &out),
        WAIT,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("FAILED: TABLE_NOT_FOUND"), "{e}");
    // A query that Athena refuses at the start fails too.
    let e = ops::run(&client, &query("SELEC 1", "", &out), WAIT)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("MALFORMED_QUERY") || e.contains("mismatched input"),
        "{e}"
    );
}

#[tokio::test]
async fn a_query_past_the_timeout_is_stopped() {
    let bucket = "t1340-timeout";
    let Some(client) = setup(bucket).await else {
        return;
    };
    let out = format!("s3://{bucket}/athena/");
    let id = ops::start(&client, &query("SELECT 1", "", &out))
        .await
        .unwrap();
    // The emulator queues a query for about 500 ms: a zero timeout ends the
    // wait while the query is still queued.
    let e = ops::wait(&client, &id, Duration::ZERO)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("did not end in 0 s"), "{e}");
    assert!(e.contains("it was stopped"), "{e}");
    let snap = client.snapshot(&id).await.unwrap();
    assert_eq!(snap.state, State::Cancelled, "{snap:?}");
}

#[tokio::test]
async fn the_first_page_tells_rows_from_no_rows() {
    let bucket = "t1340-rows";
    let Some(client) = setup(bucket).await else {
        return;
    };
    let out = format!("s3://{bucket}/athena/");
    make_table(&client, bucket, "t1340_rows", &out).await;
    for (sql, want) in [
        ("SELECT id FROM orders WHERE id > 1", true),
        ("SELECT id FROM orders WHERE id > 5", false),
    ] {
        let done = ops::run(&client, &query(sql, "t1340_rows", &out), WAIT)
            .await
            .unwrap();
        let (rows, labels) = ops::first_page(&client, &done.id, spec::TRIGGER_PAGE_ROWS)
            .await
            .unwrap();
        assert!(rows.len() <= 2, "{rows:?}");
        assert_eq!(spec::has_data_row(&rows, &labels), want, "{sql}: {rows:?}");
    }
}
