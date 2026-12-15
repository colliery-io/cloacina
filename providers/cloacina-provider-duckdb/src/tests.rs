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

//! Tests against temporary DuckDB files. No service is needed.

use super::*;
use cloacina_constructor_contract::{
    PollOutcome, TaskInvocation, TaskObject, TaskOutcome, TriggerInvocation, TriggerObject,
};
use serde_json::json;

/// No S3 setting: the tests on local files.
static NO_S3: s3::S3Place = s3::S3Place {
    region: String::new(),
    endpoint: String::new(),
};

/// A database file of its own for each test. The directory stays for the
/// whole test run.
fn fresh_db(name: &str) -> String {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(|| tempfile::tempdir().unwrap());
    dir.path()
        .join(format!("{name}.duckdb"))
        .display()
        .to_string()
}

async fn run_member(member: Box<dyn TaskObject>, context: Value) -> TaskOutcome {
    let inv = TaskInvocation {
        context_json: context.to_string(),
        log_context: None,
    };
    serde_json::from_str(&member.execute(serde_json::to_string(&inv).unwrap()).await).unwrap()
}

fn context_of(out: &TaskOutcome) -> Value {
    assert!(out.success, "member failed: {:?}", out.error);
    serde_json::from_str(out.context_json.as_deref().unwrap()).unwrap()
}

