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

//! JSON values to Postgres parameters, and Postgres rows to JSON.
//!
//! The statement is prepared first, so each parameter is converted to the type
//! that the server asks for. The type map is in the README.

use std::error::Error;

use bytes::{BufMut, BytesMut};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat, Utc};
use cloacina_constructor_contract::ConstructorError;
use serde_json::{Map, Value};
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, to_sql_checked};

/// One parameter, ready to bind.
pub type Param = Box<dyn ToSql + Sync + Send>;

/// Converts the JSON parameters to the types of the prepared statement.
pub fn params(types: &[Type], values: &[Value]) -> Result<Vec<Param>, ConstructorError> {
    if types.len() != values.len() {
        return Err(ConstructorError::msg(format!(
            "the statement has {} parameters, and `sql_params` has {} values",
            types.len(),
            values.len()
        )));
    }
    types
        .iter()
        .zip(values)
        .enumerate()
        .map(|(i, (ty, v))| {
            param(ty, v).map_err(|e| ConstructorError::msg(format!("parameter ${}: {e}", i + 1)))
        })
        .collect()
}

fn param(ty: &Type, v: &Value) -> Result<Param, String> {
    // JSON null binds SQL NULL of the type the server asks for.
    let null = v.is_null();
    let want = |what: &str| format!("type {} needs {what}, got {v}", ty.name());
    Ok(match *ty {
        Type::BOOL => Box::new(if null {
            None
        } else {
            Some(v.as_bool().ok_or_else(|| want("a boolean"))?)
        }),
        Type::INT2 => Box::new(if null {
            None
        } else {
            Some(int::<i16>(v).ok_or_else(|| want("an integer that fits int2"))?)
        }),
        Type::INT4 => Box::new(if null {
            None
        } else {
            Some(int::<i32>(v).ok_or_else(|| want("an integer that fits int4"))?)
        }),
        Type::INT8 => Box::new(if null {
            None
        } else {
            Some(
                v.as_i64()
                    .ok_or_else(|| want("an integer that fits int8"))?,
            )
        }),
        Type::OID => Box::new(if null {
            None
        } else {
            Some(
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| want("an unsigned 32-bit integer"))?,
            )
        }),
        Type::FLOAT4 => Box::new(if null {
            None
        } else {
            Some(v.as_f64().ok_or_else(|| want("a number"))? as f32)
        }),
        Type::FLOAT8 => Box::new(if null {
            None
        } else {
            Some(v.as_f64().ok_or_else(|| want("a number"))?)
        }),
        Type::NUMERIC => Box::new(if null {
            None
        } else {
            let text = match v {
                Value::Number(n) => n.to_string(),
                Value::String(s) => s.clone(),
                _ => return Err(want("a number or a decimal string")),
            };
            Some(Numeric::parse(&text).ok_or_else(|| want("a decimal number"))?)
        }),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            Box::new(if null {
                None
            } else {
                Some(v.as_str().ok_or_else(|| want("a string"))?.to_string())
            })
        }
        Type::JSON | Type::JSONB => Box::new(if null { None } else { Some(v.clone()) }),
        Type::UUID => Box::new(if null {
            None
        } else {
            let s = v.as_str().ok_or_else(|| want("a UUID string"))?;
            Some(uuid::Uuid::parse_str(s).map_err(|_| want("a UUID string"))?)
        }),
        Type::DATE => Box::new(if null {
            None
        } else {
            let s = v
                .as_str()
                .ok_or_else(|| want("a date string (YYYY-MM-DD)"))?;
            Some(
                NaiveDate::parse_from_str(s, "%Y-%m-%d")
                    .map_err(|_| want("a date string (YYYY-MM-DD)"))?,
            )
        }),
        Type::TIME => Box::new(if null {
            None
        } else {
            let s = v.as_str().ok_or_else(|| want("a time string (HH:MM:SS)"))?;
            Some(
                NaiveTime::parse_from_str(s, "%H:%M:%S%.f")
                    .map_err(|_| want("a time string (HH:MM:SS)"))?,
            )
        }),
        Type::TIMESTAMP => Box::new(if null {
            None
        } else {
            let s = v.as_str().ok_or_else(|| want("a timestamp string"))?;
            Some(
                parse_timestamp(s)
                    .ok_or_else(|| want("a timestamp string (YYYY-MM-DDTHH:MM:SS)"))?,
            )
        }),
        Type::TIMESTAMPTZ => Box::new(if null {
            None
        } else {
            let s = v
                .as_str()
                .ok_or_else(|| want("an RFC 3339 timestamp string"))?;
            Some(
                DateTime::parse_from_rfc3339(s)
                    .map_err(|_| want("an RFC 3339 timestamp string"))?
                    .with_timezone(&Utc),
            )
        }),
        Type::BYTEA => Box::new(if null {
            None
        } else {
            let s = v
                .as_str()
                .ok_or_else(|| want("a hex string that starts with \\x"))?;
            Some(parse_hex(s).ok_or_else(|| want("a hex string that starts with \\x"))?)
        }),
        _ => {
            return Err(format!(
                "type {} is not supported; cast the parameter in the SQL, for example `$1::text::{}`",
                ty.name(),
                ty.name()
            ));
        }
    })
}

