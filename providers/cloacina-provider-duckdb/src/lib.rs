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

//! `cloacina-provider-duckdb`: DuckDB members for cloacina workflows
//! (COLLIERY-I-0696, CLOACINA-T-1333). The members are the members of
//! `cloacina-provider-postgres`, with `database` (a file path or `:memory:`)
//! in place of `connection`. There are no credentials and no extensions
//! (decision 26).
//!
//! DuckDB has no async API. Each call runs on a blocking thread of the
//! provider's runtime, so a long query does not hold the runtime (decision
//! 29).
//!
//! The process keeps one DuckDB database for each `database` value; each call
//! uses its own connection to it. DuckDB lets one process write a database
//! file: a second process that opens the same file fails with DuckDB's lock
//! error.

// The macros emit wasm-guest glue that the host build does not use.
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg that the lint flags.
#![allow(unexpected_cfgs)]

pub mod s3;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, NaiveDate, NaiveTime};
use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};
use duckdb::arrow::datatypes::DataType;
use duckdb::types::{TimeUnit, Value as DValue};
use duckdb::{Connection, params_from_iter};
use serde_json::{Map, Value};

/// The `database` value of an in-memory database. All members of the process
/// that name it share one database.
pub const IN_MEMORY: &str = ":memory:";

fn db_error(database: &str, e: impl std::fmt::Display) -> ConstructorError {
    ConstructorError::msg(format!("database `{database}`: {e}"))
}

/// The database of each `database` value in this process.
fn databases() -> &'static Mutex<HashMap<String, Connection>> {
    static DBS: OnceLock<Mutex<HashMap<String, Connection>>> = OnceLock::new();
    DBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A new connection to the database of `database`; opens it on first use.
fn connect(database: &str) -> Result<Connection, ConstructorError> {
    let mut map = databases().lock().unwrap_or_else(|e| e.into_inner());
    if !map.contains_key(database) {
        let c = if database == IN_MEMORY {
            Connection::open_in_memory()
        } else {
            Connection::open(database)
        }
        .map_err(|e| db_error(database, e))?;
        map.insert(database.to_string(), c);
    }
    map[database].try_clone().map_err(|e| db_error(database, e))
}

/// The S3 setup of a call whose SQL or path names `s3://`, else `None`
/// (CLOACINA-T-1362).
async fn s3_for(
    database: &str,
    place: &s3::S3Place,
    texts: &[&str],
) -> Result<Option<s3::S3Setup>, ConstructorError> {
    if !texts.iter().any(|t| s3::names_s3(t)) {
        return Ok(None);
    }
    s3::claim(database, place)?;
    Ok(Some(s3::setup(place).await?))
}

/// Runs `f` with a connection, on a blocking thread. With an S3 setup, the
/// connection gets `httpfs` and the S3 secret first.
async fn blocking<T: Send + 'static>(
    database: &str,
    s3: Option<s3::S3Setup>,
    f: impl FnOnce(&Connection) -> Result<T, ConstructorError> + Send + 'static,
) -> Result<T, ConstructorError> {
    let db = database.to_string();
    tokio::task::spawn_blocking(move || {
        let c = connect(&db)?;
        if let Some(setup) = &s3 {
            s3::apply(&c, &db, setup)?;
        }
        f(&c)
    })
    .await
    .map_err(|e| db_error(database, e))?
}

