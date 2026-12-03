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

//! JSON values to MySQL parameters, and MySQL values to JSON and to file
//! cells. The type map is in the README.
//!
//! MySQL does not tell the client the types of the parameters, so a JSON
//! value binds by its own kind: a number as a number, a string as a string.
//! The server converts it to the type of the column.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use cloacina_constructor_contract::ConstructorError;
use cloacina_tabular::{Cell, ColumnType};
use mysql_async::consts::{ColumnFlags, ColumnType as My};
use mysql_async::{Column, Row, Value as MyValue};
use serde_json::{Map, Value};

/// The character set number of binary strings.
const BINARY_CHARSET: u16 = 63;

/// Converts the JSON parameters to MySQL values.
pub fn params(values: &[Value]) -> Vec<MyValue> {
    values.iter().map(param).collect()
}

fn param(v: &Value) -> MyValue {
    match v {
        Value::Null => MyValue::NULL,
        Value::Bool(b) => MyValue::Int(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                MyValue::Int(i)
            } else if let Some(u) = n.as_u64() {
                MyValue::UInt(u)
            } else {
                MyValue::Double(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(s) => MyValue::Bytes(s.as_bytes().to_vec()),
        other => MyValue::Bytes(other.to_string().into_bytes()),
    }
}

/// A cursor value of `new_rows`, bound for a comparison with its column. A
/// time in the form this provider writes (`...Z` for a TIMESTAMP) binds as a
/// date value, so the comparison does not depend on how the server reads text.
pub fn cursor_param(v: &Value) -> MyValue {
    if let Value::String(s) = v {
        let naive = s.strip_suffix('Z').unwrap_or(s);
        if let Ok(t) = NaiveDateTime::parse_from_str(naive, "%Y-%m-%dT%H:%M:%S%.f") {
            use chrono::{Datelike, Timelike};
            return MyValue::Date(
                t.year() as u16,
                t.month() as u8,
                t.day() as u8,
                t.hour() as u8,
                t.minute() as u8,
                t.second() as u8,
                t.nanosecond() / 1_000,
            );
        }
    }
    param(v)
}

fn is_binary(col: &Column) -> bool {
    col.character_set() == BINARY_CHARSET
}

fn is_text_type(t: My) -> bool {
    matches!(
        t,
        My::MYSQL_TYPE_VARCHAR
            | My::MYSQL_TYPE_VAR_STRING
            | My::MYSQL_TYPE_STRING
            | My::MYSQL_TYPE_TINY_BLOB
            | My::MYSQL_TYPE_MEDIUM_BLOB
            | My::MYSQL_TYPE_LONG_BLOB
            | My::MYSQL_TYPE_BLOB
            | My::MYSQL_TYPE_ENUM
            | My::MYSQL_TYPE_SET
    )
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + 2 * bytes.len());
    s.push_str("\\x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn date_parts(v: &MyValue) -> Option<NaiveDateTime> {
    if let MyValue::Date(y, mo, d, h, mi, s, us) = v {
        NaiveDate::from_ymd_opt((*y).into(), (*mo).into(), (*d).into())?.and_hms_micro_opt(
            (*h).into(),
            (*mi).into(),
            (*s).into(),
            *us,
        )
    } else {
        None
    }
}

/// A MySQL TIME, which can be negative or above 24 hours: `[-]HH:MM:SS[.ffffff]`.
fn time_text(v: &MyValue) -> Option<String> {
    if let MyValue::Time(neg, days, h, m, s, us) = v {
        let hours = u64::from(*days) * 24 + u64::from(*h);
        let mut out = format!(
            "{}{:02}:{:02}:{:02}",
            if *neg { "-" } else { "" },
            hours,
            m,
            s
        );
        if *us != 0 {
            // The same fraction form as a Postgres `time`: 3, 6 digits.
            let t = NaiveTime::from_hms_micro_opt(0, 0, 0, *us).unwrap();
            out.push_str(&t.format("%.f").to_string());
        }
        Some(out)
    } else {
        None
    }
}

fn bits(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b))
}