fn int<T: TryFrom<i64>>(v: &Value) -> Option<T> {
    v.as_i64().and_then(|n| T::try_from(n).ok())
}

fn parse_timestamp(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f"))
        .ok()
}

fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let hex = s.strip_prefix("\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("\\x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Converts one row to a JSON object, keyed by column name.
pub fn row_to_json(row: &Row) -> Result<Map<String, Value>, ConstructorError> {
    let mut out = Map::with_capacity(row.len());
    for (i, col) in row.columns().iter().enumerate() {
        let v = cell(row, i, col.type_())
            .map_err(|e| ConstructorError::msg(format!("column `{}`: {e}", col.name())))?;
        out.insert(col.name().to_string(), v);
    }
    Ok(out)
}

fn cell(row: &Row, i: usize, ty: &Type) -> Result<Value, String> {
    fn get<'a, T: FromSql<'a>>(row: &'a Row, i: usize) -> Result<Option<T>, String> {
        row.try_get::<_, Option<T>>(i).map_err(|e| e.to_string())
    }
    let v = match *ty {
        Type::BOOL => get::<bool>(row, i)?.map(Value::from),
        Type::CHAR => get::<i8>(row, i)?.map(Value::from),
        Type::INT2 => get::<i16>(row, i)?.map(Value::from),
        Type::INT4 => get::<i32>(row, i)?.map(Value::from),
        Type::INT8 => get::<i64>(row, i)?.map(Value::from),
        Type::OID => get::<u32>(row, i)?.map(Value::from),
        Type::FLOAT4 => get::<f32>(row, i)?.map(|f| Value::from(f as f64)),
        Type::FLOAT8 => get::<f64>(row, i)?.map(Value::from),
        Type::NUMERIC => get::<Numeric>(row, i)?.map(|n| Value::from(n.0)),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            get::<String>(row, i)?.map(Value::from)
        }
        Type::JSON | Type::JSONB => get::<Value>(row, i)?,
        Type::UUID => get::<uuid::Uuid>(row, i)?.map(|u| Value::from(u.to_string())),
        Type::DATE => {
            get::<NaiveDate>(row, i)?.map(|d| Value::from(d.format("%Y-%m-%d").to_string()))
        }
        Type::TIME => {
            get::<NaiveTime>(row, i)?.map(|t| Value::from(t.format("%H:%M:%S%.f").to_string()))
        }
        Type::TIMESTAMP => get::<NaiveDateTime>(row, i)?
            .map(|t| Value::from(t.format("%Y-%m-%dT%H:%M:%S%.f").to_string())),
        Type::TIMESTAMPTZ => get::<DateTime<Utc>>(row, i)?
            .map(|t| Value::from(t.to_rfc3339_opts(SecondsFormat::AutoSi, true))),
        Type::BYTEA => get::<Vec<u8>>(row, i)?.map(|b| Value::from(to_hex(&b))),
        _ => {
            return Err(format!(
                "type {} is not supported; cast it in the SQL, for example `col::text`",
                ty.name()
            ));
        }
    };
    Ok(v.unwrap_or(Value::Null))
}

/// A Postgres `numeric`, as its decimal text. Text keeps every digit; a JSON
/// float would not.
#[derive(Debug, Clone, PartialEq)]
pub struct Numeric(pub String);

const NUMERIC_POS: u16 = 0x0000;
const NUMERIC_NEG: u16 = 0x4000;
const NUMERIC_NAN: u16 = 0xC000;
const NUMERIC_PINF: u16 = 0xD000;
const NUMERIC_NINF: u16 = 0xF000;

impl Numeric {
    /// Parses decimal text (`-12.50`, `NaN`, `Infinity`). Gives `None` for
    /// text that is not a decimal number.
    pub fn parse(s: &str) -> Option<Self> {
        let t = s.trim();
        match t {
            "NaN" | "Infinity" | "-Infinity" => return Some(Numeric(t.to_string())),
            _ => {}
        }
        let body = t.strip_prefix(['-', '+']).unwrap_or(t);
        let (int, frac) = body.split_once('.').unwrap_or((body, ""));
        if (int.is_empty() && frac.is_empty())
            || !int.chars().all(|c| c.is_ascii_digit())
            || !frac.chars().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        Some(Numeric(t.to_string()))
    }

