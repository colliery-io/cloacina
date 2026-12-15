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

//! One poll of the `new_rows` trigger: the SQL, the cursor and the rows that
//! fire.
//!
//! The trigger fires on the rows of a table whose `column` is above the last
//! value that it saw. The cursor keeps that value: `{"last": <value>}`, and
//! with a `key`, `{"last": <value>, "key": <key>}`.
//!
//! - No cursor and no `start`: the first poll stores the largest value (and
//!   its key) and does not fire.
//! - No cursor and `start` set: rows above `start` fire. `start` is JSON when
//!   it parses as JSON (`0`), else a string (`2026-01-01T00:00:00Z`).
//! - One fire takes at most `max_rows` rows, in `column` order.
//!
//! The provider runs the SQL with its own driver. [`Spec::poll`] gives it the
//! SQL, the parameters and the row limit, and gives back a [`Polled`].

use std::future::Future;

use serde_json::{Map, Value};

/// The column alias that carries the cursor value of each row.
pub const CURSOR_ALIAS: &str = "__cloacina_cursor";
/// The column alias that carries the key value of each row.
pub const KEY_ALIAS: &str = "__cloacina_key";

/// How the SQL of a database marks a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placeholders {
    /// `?` for each parameter (MySQL, DuckDB).
    Question,
    /// `$1`, `$2` and so on (Postgres).
    Numbered,
}

impl Placeholders {
    /// The mark of parameter `n` (from 1).
    fn mark(self, n: usize) -> String {
        match self {
            Placeholders::Question => "?".to_string(),
            Placeholders::Numbered => format!("${n}"),
        }
    }
}

/// The config of one `new_rows` member.
#[derive(Clone, Copy, Debug)]
pub struct Spec<'a> {
    /// The table, as SQL.
    pub table: &'a str,
    /// The column that only goes up.
    pub column: &'a str,
    /// The select list of the rows in the fire context.
    pub select: &'a str,
    /// A SQL condition that the rows must also meet; empty for none.
    pub filter: &'a str,
    /// The value to start above; empty for the largest value at the first poll.
    pub start: &'a str,
    /// The most rows that one fire takes.
    pub max_rows: u64,
    /// A column that orders rows with one `column` value; empty for none.
    pub key: &'a str,
    /// The parameter marks of the database.
    pub placeholders: Placeholders,
}

/// What one poll gives the member to do.
#[derive(Debug, PartialEq)]
pub struct Polled {
    /// True when the trigger fires.
    pub fire: bool,
    /// The new cursor to store. `None`: keep the cursor of the poll.
    pub cursor: Option<Value>,
    /// The keys to set in the fire context, in order: `row_count`, then
    /// `rows`. Empty when the trigger does not fire.
    pub context: Vec<(&'static str, Value)>,
}

impl Spec<'_> {
    fn filter_sql(&self) -> Option<String> {
        if self.filter.trim().is_empty() {
            None
        } else {
            Some(format!("({})", self.filter))
        }
    }