fn param(v: &Value) -> DValue {
    match v {
        Value::Null => DValue::Null,
        Value::Bool(b) => DValue::Boolean(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                DValue::BigInt(i)
            } else if let Some(u) = n.as_u64() {
                DValue::UBigInt(u)
            } else {
                DValue::Double(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(s) => DValue::Text(s.clone()),
        other => DValue::Text(other.to_string()),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + 2 * bytes.len());
    s.push_str("\\x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn timestamp_text(unit: TimeUnit, v: i64, utc: bool) -> Result<String, String> {
    let t = DateTime::from_timestamp_micros(unit.to_micros(v))
        .ok_or("a timestamp out of range")?
        .naive_utc();
    let s = t.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
    Ok(if utc { format!("{s}Z") } else { s })
}

/// One DuckDB value as JSON. `ty` is the column type, when known, so that a
/// `TIMESTAMPTZ` gets its `Z`.
fn to_json(v: DValue, ty: Option<&DataType>) -> Result<Value, String> {
    let utc = matches!(ty, Some(DataType::Timestamp(_, Some(_))));
    Ok(match v {
        DValue::Null => Value::Null,
        DValue::Boolean(b) => Value::from(b),
        DValue::TinyInt(i) => Value::from(i),
        DValue::SmallInt(i) => Value::from(i),
        DValue::Int(i) => Value::from(i),
        DValue::BigInt(i) => Value::from(i),
        DValue::UTinyInt(u) => Value::from(u),
        DValue::USmallInt(u) => Value::from(u),
        DValue::UInt(u) => Value::from(u),
        DValue::UBigInt(u) => Value::from(u),
        DValue::HugeInt(i) => match i64::try_from(i) {
            Ok(x) => Value::from(x),
            Err(_) => Value::from(i.to_string()),
        },
        DValue::UHugeInt(u) => match u64::try_from(u) {
            Ok(x) => Value::from(x),
            Err(_) => Value::from(u.to_string()),
        },
        DValue::Float(f) => Value::from(f64::from(f)),
        DValue::Double(f) => Value::from(f),
        DValue::Decimal(d) => Value::from(d.to_string()),
        DValue::Timestamp(unit, v) => Value::from(timestamp_text(unit, v, utc)?),
        DValue::Text(s) | DValue::Enum(s) => Value::from(s),
        DValue::Blob(b) => Value::from(hex(&b)),
        DValue::Date32(d) => {
            let date = NaiveDate::from_ymd_opt(1970, 1, 1)
                .unwrap()
                .checked_add_signed(chrono::Duration::days(d.into()))
                .ok_or("a date out of range")?;
            Value::from(date.format("%Y-%m-%d").to_string())
        }
        DValue::Time64(unit, v) => {
            let micros = unit.to_micros(v);
            let t = NaiveTime::from_num_seconds_from_midnight_opt(
                u32::try_from(micros / 1_000_000).map_err(|e| e.to_string())?,
                u32::try_from((micros % 1_000_000) * 1_000).map_err(|e| e.to_string())?,
            )
            .ok_or("a time out of range")?;
            Value::from(t.format("%H:%M:%S%.f").to_string())
        }
        DValue::List(items) | DValue::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|x| to_json(x, None))
                .collect::<Result<_, _>>()?,
        ),
        DValue::Struct(fields) => {
            let mut m = Map::new();
            for (k, v) in fields.iter() {
                m.insert(k.clone(), to_json(v.clone(), None)?);
            }
            Value::Object(m)
        }
        DValue::Union(inner) => to_json(*inner, None)?,
        other => {
            return Err(format!(
                "a value of this type is not supported ({other:?}); cast it in the SQL, \
                 for example `CAST(col AS VARCHAR)`"
            ));
        }
    })
}

/// Runs `sql` and gives at most `max_rows` rows; one more row is an error.
pub async fn run_query(
    database: &str,
    place: &s3::S3Place,
    sql: &str,
    sql_params: &[Value],
    max_rows: u64,
) -> Result<Vec<Map<String, Value>>, ConstructorError> {
    let s3 = s3_for(database, place, &[sql]).await?;
    let (sql, values) = (
        sql.to_string(),
        sql_params.iter().map(param).collect::<Vec<_>>(),
    );
    let db = database.to_string();
    blocking(database, s3, move |c| {
        let mut stmt = c.prepare(&sql).map_err(|e| db_error(&db, e))?;
        check_params(stmt.parameter_count(), values.len())?;
        let mut rows = stmt
            .query(params_from_iter(values))
            .map_err(|e| db_error(&db, e))?;
        let (names, types) = {
            let s = rows.as_ref().expect("a query has a statement");
            let names = s.column_names();
            let types: Vec<DataType> = (0..names.len()).map(|i| s.column_type(i)).collect();
            (names, types)
        };
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|e| db_error(&db, e))? {
            if out.len() as u64 >= max_rows {
                return Err(ConstructorError::msg(format!(
                    "the query returned more than max_rows ({max_rows}) rows; \
                     add a LIMIT, raise max_rows, or use query_to_file"
                )));
            }
            let mut m = Map::with_capacity(names.len());
            for (i, name) in names.iter().enumerate() {
                let v: DValue = row.get(i).map_err(|e| db_error(&db, e))?;
                let j = to_json(v, Some(&types[i]))
                    .map_err(|e| ConstructorError::msg(format!("column `{name}`: {e}")))?;
                m.insert(name.clone(), j);
            }
            out.push(m);
        }
        Ok(out)
    })
    .await
}