fn query_member(db: &str, sql: &str, max_rows: u64) -> Box<dyn TaskObject> {
    let cfg = __QueryConfig {
        database: db.into(),
        sql: sql.into(),
        max_rows,
        params_key: "sql_params".into(),
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    Query::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

fn execute_member(db: &str, sql: &str) -> Box<dyn TaskObject> {
    let cfg = __ExecuteConfig {
        database: db.into(),
        sql: sql.into(),
        params_key: "sql_params".into(),
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    Execute::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn execute_then_query_through_the_members() {
    let db = fresh_db("members");
    run_execute(
        &db,
        &NO_S3,
        "CREATE TABLE t (id INTEGER, name VARCHAR)",
        &[],
    )
    .await
    .unwrap();
    let out = run_member(
        execute_member(&db, "INSERT INTO t VALUES (?, ?), (?, ?)"),
        json!({ "sql_params": [1, "robin", 2, "sam"], "keep": true }),
    )
    .await;
    let ctx = context_of(&out);
    assert_eq!(ctx["rows_affected"], 2);
    assert_eq!(ctx["keep"], true);

    let out = run_member(
        query_member(&db, "SELECT id, name FROM t WHERE id >= ? ORDER BY id", 10),
        json!({ "sql_params": [1] }),
    )
    .await;
    let ctx = context_of(&out);
    assert_eq!(ctx["row_count"], 2);
    assert_eq!(
        ctx["rows"],
        json!([{ "id": 1, "name": "robin" }, { "id": 2, "name": "sam" }])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_in_memory_database_is_shared_by_the_members_of_the_process() {
    run_execute(
        IN_MEMORY,
        &NO_S3,
        "CREATE OR REPLACE TABLE mem_t1333 AS SELECT 42 AS n",
        &[],
    )
    .await
    .unwrap();
    let rows = run_query(IN_MEMORY, &NO_S3, "SELECT n FROM mem_t1333", &[], 1)
        .await
        .unwrap();
    assert_eq!(rows[0]["n"], 42);
}

#[tokio::test(flavor = "multi_thread")]
async fn more_rows_than_max_rows_fails_the_task() {
    let db = fresh_db("cap");
    let err = run_query(&db, &NO_S3, "SELECT * FROM range(5)", &[], 4)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("max_rows (4)"), "{err}");
    assert_eq!(
        run_query(&db, &NO_S3, "SELECT * FROM range(4)", &[], 4)
            .await
            .unwrap()
            .len(),
        4
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_name_the_problem() {
    let db = fresh_db("errors");
    let err = run_query(&db, &NO_S3, "SELECT * FROM no_such_table_t1333", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("no_such_table_t1333") && err.contains(&db),
        "{err}"
    );
    let err = run_query(&db, &NO_S3, "SELECT ? + ?", &[json!(1)], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("2 parameters") && err.contains("1 values"),
        "{err}"
    );
    let err = run_query("/no/such/dir/t1333.duckdb", &NO_S3, "SELECT 1", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("/no/such/dir/t1333.duckdb"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn types_map_to_json() {
    let db = fresh_db("types");
    let rows = run_query(&db, &NO_S3,
        "SELECT true AS b, -7::TINYINT AS ti, 70000 AS i, 9007199254740993::BIGINT AS bi, \
         18446744073709551615::UBIGINT AS ub, 170141183460469231731687303715884105727::HUGEINT AS h, \
         1.5::FLOAT AS f, 2.25::DOUBLE AS d, 12345.6789::DECIMAL(10,4) AS n, 'text' AS t, \
         '\\x00\\xFF'::BLOB AS bl, DATE '2026-12-03' AS dt, TIME '04:05:06.5' AS tm, \
         TIMESTAMP '2026-12-03 04:05:06.123456' AS ts, \
         TIMESTAMPTZ '2026-12-03 04:05:06+00' AS tz, [1, 2] AS l, {'k': 'v'} AS s, \
         NULL::INTEGER AS nul",
        &[],
        1,
    )
    .await
    .unwrap();
    let r = &rows[0];
    assert_eq!(r["b"], true);
    assert_eq!(r["ti"], -7);
    assert_eq!(r["i"], 70000);
    assert_eq!(r["bi"], 9007199254740993_i64);
    assert_eq!(r["ub"], json!(u64::MAX));
    assert_eq!(r["h"], "170141183460469231731687303715884105727");
    assert_eq!(r["f"], 1.5);
    assert_eq!(r["d"], 2.25);
    assert_eq!(r["n"], "12345.6789");
    assert_eq!(r["t"], "text");
    assert_eq!(r["bl"], "\\x00ff");
    assert_eq!(r["dt"], "2026-12-03");
    assert_eq!(r["tm"], "04:05:06.500");
    assert_eq!(r["ts"], "2026-12-03T04:05:06.123456");
    assert_eq!(r["tz"], "2026-12-03T04:05:06Z");
    assert_eq!(r["l"], json!([1, 2]));
    assert_eq!(r["s"], json!({ "k": "v" }));
    assert!(r["nul"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unsupported_type_names_the_column_and_the_cast() {
    let db = fresh_db("interval");
    let err = run_query(&db, &NO_S3, "SELECT INTERVAL 1 DAY AS iv", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("column `iv`") && err.contains("CAST("),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn many_members_on_one_file_at_once_all_write() {
    let db = fresh_db("concurrent");
    run_execute(&db, &NO_S3, "CREATE TABLE t (n INTEGER)", &[])
        .await
        .unwrap();
    let mut calls = Vec::new();
    for i in 0..16 {
        let db = db.clone();
        calls.push(tokio::spawn(async move {
            run_execute(&db, &NO_S3, "INSERT INTO t VALUES (?)", &[json!(i)]).await
        }));
    }
    for c in calls {
        c.await.unwrap().unwrap();
    }
    let rows = run_query(
        &db,
        &NO_S3,
        "SELECT count(*) AS c, sum(n) AS s FROM t",
        &[],
        1,
    )
    .await
    .unwrap();
    assert_eq!(rows[0]["c"], 16);
    // The sum is a HUGEINT; one that fits an i64 is a JSON number.
    assert_eq!(rows[0]["s"], 120);
}

#[test]
fn a_long_call_does_not_hold_the_runtime() {
    // One worker thread, as the provider's runtime has by default.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let db = fresh_db("long");
        let ticks = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let t = ticks.clone();
        let ticker = tokio::spawn(async move {
            loop {
                t.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        });
        let started = std::time::Instant::now();
        // A cross join that takes some hundreds of milliseconds.
        run_query(&db, &NO_S3,
            "SELECT count(*) AS c FROM range(4000) a, range(4000) b WHERE (a.range * b.range) % 7 = 3",
            &[],
            1,
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();
        ticker.abort();
        let n = ticks.load(Ordering::Relaxed);
        // The query must take long enough to show anything (755 ms here,
        // debug build), and the ticker must run all that time: one tick per
        // 10 ms, with a wide margin.
        assert!(elapsed.as_millis() >= 200, "the query took only {elapsed:?}");
        assert!(
            u128::from(n) >= elapsed.as_millis() / 40,
            "the runtime ticked {n} times in {elapsed:?}"
        );
    });
}

// ----- query_to_file -----

#[tokio::test(flavor = "multi_thread")]
async fn query_to_file_writes_parquet_and_csv_with_copy() {
    let db = fresh_db("to_file");
    run_execute(
        &db,
        &NO_S3,
        "CREATE TABLE t AS SELECT range AS id, 'row ' || range AS name FROM range(1, 4)",
        &[],
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let parquet = dir.path().join("rows.parquet");
    let cfg = __QueryToFileConfig {
        database: db.clone(),
        sql: "SELECT id, name FROM t WHERE id >= ? ORDER BY id".into(),
        format: "parquet".into(),
        path: parquet.display().to_string(),
        params_key: "sql_params".into(),
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    let m = QueryToFile::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    let ctx = context_of(&run_member(m, json!({ "sql_params": [2] })).await);
    assert_eq!(ctx["row_count"], 2);
    assert_eq!(ctx["file_path"], parquet.display().to_string());
    // DuckDB reads the file back.
    let back = run_query(
        &db,
        &NO_S3,
        &format!(
            "SELECT id, name FROM read_parquet('{}') ORDER BY id",
            parquet.display()
        ),
        &[],
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        back,
        vec![
            json!({ "id": 2, "name": "row 2" })
                .as_object()
                .unwrap()
                .clone(),
            json!({ "id": 3, "name": "row 3" })
                .as_object()
                .unwrap()
                .clone(),
        ]
    );

    let csv = dir.path().join("rows.csv");
    let w = run_query_to_file(
        &db,
        &NO_S3,
        "SELECT id, name FROM t ORDER BY id",
        &[],
        "csv",
        &csv,
    )
    .await
    .unwrap();
    assert_eq!(w.rows, 3);
    assert_eq!(
        std::fs::read_to_string(&csv).unwrap(),
        "id,name\n1,row 1\n2,row 2\n3,row 3\n"
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        2,
        "no temporary file stays"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_copy_leaves_no_file() {
    let db = fresh_db("copy_fail");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fails.parquet");
    let err = run_query_to_file(
        &db,
        &NO_S3,
        "SELECT CAST(CASE WHEN range = 5000 THEN 'x' ELSE range::VARCHAR END AS INTEGER) AS n \
         FROM range(10000)",
        &[],
        "parquet",
        &path,
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(
        err.contains("Conversion Error") || err.contains("convert"),
        "{err}"
    );
    assert!(!path.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let err = run_query_to_file(
        &db,
        &NO_S3,
        "SELECT 1",
        &[],
        "csv",
        Path::new("/no/such/dir/x.csv"),
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("/no/such/dir/x.csv"), "{err}");
    let err = run_query_to_file(&db, &NO_S3, "SELECT 1", &[], "json", &path)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("`json`"), "{err}");
}

// ----- triggers -----

async fn poll(member: &dyn TriggerObject, cursor: Option<Value>) -> PollOutcome {
    let inv = TriggerInvocation {
        context_json: None,
        cursor,
        log_context: None,
    };
    serde_json::from_str(&member.poll(serde_json::to_string(&inv).unwrap()).await).unwrap()
}

fn fire_context(out: &PollOutcome) -> Value {
    assert!(out.error.is_none(), "poll failed: {:?}", out.error);
    assert!(out.fire, "expected a fire");
    serde_json::from_str(out.context_json.as_deref().unwrap()).unwrap()
}

fn new_rows(
    db: &str,
    column: &str,
    filter: &str,
    start: &str,
    max_rows: u64,
) -> Box<dyn TriggerObject> {
    let cfg = __NewRowsConfig {
        database: db.into(),
        table: "t".into(),
        column: column.into(),
        select: "id".into(),
        filter: filter.into(),
        start: start.into(),
        max_rows,
        key: String::new(),
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    NewRows::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

fn ids(ctx: &Value) -> Vec<i64> {
    ctx["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}

async fn insert(db: &str, ids: &[i64]) {
    for id in ids {
        run_execute(db, &NO_S3, "INSERT INTO t (id) VALUES (?)", &[json!(id)])
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_present_fires_on_rows_and_skips_on_none() {
    let db = fresh_db("present");
    run_execute(&db, &NO_S3, "CREATE TABLE t (id BIGINT)", &[])
        .await
        .unwrap();
    let cfg = __RowsPresentConfig {
        database: db.clone(),
        sql: "SELECT id FROM t".into(),
        max_rows: 10,
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    let trigger = RowsPresent::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    assert!(!poll(trigger.as_ref(), None).await.fire);
    insert(&db, &[1, 2]).await;
    assert_eq!(
        fire_context(&poll(trigger.as_ref(), None).await)["row_count"],
        2
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn new_rows_follows_its_cursor() {
    let db = fresh_db("new_rows");
    run_execute(&db, &NO_S3, "CREATE TABLE t (id BIGINT)", &[])
        .await
        .unwrap();
    insert(&db, &[1, 2, 3]).await;

    // Empty start: the first poll stores the largest value and skips.
    let trigger = new_rows(&db, "id", "", "", 2);
    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": 3 })));
    insert(&db, &[4, 5, 6]).await;
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert_eq!(ids(&fire_context(&out)), [4, 5]);
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert_eq!(ids(&fire_context(&out)), [6]);
    assert!(!poll(trigger.as_ref(), out.cursor).await.fire);

    // A start value and a filter.
    let trigger = new_rows(&db, "id", "id % 2 = 0", "1", 100);
    assert_eq!(
        ids(&fire_context(&poll(trigger.as_ref(), None).await)),
        [2, 4, 6]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn new_rows_on_an_empty_table_fires_on_the_first_rows() {
    let db = fresh_db("new_empty");
    run_execute(&db, &NO_S3, "CREATE TABLE t (id BIGINT)", &[])
        .await
        .unwrap();
    let trigger = new_rows(&db, "id", "", "", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": null })));
    // Nothing new: skip, and the cursor stays.
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": null })));

    insert(&db, &[7, 8]).await;
    let out = poll(trigger.as_ref(), out.cursor).await;
    let ctx = fire_context(&out);
    assert_eq!(ids(&ctx), [7, 8]);
    assert_eq!(ctx["row_count"], 2);
    assert!(ctx["rows"][0].get("__cloacina_cursor").is_none());
    assert_eq!(out.cursor, Some(json!({ "last": 8 })));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_poll_keeps_no_new_cursor() {
    let db = fresh_db("new_failed");
    let cfg = __NewRowsConfig {
        database: db,
        table: "no_such_table_t1452".into(),
        column: "id".into(),
        select: "id".into(),
        filter: String::new(),
        start: "0".into(),
        max_rows: 10,
        key: String::new(),
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    let trigger = NewRows::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    let out = poll(trigger.as_ref(), Some(json!({ "last": 9 }))).await;
    assert!(out.error.unwrap().contains("no_such_table_t1452"));
    assert!(!out.fire);
    assert_eq!(out.cursor, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn new_rows_keeps_a_timestamp_cursor() {
    let db = fresh_db("new_ts");
    run_execute(
        &db,
        &NO_S3,
        "CREATE TABLE t (id BIGINT, seen TIMESTAMPTZ)",
        &[],
    )
    .await
    .unwrap();
    run_execute(
        &db,
        &NO_S3,
        "INSERT INTO t VALUES (1, '2025-12-31 00:00:00+00'), (2, '2026-12-03 04:05:06.123456+00')",
        &[],
    )
    .await
    .unwrap();
    let trigger = new_rows(&db, "seen", "", "2026-01-01T00:00:00Z", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert_eq!(ids(&fire_context(&out)), [2]);
    assert_eq!(
        out.cursor,
        Some(json!({ "last": "2026-12-03T04:05:06.123456Z" }))
    );
    assert!(
        !poll(trigger.as_ref(), out.cursor).await.fire,
        "the stored time binds back exactly"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_reads_its_params_key() {
    let db = fresh_db("params_key");
    let cfg = __QueryConfig {
        database: db,
        sql: "SELECT ? + 1 AS n".into(),
        max_rows: 1,
        params_key: "my_params".into(),
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    let out = run_member(
        Query::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap()),
        json!({ "my_params": [41], "sql_params": [0] }),
    )
    .await;
    assert_eq!(context_of(&out)["rows"], json!([{ "n": 42 }]));
}

// ----- new_rows key (CLOACINA-T-1357) -----

fn keyed(db: &str, table: &str, key: &str, start: &str, max_rows: u64) -> Box<dyn TriggerObject> {
    let cfg = __NewRowsConfig {
        database: db.into(),
        table: table.into(),
        column: "batch".into(),
        select: "id".into(),
        filter: String::new(),
        start: start.into(),
        max_rows,
        key: key.into(),
        s3_region: String::new(),
        s3_endpoint: String::new(),
    };
    NewRows::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn new_rows_with_a_key_takes_every_row_of_one_value() {
    let db = fresh_db(&format!("key_{}", line!()));
    run_execute(&db, &NO_S3, "CREATE TABLE t (id BIGINT, batch BIGINT)", &[])
        .await
        .unwrap();
    let t = "t".to_string();
    // Five rows of one batch value: a cut at max_rows falls inside it.
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (1, 1)", &[])
        .await
        .unwrap();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (2, 1)", &[])
        .await
        .unwrap();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (3, 1)", &[])
        .await
        .unwrap();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (4, 1)", &[])
        .await
        .unwrap();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (5, 1)", &[])
        .await
        .unwrap();
    let trigger = keyed(&db, &t, "id", "0", 2);
    let mut cursor = None;
    let mut seen = Vec::new();
    for _ in 0..3 {
        let out = poll(trigger.as_ref(), cursor).await;
        seen.push(ids(&fire_context(&out)));
        cursor = out.cursor;
    }
    assert_eq!(seen, [vec![1, 2], vec![3, 4], vec![5]]);
    assert_eq!(cursor, Some(json!({ "last": 1, "key": 5 })));
    assert!(!poll(trigger.as_ref(), cursor.clone()).await.fire);

    // A later row with the same batch value and a larger key fires.
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (6, 1)", &[])
        .await
        .unwrap();
    let out = poll(trigger.as_ref(), cursor).await;
    assert_eq!(ids(&fire_context(&out)), [6]);

    // Without the key, the same cut loses rows 3 to 5.
    let plain = keyed(&db, &t, "", "0", 2);
    // (Which two rows come first is not defined: the order is on `batch` only.)
    let out = poll(plain.as_ref(), None).await;
    assert_eq!(ids(&fire_context(&out)).len(), 2);
    assert!(!poll(plain.as_ref(), out.cursor).await.fire);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_from_before_the_key_compares_the_column_once() {
    let db = fresh_db(&format!("key_{}", line!()));
    run_execute(&db, &NO_S3, "CREATE TABLE t (id BIGINT, batch BIGINT)", &[])
        .await
        .unwrap();
    let t = "t".to_string();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (1, 1)", &[])
        .await
        .unwrap();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (2, 2)", &[])
        .await
        .unwrap();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (3, 2)", &[])
        .await
        .unwrap();
    let trigger = keyed(&db, &t, "id", "", 100);
    let out = poll(trigger.as_ref(), Some(json!({ "last": 1 }))).await;
    assert_eq!(ids(&fire_context(&out)), [2, 3]);
    assert_eq!(out.cursor, Some(json!({ "last": 2, "key": 3 })));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_poll_with_a_key_stores_the_last_row_and_its_key() {
    let db = fresh_db(&format!("key_{}", line!()));
    run_execute(&db, &NO_S3, "CREATE TABLE t (id BIGINT, batch BIGINT)", &[])
        .await
        .unwrap();
    let t = "t".to_string();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (1, 4)", &[])
        .await
        .unwrap();
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (2, 4)", &[])
        .await
        .unwrap();
    let trigger = keyed(&db, &t, "id", "", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": 4, "key": 2 })));
    run_execute(&db, &NO_S3, "INSERT INTO t VALUES (3, 4)", &[])
        .await
        .unwrap();
    assert_eq!(
        ids(&fire_context(&poll(trigger.as_ref(), out.cursor).await)),
        [3]
    );
}

/// One row of each common type, as CSV. The postgres provider's test checks
/// the same text (CLOACINA-T-1358).
const SAME_CSV: &str = "b,i,f,n,t,bt,d,tm,ts,tz\n\
true,7,2.5,12.50,robin,\\x00ff,2026-12-03,04:05:06.500,2026-12-03T04:05:06.123456,2026-12-03T04:05:06Z\n";

#[tokio::test(flavor = "multi_thread")]
async fn csv_values_have_the_forms_of_the_other_providers() {
    let db = fresh_db("same_csv");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("row.csv");
    run_query_to_file(
        &db,
        &NO_S3,
        "SELECT true AS b, 7 AS i, 2.5::DOUBLE AS f, 12.50::DECIMAL(10,2) AS n, 'robin' AS t, \
         '\\x00\\xFF'::BLOB AS bt, DATE '2026-12-03' AS d, TIME '04:05:06.5' AS tm, \
         TIMESTAMP '2026-12-03 04:05:06.123456' AS ts, TIMESTAMPTZ '2026-12-03 04:05:06+00' AS tz",
        &[],
        "csv",
        &path,
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), SAME_CSV);
}
