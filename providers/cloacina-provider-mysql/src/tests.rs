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

//! Tests against a live MySQL: the `angreal services` database
//! (localhost:13306, user `cloacina`) unless `MYSQL_TEST_HOST` and
//! `MYSQL_TEST_PORT` say otherwise. CI starts the same database as a service.

use super::*;
use cloacina_constructor_contract::{
    PollOutcome, TaskInvocation, TaskObject, TaskOutcome, TriggerInvocation, TriggerObject,
};
use serde_json::json;

/// One runtime for every database test: the pools live for the process, as
/// in the agent, where the provider has one runtime.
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

/// The connection name the tests use.
pub const CONN: &str = "provider_test";

fn test_port() -> String {
    std::env::var("MYSQL_TEST_PORT").unwrap_or_else(|_| "13306".into())
}

pub fn setup() {
    let host = std::env::var("MYSQL_TEST_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    conn::test_env::set("MYSQL_PROVIDER_TEST_HOST", &host);
    conn::test_env::set("MYSQL_PROVIDER_TEST_PORT", &test_port());
    conn::test_env::set("MYSQL_PROVIDER_TEST_USER", "cloacina");
    conn::test_env::set("MYSQL_PROVIDER_TEST_PASSWORD", "cloacina");
    conn::test_env::set("MYSQL_PROVIDER_TEST_DATABASE", "cloacina");
    conn::test_env::set("MYSQL_PROVIDER_TEST_SSLMODE", "disable");
}

/// A table of its own for each test, so tests can run at the same time.
pub async fn fresh_table(name: &str, columns: &str) -> String {
    setup();
    let table = format!("t1332_{name}");
    run_execute(CONN, &format!("DROP TABLE IF EXISTS {table}"), &[])
        .await
        .unwrap();
    run_execute(CONN, &format!("CREATE TABLE {table} ({columns})"), &[])
        .await
        .unwrap();
    table
}

/// SQL for the numbers 1 to `n` (at most 99 999), as column `n`.
fn seq(n: u64) -> String {
    let d = "(SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
             UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
             UNION ALL SELECT 8 UNION ALL SELECT 9)";
    format!(
        "(SELECT a.d + 10*b.d + 100*c.d + 1000*e.d + 10000*f.d + 1 AS n \
         FROM {d} a, {d} b, {d} c, {d} e, {d} f \
         HAVING n <= {n}) AS seq"
    )
}

