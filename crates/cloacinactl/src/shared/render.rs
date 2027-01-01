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

//! Generic renderers of JSON values for list and object responses. The
//! table mode takes its columns from the keys of the first object. That is
//! enough for the simple lists of v1. Renderers for each type can come
//! later.

use serde_json::Value;

use crate::OutputFormat;
use crate::shared::error::CliError;

pub(crate) fn list(body: &Value, format: OutputFormat) -> Result<(), CliError> {
    // CLOACINA-T-0594 / API-03: every server list endpoint emits the
    // unified `{items: [...], total: N}` envelope. The CLI reads
    // `body.items`; a bare array is still accepted for backwards
    // compatibility with the (rare) endpoints that return a top-level
    // array. The old silent `body → body.<key>` fallback that swallowed
    // real data is removed — a non-list response now errors explicitly.
    let items: Vec<Value> = if let Some(arr) = body.get("items").and_then(|v| v.as_array()) {
        arr.clone()
    } else if let Some(arr) = body.as_array() {
        arr.clone()
    } else {
        return Err(CliError::UserError(format!(
            "list response is neither an `items` envelope nor a bare array: {}",
            body
        )));
    };
    match format {
        OutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&items)
                    .map_err(|e| CliError::UserError(e.to_string()))?
            );
        }
        OutputFormat::Yaml => {
            print!(
                "{}",
                serde_yaml::to_string(&items).map_err(|e| CliError::UserError(e.to_string()))?
            );
        }
        OutputFormat::Id => {
            for item in &items {
                if let Some(id) = item
                    .get("id")
                    .or_else(|| item.get("name"))
                    .and_then(|v| v.as_str())
                {
                    println!("{id}");
                }
            }
        }
        OutputFormat::Table => print!("{}", items_text(&items, cell_limit())),
    }
    Ok(())
}

pub(crate) fn object(body: &Value, format: OutputFormat) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(body)
                    .map_err(|e| CliError::UserError(e.to_string()))?
            );
        }
        OutputFormat::Yaml => {
            print!(
                "{}",
                serde_yaml::to_string(body).map_err(|e| CliError::UserError(e.to_string()))?
            );
        }
        OutputFormat::Id => {
            if let Some(id) = body
                .get("id")
                .or_else(|| body.get("name"))
                .and_then(|v| v.as_str())
            {
                println!("{id}");
            }
        }
        OutputFormat::Table => {
            if let Some(map) = body.as_object() {
                let width = map.keys().map(|k| k.len()).max().unwrap_or(0);
                for (k, v) in map {
                    let rendered = match v {
                        Value::String(s) => s.clone(),
                        _ => serde_json::to_string(v).unwrap_or_default(),
                    };
                    println!("{:<width$}  {}", k, rendered, width = width);
                }
            } else {
                println!("{body}");
            }
        }
    }
    Ok(())
}

/// The longest cell of the generic table on a terminal. A UUID, an RFC 3339
/// time and a namespaced task name fit. Output that is not a terminal (a
/// pipe, a file) gets each cell in full.
const TERMINAL_CELL_MAX: usize = 48;

/// The cell limit of this run: [`TERMINAL_CELL_MAX`] on a terminal, none
/// elsewhere.
pub(crate) fn cell_limit() -> Option<usize> {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal().then_some(TERMINAL_CELL_MAX)
}

/// The table of a list with no columns of its own. The columns come from the
/// keys of the first row. The server leaves out the priority of a row that has
/// none, so a later row can add that column.
fn items_text(items: &[Value], limit: Option<usize>) -> String {
    if items.is_empty() {
        return "No items.\n".to_string();
    }
    let first = items[0].as_object().cloned().unwrap_or_default();
    let mut columns: Vec<String> = first.keys().cloned().collect();
    let priority = "priority".to_string();
    if !columns.contains(&priority) && items.iter().any(|item| item.get(&priority).is_some()) {
        columns.push(priority);
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            columns
                .iter()
                .map(|c| match (c.as_str(), item.get(c)) {
                    ("priority", value) => priority_text(value),
                    (_, value) => value.map(cell_text).unwrap_or_default(),
                })
                .collect()
        })
        .collect();
    let headers: Vec<String> = columns.iter().map(|c| c.to_uppercase()).collect();
    table_text(&headers, &rows, limit)
}