fn check_params(want: usize, got: usize) -> Result<(), ConstructorError> {
    if want != got {
        return Err(ConstructorError::msg(format!(
            "the statement has {want} parameters, and `sql_params` has {got} values"
        )));
    }
    Ok(())
}

/// Runs `sql` and gives the count of rows it changed.
pub async fn run_execute(
    database: &str,
    place: &s3::S3Place,
    sql: &str,
    sql_params: &[Value],
) -> Result<u64, ConstructorError> {
    let s3 = s3_for(database, place, &[sql]).await?;
    let (sql, values) = (
        sql.to_string(),
        sql_params.iter().map(param).collect::<Vec<_>>(),
    );
    let db = database.to_string();
    blocking(database, s3, move |c| {
        let mut stmt = c.prepare(&sql).map_err(|e| db_error(&db, e))?;
        check_params(stmt.parameter_count(), values.len())?;
        let n = stmt
            .execute(params_from_iter(values))
            .map_err(|e| db_error(&db, e))?;
        Ok(n as u64)
    })
    .await
}

/// The file column type of a DuckDB column, for CSV through
/// `cloacina-tabular` (CLOACINA-T-1358). Nested and other types are written as
/// their JSON text.
fn file_type(ty: &DataType) -> Result<cloacina_tabular::ColumnType, String> {
    use cloacina_tabular::ColumnType as C;
    Ok(match ty {
        DataType::Boolean => C::Bool,
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32 => C::Int64,
        DataType::UInt64 => C::UInt64,
        DataType::Float16 | DataType::Float32 | DataType::Float64 => C::Float64,
        DataType::Binary | DataType::LargeBinary | DataType::FixedSizeBinary(_) => C::Bytes,
        DataType::Date32 | DataType::Date64 => C::Date,
        DataType::Time32(_) | DataType::Time64(_) => C::Time,
        DataType::Timestamp(_, None) => C::Timestamp,
        DataType::Timestamp(_, Some(_)) => C::TimestampTz,
        DataType::Interval(_) | DataType::Duration(_) | DataType::Map(..) => {
            return Err(format!(
                "type {ty} is not supported; cast it in the SQL, for example `CAST(col AS VARCHAR)`"
            ));
        }
        _ => C::Text,
    })
}

/// One DuckDB value as a cell of `ty` (from [`file_type`]).
fn file_cell(
    v: DValue,
    ty: cloacina_tabular::ColumnType,
    dt: &DataType,
) -> Result<cloacina_tabular::Cell, String> {
    use cloacina_tabular::{Cell, ColumnType as C};
    if matches!(v, DValue::Null) {
        return Ok(Cell::Null);
    }
    Ok(match (ty, v) {
        (C::Bytes, DValue::Blob(b)) => Cell::Bytes(b),
        (C::Timestamp, DValue::Timestamp(unit, x)) => Cell::Timestamp(
            DateTime::from_timestamp_micros(unit.to_micros(x))
                .ok_or("a timestamp out of range")?
                .naive_utc(),
        ),
        (C::TimestampTz, DValue::Timestamp(unit, x)) => Cell::TimestampTz(
            DateTime::from_timestamp_micros(unit.to_micros(x)).ok_or("a timestamp out of range")?,
        ),
        (ty, v) => {
            let json = to_json(v, Some(dt))?;
            match ty {
                C::Bool => Cell::Bool(json.as_bool().ok_or("not a boolean")?),
                C::Int64 => Cell::Int64(json.as_i64().ok_or("not an integer")?),
                C::UInt64 => Cell::UInt64(json.as_u64().ok_or("not an unsigned integer")?),
                C::Float64 => Cell::Float64(json.as_f64().ok_or("not a number")?),
                C::Date => Cell::Date(
                    NaiveDate::parse_from_str(json.as_str().ok_or("not a date")?, "%Y-%m-%d")
                        .map_err(|e| e.to_string())?,
                ),
                C::Time => Cell::Time(
                    NaiveTime::parse_from_str(json.as_str().ok_or("not a time")?, "%H:%M:%S%.f")
                        .map_err(|e| e.to_string())?,
                ),
                C::Text => match json {
                    Value::String(s) => Cell::Text(s),
                    other => Cell::Text(other.to_string()),
                },
                other => return Err(format!("unexpected value for {other:?}")),
            }
        }
    })
}