async fn run_member(member: Box<dyn TaskObject>, context: serde_json::Value) -> TaskOutcome {
    let inv = TaskInvocation {
        context_json: context.to_string(),
        log_context: None,
    };
    serde_json::from_str(&member.execute(serde_json::to_string(&inv).unwrap()).await).unwrap()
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
        execute_member(&format!("INSERT INTO {t} VALUES (?, ?), (?, ?)")),
        json!({ "sql_params": [1, "robin", 2, "sam"], "keep": true }),
    )
    .await;
    let ctx = context_of(&out);
    assert_eq!(ctx["rows_affected"], 2);
    assert_eq!(ctx["keep"], true);

    let out = run_member(
        query_member(
            &format!("SELECT id, name FROM {t} WHERE id >= ? ORDER BY id"),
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

db_test!(more_rows_than_max_rows_fails_the_task, {
    setup();
    let out = run_member(
        query_member(&format!("SELECT n FROM {}", seq(5)), 4),
        json!({}),
    )
    .await;
    assert!(out.error.unwrap().contains("max_rows (4)"));
    let out = run_member(
        query_member(&format!("SELECT n FROM {}", seq(4)), 4),
        json!({}),
    )
    .await;
    assert_eq!(context_of(&out)["row_count"], 4);
});

db_test!(a_sql_error_names_the_problem_and_the_connection, {
    setup();
    let out = run_member(
        query_member("SELECT * FROM no_such_table_t1332", 10),
        json!({}),
    )
    .await;
    let err = out.error.unwrap();
    assert!(
        err.contains("no_such_table_t1332") && err.contains("provider_test"),
        "{err}"
    );
});

db_test!(a_missing_variable_fails_the_task_by_name, {
    let cfg = __QueryConfig {
        connection: "t1332_unset".into(),
        sql: "SELECT 1".into(),
        max_rows: 1,
        params_key: "sql_params".into(),
    };
    let m = Query::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    let out = run_member(m, json!({})).await;
    assert!(out.error.unwrap().contains("MYSQL_T1332_UNSET_HOST"));
});

db_test!(a_wrong_password_fails_without_the_password_in_the_text, {
    for (k, v) in [
        ("HOST", "127.0.0.1".to_string()),
        ("PORT", test_port()),
        ("USER", "cloacina".into()),
        ("PASSWORD", "wrong-secret-t1332".into()),
        ("DATABASE", "cloacina".into()),
        ("SSLMODE", "disable".into()),
    ] {
        conn::test_env::set(&format!("MYSQL_T1332_BADPW_{k}"), &v);
    }
    let err = run_query("t1332_badpw", "SELECT 1", &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Access denied"), "{err}");
    assert!(!err.contains("wrong-secret-t1332"), "{err}");
});

db_test!(a_wrong_count_of_params_is_named, {
    setup();
    let err = run_query(CONN, "SELECT ? + ? AS s", &[json!(1)], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("2 parameters") && err.contains("1 values"),
        "{err}"
    );
});

db_test!(calls_share_one_pool_of_the_configured_size, {
    setup();
    conn::test_env::set("MYSQL_PROVIDER_TEST_POOL_SIZE", "2");
    let mut calls = Vec::new();
    for _ in 0..8 {
        calls.push(tokio::spawn(run_query(
            CONN,
            "SELECT SLEEP(0.05) AS s",
            &[],
            1,
        )));
    }
    for c in calls {
        c.await.unwrap().unwrap();
    }
    conn::test_env::set("MYSQL_PROVIDER_TEST_POOL_SIZE", "4");
});

db_test!(types_map_to_json, {
    let t = fresh_table(
        "types",
        "b BOOL, i INT, ub BIGINT UNSIGNED, f FLOAT, d DOUBLE, n DECIMAL(10,4), \
         t VARCHAR(10), j JSON, dt DATE, tm TIME(6), ts DATETIME(6), tz TIMESTAMP(6) NULL, \
         vb VARBINARY(10), bt BIT(8), e ENUM('a','b'), tx TEXT, bl BLOB",
    )
    .await;
    run_execute(
        CONN,
        &format!(
            "INSERT INTO {t} VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, UNHEX('00ff10'), \
             b'00000101', 'b', 'long text', UNHEX('0102'))"
        ),
        &[
            json!(true),
            json!(-7),
            json!(u64::MAX),
            json!(1.5),
            json!(2.25),
            json!("12345.6789"),
            json!("var"),
            json!({ "k": [1, 2] }),
            json!("2026-12-03"),
            json!("-26:03:04.5"),
            json!("2026-12-03 04:05:06.123456"),
            json!("2026-12-03 04:05:06"),
        ],
    )
    .await
    .unwrap();
    run_execute(
        CONN,
        &format!("INSERT INTO {t} VALUES ({})", vec!["NULL"; 17].join(", ")),
        &[],
    )
    .await
    .unwrap();

    let rows = run_query(CONN, &format!("SELECT * FROM {t} ORDER BY b DESC"), &[], 2)
        .await
        .unwrap();
    let r = &rows[0];
    assert_eq!(r["b"], 1);
    assert_eq!(r["i"], -7);
    assert_eq!(r["ub"], json!(u64::MAX));
    assert_eq!(r["f"], 1.5);
    assert_eq!(r["d"], 2.25);
    assert_eq!(r["n"], "12345.6789");
    assert_eq!(r["t"], "var");
    assert_eq!(r["j"], json!({ "k": [1, 2] }));
    assert_eq!(r["dt"], "2026-12-03");
    assert_eq!(r["tm"], "-26:03:04.500");
    assert_eq!(r["ts"], "2026-12-03T04:05:06.123456");
    assert_eq!(r["tz"], "2026-12-03T04:05:06Z");
    assert_eq!(r["vb"], "\\x00ff10");
    assert_eq!(r["bt"], 5);
    assert_eq!(r["e"], "b");
    assert_eq!(r["tx"], "long text");
    assert_eq!(r["bl"], "\\x0102");
    assert!(rows[1].values().all(|v| v.is_null()), "{:?}", rows[1]);
});

db_test!(an_unsupported_type_names_the_column_and_the_cast, {
    let t = fresh_table("geo", "g POINT").await;
    run_execute(CONN, &format!("INSERT INTO {t} VALUES (POINT(1, 2))"), &[])
        .await
        .unwrap();
    let err = run_query(CONN, &format!("SELECT g FROM {t}"), &[], 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("column `g`") && err.contains("CAST("), "{err}");
});

// ----- query_to_file -----

fn read_parquet(path: &std::path::Path) -> Vec<arrow_array::RecordBatch> {
    let file = std::fs::File::open(path).unwrap();
    parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap()
        .map(|b| b.unwrap())
        .collect()
}

db_test!(query_to_file_writes_parquet_and_csv, {
    use arrow_array::Array;
    use arrow_array::cast::AsArray;
    use arrow_array::types::{Int64Type, TimestampMicrosecondType, UInt64Type};
    let t = fresh_table(
        "to_file",
        "id BIGINT PRIMARY KEY, name TEXT, amount DECIMAL(10,2), ub BIGINT UNSIGNED, \
         at TIMESTAMP(6) NULL",
    )
    .await;
    run_execute(
        CONN,
        &format!(
            "INSERT INTO {t} VALUES (1, 'robin', 12.50, 18446744073709551615, \
             '2026-12-03 04:05:06'), (2, NULL, NULL, NULL, NULL)"
        ),
        &[],
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();

    let path = dir.path().join("rows.parquet");
    let cfg = __QueryToFileConfig {
        connection: CONN.into(),
        sql: format!("SELECT id, name, amount, ub, at FROM {t} WHERE id >= ? ORDER BY id"),
        format: "parquet".into(),
        path: path.display().to_string(),
        params_key: "sql_params".into(),
    };
    let m = QueryToFile::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    let ctx = context_of(&run_member(m, json!({ "sql_params": [1] })).await);
    assert_eq!(ctx["row_count"], 2);
    assert_eq!(ctx["file_path"], path.display().to_string());
    let b = &read_parquet(&path)[0];
    assert_eq!(
        b.column(0).as_primitive::<Int64Type>().values().to_vec(),
        [1, 2]
    );
    assert_eq!(b.column(1).as_string::<i32>().value(0), "robin");
    assert!(b.column(1).is_null(1));
    assert_eq!(b.column(2).as_string::<i32>().value(0), "12.50");
    assert_eq!(b.column(3).as_primitive::<UInt64Type>().value(0), u64::MAX);
    assert_eq!(
        b.column(4)
            .as_primitive::<TimestampMicrosecondType>()
            .value(0),
        chrono::DateTime::parse_from_rfc3339("2026-12-03T04:05:06Z")
            .unwrap()
            .timestamp_micros()
    );

    let csv = dir.path().join("rows.csv");
    file::run_query_to_file(
        CONN,
        &format!("SELECT id, name FROM {t} ORDER BY id"),
        &[],
        "csv",
        &csv,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&csv).unwrap(),
        "id,name\n1,robin\n2,\n"
    );
});

db_test!(a_result_larger_than_a_batch_writes_every_row, {
    use arrow_array::cast::AsArray;
    use arrow_array::types::Int64Type;
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.parquet");
    let n = 20_000u64;
    let w = file::run_query_to_file(
        CONN,
        &format!("SELECT CAST(n AS SIGNED) AS n FROM {} ORDER BY n", seq(n)),
        &[],
        "parquet",
        &path,
    )
    .await
    .unwrap();
    assert_eq!(w.rows, n);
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
    // Bad JSON text at row 5000 is an error of that row.
    let err = file::run_query_to_file(
        CONN,
        &format!(
            "SELECT CAST(IF(n = 5000, JSON_EXTRACT('not json', '$'), n) AS CHAR) AS x \
             FROM {} ORDER BY n",
            seq(10_000)
        ),
        &[],
        "parquet",
        &path,
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("Invalid JSON"), "{err}");
    for _ in 0..50 {
        if std::fs::read_dir(dir.path()).unwrap().count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!path.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
});

db_test!(a_column_with_no_file_type_fails_before_a_file_is_made, {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("geo.csv");
    let err = file::run_query_to_file(CONN, "SELECT POINT(1, 2) AS g", &[], "csv", &path)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("column `g`"), "{err}");
    assert!(!path.exists());
});

// ----- triggers -----

async fn poll(member: &dyn TriggerObject, cursor: Option<serde_json::Value>) -> PollOutcome {
    let inv = TriggerInvocation {
        context_json: None,
        cursor,
        log_context: None,
    };
    serde_json::from_str(&member.poll(serde_json::to_string(&inv).unwrap()).await).unwrap()
}

fn fire_context(out: &PollOutcome) -> serde_json::Value {
    assert!(out.error.is_none(), "poll failed: {:?}", out.error);
    assert!(out.fire, "expected a fire");
    serde_json::from_str(out.context_json.as_deref().unwrap()).unwrap()
}

fn new_rows(
    table: &str,
    column: &str,
    filter: &str,
    start: &str,
    max_rows: u64,
) -> Box<dyn TriggerObject> {
    let cfg = __NewRowsConfig {
        connection: CONN.into(),
        table: table.into(),
        column: column.into(),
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
            &format!("INSERT INTO {t} (id, name) VALUES (?, ?)"),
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
    let t = fresh_table("present", "id BIGINT PRIMARY KEY, name TEXT").await;
    let cfg = __RowsPresentConfig {
        connection: CONN.into(),
        sql: format!("SELECT id FROM {t}"),
        max_rows: 10,
    };
    let trigger = RowsPresent::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap());
    assert!(!poll(trigger.as_ref(), None).await.fire);
    insert(&t, &[1, 2]).await;
    assert_eq!(
        fire_context(&poll(trigger.as_ref(), None).await)["row_count"],
        2
    );
});

db_test!(new_rows_skips_the_rows_there_now_then_fires_on_new_ones, {
    let t = fresh_table("new_now", "id BIGINT PRIMARY KEY, name TEXT").await;
    insert(&t, &[1, 2, 3]).await;
    let trigger = new_rows(&t, "id", "", "", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": 3 })));
    insert(&t, &[4, 5]).await;
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert_eq!(ids(&fire_context(&out)), [4, 5]);
    assert_eq!(out.cursor, Some(json!({ "last": 5 })));
    assert!(!poll(trigger.as_ref(), out.cursor).await.fire);
});

db_test!(new_rows_on_an_empty_table_fires_on_the_first_rows, {
    let t = fresh_table("new_empty", "id BIGINT PRIMARY KEY, name TEXT").await;
    let trigger = new_rows(&t, "id", "", "", 100);
    let out = poll(trigger.as_ref(), None).await;
    assert_eq!(out.cursor, Some(json!({ "last": null })));
    insert(&t, &[7]).await;
    assert_eq!(
        ids(&fire_context(&poll(trigger.as_ref(), out.cursor).await)),
        [7]
    );
});

db_test!(new_rows_takes_max_rows_per_fire_with_a_filter, {
    let t = fresh_table("new_batches", "id BIGINT PRIMARY KEY, name TEXT").await;
    insert(&t, &[1, 2, 3, 4, 5, 6]).await;
    let trigger = new_rows(&t, "id", "id % 2 = 0", "0", 2);
    let out = poll(trigger.as_ref(), None).await;
    assert_eq!(ids(&fire_context(&out)), [2, 4]);
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert_eq!(ids(&fire_context(&out)), [6]);
});

db_test!(new_rows_keeps_a_timestamp_cursor, {
    let t = fresh_table("new_ts", "id BIGINT, name TEXT, at TIMESTAMP(6) NULL").await;
    run_execute(
        CONN,
        &format!(
            "INSERT INTO {t} VALUES (1, 'old', '2025-12-31 00:00:00'), \
             (2, 'new', '2026-12-03 04:05:06.123456')"
        ),
        &[],
    )
    .await
    .unwrap();
    let trigger = new_rows(&t, "at", "", "2026-01-01T00:00:00Z", 100);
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
});

db_test!(new_rows_starts_above_the_start_value, {
    let t = fresh_table("new_start", "id BIGINT PRIMARY KEY, name TEXT").await;
    insert(&t, &[1, 2, 3]).await;
    let trigger = new_rows(&t, "id", "", "1", 100);
    let out = poll(trigger.as_ref(), None).await;
    let ctx = fire_context(&out);
    assert_eq!(ids(&ctx), [2, 3]);
    assert_eq!(ctx["row_count"], 2);
    assert!(ctx["rows"][0].get("__cloacina_cursor").is_none());
    assert_eq!(out.cursor, Some(json!({ "last": 3 })));
    // Nothing new: skip, and the cursor stays.
    let out = poll(trigger.as_ref(), out.cursor).await;
    assert!(!out.fire);
    assert_eq!(out.cursor, Some(json!({ "last": 3 })));
});

db_test!(a_failed_poll_keeps_no_new_cursor, {
    setup();
    let trigger = new_rows("no_such_table_t1452", "id", "", "0", 10);
    let out = poll(trigger.as_ref(), Some(json!({ "last": 9 }))).await;
    assert!(out.error.unwrap().contains("no_such_table_t1452"));
    assert!(!out.fire);
    assert_eq!(out.cursor, None);
});

db_test!(a_member_reads_its_params_key, {
    setup();
    let cfg = __QueryConfig {
        connection: CONN.into(),
        sql: "SELECT ? + 1 AS n".into(),
        max_rows: 1,
        params_key: "my_params".into(),
    };
    let out = run_member(
        Query::__constructor_make(&fidius_core::wire::serialize(&cfg).unwrap()),
        json!({ "my_params": [41], "sql_params": [0] }),
    )
    .await;
    assert_eq!(context_of(&out)["rows"], json!([{ "n": 42 }]));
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
        "id BIGINT PRIMARY KEY, batch BIGINT",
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
        "id BIGINT PRIMARY KEY, batch BIGINT",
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
        "id BIGINT PRIMARY KEY, batch BIGINT",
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

/// CLOACINA-T-1407: the host can stop the runtime of a provider, and the next
/// call starts a new one. Each runtime gets a pool that works on it.
#[test]
fn a_new_runtime_works_after_the_old_one_stopped() {
    setup();
    for name in ["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "SSLMODE"] {
        let value = conn::test_env::get(&format!("MYSQL_PROVIDER_TEST_{name}")).unwrap();
        conn::test_env::set(&format!("MYSQL_T1407_RUNTIMES_{name}"), &value);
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