fn unsupported(col: &Column) -> String {
    format!(
        "type {:?} is not supported; cast it in the SQL, for example `CAST({} AS CHAR)`",
        col.column_type(),
        col.name_str()
    )
}

/// One value as JSON.
fn cell_json(col: &Column, v: &MyValue) -> Result<Value, String> {
    let t = col.column_type();
    Ok(match v {
        MyValue::NULL => Value::Null,
        MyValue::Int(i) => Value::from(*i),
        MyValue::UInt(u) => Value::from(*u),
        MyValue::Float(f) => Value::from(f64::from(*f)),
        MyValue::Double(f) => Value::from(*f),
        MyValue::Date(..) => {
            let dt = date_parts(v).ok_or("a date out of range")?;
            match t {
                My::MYSQL_TYPE_DATE | My::MYSQL_TYPE_NEWDATE => {
                    Value::from(dt.date().format("%Y-%m-%d").to_string())
                }
                My::MYSQL_TYPE_TIMESTAMP | My::MYSQL_TYPE_TIMESTAMP2 => {
                    Value::from(format!("{}Z", dt.format("%Y-%m-%dT%H:%M:%S%.f")))
                }
                _ => Value::from(dt.format("%Y-%m-%dT%H:%M:%S%.f").to_string()),
            }
        }
        MyValue::Time(..) => Value::from(time_text(v).unwrap()),
        MyValue::Bytes(b) => match t {
            My::MYSQL_TYPE_JSON => serde_json::from_slice(b).map_err(|e| e.to_string())?,
            My::MYSQL_TYPE_DECIMAL | My::MYSQL_TYPE_NEWDECIMAL => {
                Value::from(String::from_utf8_lossy(b).into_owned())
            }
            My::MYSQL_TYPE_BIT => Value::from(bits(b)),
            _ if is_text_type(t) && is_binary(col) => Value::from(hex(b)),
            _ if is_text_type(t) => Value::from(
                String::from_utf8(b.clone()).map_err(|_| "text that is not UTF-8".to_string())?,
            ),
            _ => return Err(unsupported(col)),
        },
    })
}

/// Converts one row to a JSON object, keyed by column name.
pub fn row_to_json(row: &Row) -> Result<Map<String, Value>, ConstructorError> {
    let cols = row.columns_ref();
    let mut out = Map::with_capacity(cols.len());
    for (i, col) in cols.iter().enumerate() {
        let v = row.as_ref(i).unwrap_or(&MyValue::NULL);
        let j = cell_json(col, v)
            .map_err(|e| ConstructorError::msg(format!("column `{}`: {e}", col.name_str())))?;
        out.insert(col.name_str().into_owned(), j);
    }
    Ok(out)
}

/// The file column type of a MySQL column, or an error that names it.
pub fn file_type(col: &Column) -> Result<ColumnType, String> {
    let unsigned = col.flags().contains(ColumnFlags::UNSIGNED_FLAG);
    Ok(match col.column_type() {
        My::MYSQL_TYPE_LONGLONG if unsigned => ColumnType::UInt64,
        My::MYSQL_TYPE_TINY
        | My::MYSQL_TYPE_SHORT
        | My::MYSQL_TYPE_LONG
        | My::MYSQL_TYPE_INT24
        | My::MYSQL_TYPE_LONGLONG
        | My::MYSQL_TYPE_YEAR => ColumnType::Int64,
        My::MYSQL_TYPE_BIT => ColumnType::UInt64,
        My::MYSQL_TYPE_FLOAT | My::MYSQL_TYPE_DOUBLE => ColumnType::Float64,
        My::MYSQL_TYPE_DECIMAL | My::MYSQL_TYPE_NEWDECIMAL | My::MYSQL_TYPE_JSON => {
            ColumnType::Text
        }
        My::MYSQL_TYPE_TIME | My::MYSQL_TYPE_TIME2 => ColumnType::Text,
        My::MYSQL_TYPE_DATE | My::MYSQL_TYPE_NEWDATE => ColumnType::Date,
        My::MYSQL_TYPE_DATETIME | My::MYSQL_TYPE_DATETIME2 => ColumnType::Timestamp,
        My::MYSQL_TYPE_TIMESTAMP | My::MYSQL_TYPE_TIMESTAMP2 => ColumnType::TimestampTz,
        t if is_text_type(t) && is_binary(col) => ColumnType::Bytes,
        t if is_text_type(t) => ColumnType::Text,
        _ => return Err(unsupported(col)),
    })
}