/// Writes the rows of `sql` to a CSV file with `cloacina-tabular`, as the
/// postgres and mysql providers do. Runs on the blocking thread of the call.
fn write_csv(
    c: &Connection,
    db: &str,
    sql: &str,
    values: Vec<DValue>,
    path: &Path,
) -> Result<u64, ConstructorError> {
    let mut stmt = c.prepare(sql).map_err(|e| db_error(db, e))?;
    check_params(stmt.parameter_count(), values.len())?;
    let mut rows = stmt
        .query(params_from_iter(values))
        .map_err(|e| db_error(db, e))?;
    let (names, types) = {
        let s = rows.as_ref().expect("a query has a statement");
        let names = s.column_names();
        let types: Vec<DataType> = (0..names.len()).map(|i| s.column_type(i)).collect();
        (names, types)
    };
    let mut columns = Vec::with_capacity(names.len());
    let mut file_types = Vec::with_capacity(names.len());
    for (name, ty) in names.iter().zip(&types) {
        let ft =
            file_type(ty).map_err(|e| ConstructorError::msg(format!("column `{name}`: {e}")))?;
        columns.push(cloacina_tabular::Column::new(name.clone(), ft));
        file_types.push(ft);
    }
    let mut w = cloacina_tabular::FileWriter::create(path, cloacina_tabular::Format::Csv, columns)
        .map_err(|e| ConstructorError::msg(e.to_string()))?;
    while let Some(row) = rows.next().map_err(|e| db_error(db, e))? {
        let mut cells = Vec::with_capacity(names.len());
        for i in 0..names.len() {
            let v: DValue = row.get(i).map_err(|e| db_error(db, e))?;
            cells.push(
                file_cell(v, file_types[i], &types[i])
                    .map_err(|e| ConstructorError::msg(format!("column `{}`: {e}", names[i])))?,
            );
        }
        w.write_row(cells)
            .map_err(|e| ConstructorError::msg(e.to_string()))?;
    }
    // A failed read drops `w` above, which removes its temporary file.
    w.finish().map_err(|e| ConstructorError::msg(e.to_string()))
}

/// A temporary name in the same directory as `path`.
fn tmp_path(path: &Path) -> Result<PathBuf, ConstructorError> {
    static N: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| ConstructorError::msg(format!("write {}: no file name", path.display())))?
        .to_string_lossy();
    let n = N.fetch_add(1, Ordering::Relaxed);
    Ok(path.with_file_name(format!(".{name}.tmp-{}-{n}", std::process::id())))
}

/// What `query_to_file` wrote.
pub struct Written {
    pub path: PathBuf,
    pub rows: u64,
}

