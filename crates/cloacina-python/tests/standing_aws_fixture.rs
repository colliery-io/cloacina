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

//! CLOACINA-T-1396 — the AWS fixture of the behaviour suite's standing
//! workload (`examples/fixtures/standing-aws-py`).
//!
//! The package loader imports the package. Its `cloaca.constructor` nodes
//! load from the s3, glue, athena and iceberg providers, each packaged as a
//! native provider. The test checks that each node is registered. Then it
//! runs the nodes in order against the AWS Emulator, three times: the second
//! run finds the database and the tables of the first, and the third run
//! comes after a drop of the Iceberg table.
//!
//! CI runs the test a second time through the relay of the standing
//! deployment (`.angreal/test/bdd/suite/aws_emulator.py`), over plain HTTP.
//!
//! Needs `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! With no emulator, the test passes with a SKIP line; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails.

use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina_python::loader::import_and_register_python_workflow_named;
use serde_json::{Value, json};

/// The tenant the fixture reads from its environment, unless
/// `STANDING_AWS_FIXTURE_TENANT` names one. The emulator keeps what a run
/// made, so a second run of the test on one emulator needs its own tenant.
fn tenant() -> String {
    std::env::var("STANDING_AWS_FIXTURE_TENANT").unwrap_or_else(|_| "t1396".to_string())
}

/// The nodes of the workflow, in the order they run.
const NODES: [&str; 19] = [
    "prepare",
    "s3_put",
    "s3_list",
    "glue_db",
    "glue_table",
    "lake_table",
    "keep",
    "athena_query",
    "s3_get",
    "lake_before",
    "mark",
    "lake_append",
    "lake_after",
    "collect",
    "lake_trim",
    "scratch_list",
    "sweep",
    "s3_delete",
    "done",
];

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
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

/// Makes the bucket with a SigV4-signed curl call, as the emulator's pod of
/// the standing deployment does for each tenant.
fn make_bucket(bucket: &str) {
    let endpoint = std::env::var("AWS_ENDPOINT_URL").unwrap();
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let _ = std::process::Command::new("curl")
        .args(["-sS", "--cacert"])
        .arg(std::env::var("SSL_CERT_FILE").unwrap_or_default())
        .args(["--aws-sigv4", "aws:amz:us-east-1:s3", "--user", &user])
        .args(["-X", "PUT", &format!("{endpoint}/{bucket}")])
        .output()
        .expect("run curl");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(python_import)]
async fn the_standing_aws_fixture_loads_and_runs_on_the_emulator() {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }
    let tenant = tenant();
    let bucket = format!("standing-{tenant}");
    // Python copies the environment into `os.environ` when it starts, so set
    // the variable first.
    // SAFETY: no other thread of this test reads it; the test runs alone
    // (serial).
    unsafe {
        std::env::set_var("CLOACINA_VAR_STANDING_TENANT", &tenant);
    }
    pyo3::Python::initialize();

    // Package and stage the four providers. A release build, as the certify
    // harness of each provider makes: the debug library of the iceberg
    // provider is over the size limit of a provider archive on Linux.
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    for name in ["s3", "glue", "athena", "iceberg"] {
        let provider = workspace_root().join(format!("providers/cloacina-provider-{name}"));
        let archive = work.path().join(format!("{name}.cloacina"));
        let mut opts = ProviderPackageOptions::new_native(provider);
        opts.output = Some(archive.clone());
        opts.release = true;
        package_constructor_provider(&opts)
            .unwrap_or_else(|e| panic!("package the {name} provider: {e}"));
        unpack_provider_archive(&archive, &providers, &[])
            .unwrap_or_else(|e| panic!("unpack the {name} provider: {e}"));
    }
    set_provider_search_path(&providers);

    let runtime = Arc::new(cloacina::Runtime::empty());
    let package = workspace_root().join("examples/fixtures/standing-aws-py");
    let namespaces = import_and_register_python_workflow_named(
        &package.join("workflow"),
        &package.join("vendor"),
        "standing_aws.tasks",
        "standing-aws-py",
        "standing_aws",
        "public",
        runtime.clone(),
    )
    .expect("import the Python package");

    let find = |id: &str| {
        let ns = namespaces
            .iter()
            .find(|n| n.task_id == id)
            .unwrap_or_else(|| panic!("{id} not registered; have {namespaces:?}"));
        runtime.get_task(ns).expect("the task")
    };
    for id in NODES {
        find(id);
    }
    assert_eq!(namespaces.len(), NODES.len(), "{namespaces:?}");

    make_bucket(&bucket);

    let mut results = Vec::new();
    for pass in 0..3 {
        if pass == 2 {
            // What `collect` asks of `lake_trim` when the table is full.
            let mut ctx = cloacina::Context::new();
            ctx.insert("query_text", json!("DROP TABLE IF EXISTS lake"))
                .expect("set the statement");
            find("lake_trim")
                .execute(ctx)
                .await
                .unwrap_or_else(|e| panic!("lake_trim (drop): {e}"));
        }
        let mut ctx = cloacina::Context::new();
        for id in NODES {
            ctx = find(id)
                .execute(ctx)
                .await
                .unwrap_or_else(|e| panic!("{id}: {e}"));
        }
        let result = ctx
            .get("standing_aws_result")
            .cloned()
            .expect("the result of the run");
        eprintln!("standing_aws_result: {result}");
        let run = result["run"].as_str().expect("the run id").to_string();
        assert!(run.starts_with(&format!("aw.{tenant}.m")), "{run}");
        let slot = run.rsplit(".m").next().unwrap().to_string();
        // s3: one key of the run.
        assert_eq!(result["s3_keys"], json!([format!("{run}.csv")]));
        // glue: the table over the folder of the object.
        assert_eq!(result["glue_table"], json!("marks"));
        assert_eq!(
            result["glue_location"],
            json!(format!("s3://{bucket}/scratch/marks/"))
        );
        assert_eq!(result["glue_format"], json!("csv"));
        assert_eq!(result["glue_columns"], json!(["run", "slot"]));
        // athena, read by s3: the row of the run, and no other row.
        assert_eq!(result["athena_state"], json!("SUCCEEDED"));
        assert_eq!(result["athena_rows"], json!([[run, slot]]));
        // iceberg: the insert committed one snapshot with one record.
        let before = result["lake_before"].as_i64().expect("lake_before");
        let after = result["lake_after"].as_i64().expect("lake_after");
        assert_eq!(after, before + 1, "{result}");
        assert_eq!(result["lake_operation"], json!("append"));
        assert_eq!(result["lake_added_records"], json!("1"));
        // s3: the data object, the result and its metadata file, at least.
        assert!(result["deleted"].as_i64().unwrap_or(0) >= 3, "{result}");
        results.push(result);
    }
    // The second run found the Iceberg table of the first. The third run
    // came after a drop of the table: it made the table again.
    assert_eq!(results[0]["lake_before"], Value::from(0));
    assert_eq!(results[1]["lake_before"], Value::from(1));
    assert_eq!(results[2]["lake_before"], Value::from(0));
}
