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

//! `cloacina-provider-postgres`: Postgres members for cloacina workflows
//! (COLLIERY-I-0696).
//!
//! - `query` runs SQL and puts the rows in the context.
//! - `execute` runs SQL and puts the count of rows changed in the context.
//! - `query_to_file` runs SQL and writes the rows to a Parquet or CSV file.
//! - `rows_present` is a trigger: it fires when a query returns rows.
//! - `new_rows` is a trigger: it fires on rows past the last value of a
//!   column that it saw, and keeps that value in its cursor.
//!
//! The provider is native: it runs on the agents of the tenant. A member reads
//! its credentials from the agent's environment (see the README). Grants are
//! advisory on a native provider.

// The macros emit wasm-guest glue that the host build does not use.
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg that the lint flags.
#![allow(unexpected_cfgs)]

pub mod conn;
pub mod convert;
pub mod file;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};
use futures_util::{TryStreamExt, pin_mut};
use serde_json::Value;

fn sql_error(connection: &str, e: impl std::fmt::Display) -> ConstructorError {
    ConstructorError::msg(format!("connection `{connection}`: {e}"))
}

/// The text of a database error, with its detail and hint when the server
/// sent them. `tokio_postgres::Error`'s own text is only "db error".
fn db_text(e: &tokio_postgres::Error) -> String {
    match e.as_db_error() {
        Some(db) => {
            let mut s = format!("{}: {}", db.severity(), db.message());
            if let Some(d) = db.detail() {
                s.push_str(&format!(" (detail: {d})"));
            }
            if let Some(h) = db.hint() {
                s.push_str(&format!(" (hint: {h})"));
            }
            s
        }
        None => error_chain(e),
    }
}

/// The text of an error and of each of its sources: `tokio_postgres::Error`
/// prints only its own kind ("error performing TLS handshake"), not why
/// (CLOACINA-T-1360).
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut s = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !s.contains(&text) {
            s.push_str(": ");
            s.push_str(&text);
        }
        source = cause.source();
    }
    if s.contains("UnknownIssuer") || s.contains("invalid peer certificate") {
        s.push_str(
            " (the server certificate is not trusted: set POSTGRES_<CONNECTION>_SSLROOTCERT \
             to the PEM file of its CA)",
        );
    }
    s
}

/// Gives a client from the pool of `connection`.
async fn client(connection: &str) -> Result<deadpool_postgres::Object, ConstructorError> {
    conn::pool(connection)?.get().await.map_err(|e| match e {
        deadpool_postgres::PoolError::Backend(pe) => sql_error(connection, db_text(&pe)),
        other => sql_error(connection, other),
    })
}

/// Runs `sql` and gives at most `max_rows` rows; one more row is an error.
pub async fn run_query(
    connection: &str,
    sql: &str,
    sql_params: &[Value],
    max_rows: u64,
) -> Result<Vec<serde_json::Map<String, Value>>, ConstructorError> {
    let client = client(connection).await?;
    let stmt = client
        .prepare_cached(sql)
        .await
        .map_err(|e| sql_error(connection, db_text(&e)))?;
    let params = convert::params(stmt.params(), sql_params)?;
    let stream = client
        .query_raw(
            &stmt,
            params
                .iter()
                .map(|p| p.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync)),
        )
        .await
        .map_err(|e| sql_error(connection, db_text(&e)))?;
    pin_mut!(stream);
    let mut rows = Vec::new();
    while let Some(row) = stream
        .try_next()
        .await
        .map_err(|e| sql_error(connection, db_text(&e)))?
    {
        if rows.len() as u64 >= max_rows {
            return Err(ConstructorError::msg(format!(
                "the query returned more than max_rows ({max_rows}) rows; \
                 add a LIMIT, raise max_rows, or use query_to_file"
            )));
        }
        rows.push(convert::row_to_json(&row)?);
    }
    Ok(rows)
}

/// Runs `sql` and gives the count of rows it changed.
pub async fn run_execute(
    connection: &str,
    sql: &str,
    sql_params: &[Value],
) -> Result<u64, ConstructorError> {
    let client = client(connection).await?;
    let stmt = client
        .prepare_cached(sql)
        .await
        .map_err(|e| sql_error(connection, db_text(&e)))?;
    let params = convert::params(stmt.params(), sql_params)?;
    let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = params
        .iter()
        .map(|p| p.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync))
        .collect();
    client
        .execute(&stmt, &refs)
        .await
        .map_err(|e| sql_error(connection, db_text(&e)))
}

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
/// Context out: `rows` (an array of objects, keyed by column name) and
/// `row_count`. A result with more than `max_rows` rows fails the task.
#[constructor(
    kind = task,
    name = "query",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Runs a Postgres query; puts `rows` and `row_count` in the context.",
    author = "cloacina"
)]
pub struct Query {
    /// The name of the connection: the variables are `POSTGRES_<CONNECTION>_*`.
    #[config]
    connection: String,
    /// The SQL. `$1`, `$2`, ... take the values of `sql_params`.
    #[config]
    sql: String,
    /// The most rows the task takes; one more fails the task. Default 1000.
    #[config(default = 1000)]
    max_rows: u64,
    /// The context key of the SQL parameters (a JSON array). Default
    /// `sql_params`.
    #[config(default = "sql_params")]
    params_key: String,
}