/// Runs `sql` and writes every row to `path`: a local path or an `s3://` URL.
///
/// - Parquet: DuckDB's `COPY ... TO`. A local file is written to a temporary
///   name and renamed; an S3 object is written by DuckDB directly.
/// - CSV: `cloacina-tabular`, in the forms of the other database providers
///   (CLOACINA-T-1358). For S3, the CSV is written to a local temporary file
///   first, then copied up with `read_csv(.., all_varchar = true)`, which
///   keeps each value's text.
pub async fn run_query_to_file(
    database: &str,
    place: &s3::S3Place,
    sql: &str,
    sql_params: &[Value],
    format: &str,
    path: &Path,
) -> Result<Written, ConstructorError> {
    let csv = match format.to_ascii_lowercase().as_str() {
        "parquet" => false,
        "csv" => true,
        _ => {
            return Err(ConstructorError::msg(format!(
                "format `{format}` is not `parquet` or `csv`"
            )));
        }
    };
    let path_text = path.display().to_string();
    let to_s3 = s3::names_s3(&path_text);
    if !to_s3 {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(d) = dir
            && !d.is_dir()
        {
            return Err(ConstructorError::msg(format!(
                "write {}: the directory does not exist",
                path.display()
            )));
        }
    }
    let s3 = s3_for(database, place, &[sql, &path_text]).await?;
    let values: Vec<DValue> = sql_params.iter().map(param).collect();
    let db = database.to_string();
    let sql = sql.to_string();
    let target = path.to_path_buf();

    let rows = match (csv, to_s3) {
        (true, false) => {
            blocking(database, s3, move |c| {
                write_csv(c, &db, &sql, values, &target)
            })
            .await?
        }
        (true, true) => {
            let local = std::env::temp_dir().join(format!(
                "cloacina-duckdb-{}-{}.csv",
                std::process::id(),
                TMP_N.fetch_add(1, Ordering::Relaxed)
            ));
            blocking(database, s3, move |c| {
                let result = (|| {
                    let n = write_csv(c, &db, &sql, values, &local)?;
                    let copy = format!(
                        "COPY (SELECT * FROM read_csv({}, all_varchar = true, header = true)) \
                         TO {} (FORMAT csv, HEADER true)",
                        quote_sql(&local.display().to_string()),
                        quote_sql(&target.display().to_string())
                    );
                    c.execute_batch(&copy).map_err(|e| db_error(&db, e))?;
                    Ok(n)
                })();
                let _ = std::fs::remove_file(&local);
                result
            })
            .await?
        }
        (false, true) => {
            let copy = format!(
                "COPY ({sql}) TO {} (FORMAT parquet)",
                quote_sql(&target.display().to_string())
            );
            blocking(database, s3, move |c| {
                let mut stmt = c.prepare(&copy).map_err(|e| db_error(&db, e))?;
                check_params(stmt.parameter_count(), values.len())?;
                let n = stmt
                    .execute(params_from_iter(values))
                    .map_err(|e| db_error(&db, e))?;
                Ok(n as u64)
            })
            .await?
        }
        (false, false) => {
            let tmp = tmp_path(path)?;
            let copy = format!(
                "COPY ({sql}) TO {} (FORMAT parquet)",
                quote_sql(&tmp.display().to_string())
            );
            blocking(database, s3, move |c| {
                let result = (|| {
                    let mut stmt = c.prepare(&copy).map_err(|e| db_error(&db, e))?;
                    check_params(stmt.parameter_count(), values.len())?;
                    let n = stmt
                        .execute(params_from_iter(values))
                        .map_err(|e| db_error(&db, e))?;
                    std::fs::rename(&tmp, &target).map_err(|e| {
                        ConstructorError::msg(format!("write {}: {e}", target.display()))
                    })?;
                    Ok(n as u64)
                })();
                if result.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                result
            })
            .await?
        }
    };
    Ok(Written {
        path: path.to_path_buf(),
        rows,
    })
}

/// A SQL string literal.
fn quote_sql(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Numbers the local temporary files of S3 CSV writes.
static TMP_N: AtomicU64 = AtomicU64::new(0);

/// The SQL parameters at `key` of the task context: a JSON array, or nothing
/// (no parameters). CLOACINA-T-1356.
fn params_at(key: &str, value: Option<&Value>) -> Result<Vec<Value>, ConstructorError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => Ok(a.clone()),
        Some(other) => Err(ConstructorError::msg(format!(
            "context key `{key}` must be a JSON array of the SQL parameters, got {other}"
        ))),
    }
}

/// Runs a query and puts its rows in the context.
///
/// Context out: `rows` and `row_count`. More than `max_rows` rows fail the task.
#[constructor(
    kind = task,
    name = "query",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Runs a DuckDB query; puts `rows` and `row_count` in the context.",
    author = "cloacina"
)]
pub struct Query {
    /// The database file, or `:memory:`.
    #[config]
    database: String,
    /// The SQL. Each `?` takes the next value of `sql_params`.
    #[config]
    sql: String,
    /// The most rows the task takes; one more fails the task. Default 1000.
    #[config(default = 1000)]
    max_rows: u64,
    /// The context key of the SQL parameters (a JSON array). Default
    /// `sql_params`.
    #[config(default = "sql_params")]
    params_key: String,
    /// The AWS region for `s3://` objects. Default: the region of the AWS SDK
    /// chain (`AWS_REGION`, the profile).
    #[config(default = "")]
    s3_region: String,
    /// The endpoint of an S3-compatible store, for example
    /// `https://minio.example.internal:9000`. Default: AWS, or
    /// `AWS_ENDPOINT_URL`.
    #[config(default = "")]
    s3_endpoint: String,
}