    /// Runs one poll. `cursor` is the cursor that the poll got. `run` runs a
    /// query with its parameters and a row limit, and gives the rows.
    ///
    /// # Errors
    ///
    /// The error of `run`. A failed poll gives no new cursor.
    pub async fn poll<F, Fut, E>(&self, cursor: Option<Value>, mut run: F) -> Result<Polled, E>
    where
        F: FnMut(String, Vec<Value>, u64) -> Fut,
        Fut: Future<Output = Result<Vec<Map<String, Value>>, E>>,
    {
        let key = self.key.trim();
        let (last, last_key) = match cursor {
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
                let row = run(sql, Vec::new(), 1).await?.into_iter().next();
                let mut cursor = Map::new();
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
                return Ok(Polled {
                    fire: false,
                    cursor: Some(Value::Object(cursor)),
                    context: Vec::new(),
                });
            }
            None => (
                serde_json::from_str(self.start)
                    .unwrap_or_else(|_| Value::String(self.start.to_string())),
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
                    p1 = self.placeholders.mark(1),
                    p2 = self.placeholders.mark(2),
                    p3 = self.placeholders.mark(3),
                ));
                params.extend([last.clone(), last, last_key]);
            } else {
                conditions.push(format!("{} > {}", self.column, self.placeholders.mark(1)));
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
        let mut rows = run(sql, params, self.max_rows).await?;
        let Some(newest) = rows.last().cloned() else {
            return Ok(Polled {
                fire: false,
                cursor: None,
                context: Vec::new(),
            });
        };
        let mut cursor = Map::new();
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
        Ok(Polled {
            fire: true,
            cursor: Some(Value::Object(cursor)),
            context: vec![
                ("row_count", Value::from(rows.len() as u64)),
                (
                    "rows",
                    Value::Array(rows.into_iter().map(Value::Object).collect()),
                ),
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A call of `run`: the SQL, the parameters and the row limit.
    type Call = (String, Vec<Value>, u64);

    fn spec(start: &'static str, key: &'static str, placeholders: Placeholders) -> Spec<'static> {
        Spec {
            table: "orders",
            column: "id",
            select: "id, name",
            filter: "",
            start,
            max_rows: 2,
            key,
            placeholders,
        }
    }

    /// Polls with `rows` as the answer of each query, and gives the poll and
    /// the calls of `run`.
    async fn poll_with(
        s: &Spec<'_>,
        cursor: Option<Value>,
        rows: Vec<Map<String, Value>>,
    ) -> (Result<Polled, String>, Vec<Call>) {
        let mut calls = Vec::new();
        let out = s
            .poll(cursor, |sql, params, limit| {
                calls.push((sql, params, limit));
                let rows = rows.clone();
                async move { Ok(rows) }
            })
            .await;
        (out, calls)
    }

    fn row(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[tokio::test]
    async fn the_first_poll_stores_the_largest_value_and_does_not_fire() {
        let s = spec("", "", Placeholders::Question);
        let (out, calls) = poll_with(&s, None, vec![row(json!({ "__cloacina_cursor": 3 }))]).await;
        assert_eq!(
            out.unwrap(),
            Polled {
                fire: false,
                cursor: Some(json!({ "last": 3 })),
                context: vec![],
            }
        );
        assert_eq!(
            calls,
            [(
                "SELECT max(id) AS __cloacina_cursor FROM orders".to_string(),
                vec![],
                1
            )]
        );
    }

    #[tokio::test]
    async fn the_first_poll_on_an_empty_table_stores_null() {
        let s = spec("", "", Placeholders::Question);
        let (out, _) = poll_with(&s, None, vec![]).await;
        assert_eq!(out.unwrap().cursor, Some(json!({ "last": null })));
    }

    #[tokio::test]
    async fn the_first_poll_with_a_key_and_a_filter_reads_the_last_row() {
        let mut s = spec("", "seq", Placeholders::Numbered);
        s.filter = "id > 0";
        let (out, calls) = poll_with(
            &s,
            None,
            vec![row(json!({ "__cloacina_cursor": 3, "__cloacina_key": 7 }))],
        )
        .await;
        assert_eq!(out.unwrap().cursor, Some(json!({ "last": 3, "key": 7 })));
        assert_eq!(
            calls[0].0,
            "SELECT id AS __cloacina_cursor, seq AS __cloacina_key FROM orders WHERE (id > 0) \
             ORDER BY id DESC, seq DESC LIMIT 1"
        );
    }

    #[tokio::test]
    async fn a_cursor_binds_last_and_the_rows_fire_without_the_aliases() {
        let s = spec("", "", Placeholders::Numbered);
        let (out, calls) = poll_with(
            &s,
            Some(json!({ "last": 3 })),
            vec![
                row(json!({ "id": 4, "__cloacina_cursor": 4 })),
                row(json!({ "id": 5, "__cloacina_cursor": 5 })),
            ],
        )
        .await;
        assert_eq!(
            out.unwrap(),
            Polled {
                fire: true,
                cursor: Some(json!({ "last": 5 })),
                context: vec![
                    ("row_count", json!(2)),
                    ("rows", json!([{ "id": 4 }, { "id": 5 }])),
                ],
            }
        );
        assert_eq!(
            calls,
            [(
                "SELECT id, name, id AS __cloacina_cursor FROM orders WHERE id > $1 \
                 ORDER BY __cloacina_cursor LIMIT 2"
                    .to_string(),
                vec![json!(3)],
                2
            )]
        );
    }

    #[tokio::test]
    async fn no_new_rows_keeps_the_cursor() {
        let s = spec("", "", Placeholders::Question);
        let (out, _) = poll_with(&s, Some(json!({ "last": 3 })), vec![]).await;
        assert_eq!(
            out.unwrap(),
            Polled {
                fire: false,
                cursor: None,
                context: vec![],
            }
        );
    }

    #[tokio::test]
    async fn a_key_cursor_binds_last_twice_and_the_key() {
        let mut s = spec("", "seq", Placeholders::Question);
        s.filter = "id % 2 = 0";
        let (out, calls) = poll_with(
            &s,
            Some(json!({ "last": 3, "key": 7 })),
            vec![row(
                json!({ "id": 4, "__cloacina_cursor": 4, "__cloacina_key": 1 }),
            )],
        )
        .await;
        assert_eq!(out.unwrap().cursor, Some(json!({ "last": 4, "key": 1 })));
        assert_eq!(
            calls,
            [(
                "SELECT id, name, id AS __cloacina_cursor, seq AS __cloacina_key FROM orders \
                 WHERE (id > ? OR (id = ? AND seq > ?)) AND (id % 2 = 0) \
                 ORDER BY __cloacina_cursor, __cloacina_key LIMIT 2"
                    .to_string(),
                vec![json!(3), json!(3), json!(7)],
                2
            )]
        );
    }

    #[tokio::test]
    async fn a_cursor_with_no_key_compares_the_column_once() {
        let s = spec("", "seq", Placeholders::Numbered);
        let (_, calls) = poll_with(&s, Some(json!({ "last": 3 })), vec![]).await;
        assert!(
            calls[0].0.contains("WHERE id > $1 ORDER BY"),
            "{}",
            calls[0].0
        );
        assert_eq!(calls[0].1, vec![json!(3)]);
    }

    #[tokio::test]
    async fn a_null_last_selects_every_row() {
        let s = spec("", "", Placeholders::Question);
        let (_, calls) = poll_with(&s, Some(json!({ "last": null })), vec![]).await;
        assert_eq!(
            calls[0].0,
            "SELECT id, name, id AS __cloacina_cursor FROM orders \
             ORDER BY __cloacina_cursor LIMIT 2"
        );
        assert!(calls[0].1.is_empty());
    }

    #[tokio::test]
    async fn start_is_json_when_it_parses_else_a_string() {
        let (_, calls) = poll_with(&spec("1", "", Placeholders::Question), None, vec![]).await;
        assert_eq!(calls[0].1, vec![json!(1)]);
        let (_, calls) = poll_with(
            &spec("2026-01-01T00:00:00Z", "", Placeholders::Question),
            None,
            vec![],
        )
        .await;
        assert_eq!(calls[0].1, vec![json!("2026-01-01T00:00:00Z")]);
    }

    #[tokio::test]
    async fn an_error_of_run_is_the_error_of_the_poll() {
        let s = spec("", "", Placeholders::Question);
        let out = s
            .poll(Some(json!({ "last": 1 })), |_, _, _| async {
                Err::<Vec<Map<String, Value>>, _>("no table".to_string())
            })
            .await;
        assert_eq!(out.unwrap_err(), "no table");
    }
}
