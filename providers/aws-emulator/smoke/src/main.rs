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

//! Smoke test of the AWS Emulator setup (CLOACINA-T-1338).
//!
//! Calls S3, Glue, Athena and STS through the AWS SDK for Rust at
//! `AWS_ENDPOINT_URL`. Prints one line per call. Lines that start with `info`
//! record what the emulator does for the provider tasks; they do not fail the
//! run. Exits 1 when a required call fails. Exits 0 with `SKIP` when the
//! emulator does not answer, or 1 when `CLOACINA_AWS_EMULATOR_REQUIRED` is set.

use std::net::{TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_config::BehaviorVersion;
use aws_sdk_athena::types::{QueryExecutionState, ResultConfiguration};
use aws_sdk_glue::types::{Column, DatabaseInput, PartitionInput, StorageDescriptor, TableInput};
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;

/// The `host:port` of an `https://host:port` endpoint.
fn host_port(endpoint: &str) -> Option<String> {
    let rest = endpoint.split("://").nth(1)?;
    let authority = rest.split('/').next()?;
    if authority.contains(':') {
        Some(authority.to_string())
    } else {
        Some(format!("{authority}:443"))
    }
}

/// Why the smoke test cannot run, or `None` when the emulator answers.
fn skip_reason() -> Option<String> {
    let Ok(endpoint) = std::env::var("AWS_ENDPOINT_URL") else {
        return Some("AWS_ENDPOINT_URL is not set; run `angreal aws-emulator up`".into());
    };
    let Some(addr) = host_port(&endpoint).and_then(|hp| hp.to_socket_addrs().ok()?.next()) else {
        return Some(format!("cannot read host and port of {endpoint}"));
    };
    if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_err() {
        return Some(format!(
            "no emulator answers at {endpoint}; run `angreal aws-emulator up`"
        ));
    }
    match std::env::var("SSL_CERT_FILE") {
        Ok(path) if std::path::Path::new(&path).exists() => None,
        _ => Some("SSL_CERT_FILE does not name the emulator's ca.pem".into()),
    }
}

struct Report {
    failed: Vec<&'static str>,
}

impl Report {
    fn check<T, E: std::error::Error>(
        &mut self,
        name: &'static str,
        result: Result<T, E>,
    ) -> Option<T> {
        match result {
            Ok(value) => {
                println!("ok      {name}");
                Some(value)
            }
            Err(err) => {
                println!(
                    "FAILED  {name}: {}",
                    aws_smithy_types::error::display::DisplayErrorContext(&err)
                );
                self.failed.push(name);
                None
            }
        }
    }

    /// A call whose result is information for the provider tasks, not a
    /// pass condition of the smoke test.
    fn info<T, E: std::error::Error>(&self, name: &str, result: Result<T, E>) -> Option<T> {
        match result {
            Ok(value) => {
                println!("info ok {name}");
                Some(value)
            }
            Err(err) => {
                println!(
                    "info NO {name}: {}",
                    aws_smithy_types::error::display::DisplayErrorContext(&err)
                );
                None
            }
        }
    }
}

/// Sends one request with curl and the emulator's CA, and returns the body.
fn curl(method: &str, url: &str, body: Option<&str>) -> Result<String, std::io::Error> {
    let ca = std::env::var("SSL_CERT_FILE").unwrap_or_default();
    let mut cmd = std::process::Command::new("curl");
    cmd.args(["-fsS", "--cacert", &ca, "-X", method, url]);
    if let Some(body) = body {
        cmd.args(["--data-binary", body]);
    }
    let out = cmd.output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

/// S3 calls the `s3` provider needs (A3): a listing cursor, copy, delete and
/// presigned URLs. Information only.
async fn probe_s3(report: &Report, s3: &aws_sdk_s3::Client, bucket: &str) {
    for key in ["smoke/a.txt", "smoke/b.txt"] {
        report.info(
            &format!("s3 put_object {key}"),
            s3.put_object()
                .bucket(bucket)
                .key(key)
                .body(ByteStream::from_static(b"x"))
                .send()
                .await,
        );
    }
    if let Some(list) = report.info(
        "s3 list_objects_v2 prefix + start_after",
        s3.list_objects_v2()
            .bucket(bucket)
            .prefix("smoke/")
            .start_after("smoke/a.txt")
            .send()
            .await,
    ) {
        let keys: Vec<_> = list.contents().iter().filter_map(|o| o.key()).collect();
        println!("        keys after smoke/a.txt: {keys:?}");
    }
    report.info(
        "s3 copy_object",
        s3.copy_object()
            .bucket(bucket)
            .key("smoke/copy.txt")
            .copy_source(format!("{bucket}/smoke/a.txt"))
            .send()
            .await,
    );
    report.info(
        "s3 delete_object",
        s3.delete_object()
            .bucket(bucket)
            .key("smoke/copy.txt")
            .send()
            .await,
    );
    let Ok(presign) = PresigningConfig::expires_in(Duration::from_secs(300)) else {
        return;
    };
    if let Some(put) = report.info(
        "s3 presign put_object",
        s3.put_object()
            .bucket(bucket)
            .key("smoke/presigned.txt")
            .presigned(presign.clone())
            .await,
    ) {
        report.info(
            "s3 presigned PUT through curl",
            curl("PUT", put.uri(), Some("presigned")),
        );
    }
    if let Some(get) = report.info(
        "s3 presign get_object",
        s3.get_object()
            .bucket(bucket)
            .key("smoke/presigned.txt")
            .presigned(presign)
            .await,
    ) && let Some(body) = report.info(
        "s3 presigned GET through curl",
        curl("GET", get.uri(), None),
    ) {
        println!("        body {body:?}");
    }
}

/// Glue Data Catalog calls the `glue` and `iceberg` providers need (A5, A6):
/// tables, a schema change with table versions, and partitions. Information
/// only.
async fn probe_glue(report: &Report, glue: &aws_sdk_glue::Client, database: &str, bucket: &str) {
    let column = |name: &str, kind: &str| Column::builder().name(name).r#type(kind).build();
    let (Ok(id), Ok(name), Ok(day), Ok(extra)) = (
        column("id", "bigint"),
        column("name", "string"),
        column("day", "string"),
        column("extra", "string"),
    ) else {
        return;
    };
    let location = format!("s3://{bucket}/tables/events/");
    let descriptor = |cols: Vec<Column>| {
        StorageDescriptor::builder()
            .set_columns(Some(cols))
            .location(&location)
            .build()
    };
    let table = |cols: Vec<Column>| {
        TableInput::builder()
            .name("events")
            .table_type("EXTERNAL_TABLE")
            .storage_descriptor(descriptor(cols))
            .partition_keys(day.clone())
            .build()
    };
    if let Ok(input) = table(vec![id.clone(), name.clone()]) {
        report.info(
            "glue create_table",
            glue.create_table()
                .database_name(database)
                .table_input(input)
                .send()
                .await,
        );
    }
    if let Ok(input) = table(vec![id, name, extra]) {
        report.info(
            "glue update_table (add a column)",
            glue.update_table()
                .database_name(database)
                .table_input(input)
                .send()
                .await,
        );
    }
    if let Some(table) = report.info(
        "glue get_table",
        glue.get_table()
            .database_name(database)
            .name("events")
            .send()
            .await,
    ) {
        let version = table.table().and_then(|t| t.version_id()).unwrap_or("none");
        let updated = table.table().and_then(|t| t.update_time()).is_some();
        println!("        version_id {version}, update_time set: {updated}");
    }
    if let Some(versions) = report.info(
        "glue get_table_versions",
        glue.get_table_versions()
            .database_name(database)
            .table_name("events")
            .send()
            .await,
    ) {
        println!("        versions {}", versions.table_versions().len());
    }
    let partition = PartitionInput::builder()
        .values("2026-12-03")
        .storage_descriptor(descriptor(Vec::new()))
        .build();
    report.info(
        "glue batch_create_partition",
        glue.batch_create_partition()
            .database_name(database)
            .table_name("events")
            .partition_input_list(partition)
            .send()
            .await,
    );
    if let Some(parts) = report.info(
        "glue get_partitions",
        glue.get_partitions()
            .database_name(database)
            .table_name("events")
            .send()
            .await,
    ) {
        println!("        partitions {}", parts.partitions().len());
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    if let Some(reason) = skip_reason() {
        // CI sets CLOACINA_AWS_EMULATOR_REQUIRED: there a skip is a failure.
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            println!("FAILED aws-emulator smoke test: {reason}");
            return ExitCode::FAILURE;
        }
        println!("SKIP aws-emulator smoke test: {reason}");
        return ExitCode::SUCCESS;
    }

    let config = aws_config::defaults(BehaviorVersion::latest()).load().await;
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let bucket = format!("cloacina-smoke-{suffix}");
    let mut report = Report { failed: Vec::new() };

    // STS: the emulator acts as one account.
    let sts = aws_sdk_sts::Client::new(&config);
    if let Some(identity) = report.check(
        "sts get_caller_identity",
        sts.get_caller_identity().send().await,
    ) {
        println!("        account {}", identity.account().unwrap_or("?"));
    }

    // S3: create and list a bucket, put and get an object.
    let s3_config = aws_sdk_s3::config::Builder::from(&config)
        .force_path_style(true)
        .build();
    let s3 = aws_sdk_s3::Client::from_conf(s3_config);
    report.check(
        "s3 create_bucket",
        s3.create_bucket().bucket(&bucket).send().await,
    );
    if let Some(list) = report.check("s3 list_buckets", s3.list_buckets().send().await) {
        let found = list.buckets().iter().any(|b| b.name() == Some(&bucket));
        report.check(
            "s3 list_buckets has the new bucket",
            if found {
                Ok(())
            } else {
                Err(std::io::Error::other("bucket not in the list"))
            },
        );
    }
    report.check(
        "s3 put_object",
        s3.put_object()
            .bucket(&bucket)
            .key("smoke/hello.txt")
            .body(ByteStream::from_static(b"hello"))
            .send()
            .await,
    );
    if let Some(object) = report.check(
        "s3 get_object",
        s3.get_object()
            .bucket(&bucket)
            .key("smoke/hello.txt")
            .send()
            .await,
    ) {
        let body = object.body.collect().await.map(|b| b.into_bytes());
        let same = matches!(&body, Ok(bytes) if bytes.as_ref() == b"hello");
        report.check(
            "s3 get_object returns the body",
            if same {
                Ok(())
            } else {
                Err(std::io::Error::other("body differs"))
            },
        );
    }

    // Glue Data Catalog: create and read a database.
    let glue = aws_sdk_glue::Client::new(&config);
    let database = format!("cloacina_smoke_{suffix}");
    let input = DatabaseInput::builder().name(&database).build();
    if let Some(input) = report.check("glue database input", input) {
        report.check(
            "glue create_database",
            glue.create_database().database_input(input).send().await,
        );
    }
    report.check(
        "glue get_database",
        glue.get_database().name(&database).send().await,
    );

    // Athena: start a query, then report the state it reaches.
    let athena = aws_sdk_athena::Client::new(&config);
    let started = report.check(
        "athena start_query_execution",
        athena
            .start_query_execution()
            .query_string("SELECT 1")
            .result_configuration(
                ResultConfiguration::builder()
                    .output_location(format!("s3://{bucket}/athena/"))
                    .build(),
            )
            .send()
            .await,
    );
    if let Some(id) = started.and_then(|s| s.query_execution_id().map(str::to_string)) {
        let mut state = None;
        for _ in 0..20 {
            let got = athena
                .get_query_execution()
                .query_execution_id(&id)
                .send()
                .await;
            state = got.ok().and_then(|g| {
                g.query_execution()
                    .and_then(|q| q.status())
                    .and_then(|s| s.state().cloned())
            });
            if matches!(
                state,
                Some(
                    QueryExecutionState::Succeeded
                        | QueryExecutionState::Failed
                        | QueryExecutionState::Cancelled
                )
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        // The final state is information, not a pass condition: the Athena
        // provider task records what the emulator runs.
        println!("info    athena query state: {state:?}");
        if let Some(rows) = report.info(
            "athena get_query_results",
            athena
                .get_query_results()
                .query_execution_id(&id)
                .send()
                .await,
        ) {
            let count = rows.result_set().map(|r| r.rows().len()).unwrap_or(0);
            println!("        rows {count}");
        }
    }

    probe_s3(&report, &s3, &bucket).await;
    probe_glue(&report, &glue, &database, &bucket).await;

    if report.failed.is_empty() {
        println!("aws-emulator smoke test passed");
        ExitCode::SUCCESS
    } else {
        println!("aws-emulator smoke test failed: {:?}", report.failed);
        ExitCode::FAILURE
    }
}