impl Query {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = params_at(&self.params_key, self.input(&self.params_key))?;
        let rows = run_query(
            &self.database,
            &self.s3_place(),
            &self.sql,
            &params,
            self.max_rows,
        )
        .await?;
        self.set("row_count", rows.len() as u64);
        self.set(
            "rows",
            Value::Array(rows.into_iter().map(Value::Object).collect()),
        );
        Ok(())
    }
}

/// Runs a statement and puts the count of rows it changed in the context.
///
/// Context out: `rows_affected`.
#[constructor(
    kind = task,
    name = "execute",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Runs a DuckDB statement; puts `rows_affected` in the context.",
    author = "cloacina"
)]
pub struct Execute {
    /// The database file, or `:memory:`.
    #[config]
    database: String,
    /// The SQL. Each `?` takes the next value of `sql_params`.
    #[config]
    sql: String,
    /// The context key of the SQL parameters (a JSON array). Default
    /// `sql_params`.
    #[config(default = "sql_params")]
    params_key: String,
    /// The AWS region for `s3://` objects. Default: the region of the AWS SDK
    /// chain (`AWS_REGION`, the profile).
    #[config(default = "")]
    s3_region: String,
    /// The endpoint of an S3-compatible store, for example
    /// `https://minio.example.internal:9000`. Default: AWS, or
    /// `AWS_ENDPOINT_URL`.
    #[config(default = "")]
    s3_endpoint: String,
}

impl Execute {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = params_at(&self.params_key, self.input(&self.params_key))?;
        let n = run_execute(&self.database, &self.s3_place(), &self.sql, &params).await?;
        self.set("rows_affected", n);
        Ok(())
    }
}

/// Runs a query and writes its rows to a Parquet or CSV file with DuckDB's
/// `COPY ... TO`. Context out: `file_path`, `row_count`.
#[constructor(
    kind = task,
    name = "query_to_file",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Runs a DuckDB query and writes the rows to a Parquet or CSV file.",
    author = "cloacina"
)]
pub struct QueryToFile {
    /// The database file, or `:memory:`.
    #[config]
    database: String,
    /// The SQL. Each `?` takes the next value of `sql_params`.
    #[config]
    sql: String,
    /// `parquet` or `csv`.
    #[config]
    format: String,
    /// The file to write. Its directory must exist. An existing file is replaced.
    #[config]
    path: String,
    /// The context key of the SQL parameters (a JSON array). Default
    /// `sql_params`.
    #[config(default = "sql_params")]
    params_key: String,
    /// A path for this run, in place of `path`.
    #[param(optional)]
    output_path: Option<String>,
    /// The AWS region for `s3://` objects. Default: the region of the AWS SDK
    /// chain (`AWS_REGION`, the profile).
    #[config(default = "")]
    s3_region: String,
    /// The endpoint of an S3-compatible store, for example
    /// `https://minio.example.internal:9000`. Default: AWS, or
    /// `AWS_ENDPOINT_URL`.
    #[config(default = "")]
    s3_endpoint: String,
}

impl QueryToFile {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = params_at(&self.params_key, self.input(&self.params_key))?;
        let path = self
            .output_path
            .clone()
            .unwrap_or_else(|| self.path.clone());
        let written = run_query_to_file(
            &self.database,
            &self.s3_place(),
            &self.sql,
            &params,
            &self.format,
            Path::new(&path),
        )
        .await?;
        self.set("file_path", written.path.display().to_string());
        self.set("row_count", written.rows);
        Ok(())
    }
}

