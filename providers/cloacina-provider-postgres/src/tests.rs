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

//! Tests against a live Postgres: the `angreal services` database
//! (localhost:15432, user `cloacina`) unless `PG_TEST_HOST` and `PG_TEST_PORT`
//! say otherwise. CI starts the same database as a service.

use super::*;
use cloacina_constructor_contract::{TaskInvocation, TaskObject, TaskOutcome};
use serde_json::json;

/// One runtime for every database test. The pools live for the process and
/// their connections run on the runtime that made them, as in the agent,
/// where the provider has one runtime.
pub fn rt() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    })
}

macro_rules! db_test {
    ($name:ident, $body:block) => {
        #[test]
        fn $name() {
            rt().block_on(async $body)
        }
    };
}

/// The connection name the tests use; its variables point at the test database.
pub const CONN: &str = "provider_test";

pub fn setup() {
    let host = std::env::var("PG_TEST_HOST").unwrap_or_else(|_| "localhost".into());
    let port = std::env::var("PG_TEST_PORT").unwrap_or_else(|_| "15432".into());
    conn::test_env::set("POSTGRES_PROVIDER_TEST_HOST", &host);
    conn::test_env::set("POSTGRES_PROVIDER_TEST_PORT", &port);
    conn::test_env::set("POSTGRES_PROVIDER_TEST_USER", "cloacina");
    conn::test_env::set("POSTGRES_PROVIDER_TEST_PASSWORD", "cloacina");
    conn::test_env::set("POSTGRES_PROVIDER_TEST_DATABASE", "cloacina");
    conn::test_env::set("POSTGRES_PROVIDER_TEST_SSLMODE", "disable");
}

