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

//! `query_to_file`: stream the rows of a query into a Parquet or CSV file.
//!
//! As in the postgres provider: the rows come as a stream, a blocking thread
//! writes them with `cloacina-tabular` through a bounded channel, and the
//! file is finished only when the last row is read.

use std::path::{Path, PathBuf};

use cloacina_constructor_contract::ConstructorError;
use cloacina_tabular::{Cell, Column, FileWriter, Format};
use mysql_async::Value as MyValue;
use mysql_async::prelude::Queryable;
use serde_json::Value;

use crate::convert;

/// Rows in flight between the query stream and the file writer.
const CHANNEL_ROWS: usize = 1024;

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
    let mut c = crate::client(connection).await?;
    let values = convert::params(sql_params);
    let stmt = crate::prepare(connection, &mut c, sql, values.len()).await?;

    // Check every column before any row is read or any file is made.
    let mut columns = Vec::new();
    let mut types = Vec::new();
    for col in stmt.columns().iter() {
        let ty = convert::file_type(col)
            .map_err(|e| ConstructorError::msg(format!("column `{}`: {e}", col.name_str())))?;
        columns.push(Column::new(col.name_str(), ty));
        types.push(ty);
    }
    let stmt_columns = stmt.columns().to_vec();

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

    let mut result = c
        .exec_iter(&stmt, crate::bind(values))
        .await
        .map_err(|e| crate::sql_error(connection, e))?;
    while let Some(row) = result
        .next()
        .await
        .map_err(|e| crate::sql_error(connection, e))?
    {
        let mut cells = Vec::with_capacity(types.len());
        for (i, ty) in types.iter().enumerate() {
            let v = row.as_ref(i).unwrap_or(&MyValue::NULL);
            cells.push(convert::file_cell(&stmt_columns[i], *ty, v).map_err(|e| {
                ConstructorError::msg(format!("column `{}`: {e}", stmt_columns[i].name_str()))
            })?);
        }
        if tx.send(Msg::Row(cells)).await.is_err() {
            // The writer stopped: its own error says why.
            break;
        }
    }
    drop(result);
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