/// Fires when a query returns rows. The fire context gets `rows` and
/// `row_count`. More than `max_rows` rows fail the poll.
#[constructor(
    kind = trigger,
    name = "rows_present",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires when a DuckDB query returns rows.",
    author = "cloacina"
)]
pub struct RowsPresent {
    /// The database file, or `:memory:`.
    #[config]
    database: String,
    /// The SQL, with no parameters.
    #[config]
    sql: String,
    /// The most rows one poll takes; one more fails the poll. Default 1000.
    #[config(default = 1000)]
    max_rows: u64,
    /// The AWS region for `s3://` objects. Default: the region of the AWS SDK
    /// chain (`AWS_REGION`, the profile).
    #[config(default = "")]
    s3_region: String,
    /// The endpoint of an S3-compatible store, for example
    /// `https://minio.example.internal:9000`. Default: AWS, or
    /// `AWS_ENDPOINT_URL`.
    #[config(default = "")]
    s3_endpoint: String,
}

impl RowsPresent {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        let rows = run_query(
            &self.database,
            &self.s3_place(),
            &self.sql,
            &[],
            self.max_rows,
        )
        .await?;
        if rows.is_empty() {
            return Ok(false);
        }
        self.set("row_count", rows.len() as u64);
        self.set(
            "rows",
            Value::Array(rows.into_iter().map(Value::Object).collect()),
        );
        Ok(true)
    }
}

/// Fires on the rows of a table whose `column` is above the last value that
/// the trigger saw. The cursor keeps that value: `{"last": <value>}`. The
/// rules are those of the postgres provider's `new_rows`.
#[constructor(
    kind = trigger,
    name = "new_rows",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires on rows past the last value of a column that it saw.",
    author = "cloacina"
)]
pub struct NewRows {
    /// The database file, or `:memory:`.
    #[config]
    database: String,
    /// The table, as SQL.
    #[config]
    table: String,
    /// The column that only goes up: an id or a time the row was written.
    #[config]
    column: String,
    /// The select list of the rows in the fire context. Default `*`.
    #[config(default = "*")]
    select: String,
    /// A SQL condition that the rows must also meet. Default: none.
    #[config(default = "")]
    filter: String,
    /// The value to start above. Default: the largest value at the first poll.
    #[config(default = "")]
    start: String,
    /// The most rows one fire takes. Default 1000.
    #[config(default = 1000)]
    max_rows: u64,
    /// A column that orders rows with one `column` value, for example the
    /// primary key. Default: none, the cursor compares `column` only.
    #[config(default = "")]
    key: String,
    /// The AWS region for `s3://` objects. Default: the region of the AWS SDK
    /// chain (`AWS_REGION`, the profile).
    #[config(default = "")]
    s3_region: String,
    /// The endpoint of an S3-compatible store, for example
    /// `https://minio.example.internal:9000`. Default: AWS, or
    /// `AWS_ENDPOINT_URL`.
    #[config(default = "")]
    s3_endpoint: String,
}

/// The column alias that carries the cursor value of each row.
const CURSOR_ALIAS: &str = "__cloacina_cursor";
/// The column alias that carries the key value of each row.
const KEY_ALIAS: &str = "__cloacina_key";

impl NewRows {
    fn filter_sql(&self) -> Option<String> {
        if self.filter.trim().is_empty() {
            None
        } else {
            Some(format!("({})", self.filter))
        }
    }