impl Query {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = params_at(&self.params_key, self.input(&self.params_key))?;
        let rows = run_query(&self.connection, &self.sql, &params, self.max_rows).await?;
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
    description = "Runs a Postgres statement; puts `rows_affected` in the context.",
    author = "cloacina"
)]
pub struct Execute {
    /// The name of the connection: the variables are `POSTGRES_<CONNECTION>_*`.
    #[config]
    connection: String,
    /// The SQL. `$1`, `$2`, ... take the values of `sql_params`.
    #[config]
    sql: String,
    /// The context key of the SQL parameters (a JSON array). Default
    /// `sql_params`.
    #[config(default = "sql_params")]
    params_key: String,
}

impl Execute {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = params_at(&self.params_key, self.input(&self.params_key))?;
        let n = run_execute(&self.connection, &self.sql, &params).await?;
        self.set("rows_affected", n);
        Ok(())
    }
}

/// Runs a query and writes its rows to a Parquet or CSV file. The context
/// gets the path and the row count, not the rows, so a large result does not
/// go into the context.
///
/// Context out: `file_path`, `row_count`.
#[constructor(
    kind = task,
    name = "query_to_file",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Runs a Postgres query and writes the rows to a Parquet or CSV file.",
    author = "cloacina"
)]
pub struct QueryToFile {
    /// The name of the connection: the variables are `POSTGRES_<CONNECTION>_*`.
    #[config]
    connection: String,
    /// The SQL. `$1`, `$2`, ... take the values of `sql_params`.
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
}

impl QueryToFile {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = params_at(&self.params_key, self.input(&self.params_key))?;
        let path = self
            .output_path
            .clone()
            .unwrap_or_else(|| self.path.clone());
        let written = file::run_query_to_file(
            &self.connection,
            &self.sql,
            &params,
            &self.format,
            std::path::Path::new(&path),
        )
        .await?;
        self.set("file_path", written.path.display().to_string());
        self.set("row_count", written.rows);
        Ok(())
    }
}

/// Fires when a query returns rows. The fire context gets `rows` and
/// `row_count`. A result with more than `max_rows` rows fails the poll.
///
/// It has no memory: it fires on each poll while the query returns rows.
/// For "rows since the last fire", use `new_rows`.
#[constructor(
    kind = trigger,
    name = "rows_present",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires when a Postgres query returns rows.",
    author = "cloacina"
)]
pub struct RowsPresent {
    /// The name of the connection: the variables are `POSTGRES_<CONNECTION>_*`.
    #[config]
    connection: String,
    /// The SQL, with no parameters.
    #[config]
    sql: String,
    /// The most rows one poll takes; one more fails the poll. Default 1000.
    #[config(default = 1000)]
    max_rows: u64,
}

impl RowsPresent {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        let rows = run_query(&self.connection, &self.sql, &[], self.max_rows).await?;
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
/// the trigger saw. The cursor keeps that value: `{"last": <value>}`.
///
/// - No cursor and `start` empty: the first poll stores the largest value
///   of `column` now, and does not fire. Later rows fire.
/// - No cursor and `start` set: rows above `start` fire. `start` is JSON
///   text when it parses as JSON (`0`), else a string (`2026-01-01T00:00:00Z`).
/// - One fire takes at most `max_rows` rows, in `column` order; the rest
///   fire on the next polls.
///
/// The fire context gets `rows` and `row_count`.
#[constructor(
    kind = trigger,
    name = "new_rows",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires on rows past the last value of a column that it saw.",
    author = "cloacina"
)]
pub struct NewRows {
    /// The name of the connection: the variables are `POSTGRES_<CONNECTION>_*`.
    #[config]
    connection: String,
    /// The table, as SQL: `orders` or `sales.orders`.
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
                let row = run_query(&self.connection, &sql, &[], 1)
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
                    p1 = "$1",
                    p2 = "$2",
                    p3 = "$3",
                ));
                params.extend([last.clone(), last, last_key]);
            } else {
                conditions.push(format!("{} > {}", self.column, "$1"));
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
        let mut rows = run_query(&self.connection, &sql, &params, self.max_rows).await?;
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

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [Query, Execute, QueryToFile],
    trigger = [RowsPresent, NewRows],
);

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tls_tests;