    fn encode(&self, out: &mut BytesMut) {
        let t = self.0.as_str();
        let special = match t {
            "NaN" => Some(NUMERIC_NAN),
            "Infinity" => Some(NUMERIC_PINF),
            "-Infinity" => Some(NUMERIC_NINF),
            _ => None,
        };
        if let Some(sign) = special {
            out.put_i16(0);
            out.put_i16(0);
            out.put_u16(sign);
            out.put_u16(0);
            return;
        }
        let neg = t.starts_with('-');
        let body = t.strip_prefix(['-', '+']).unwrap_or(t);
        let (int, frac) = body.split_once('.').unwrap_or((body, ""));
        let int = int.trim_start_matches('0');
        let dscale = frac.len() as u16;

        // Pad to whole groups of four digits on each side of the point.
        let int_pad = (4 - int.len() % 4) % 4;
        let frac_pad = (4 - frac.len() % 4) % 4;
        let int_digits = format!("{}{}", "0".repeat(int_pad), int);
        let frac_digits = format!("{}{}", frac, "0".repeat(frac_pad));
        let group = |s: &str| -> Vec<i16> {
            s.as_bytes()
                .chunks(4)
                .map(|c| std::str::from_utf8(c).unwrap().parse::<i16>().unwrap())
                .collect()
        };
        let int_groups = group(&int_digits);
        let frac_groups = group(&frac_digits);
        let mut weight = int_groups.len() as i16 - 1;
        let mut digits: Vec<i16> = int_groups.into_iter().chain(frac_groups).collect();
        // Drop leading zero groups (each lowers the weight) and trailing ones.
        while digits.first() == Some(&0) {
            digits.remove(0);
            weight -= 1;
        }
        while digits.last() == Some(&0) {
            digits.pop();
        }
        if digits.is_empty() {
            weight = 0;
        }
        out.put_i16(digits.len() as i16);
        out.put_i16(weight);
        out.put_u16(if neg && !digits.is_empty() {
            NUMERIC_NEG
        } else {
            NUMERIC_POS
        });
        out.put_u16(dscale);
        for d in digits {
            out.put_i16(d);
        }
    }

    fn decode(raw: &[u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        let rd = |at: usize| -> Result<u16, Box<dyn Error + Sync + Send>> {
            raw.get(at..at + 2)
                .map(|b| u16::from_be_bytes([b[0], b[1]]))
                .ok_or_else(|| "numeric: short value".into())
        };
        let ndigits = rd(0)? as i16 as usize;
        let weight = rd(2)? as i16 as i32;
        let sign = rd(4)?;
        let dscale = rd(6)? as usize;
        match sign {
            NUMERIC_NAN => return Ok(Numeric("NaN".into())),
            NUMERIC_PINF => return Ok(Numeric("Infinity".into())),
            NUMERIC_NINF => return Ok(Numeric("-Infinity".into())),
            NUMERIC_POS | NUMERIC_NEG => {}
            other => return Err(format!("numeric: unknown sign {other:#x}").into()),
        }
        let mut digits = Vec::with_capacity(ndigits);
        for k in 0..ndigits {
            digits.push(rd(8 + 2 * k)?);
        }
        let digit_at = |idx: i32| -> u16 {
            if idx >= 0 && (idx as usize) < digits.len() {
                digits[idx as usize]
            } else {
                0
            }
        };
        let mut s = String::new();
        if sign == NUMERIC_NEG {
            s.push('-');
        }
        if weight < 0 {
            s.push('0');
        } else {
            for idx in 0..=weight {
                if idx == 0 {
                    s.push_str(&digit_at(idx).to_string());
                } else {
                    s.push_str(&format!("{:04}", digit_at(idx)));
                }
            }
        }
        if dscale > 0 {
            s.push('.');
            let mut frac = String::new();
            let mut idx = weight + 1;
            while frac.len() < dscale {
                frac.push_str(&format!("{:04}", digit_at(idx)));
                idx += 1;
            }
            frac.truncate(dscale);
            s.push_str(&frac);
        }
        Ok(Numeric(s))
    }
}

impl<'a> FromSql<'a> for Numeric {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Numeric::decode(raw)
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

impl ToSql for Numeric {
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        self.encode(out);
        Ok(IsNull::No)
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
    to_sql_checked!();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(s: &str) -> String {
        let mut buf = BytesMut::new();
        Numeric::parse(s).unwrap().encode(&mut buf);
        Numeric::decode(&buf).unwrap().0
    }

    #[test]
    fn numeric_text_round_trips_through_the_wire_form() {
        for (input, want) in [
            ("0", "0"),
            ("1", "1"),
            ("-1", "-1"),
            ("12345", "12345"),
            ("10000", "10000"),
            ("0.5", "0.5"),
            ("-0.0001", "-0.0001"),
            ("123456789.000123", "123456789.000123"),
            ("1.10", "1.10"),
            ("0.00", "0.00"),
            (
                "99999999999999999999999999999999.123",
                "99999999999999999999999999999999.123",
            ),
            ("NaN", "NaN"),
        ] {
            assert_eq!(round_trip(input), want, "{input}");
        }
    }

    #[test]
    fn text_that_is_not_a_number_is_refused() {
        assert!(Numeric::parse("1e5").is_none());
        assert!(Numeric::parse("abc").is_none());
        assert!(Numeric::parse(".").is_none());
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(
            parse_hex(&to_hex(&[0, 1, 254, 255])).unwrap(),
            vec![0, 1, 254, 255]
        );
        assert!(parse_hex("00ff").is_none());
    }
}