    async fn poll(&self) -> Result<bool, ConstructorError> {
        let key = self.key.trim();
        let (last, last_key) = match self.cursor() {
            Some(c) => (
                c.get("last").cloned().unwrap_or(Value::Null),
                c.get("key").cloned().unwrap_or(Value::Null),
            ),
            None if self.start.trim().is_empty() => {
                // First poll: remember the largest value now (and its key),
                // and skip.
                let filter = self
                    .filter_sql()
                    .map(|f| format!(" WHERE {f}"))
                    .unwrap_or_default();
                let sql = if key.is_empty() {
                    format!(
                        "SELECT max({col}) AS {CURSOR_ALIAS} FROM {table}{filter}",
                        col = self.column,
                        table = self.table,
                    )
                } else {
                    format!(
                        "SELECT {col} AS {CURSOR_ALIAS}, {key} AS {KEY_ALIAS} FROM {table}{filter} \
                         ORDER BY {col} DESC, {key} DESC LIMIT 1",
                        col = self.column,
                        table = self.table,
                    )
                };
                let row = run_query(&self.database, &self.s3_place(), &sql, &[], 1)
                    .await?
                    .into_iter()
                    .next();
                let mut cursor = serde_json::Map::new();
                let (max, max_key) = match row {
                    Some(mut r) => (
                        r.remove(CURSOR_ALIAS).unwrap_or(Value::Null),
                        r.remove(KEY_ALIAS),
                    ),
                    None => (Value::Null, None),
                };
                cursor.insert("last".into(), max);
                if let Some(k) = max_key {
                    cursor.insert("key".into(), k);
                }
                self.set_cursor(Value::Object(cursor));
                return Ok(false);
            }
            None => (
                serde_json::from_str(&self.start)
                    .unwrap_or_else(|_| Value::String(self.start.clone())),
                Value::Null,
            ),
        };

        // The bound on the cursor: `column > last`, or with a key and a
        // cursor that has one, `(column, key)` after `(last, last_key)`.
        // `last` null: the table was empty, so every row is new.
        let mut conditions = Vec::new();
        let mut params = Vec::new();
        if !last.is_null() {
            if !key.is_empty() && !last_key.is_null() {
                conditions.push(format!(
                    "({col} > {p1} OR ({col} = {p2} AND {key} > {p3}))",
                    col = self.column,
                    p1 = "?",
                    p2 = "?",
                    p3 = "?",
                ));
                params.extend([last.clone(), last, last_key]);
            } else {
                conditions.push(format!("{} > {}", self.column, "?"));
                params.push(last);
            }
        }
        conditions.extend(self.filter_sql());
        let where_sql = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let (key_select, key_order) = if key.is_empty() {
            (String::new(), String::new())
        } else {
            (format!(", {key} AS {KEY_ALIAS}"), format!(", {KEY_ALIAS}"))
        };
        let sql = format!(
            "SELECT {select}, {col} AS {CURSOR_ALIAS}{key_select} FROM {table}{where_sql} \
             ORDER BY {CURSOR_ALIAS}{key_order} LIMIT {limit}",
            select = self.select,
            col = self.column,
            table = self.table,
            limit = self.max_rows,
        );
        let mut rows = run_query(
            &self.database,
            &self.s3_place(),
            &sql,
            &params,
            self.max_rows,
        )
        .await?;
        let Some(newest) = rows.last().cloned() else {
            return Ok(false);
        };
        let mut cursor = serde_json::Map::new();
        cursor.insert(
            "last".into(),
            newest.get(CURSOR_ALIAS).cloned().unwrap_or(Value::Null),
        );
        if let Some(k) = newest.get(KEY_ALIAS) {
            cursor.insert("key".into(), k.clone());
        }
        for r in &mut rows {
            r.remove(CURSOR_ALIAS);
            r.remove(KEY_ALIAS);
        }
        self.set_cursor(Value::Object(cursor));
        self.set("row_count", rows.len() as u64);
        self.set(
            "rows",
            Value::Array(rows.into_iter().map(Value::Object).collect()),
        );
        Ok(true)
    }
}

impl Query {
    fn s3_place(&self) -> s3::S3Place {
        s3::S3Place {
            region: self.s3_region.clone(),
            endpoint: self.s3_endpoint.clone(),
        }
    }
}

impl Execute {
    fn s3_place(&self) -> s3::S3Place {
        s3::S3Place {
            region: self.s3_region.clone(),
            endpoint: self.s3_endpoint.clone(),
        }
    }
}

impl QueryToFile {
    fn s3_place(&self) -> s3::S3Place {
        s3::S3Place {
            region: self.s3_region.clone(),
            endpoint: self.s3_endpoint.clone(),
        }
    }
}

impl RowsPresent {
    fn s3_place(&self) -> s3::S3Place {
        s3::S3Place {
            region: self.s3_region.clone(),
            endpoint: self.s3_endpoint.clone(),
        }
    }
}

impl NewRows {
    fn s3_place(&self) -> s3::S3Place {
        s3::S3Place {
            region: self.s3_region.clone(),
            endpoint: self.s3_endpoint.clone(),
        }
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [Query, Execute, QueryToFile],
    trigger = [RowsPresent, NewRows],
);

#[cfg(test)]
mod tests;
