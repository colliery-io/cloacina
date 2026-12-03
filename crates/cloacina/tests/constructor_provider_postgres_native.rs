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

//! CLOACINA-T-1328: `cloacina-provider-postgres` loads as a native provider
//! and its `execute`, `query` and `query_to_file` members run through the
//! loader, with their credentials from the environment.
//!
//! The members run on the provider's own async runtime, as on an agent. The
//! test runs more calls at once than the pool has connections, to show that
//! the calls wait for a connection and do not stall that runtime.
//!
//! Needs the `angreal services` Postgres (localhost:15432, or `PG_TEST_HOST`
//! and `PG_TEST_PORT`). With no database there, the test passes with a note.
#![cfg(feature = "constructors-wasm")]

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cloacina::Context;
use cloacina::registry::loader::grants::ResolvedGrants;
use cloacina::registry::loader::load_task_constructor;
use serde::Serialize;

const PROVIDER: &str = "cloacina-provider-postgres";

#[derive(Serialize)]
struct QueryConfig {
    connection: String,
    sql: String,
    max_rows: u64,
    params_key: String,
}

#[derive(Serialize)]
struct QueryToFileConfig {
    connection: String,
    sql: String,
    format: String,
    path: String,
    params_key: String,
}

#[derive(Serialize)]
struct ExecuteConfig {
    connection: String,
    sql: String,
    params_key: String,
}

fn provider_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../providers/cloacina-provider-postgres")
}

fn dylib_ext() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    }
}

/// Builds the provider in its own target dir and stages it as the loader
/// expects: `<root>/<PROVIDER>/{provider.json, <library>}`.
fn build_and_stage(root: &Path) -> PathBuf {
    let dir = provider_dir();
    let status = std::process::Command::new(env!("CARGO"))
        .arg("build")
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .status()
        .expect("spawn cargo build (postgres provider)");
    assert!(status.success(), "postgres provider build failed");
    let out = std::process::Command::new(env!("CARGO"))
        .args(["run", "--quiet", "--bin", "emit_manifest"])
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .output()
        .expect("run emit_manifest");
    assert!(out.status.success(), "emit_manifest failed");

    let component = format!("lib{}.{}", PROVIDER.replace('-', "_"), dylib_ext());
    let pkg_dir = root.join(PROVIDER);
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::copy(
        dir.join("target/debug").join(&component),
        pkg_dir.join(&component),
    )
    .expect("copy the provider library");
    let mut manifest: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    manifest["runtime"] = serde_json::json!("native");
    manifest["component"] = serde_json::json!(component);
    std::fs::write(
        pkg_dir.join("provider.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    root.to_path_buf()
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_members_run_through_the_loader_with_credentials_from_the_environment() {
    let host = std::env::var("PG_TEST_HOST").unwrap_or_else(|_| "localhost".into());
    let port = std::env::var("PG_TEST_PORT").unwrap_or_else(|_| "15432".into());
    if TcpStream::connect_timeout(
        &format!("{host}:{port}")
            .parse()
            .unwrap_or_else(|_| "127.0.0.1:15432".parse().unwrap()),
        Duration::from_secs(2),
    )
    .is_err()
    {
        eprintln!("SKIP: no Postgres at {host}:{port} (start it with `angreal services up`)");
        return;
    }

    // One test function sets the variables, so no other thread reads the
    // environment while it changes.
    // SAFETY: this test binary has no other test that reads the environment.
    unsafe {
        std::env::set_var("POSTGRES_T1328_LOADER_HOST", &host);
        std::env::set_var("POSTGRES_T1328_LOADER_PORT", &port);
        std::env::set_var("POSTGRES_T1328_LOADER_USER", "cloacina");
        std::env::set_var("POSTGRES_T1328_LOADER_PASSWORD", "cloacina");
        std::env::set_var("POSTGRES_T1328_LOADER_DATABASE", "cloacina");
        std::env::set_var("POSTGRES_T1328_LOADER_SSLMODE", "disable");
        std::env::set_var("POSTGRES_T1328_LOADER_POOL_SIZE", "2");
    }

    let work = tempfile::TempDir::new().unwrap();
    let search_path = build_and_stage(work.path());
    let grants = ResolvedGrants::default();
    let execute = |sql: &str| {
        load_task_constructor(
            &search_path,
            PROVIDER,
            "execute",
            &ExecuteConfig {
                connection: "t1328_loader".into(),
                sql: sql.into(),
                params_key: "sql_params".into(),
            },
            &grants,
        )
        .expect("load execute")
    };

    for sql in [
        "DROP TABLE IF EXISTS t1328_loader",
        "CREATE TABLE t1328_loader (id int primary key, name text)",
    ] {
        execute(sql).execute(Context::new()).await.expect(sql);
    }
    let mut ctx = Context::new();
    ctx.insert("sql_params", serde_json::json!([1, "robin", 2, "sam"]))
        .unwrap();
    let out = execute("INSERT INTO t1328_loader VALUES ($1, $2), ($3, $4)")
        .execute(ctx)
        .await
        .expect("insert");
    assert_eq!(out.get("rows_affected"), Some(&serde_json::json!(2)));

    let query = std::sync::Arc::new(
        load_task_constructor(
            &search_path,
            PROVIDER,
            "query",
            &QueryConfig {
                connection: "t1328_loader".into(),
                // pg_sleep holds each connection a little, so the calls queue.
                sql:
                    "SELECT id, name, pg_sleep(0.05)::text AS slept FROM t1328_loader WHERE id = $1"
                        .into(),
                max_rows: 1,
                params_key: "sql_params".into(),
            },
            &grants,
        )
        .expect("load query"),
    );

    // Eight calls at once on a pool of two.
    let mut calls = Vec::new();
    for i in 0..8 {
        let q = query.clone();
        calls.push(tokio::spawn(async move {
            let mut ctx = Context::new();
            ctx.insert("sql_params", serde_json::json!([1 + i % 2]))
                .unwrap();
            q.execute(ctx).await
        }));
    }
    let all = tokio::time::timeout(Duration::from_secs(30), futures::future::join_all(calls))
        .await
        .expect("the calls finish: the provider runtime does not stall");
    for (i, r) in all.into_iter().enumerate() {
        let out = r.unwrap().expect("query");
        let rows = out.get("rows").unwrap();
        let want = if i % 2 == 0 { "robin" } else { "sam" };
        assert_eq!(rows[0]["name"], want, "call {i}");
        assert_eq!(out.get("row_count"), Some(&serde_json::json!(1)));
    }

    // CLOACINA-T-1330: `query_to_file` writes on a blocking thread of the
    // provider's runtime and puts the path in the context.
    let file = work.path().join("rows.csv");
    let to_file = load_task_constructor(
        &search_path,
        PROVIDER,
        "query_to_file",
        &QueryToFileConfig {
            connection: "t1328_loader".into(),
            sql: "SELECT id, name FROM t1328_loader ORDER BY id".into(),
            format: "csv".into(),
            path: file.display().to_string(),
            params_key: "sql_params".into(),
        },
        &grants,
    )
    .expect("load query_to_file");
    let out = to_file
        .execute(Context::new())
        .await
        .expect("query_to_file");
    assert_eq!(out.get("row_count"), Some(&serde_json::json!(2)));
    assert_eq!(
        out.get("file_path"),
        Some(&serde_json::json!(file.display().to_string()))
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "id,name\n1,robin\n2,sam\n"
    );
}