/// The priority of a row (CLOACINA-T-1718): the given number, and the asked
/// one when it is different. `-` when the row has none.
pub(crate) fn priority_text(priority: Option<&Value>) -> String {
    let number = |key: &str| priority.and_then(|p| p.get(key)).and_then(Value::as_u64);
    match (number("given"), number("asked")) {
        (Some(given), Some(asked)) if asked != given => format!("{given} (asked {asked})"),
        (Some(given), _) => given.to_string(),
        (None, _) => "-".to_string(),
    }
}

/// The text of one cell: a string as it is, another value as JSON.
pub(crate) fn cell_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        _ => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// A table with a header line. Each column is as wide as its longest cell
/// (CLOACINA-T-1612), so a cell is cut only at `limit`.
pub(crate) fn table_text(headers: &[String], rows: &[Vec<String>], limit: Option<usize>) -> String {
    let cut = |cell: &String| match limit {
        Some(max) => truncate(cell, max),
        None => cell.clone(),
    };
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(cut).collect())
        .collect();
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(i, header)| {
            rows.iter()
                .filter_map(|row| row.get(i))
                .map(|cell| cell.chars().count())
                .chain([header.chars().count()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cells: &[String]| {
        let text: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(cell, w)| format!("{:<w$}", cell, w = *w))
            .collect();
        format!("{}\n", text.join("  ").trim_end())
    };
    let mut out = line(headers);
    for row in &rows {
        out.push_str(&line(row));
    }
    out
}

/// `s`, cut to `max` characters with `…` at the end when it is longer.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let kept: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{kept}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(cells: &[&str]) -> Vec<String> {
        cells.iter().map(|c| c.to_string()).collect()
    }

    /// CLOACINA-T-1612: a column is as wide as its longest cell. The table
    /// cut each cell to the width of its header before.
    #[test]
    fn a_column_is_as_wide_as_its_longest_cell() {
        let headers = strings(&["ID", "EVENT_TYPE"]);
        let rows = vec![
            strings(&[
                "7d8e9f0a-1b2c-3d4e-5f60-718293a4b5c6",
                "task_retry_scheduled",
            ]),
            strings(&["1", "task_failed"]),
        ];
        assert_eq!(
            table_text(&headers, &rows, None),
            "ID                                    EVENT_TYPE\n\
             7d8e9f0a-1b2c-3d4e-5f60-718293a4b5c6  task_retry_scheduled\n\
             1                                     task_failed\n"
        );
    }

    /// CLOACINA-T-1718: `backfill list` and `instance list` have an object in
    /// the priority of a row, and no key for a row with no priority.
    #[test]
    fn the_priority_of_a_row_is_a_number() {
        let items = [
            serde_json::json!({"id": "a"}),
            serde_json::json!({"id": "b", "priority": {"asked": 7, "given": 3}}),
            serde_json::json!({"id": "c", "priority": {"asked": 4, "given": 4}}),
        ];
        assert_eq!(
            items_text(&items, None),
            "ID  PRIORITY\na   -\nb   3 (asked 7)\nc   4\n"
        );
        assert_eq!(items_text(&items[..1], None), "ID\na\n");
        assert_eq!(items_text(&[], None), "No items.\n");
    }

    #[test]
    fn a_cell_is_cut_only_at_the_limit() {
        let headers = strings(&["DATA"]);
        let rows = vec![strings(&["abcdefghij"]), strings(&["é–é–é–é–"])];
        assert_eq!(
            table_text(&headers, &rows, Some(6)),
            "DATA\nabcde…\né–é–é…\n"
        );
        assert_eq!(truncate("abc", 3), "abc");
    }
}