/// A table name of its own for each test, so tests can run at the same time.
pub async fn fresh_table(name: &str, columns: &str) -> String {
    setup();
    let table = format!("t1328_{name}");
    run_execute(CONN, &format!("DROP TABLE IF EXISTS {table}"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("CREATE TABLE {table} ({columns})"), &[])
        .await
        .unwrap();
    table
}

/// Runs a member through its `TaskObject`, as the host does.
async fn run_member(member: Box<dyn TaskObject>, context: serde_json::Value) -> TaskOutcome {
    let inv = TaskInvocation {
        context_json: context.to_string(),
        log_context: None,
    };
    let out = member.execute(serde_json::to_string(&inv).unwrap()).await;
    serde_json::from_str(&out).unwrap()
}

fn query_member(sql: &str, max_rows: u64) -> Box<dyn TaskObject> {
    let cfg = __QueryConfig {
        connection: CONN.into(),
        sql: sql.into(),
        max_rows,
        params_key: "sql_params".into(),
    };
    Query::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

fn execute_member(sql: &str) -> Box<dyn TaskObject> {
    let cfg = __ExecuteConfig {
        connection: CONN.into(),
        sql: sql.into(),
        params_key: "sql_params".into(),
    };
    Execute::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

fn context_of(out: &TaskOutcome) -> serde_json::Value {
    assert!(out.success, "member failed: {:?}", out.error);
    serde_json::from_str(out.context_json.as_deref().unwrap()).unwrap()
}

db_test!(execute_then_query_through_the_members, {
    let t = fresh_table("members", "id int primary key, name text").await;

    let out = run_member(
        execute_member(&format!("INSERT INTO {t} VALUES ($1, $2), ($3, $4)")),
        json!({ "sql_params": [1, "robin", 2, "sam"], "keep": true }),
    )
    .await;
    let ctx = context_of(&out);
    assert_eq!(ctx["rows_affected"], 2);
    assert_eq!(ctx["keep"], true, "the member keeps the incoming context");

    let out = run_member(
        query_member(
            &format!("SELECT id, name FROM {t} WHERE id >= $1 ORDER BY id"),
            10,
        ),
        json!({ "sql_params": [1] }),
    )
    .await;
    let ctx = context_of(&out);
    assert_eq!(ctx["row_count"], 2);
    assert_eq!(
        ctx["rows"],
        json!([{ "id": 1, "name": "robin" }, { "id": 2, "name": "sam" }])
    );
});

db_test!(a_query_without_params_needs_no_sql_params, {
    setup();
    let out = run_member(query_member("SELECT 1 AS one", 1), json!({})).await;
    assert_eq!(context_of(&out)["rows"], json!([{ "one": 1 }]));
});

db_test!(more_rows_than_max_rows_fails_the_task, {
    setup();
    let out = run_member(
        query_member("SELECT generate_series(1, 5) AS n", 4),
        json!({}),
    )
    .await;
    assert!(!out.success);
    let err = out.error.unwrap();
    assert!(err.contains("max_rows (4)"), "{err}");

    let out = run_member(
        query_member("SELECT generate_series(1, 4) AS n", 4),
        json!({}),
    )
    .await;
    assert_eq!(context_of(&out)["row_count"], 4);
});

db_test!(a_sql_error_names_the_problem_and_not_the_password, {
    setup();
    let out = run_member(
        query_member("SELECT * FROM no_such_table_t1328", 10),
        json!({}),
    )
    .await;
    assert!(!out.success);
    let err = out.error.unwrap();
    assert!(err.contains("no_such_table_t1328"), "{err}");
    assert!(err.contains("provider_test"), "{err}");
    assert!(!err.contains("cloacina\""), "{err}");
});

db_test!(a_missing_variable_fails_the_task_by_name, {
    let cfg = __QueryConfig {
        connection: "t1328_unset".into(),
        sql: "SELECT 1".into(),
        max_rows: 1,
        params_key: "sql_params".into(),
    };
    let m = Query::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    let out = run_member(m, json!({})).await;
    assert!(out.error.unwrap().contains("POSTGRES_T1328_UNSET_HOST"));
});

db_test!(a_wrong_password_fails_with_the_server_message, {
    conn::test_env::set("POSTGRES_T1328_BADPW_HOST", "localhost");
    conn::test_env::set(
        "POSTGRES_T1328_BADPW_PORT",
        &std::env::var("PG_TEST_PORT").unwrap_or_else(|_| "15432".into()),
    );
    conn::test_env::set("POSTGRES_T1328_BADPW_USER", "cloacina");
    conn::test_env::set("POSTGRES_T1328_BADPW_PASSWORD", "wrong-secret-t1328");
    conn::test_env::set("POSTGRES_T1328_BADPW_DATABASE", "cloacina");
    conn::test_env::set("POSTGRES_T1328_BADPW_SSLMODE", "disable");
    let err = run_query("t1328_badpw", "SELECT 1", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("password"), "{err}");
    assert!(!err.contains("wrong-secret-t1328"), "{err}");
});

db_test!(calls_reuse_one_pool, {
    setup();
    let a = conn::pool(CONN).unwrap();
    run_query(CONN, "SELECT 1", &[], 1).await.unwrap();
    let b = conn::pool(CONN).unwrap();
    // A deadpool `Pool` is a handle: two handles of one pool share its status.
    assert_eq!(a.status().max_size, b.status().max_size);
    let before = a.status().size;
    for _ in 0..10 {
        run_query(CONN, "SELECT 1", &[], 1).await.unwrap();
    }
    assert!(b.status().size <= conn::DEFAULT_POOL_SIZE);
    assert!(a.status().size >= before.min(1));
});

db_test!(types_map_both_ways, {
    let t = fresh_table(
        "types",
        "b bool, i2 int2, i4 int4, i8 int8, f4 float4, f8 float8, n numeric, \
         t text, v varchar(10), j jsonb, u uuid, d date, tm time, ts timestamp, \
         tz timestamptz, by bytea",
    )
    .await;
    let row = json!([
        true, 7, 70000, 9007199254740993_i64, 1.5, 2.25, "12345.6789",
        "text", "var", { "k": [1, 2] }, "6f1c1a8e-4c84-4b16-9a40-1b2b3c4d5e6f",
        "2026-12-03", "04:05:06.5", "2026-12-03T04:05:06.123456",
        "2026-12-03T04:05:06Z", "\\x00ff10"
    ]);
    let placeholders: Vec<String> = (1..=16).map(|i| format!("${i}")).collect();
    run_execute(
        CONN,
        &format!("INSERT INTO {t} VALUES ({})", placeholders.join(", ")),
        row.as_array().unwrap(),
    )
    .await
    .unwrap();
    // A row of NULLs, one per type.
    run_execute(
        CONN,
        &format!("INSERT INTO {t} VALUES ({})", placeholders.join(", ")),
        &vec![serde_json::Value::Null; 16],
    )
    .await
    .unwrap();

    let rows = run_query(
        CONN,
        &format!("SELECT * FROM {t} ORDER BY b NULLS LAST"),
        &[],
        2,
    )
    .await
    .unwrap();
    let r = &rows[0];
    assert_eq!(r["b"], true);
    assert_eq!(r["i2"], 7);
    assert_eq!(r["i4"], 70000);
    assert_eq!(r["i8"], 9007199254740993_i64);
    assert_eq!(r["f4"], 1.5);
    assert_eq!(r["f8"], 2.25);
    assert_eq!(r["n"], "12345.6789");
    assert_eq!(r["t"], "text");
    assert_eq!(r["v"], "var");
    assert_eq!(r["j"], json!({ "k": [1, 2] }));
    assert_eq!(r["u"], "6f1c1a8e-4c84-4b16-9a40-1b2b3c4d5e6f");
    assert_eq!(r["d"], "2026-12-03");
    assert_eq!(r["tm"], "04:05:06.500");
    assert_eq!(r["ts"], "2026-12-03T04:05:06.123456");
    assert_eq!(r["tz"], "2026-12-03T04:05:06Z");
    assert_eq!(r["by"], "\\x00ff10");
    assert!(rows[1].values().all(|v| v.is_null()));
});

db_test!(numeric_values_keep_every_digit, {
    setup();
    for v in [
        "0",
        "-1",
        "0.0001",
        "10000",
        "123456789012345678901234567890.123456789",
        "-0.50",
        "NaN",
    ] {
        let rows = run_query(CONN, "SELECT $1::numeric AS n", &[json!(v)], 1)
            .await
            .unwrap();
        assert_eq!(rows[0]["n"], v, "numeric {v}");
    }
    // A JSON number binds to numeric too.
    let rows = run_query(CONN, "SELECT $1::numeric AS n", &[json!(2.5)], 1)
        .await
        .unwrap();
    assert_eq!(rows[0]["n"], "2.5");
});

db_test!(an_unsupported_type_names_the_column_and_the_cast, {
    setup();
    let err = run_query(CONN, "SELECT ARRAY[1,2] AS arr", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("column `arr`") && err.contains("::text"),
        "{err}"
    );
});

db_test!(a_param_of_the_wrong_kind_names_its_position, {
    setup();
    let err = run_query(
        CONN,
        "SELECT $1::int4 + $2::int4 AS s",
        &[json!(1), json!("x")],
        1,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("parameter $2") && err.contains("int4"),
        "{err}"
    );

    let err = run_query(CONN, "SELECT $1::int4 AS s", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("1 parameters") && err.contains("0 values"),
        "{err}"
    );
});

// ----- query_to_file (CLOACINA-T-1330) -----

fn read_parquet(path: &std::path::Path) -> Vec<arrow_array::RecordBatch> {
    let file = std::fs::File::open(path).unwrap();
    parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap()
        .map(|b| b.unwrap())
        .collect()
}

fn to_file_member(sql: &str, format: &str, path: &str) -> Box<dyn TaskObject> {
    let cfg = __QueryToFileConfig {
        connection: CONN.into(),
        sql: sql.into(),
        format: format.into(),
        path: path.into(),
        params_key: "sql_params".into(),
    };
    QueryToFile::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

db_test!(query_to_file_writes_parquet_that_matches_the_rows, {
    use arrow_array::Array;
    use arrow_array::cast::AsArray;
    use arrow_array::types::{Int64Type, TimestampMicrosecondType};
    let t = fresh_table(
        "to_parquet",
        "id int8 primary key, name text, amount numeric, doc jsonb, at timestamptz",
    )
    .await;
    run_execute(
        CONN,
        &format!(
            "INSERT INTO {t} VALUES \
             (1, 'robin', 12.50, '{{\"a\": 1}}', '2026-12-03T04:05:06Z'), \
             (2, NULL, NULL, NULL, NULL)"
        ),
        &[],
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.parquet");
    let out = run_member(
        to_file_member(
            &format!("SELECT id, name, amount, doc, at FROM {t} WHERE id >= $1 ORDER BY id"),
            "parquet",
            path.to_str().unwrap(),
        ),
        json!({ "sql_params": [1] }),
    )
    .await;
    let ctx = context_of(&out);
    assert_eq!(ctx["row_count"], 2);
    assert_eq!(ctx["file_path"], path.to_str().unwrap());
    assert!(
        ctx.get("rows").is_none(),
        "the rows stay out of the context"
    );

    let batches = read_parquet(&path);
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    assert_eq!(
        b.column(0).as_primitive::<Int64Type>().values().to_vec(),
        [1, 2]
    );
    assert_eq!(b.column(1).as_string::<i32>().value(0), "robin");
    assert!(b.column(1).is_null(1));
    assert_eq!(b.column(2).as_string::<i32>().value(0), "12.50");
    assert_eq!(b.column(3).as_string::<i32>().value(0), r#"{"a":1}"#);
    assert_eq!(
        b.column(4)
            .as_primitive::<TimestampMicrosecondType>()
            .value(0),
        chrono::DateTime::parse_from_rfc3339("2026-12-03T04:05:06Z")
            .unwrap()
            .timestamp_micros()
    );
});

db_test!(query_to_file_writes_csv_with_a_header, {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv");
    let w = file::run_query_to_file(
        CONN,
        "SELECT n, 'row ' || n AS label FROM generate_series(1, 3) n",
        &[],
        "csv",
        &path,
    )
    .await
    .unwrap();
    assert_eq!(w.rows, 3);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "n,label\n1,row 1\n2,row 2\n3,row 3\n"
    );
});

db_test!(output_path_in_the_context_replaces_the_configured_path, {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let configured = dir.path().join("configured.csv");
    let per_run = dir.path().join("run-42.csv");
    let out = run_member(
        to_file_member("SELECT 1 AS one", "csv", configured.to_str().unwrap()),
        json!({ "output_path": per_run.to_str().unwrap() }),
    )
    .await;
    assert_eq!(context_of(&out)["file_path"], per_run.to_str().unwrap());
    assert!(per_run.exists());
    assert!(!configured.exists());
});

db_test!(a_result_larger_than_a_batch_writes_every_row, {
    use arrow_array::cast::AsArray;
    use arrow_array::types::Int64Type;
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.parquet");
    let n = 20_000;
    let w = file::run_query_to_file(
        CONN,
        "SELECT n::int8 FROM generate_series(1, $1) n",
        &[json!(n)],
        "parquet",
        &path,
    )
    .await
    .unwrap();
    assert_eq!(w.rows, n as u64);
    let values: Vec<i64> = read_parquet(&path)
        .iter()
        .flat_map(|b| b.column(0).as_primitive::<Int64Type>().values().to_vec())
        .collect();
    assert_eq!(values, (1..=n as i64).collect::<Vec<_>>());
});

db_test!(a_query_that_fails_part_way_leaves_no_file, {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fails.parquet");
    // Division by zero at row 5000, after rows went to the writer.
    let err = file::run_query_to_file(
        CONN,
        "SELECT 1 / (n - 5000) AS x FROM generate_series(1, 10000) n",
        &[],
        "parquet",
        &path,
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("division by zero"), "{err}");
    // The writer thread removes its temporary file when it sees the closed
    // channel; give it a moment.
    for _ in 0..50 {
        if std::fs::read_dir(dir.path()).unwrap().count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no temporary file stays"
    );
});

db_test!(a_path_that_cannot_be_written_is_named, {
    setup();
    let err = file::run_query_to_file(
        CONN,
        "SELECT 1 AS one",
        &[],
        "csv",
        std::path::Path::new("/no/such/dir/t1330.csv"),
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("/no/such/dir/t1330.csv"), "{err}");
});

db_test!(a_column_with_no_file_type_fails_before_a_file_is_made, {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("arr.csv");
    let err = file::run_query_to_file(CONN, "SELECT ARRAY[1] AS arr", &[], "csv", &path)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("column `arr`") && err.contains("::text"),
        "{err}"
    );
    assert!(!path.exists());

    let err = file::run_query_to_file(CONN, "SELECT 1", &[], "json", &path)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("`json`"), "{err}");
});

// ----- triggers (CLOACINA-T-1331) -----

use cloacina_constructor_contract::{PollOutcome, TriggerInvocation, TriggerObject};

async fn poll(member: &dyn TriggerObject, cursor: Option<serde_json::Value>) -> PollOutcome {
    let inv = TriggerInvocation {
        context_json: None,
        cursor,
        log_context: None,
    };
    let out = member.poll(serde_json::to_string(&inv).unwrap()).await;
    serde_json::from_str(&out).unwrap()
}

fn fire_context(out: &PollOutcome) -> serde_json::Value {
    assert!(out.error.is_none(), "poll failed: {:?}", out.error);
    assert!(out.fire, "expected a fire");
    serde_json::from_str(out.context_json.as_deref().unwrap()).unwrap()
}

fn rows_present(sql: &str, max_rows: u64) -> Box<dyn TriggerObject> {
    let cfg = __RowsPresentConfig {
        connection: CONN.into(),
        sql: sql.into(),
        max_rows,
    };
    RowsPresent::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

fn new_rows(table: &str, filter: &str, start: &str, max_rows: u64) -> Box<dyn TriggerObject> {
    let cfg = __NewRowsConfig {
        connection: CONN.into(),
        table: table.into(),
        column: "id".into(),
        select: "id, name".into(),
        filter: filter.into(),
        start: start.into(),
        max_rows,
        key: String::new(),
    };
    NewRows::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

async fn insert(t: &str, ids: &[i64]) {
    for id in ids {
        run_execute(
            CONN,
            &format!("INSERT INTO {t} VALUES ($1, $2)"),
            &[json!(id), json!(format!("row {id}"))],
        )
        .await
        .unwrap();
    }
}

fn ids(ctx: &serde_json::Value) -> Vec<i64> {
    ctx["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}

db_test!(rows_present_fires_on_rows_and_skips_on_none, {
    let t = fresh_table("present", "id int8 primary key, name text").await;
    let trigger = rows_present(&format!("SELECT id FROM {t}"), 10);
    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire && out.error.is_none(), "{out:?}");

    insert(&t, &[1, 2]).await;
    let ctx = fire_context(&poll(trigger.as_ref(), None).await);
    assert_eq!(ctx["row_count"], 2);
    // No memory: the same rows fire again.
    assert!(poll(trigger.as_ref(), None).await.fire);

    let small = rows_present(&format!("SELECT id FROM {t}"), 1);
    let out = poll(small.as_ref(), None).await;
    assert!(out.error.unwrap().contains("max_rows (1)"));
});

db_test!(new_rows_with_no_start_skips_the_rows_there_now, {
    let t = fresh_table("new_now", "id int8 primary key, name text").await;
    insert(&t, &[1, 2, 3]).await;
    let trigger = new_rows(&t, "", "", 100);

    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire, "the first poll only stores the largest value");
    assert_eq!(out.cursor, Some(json!({ "last": 3 })));

    // Nothing new: skip, and the cursor stays.
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": 3 })));

    insert(&t, &[4, 5]).await;
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert_eq!(ids(&fire_context(&out)), [4, 5]);
    assert_eq!(out.cursor, Some(json!({ "last": 5 })));
    let ctx = fire_context(&out);
    assert!(ctx["rows"][0].get("__cloacina_cursor").is_none());
});

db_test!(new_rows_on_an_empty_table_fires_on_the_first_rows, {
    let t = fresh_table("new_empty", "id int8 primary key, name text").await;
    let trigger = new_rows(&t, "", "", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": null })));

    insert(&t, &[7]).await;
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert_eq!(ids(&fire_context(&out)), [7]);
    assert_eq!(out.cursor, Some(json!({ "last": 7 })));
});

db_test!(new_rows_starts_above_the_start_value, {
    let t = fresh_table("new_start", "id int8 primary key, name text").await;
    insert(&t, &[1, 2, 3]).await;
    let trigger = new_rows(&t, "", "1", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert_eq!(ids(&fire_context(&out)), [2, 3]);
});

db_test!(new_rows_takes_max_rows_per_fire_and_the_rest_next, {
    let t = fresh_table("new_batches", "id int8 primary key, name text").await;
    insert(&t, &[1, 2, 3, 4, 5]).await;
    let trigger = new_rows(&t, "", "0", 2);
    let mut cursor = None;
    let mut seen = Vec::new();
    for _ in 0..3 {
        let out = poll(trigger.as_ref(), cursor).await;
        seen.push(ids(&fire_context(&out)));
        cursor = out.cursor;
    }
    assert_eq!(seen, [vec![1, 2], vec![3, 4], vec![5]]);
    assert!(!poll(trigger.as_ref(), cursor).await.fire);
});

db_test!(new_rows_applies_the_filter, {
    let t = fresh_table("new_filter", "id int8 primary key, name text").await;
    insert(&t, &[1, 2, 3, 4]).await;
    let trigger = new_rows(&t, "id % 2 = 0", "0", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert_eq!(ids(&fire_context(&out)), [2, 4]);
});

db_test!(new_rows_keeps_a_timestamp_cursor, {
    let t = fresh_table("new_ts", "at timestamptz primary key, name text").await;
    let cfg = __NewRowsConfig {
        connection: CONN.into(),
        table: t.clone(),
        column: "at".into(),
        select: "name".into(),
        filter: String::new(),
        start: "2026-01-01T00:00:00Z".into(),
        max_rows: 100,
        key: String::new(),
    };
    let trigger = NewRows::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    run_execute(
        CONN,
        &format!(
            "INSERT INTO {t} VALUES ('2025-12-31T00:00:00Z', 'old'), \
             ('2026-12-03T04:05:06.123456Z', 'new')"
        ),
        &[],
    )
    .await
    .unwrap();
    let out = poll(trigger.as_ref(), None).await;
    assert_eq!(fire_context(&out)["rows"], json!([{ "name": "new" }]));
    assert_eq!(
        out.cursor,
        Some(json!({ "last": "2026-12-03T04:05:06.123456Z" }))
    );
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert!(!out.fire, "the stored timestamp binds back exactly");
});

db_test!(a_failed_poll_keeps_no_new_cursor, {
    setup();
    let trigger = new_rows("no_such_table_t1331", "", "0", 10);
    let out = poll(trigger.as_ref(), Some(json!({ "last": 9 }))).await;
    assert!(out.error.unwrap().contains("no_such_table_t1331"));
    assert!(!out.fire);
    assert_eq!(
        out.cursor, None,
        "a failed poll returns no cursor; the host keeps the old one"
    );
});

// ----- params_key (CLOACINA-T-1356) -----

db_test!(two_members_read_their_own_params_keys, {
    let t = fresh_table("params_key", "id int8 primary key, name text").await;
    let insert = __ExecuteConfig {
        connection: CONN.into(),
        sql: format!("INSERT INTO {t} VALUES ($1, $2)"),
        params_key: "insert_params".into(),
    };
    let read = __QueryConfig {
        connection: CONN.into(),
        sql: format!("SELECT name FROM {t} WHERE id = $1"),
        max_rows: 1,
        params_key: "read_params".into(),
    };
    // One context holds both keys; no task between the members.
    let ctx = json!({ "insert_params": [7, "robin"], "read_params": [7] });
    let out = run_member(
        Execute::__constructor_make(&fidius_core::wire::serialize(&insert).unwrap()),
        ctx,
    )
    .await;
    let ctx = context_of(&out);
    assert_eq!(ctx["rows_affected"], 1);
    let out = run_member(
        Query::__constructor_make(&fidius_core::wire::serialize(&read).unwrap()),
        ctx,
    )
    .await;
    assert_eq!(context_of(&out)["rows"], json!([{ "name": "robin" }]));
});

db_test!(a_params_value_that_is_not_an_array_names_the_key, {
    setup();
    let cfg = __QueryConfig {
        connection: CONN.into(),
        sql: "SELECT $1::int4 AS n".into(),
        max_rows: 1,
        params_key: "my_params".into(),
    };
    let out = run_member(
        Query::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap()),
        json!({ "my_params": { "n": 1 } }),
    )
    .await;
    let err = out.error.unwrap();
    assert!(
        err.contains("`my_params`") && err.contains("JSON array"),
        "{err}"
    );
});

// ----- new_rows key (CLOACINA-T-1357) -----

fn keyed(table: &str, key: &str, start: &str, max_rows: u64) -> Box<dyn TriggerObject> {
    let cfg = __NewRowsConfig {
        connection: CONN.into(),
        table: table.into(),
        column: "batch".into(),
        select: "id".into(),
        filter: String::new(),
        start: start.into(),
        max_rows,
        key: key.into(),
    };
    NewRows::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap())
}

db_test!(new_rows_with_a_key_takes_every_row_of_one_value, {
    let t = fresh_table(
        &format!("key_{}", line!()),
        "id int8 primary key, batch int8",
    )
    .await;
    // Five rows of one batch value: a cut at max_rows falls inside it.
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (1, 1)"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (2, 1)"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (3, 1)"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (4, 1)"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (5, 1)"), &[])
        .await
        .unwrap();
    let trigger = keyed(&t, "id", "0", 2);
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
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (6, 1)"), &[])
        .await
        .unwrap();
    let out = poll(trigger.as_ref(), cursor).await;
    assert_eq!(ids(&fire_context(&out)), [6]);

    // Without the key, the same cut loses rows 3 to 5.
    let plain = keyed(&t, "", "0", 2);
    // (Which two rows come first is not defined: the order is on `batch` only.)
    let out = poll(plain.as_ref(), None).await;
    assert_eq!(ids(&fire_context(&out)).len(), 2);
    assert!(!poll(plain.as_ref(), out.cursor).await.fire);
});

db_test!(a_cursor_from_before_the_key_compares_the_column_once, {
    let t = fresh_table(
        &format!("key_{}", line!()),
        "id int8 primary key, batch int8",
    )
    .await;
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (1, 1)"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (2, 2)"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (3, 2)"), &[])
        .await
        .unwrap();
    let trigger = keyed(&t, "id", "", 100);
    let out = poll(trigger.as_ref(), Some(json!({ "last": 1 }))).await;
    assert_eq!(ids(&fire_context(&out)), [2, 3]);
    assert_eq!(out.cursor, Some(json!({ "last": 2, "key": 3 })));
});

db_test!(the_first_poll_with_a_key_stores_the_last_row_and_its_key, {
    let t = fresh_table(
        &format!("key_{}", line!()),
        "id int8 primary key, batch int8",
    )
    .await;
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (1, 4)"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (2, 4)"), &[])
        .await
        .unwrap();
    let trigger = keyed(&t, "id", "", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": 4, "key": 2 })));
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (3, 4)"), &[])
        .await
        .unwrap();
    assert_eq!(
        ids(&fire_context(&poll(trigger.as_ref(), out.cursor).await)),
        [3]
    );
});

/// One row of each common type, as CSV. The duckdb provider's test checks
/// the same text (CLOACINA-T-1358).
const SAME_CSV: &str = "b,i,f,n,t,bt,d,tm,ts,tz\n\
true,7,2.5,12.50,robin,\\x00ff,2026-12-03,04:05:06.500,2026-12-03T04:05:06.123456,2026-12-03T04:05:06Z\n";

db_test!(csv_values_have_the_forms_of_the_other_providers, {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("row.csv");
    file::run_query_to_file(
        CONN,
        "SELECT true AS b, 7 AS i, 2.5::float8 AS f, 12.50::numeric(10,2) AS n, 'robin' AS t, \
         '\\x00ff'::bytea AS bt, DATE '2026-12-03' AS d, TIME '04:05:06.5' AS tm, \
         TIMESTAMP '2026-12-03 04:05:06.123456' AS ts, TIMESTAMPTZ '2026-12-03 04:05:06+00' AS tz",
        &[],
        "csv",
        &path,
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), SAME_CSV);
});

/// CLOACINA-T-1407: the host can stop the runtime of a provider, and the next
/// call starts a new one. Each runtime gets a pool that works on it.
#[test]
fn a_new_runtime_works_after_the_old_one_stopped() {
    setup();
    for name in ["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "SSLMODE"] {
        let value = conn::test_env::get(&format!("POSTGRES_PROVIDER_TEST_{name}")).unwrap();
        conn::test_env::set(&format!("POSTGRES_T1407_RUNTIMES_{name}"), &value);
    }
    for turn in 0..3 {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let rows = rt.block_on(async {
            let query = run_query("t1407_runtimes", "SELECT 1 AS n", &[], 1);
            tokio::time::timeout(std::time::Duration::from_secs(20), query).await
        });
        let rows = rows
            .unwrap_or_else(|_| panic!("runtime {turn}: no answer in 20 s"))
            .unwrap_or_else(|e| panic!("runtime {turn}: {e}"));
        assert_eq!(rows[0]["n"], 1, "runtime {turn}");
    }
}