/// One value as a file cell of type `ty` (from [`file_type`]).
pub fn file_cell(col: &Column, ty: ColumnType, v: &MyValue) -> Result<Cell, String> {
    if matches!(v, MyValue::NULL) {
        return Ok(Cell::Null);
    }
    Ok(match ty {
        ColumnType::Int64 => match v {
            MyValue::Int(i) => Cell::Int64(*i),
            MyValue::UInt(u) => Cell::Int64(i64::try_from(*u).map_err(|e| e.to_string())?),
            _ => return Err(format!("unexpected value {v:?}")),
        },
        ColumnType::UInt64 => match v {
            MyValue::UInt(u) => Cell::UInt64(*u),
            MyValue::Int(i) => Cell::UInt64(u64::try_from(*i).map_err(|e| e.to_string())?),
            MyValue::Bytes(b) => Cell::UInt64(bits(b)),
            _ => return Err(format!("unexpected value {v:?}")),
        },
        ColumnType::Float64 => match v {
            MyValue::Float(f) => Cell::Float64(f64::from(*f)),
            MyValue::Double(f) => Cell::Float64(*f),
            _ => return Err(format!("unexpected value {v:?}")),
        },
        ColumnType::Date => Cell::Date(date_parts(v).ok_or("a date out of range")?.date()),
        ColumnType::Timestamp => Cell::Timestamp(date_parts(v).ok_or("a date out of range")?),
        ColumnType::TimestampTz => {
            Cell::TimestampTz(date_parts(v).ok_or("a date out of range")?.and_utc())
        }
        ColumnType::Bytes => match v {
            MyValue::Bytes(b) => Cell::Bytes(b.clone()),
            _ => return Err(format!("unexpected value {v:?}")),
        },
        ColumnType::Text => match cell_json(col, v)? {
            Value::String(s) => Cell::Text(s),
            other => Cell::Text(other.to_string()),
        },
        other => return Err(format!("no cell of type {other:?}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_params_bind_by_their_kind() {
        assert_eq!(param(&Value::Null), MyValue::NULL);
        assert_eq!(param(&serde_json::json!(true)), MyValue::Int(1));
        assert_eq!(param(&serde_json::json!(-3)), MyValue::Int(-3));
        assert_eq!(param(&serde_json::json!(u64::MAX)), MyValue::UInt(u64::MAX));
        assert_eq!(param(&serde_json::json!(2.5)), MyValue::Double(2.5));
        assert_eq!(
            param(&serde_json::json!("a")),
            MyValue::Bytes(b"a".to_vec())
        );
        assert_eq!(
            param(&serde_json::json!({ "k": 1 })),
            MyValue::Bytes(br#"{"k":1}"#.to_vec())
        );
    }

    #[test]
    fn a_time_cursor_binds_as_a_date_value() {
        assert_eq!(
            cursor_param(&serde_json::json!("2026-12-03T04:05:06.5Z")),
            MyValue::Date(2026, 12, 3, 4, 5, 6, 500_000)
        );
        assert_eq!(cursor_param(&serde_json::json!(7)), MyValue::Int(7));
        assert_eq!(
            cursor_param(&serde_json::json!("abc")),
            MyValue::Bytes(b"abc".to_vec())
        );
    }

    #[test]
    fn time_text_covers_negative_and_long_times() {
        assert_eq!(
            time_text(&MyValue::Time(true, 1, 2, 3, 4, 0)).unwrap(),
            "-26:03:04"
        );
        assert_eq!(
            time_text(&MyValue::Time(false, 0, 4, 5, 6, 500_000)).unwrap(),
            "04:05:06.500"
        );
    }
}
