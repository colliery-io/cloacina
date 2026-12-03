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

//! `query_to_file`: stream the rows of a query into a Parquet or CSV file
//! (CLOACINA-T-1330).
//!
//! The rows come from the server as a stream. A blocking thread writes them
//! with `cloacina-tabular`, so the file writes do not hold the provider's
//! async runtime. A bounded channel between the two keeps memory small.

use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use cloacina_constructor_contract::ConstructorError;
use cloacina_tabular::{Cell, Column, ColumnType, FileWriter, Format};
use futures_util::{TryStreamExt, pin_mut};
use serde_json::Value;
use tokio_postgres::Row;
use tokio_postgres::types::Type;

use crate::convert::{self, Numeric};

/// Rows in flight between the query stream and the file writer.
const CHANNEL_ROWS: usize = 1024;

/// The file column type of a Postgres type, or `None` when it has no map.
fn column_type(ty: &Type) -> Option<ColumnType> {
    Some(match *ty {
        Type::BOOL => ColumnType::Bool,
        Type::CHAR | Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => ColumnType::Int64,
        Type::FLOAT4 | Type::FLOAT8 => ColumnType::Float64,
        Type::NUMERIC
        | Type::TEXT
        | Type::VARCHAR
        | Type::BPCHAR
        | Type::NAME
        | Type::UNKNOWN
        | Type::JSON
        | Type::JSONB
        | Type::UUID => ColumnType::Text,
        Type::BYTEA => ColumnType::Bytes,
        Type::DATE => ColumnType::Date,
        Type::TIME => ColumnType::Time,
        Type::TIMESTAMP => ColumnType::Timestamp,
        Type::TIMESTAMPTZ => ColumnType::TimestampTz,
        _ => return None,
    })
}

fn cell(row: &Row, i: usize, ty: &Type) -> Result<Cell, String> {
    fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
        row: &'a Row,
        i: usize,
    ) -> Result<Option<T>, String> {
        row.try_get::<_, Option<T>>(i).map_err(|e| e.to_string())
    }
    let c = match *ty {
        Type::BOOL => get::<bool>(row, i)?.map(Cell::Bool),
        Type::CHAR => get::<i8>(row, i)?.map(|v| Cell::Int64(v.into())),
        Type::INT2 => get::<i16>(row, i)?.map(|v| Cell::Int64(v.into())),
        Type::INT4 => get::<i32>(row, i)?.map(|v| Cell::Int64(v.into())),
        Type::INT8 => get::<i64>(row, i)?.map(Cell::Int64),
        Type::OID => get::<u32>(row, i)?.map(|v| Cell::Int64(v.into())),
        Type::FLOAT4 => get::<f32>(row, i)?.map(|v| Cell::Float64(v.into())),
        Type::FLOAT8 => get::<f64>(row, i)?.map(Cell::Float64),
        Type::NUMERIC => get::<Numeric>(row, i)?.map(|n| Cell::Text(n.0)),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            get::<String>(row, i)?.map(Cell::Text)
        }
        Type::JSON | Type::JSONB => get::<Value>(row, i)?.map(|v| Cell::Text(v.to_string())),
        Type::UUID => get::<uuid::Uuid>(row, i)?.map(|u| Cell::Text(u.to_string())),
        Type::BYTEA => get::<Vec<u8>>(row, i)?.map(Cell::Bytes),
        Type::DATE => get::<NaiveDate>(row, i)?.map(Cell::Date),
        Type::TIME => get::<NaiveTime>(row, i)?.map(Cell::Time),
        Type::TIMESTAMP => get::<NaiveDateTime>(row, i)?.map(Cell::Timestamp),
        Type::TIMESTAMPTZ => get::<DateTime<Utc>>(row, i)?.map(Cell::TimestampTz),
        _ => return Err(format!("type {} has no file type", ty.name())),
    };
    Ok(c.unwrap_or(Cell::Null))
}

enum Msg {
    Row(Vec<Cell>),
    Done,
}

/// What `query_to_file` wrote.
pub struct Written {
    pub path: PathBuf,
    pub rows: u64,
}

/// Runs `sql` and writes every row to `path` in `format`.
pub async fn run_query_to_file(
    connection: &str,
    sql: &str,
    sql_params: &[Value],
    format: &str,
    path: &Path,
) -> Result<Written, ConstructorError> {
    let format: Format = format
        .parse()
        .map_err(|e: cloacina_tabular::TabularError| ConstructorError::msg(e.to_string()))?;
    let client = crate::client(connection).await?;
    let stmt = client
        .prepare_cached(sql)
        .await
        .map_err(|e| crate::sql_error(connection, crate::db_text(&e)))?;

    // Check every column before any row is read or any file is made.
    let mut columns = Vec::with_capacity(stmt.columns().len());
    let mut types = Vec::with_capacity(stmt.columns().len());
    for col in stmt.columns() {
        let ty = column_type(col.type_()).ok_or_else(|| {
            ConstructorError::msg(format!(
                "column `{}`: type {} has no file type; cast it in the SQL, for example `{}::text`",
                col.name(),
                col.type_().name(),
                col.name()
            ))
        })?;
        columns.push(Column::new(col.name(), ty));
        types.push(col.type_().clone());
    }

    let params = convert::params(stmt.params(), sql_params)?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Msg>(CHANNEL_ROWS);
    let target = path.to_path_buf();
    let writer = tokio::task::spawn_blocking(move || -> Result<u64, String> {
        let mut w = FileWriter::create(&target, format, columns).map_err(|e| e.to_string())?;
        while let Some(msg) = rx.blocking_recv() {
            match msg {
                Msg::Row(row) => w.write_row(row).map_err(|e| e.to_string())?,
                Msg::Done => return w.finish().map_err(|e| e.to_string()),
            }
        }
        // The channel closed with no `Done`: the read failed or the call was
        // dropped. Dropping the writer removes its temporary file.
        Err("the query stopped before its last row".into())
    });

    let read = async {
        let stream = client
            .query_raw(
                &stmt,
                params
                    .iter()
                    .map(|p| p.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync)),
            )
            .await
            .map_err(|e| crate::sql_error(connection, crate::db_text(&e)))?;
        pin_mut!(stream);
        while let Some(row) = stream
            .try_next()
            .await
            .map_err(|e| crate::sql_error(connection, crate::db_text(&e)))?
        {
            let mut cells = Vec::with_capacity(types.len());
            for (i, ty) in types.iter().enumerate() {
                cells.push(cell(&row, i, ty).map_err(|e| {
                    ConstructorError::msg(format!("column `{}`: {e}", row.columns()[i].name()))
                })?);
            }
            if tx.send(Msg::Row(cells)).await.is_err() {
                // The writer stopped: its own error says why.
                break;
            }
        }
        Ok::<(), ConstructorError>(())
    };
    // A failed read closes the channel with no `Done`, so no file is made.
    read.await?;
    // The writer may have stopped on its own error; then this send fails and
    // the writer's result below says why.
    let _ = tx.send(Msg::Done).await;
    drop(tx);
    let rows = writer
        .await
        .map_err(|e| ConstructorError::msg(format!("write {}: {e}", path.display())))?
        .map_err(ConstructorError::msg)?;
    Ok(Written {
        path: path.to_path_buf(),
        rows,
    })
}
