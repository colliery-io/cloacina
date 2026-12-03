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
        None => e.to_string(),
    }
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
    /// The most rows the task takes; one more fails the task.
    #[config]
    max_rows: u64,
    /// The values of the parameters, in order.
    #[param(optional)]
    sql_params: Option<Vec<Value>>,
}

impl Query {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = self.sql_params.clone().unwrap_or_default();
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
    /// The values of the parameters, in order.
    #[param(optional)]
    sql_params: Option<Vec<Value>>,
}

impl Execute {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = self.sql_params.clone().unwrap_or_default();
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
    /// The values of the parameters, in order.
    #[param(optional)]
    sql_params: Option<Vec<Value>>,
    /// A path for this run, in place of `path`.
    #[param(optional)]
    output_path: Option<String>,
}

impl QueryToFile {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let params = self.sql_params.clone().unwrap_or_default();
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

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [Query, Execute, QueryToFile],
);

#[cfg(test)]
mod tests;
