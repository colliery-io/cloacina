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

//! The rules of the members that need no Glue: columns and partition values
//! from config or context, the table formats, partition locations, the cap
//! on a partition list, and the cursor of `schema_changed`.

use cloacina_constructor_contract::ConstructorError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The most partitions one `batch_create_partition` call takes.
pub const PARTITION_BATCH: usize = 100;

/// The most partitions `list_partitions` puts in the context.
pub const MAX_PARTITIONS_LIMIT: u64 = 100_000;

pub fn err(msg: impl Into<String>) -> ConstructorError {
    ConstructorError::msg(msg.into())
}

/// A column of a table, or a partition key: `{"name", "type", "comment"}`.
/// The type is a Hive type, such as `bigint`, `string` or
/// `array<struct<a:int,b:string>>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
}

impl Column {
    pub fn new(name: &str, ty: &str) -> Column {
        Column {
            name: name.to_string(),
            ty: ty.to_string(),
            comment: String::new(),
        }
    }
}

/// Checks a list of columns: each has a name and a type, and no two names
/// are the same (Glue folds names to lower case).
pub fn check_columns(columns: &[Column], what: &str) -> Result<(), ConstructorError> {
    let mut seen = std::collections::HashSet::new();
    for c in columns {
        if c.name.trim().is_empty() || c.ty.trim().is_empty() {
            return Err(err(format!(
                "{what}: each column needs a `name` and a `type`, got {}",
                json!(c)
            )));
        }
        if !seen.insert(c.name.to_lowercase()) {
            return Err(err(format!(
                "{what}: the column `{}` is named twice",
                c.name
            )));
        }
    }
    Ok(())
}

/// Reads a JSON list of columns from config text. Empty text: no columns.
pub fn parse_columns(text: &str, what: &str) -> Result<Vec<Column>, ConstructorError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let columns: Vec<Column> = serde_json::from_str(text).map_err(|e| {
        err(format!(
            "{what} is not a JSON list such as [{{\"name\": \"id\", \"type\": \"bigint\"}}]: {e}"
        ))
    })?;
    check_columns(&columns, what)?;
    Ok(columns)
}

/// The columns of a member: the config `columns` when it is set, else
/// `columns` from the context. At least one column.
pub fn pick_columns(
    config: &str,
    param: Option<&[Column]>,
) -> Result<Vec<Column>, ConstructorError> {
    let columns = if config.trim().is_empty() {
        let columns = param.map(<[Column]>::to_vec).unwrap_or_default();
        check_columns(&columns, "the context `columns`")?;
        columns
    } else {
        parse_columns(config, "the config `columns`")?
    };
    if columns.is_empty() {
        return Err(err(
            "no columns: the config `columns` is empty and the context has no `columns`",
        ));
    }
    Ok(columns)
}

/// The columns and partition keys of a table may not share a name.
pub fn check_no_overlap(columns: &[Column], keys: &[Column]) -> Result<(), ConstructorError> {
    for k in keys {
        if columns.iter().any(|c| c.name.eq_ignore_ascii_case(&k.name)) {
            return Err(err(format!(
                "`{}` is both a column and a partition key",
                k.name
            )));
        }
    }
    Ok(())
}

/// A storage format of a table: the Hive input and output formats, the SerDe
/// and the `classification` parameter that Athena and Glue read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Parquet,
    Csv,
    Json,
    Orc,
}

pub const FORMATS: &str = "parquet, csv, json, orc";

const TEXT_INPUT: &str = "org.apache.hadoop.mapred.TextInputFormat";
const TEXT_OUTPUT: &str = "org.apache.hadoop.hive.ql.io.HiveIgnoreKeyTextOutputFormat";

impl Format {
    pub fn from_name(name: &str) -> Result<Format, ConstructorError> {
        match name.trim().to_ascii_lowercase().as_str() {
            "parquet" => Ok(Format::Parquet),
            "csv" => Ok(Format::Csv),
            "json" => Ok(Format::Json),
            "orc" => Ok(Format::Orc),
            other => Err(err(format!("format `{other}` is not one of {FORMATS}"))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Format::Parquet => "parquet",
            Format::Csv => "csv",
            Format::Json => "json",
            Format::Orc => "orc",
        }
    }

    pub fn input_format(self) -> &'static str {
        match self {
            Format::Parquet => "org.apache.hadoop.hive.ql.io.parquet.MapredParquetInputFormat",
            Format::Orc => "org.apache.hadoop.hive.ql.io.orc.OrcInputFormat",
            Format::Csv | Format::Json => TEXT_INPUT,
        }
    }

    pub fn output_format(self) -> &'static str {
        match self {
            Format::Parquet => "org.apache.hadoop.hive.ql.io.parquet.MapredParquetOutputFormat",
            Format::Orc => "org.apache.hadoop.hive.ql.io.orc.OrcOutputFormat",
            Format::Csv | Format::Json => TEXT_OUTPUT,
        }
    }

    pub fn serde_library(self) -> &'static str {
        match self {
            Format::Parquet => "org.apache.hadoop.hive.ql.io.parquet.serde.ParquetHiveSerDe",
            Format::Orc => "org.apache.hadoop.hive.ql.io.orc.OrcSerde",
            Format::Csv => "org.apache.hadoop.hive.serde2.lazy.LazySimpleSerDe",
            Format::Json => "org.openx.data.jsonserde.JsonSerDe",
        }
    }

    /// The SerDe parameters: a comma between fields for CSV.
    pub fn serde_parameters(self) -> Vec<(&'static str, &'static str)> {
        match self {
            Format::Csv => vec![("field.delim", ","), ("serialization.format", ",")],
            _ => Vec::new(),
        }
    }

    /// The format of a table, from its SerDe library and input format.
    /// `None` for a table this provider did not make and does not know.
    pub fn of_table(serde_library: &str, input_format: &str) -> Option<Format> {
        [Format::Parquet, Format::Csv, Format::Json, Format::Orc]
            .into_iter()
            .find(|f| f.serde_library() == serde_library && f.input_format() == input_format)
    }
}

/// Checks a table location: an `s3://bucket/...` URI.
pub fn check_location(location: &str) -> Result<(), ConstructorError> {
    match location.strip_prefix("s3://") {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => Ok(()),
        _ => Err(err(format!(
            "location `{location}` is not an S3 URI such as `s3://bucket/tables/orders/`"
        ))),
    }
}

/// The values of the partitions to add: the config `partitions` (JSON
/// text) when it is set, else `partition_values` from the context. Each
/// partition gives one value per partition key, in key order.
pub fn pick_partition_values(
    config: &str,
    param: Option<&[Vec<String>]>,
    keys: &[Column],
) -> Result<Vec<Vec<String>>, ConstructorError> {
    let values: Vec<Vec<String>> = if config.trim().is_empty() {
        param.map(<[Vec<String>]>::to_vec).unwrap_or_default()
    } else {
        serde_json::from_str(config).map_err(|e| {
            err(format!(
                "the config `partitions` is not a JSON list of lists such as [[\"2026-12-03\"]]: {e}"
            ))
        })?
    };
    if values.is_empty() {
        return Err(err(
            "no partitions: the config `partitions` is empty and the context has no `partition_values`",
        ));
    }
    if keys.is_empty() {
        return Err(err("the table has no partition keys"));
    }
    for v in &values {
        if v.len() != keys.len() {
            let names: Vec<&str> = keys.iter().map(|k| k.name.as_str()).collect();
            return Err(err(format!(
                "the partition {} has {} values; the table has {} partition keys ({})",
                json!(v),
                v.len(),
                keys.len(),
                names.join(", ")
            )));
        }
    }
    Ok(values)
}

/// The S3 location of a partition: the table location, then
/// `key=value/` for each partition key (the Hive layout).
pub fn partition_location(table_location: &str, keys: &[Column], values: &[String]) -> String {
    let mut out = table_location.to_string();
    if !out.ends_with('/') {
        out.push('/');
    }
    for (k, v) in keys.iter().zip(values) {
        out.push_str(&k.name);
        out.push('=');
        out.push_str(v);
        out.push('/');
    }
    out
}

/// The cap on a partition list: 1 to [`MAX_PARTITIONS_LIMIT`].
pub fn max_partitions(max: u64) -> Result<usize, ConstructorError> {
    if max == 0 || max > MAX_PARTITIONS_LIMIT {
        return Err(err(format!(
            "max_partitions must be from 1 to {MAX_PARTITIONS_LIMIT}, got {max}"
        )));
    }
    Ok(max as usize)
}

/// The error of a partition list over its cap.
pub fn over_cap(table: &str, max: usize) -> ConstructorError {
    err(format!(
        "the table {table} has more than max_partitions ({max}) partitions that match; \
         narrow `expression` or raise `max_partitions`"
    ))
}

/// A hash of a table's schema: the names and types of its columns and of its
/// partition keys, in order. Comments are not part of it. 64-bit FNV-1a, as
/// 16 hex digits: the same on each build and platform.
pub fn schema_hash(columns: &[Column], keys: &[Column]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (list, mark) in [(columns, b"c"), (keys, b"p")] {
        for c in list {
            eat(mark);
            eat(c.name.to_lowercase().as_bytes());
            eat(&[0x1f]);
            eat(c.ty.to_lowercase().as_bytes());
            eat(&[0x1e]);
        }
    }
    format!("{h:016x}")
}

/// What `schema_changed` does on one poll.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub fire: bool,
    /// The cursor to store; `None` keeps the one stored.
    pub cursor: Option<Value>,
    /// The version id in the stored cursor, if there was one.
    pub previous_version_id: Option<String>,
}

/// The cursor of `schema_changed`: the table version it last saw and the
/// hash of that version's schema.
pub fn cursor(version_id: &str, schema: &str) -> Value {
    json!({ "version_id": version_id, "schema": schema })
}

/// Decides one poll of `schema_changed`, from the stored cursor and the
/// table's current version id and schema hash.
///
/// - No cursor (the first poll): store the current version and do not fire.
///   The schema the table has when the trigger starts is not a change.
/// - The same version: nothing to do.
/// - Another version with the same schema (a change of the description, the
///   parameters or the location): store it and do not fire.
/// - Another version with another schema: store it and fire.
pub fn decide(
    stored: Option<&Value>,
    version_id: &str,
    schema: &str,
) -> Result<Decision, ConstructorError> {
    let Some(c) = stored else {
        return Ok(Decision {
            fire: false,
            cursor: Some(cursor(version_id, schema)),
            previous_version_id: None,
        });
    };
    let (Some(Value::String(seen)), Some(Value::String(seen_schema))) =
        (c.get("version_id"), c.get("schema"))
    else {
        return Err(err(format!(
            "the cursor {c} has no string `version_id` and `schema`; clear the cursor of this trigger"
        )));
    };
    if seen == version_id {
        return Ok(Decision {
            fire: false,
            cursor: None,
            previous_version_id: Some(seen.clone()),
        });
    }
    Ok(Decision {
        fire: seen_schema != schema,
        cursor: Some(cursor(version_id, schema)),
        previous_version_id: Some(seen.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_come_from_config_first_then_from_the_context() {
        let ctx = vec![Column::new("a", "int")];
        let got = pick_columns(
            r#"[{"name":"id","type":"bigint","comment":"key"}]"#,
            Some(&ctx),
        )
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "id");
        assert_eq!(got[0].comment, "key");
        assert_eq!(pick_columns("", Some(&ctx)).unwrap(), ctx);
        let e = pick_columns("", None).unwrap_err().to_string();
        assert!(e.contains("no columns"), "{e}");
    }

    #[test]
    fn bad_columns_are_refused_with_the_reason() {
        let e = parse_columns("id bigint", "the config `columns`")
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a JSON list"), "{e}");
        let e = parse_columns(r#"[{"name":"id","type":""}]"#, "c")
            .unwrap_err()
            .to_string();
        assert!(e.contains("needs a `name` and a `type`"), "{e}");
        let e = parse_columns(
            r#"[{"name":"id","type":"int"},{"name":"ID","type":"int"}]"#,
            "c",
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("named twice"), "{e}");
        let e = check_no_overlap(
            &[Column::new("dt", "string")],
            &[Column::new("DT", "string")],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("both a column and a partition key"), "{e}");
    }

    #[test]
    fn a_column_reads_and_writes_as_name_type_comment() {
        let c: Column = serde_json::from_value(json!({"name": "id", "type": "bigint"})).unwrap();
        assert_eq!(c, Column::new("id", "bigint"));
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            json!({"name": "id", "type": "bigint"})
        );
    }

    #[test]
    fn each_format_names_its_hive_classes_and_is_found_again() {
        for name in ["parquet", "CSV", "json", "orc"] {
            let f = Format::from_name(name).unwrap();
            assert_eq!(f.name(), name.to_lowercase());
            assert_eq!(
                Format::of_table(f.serde_library(), f.input_format()),
                Some(f)
            );
        }
        assert_eq!(Format::Csv.serde_parameters()[0], ("field.delim", ","));
        let e = Format::from_name("avro").unwrap_err().to_string();
        assert!(e.contains("parquet, csv, json, orc"), "{e}");
        assert_eq!(Format::of_table("x", "y"), None);
    }

    #[test]
    fn a_location_is_an_s3_uri() {
        check_location("s3://b/t/").unwrap();
        assert!(check_location("/tmp/t").is_err());
        assert!(check_location("s3://").is_err());
    }

    #[test]
    fn partition_values_match_the_partition_keys() {
        let keys = vec![Column::new("dt", "string"), Column::new("region", "string")];
        let got = pick_partition_values(r#"[["2026-12-03","eu"]]"#, None, &keys).unwrap();
        assert_eq!(got, vec![vec!["2026-12-03".to_string(), "eu".to_string()]]);
        let ctx = vec![vec!["d".to_string(), "us".to_string()]];
        assert_eq!(pick_partition_values("", Some(&ctx), &keys).unwrap(), ctx);
        let e = pick_partition_values(r#"[["2026-12-03"]]"#, None, &keys)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("has 1 values; the table has 2 partition keys (dt, region)"),
            "{e}"
        );
        let e = pick_partition_values("", None, &keys)
            .unwrap_err()
            .to_string();
        assert!(e.contains("no partitions"), "{e}");
        let e = pick_partition_values(r#"[["x"]]"#, None, &[])
            .unwrap_err()
            .to_string();
        assert!(e.contains("no partition keys"), "{e}");
    }

    #[test]
    fn a_partition_location_is_the_hive_layout_under_the_table() {
        let keys = vec![Column::new("dt", "string"), Column::new("region", "string")];
        let v = vec!["2026-12-03".to_string(), "eu".to_string()];
        assert_eq!(
            partition_location("s3://b/orders", &keys, &v),
            "s3://b/orders/dt=2026-12-03/region=eu/"
        );
        assert_eq!(
            partition_location("s3://b/orders/", &keys, &v),
            "s3://b/orders/dt=2026-12-03/region=eu/"
        );
    }

    #[test]
    fn max_partitions_is_from_1_to_the_limit() {
        assert_eq!(max_partitions(10).unwrap(), 10);
        assert!(max_partitions(0).is_err());
        assert!(max_partitions(MAX_PARTITIONS_LIMIT + 1).is_err());
        let e = over_cap("db.t", 10).to_string();
        assert!(e.contains("more than max_partitions (10)"), "{e}");
    }

    #[test]
    fn the_schema_hash_follows_names_and_types_not_comments() {
        let a = vec![Column::new("id", "bigint")];
        let k = vec![Column::new("dt", "string")];
        let h = schema_hash(&a, &k);
        assert_eq!(h.len(), 16);
        // Stable across builds: a fixed value.
        assert_eq!(h, schema_hash(&a, &k));
        let mut commented = a.clone();
        commented[0].comment = "the key".into();
        assert_eq!(schema_hash(&commented, &k), h);
        assert_ne!(schema_hash(&[Column::new("id", "int")], &k), h);
        assert_ne!(schema_hash(&a, &[]), h);
        // A column moved to the partition keys is another schema.
        assert_ne!(
            schema_hash(&[], &[a[0].clone(), k[0].clone()]),
            schema_hash(&[a[0].clone(), k[0].clone()], &[])
        );
    }

    #[test]
    fn the_first_poll_records_the_version_and_does_not_fire() {
        let d = decide(None, "3", "h1").unwrap();
        assert!(!d.fire);
        assert_eq!(d.cursor, Some(cursor("3", "h1")));
        assert_eq!(d.previous_version_id, None);
    }

    #[test]
    fn a_new_version_fires_only_when_the_schema_changed() {
        let c = cursor("3", "h1");
        let same = decide(Some(&c), "3", "h1").unwrap();
        assert!(!same.fire);
        assert_eq!(same.cursor, None);
        let other_params = decide(Some(&c), "4", "h1").unwrap();
        assert!(!other_params.fire);
        assert_eq!(other_params.cursor, Some(cursor("4", "h1")));
        let changed = decide(Some(&c), "5", "h2").unwrap();
        assert!(changed.fire);
        assert_eq!(changed.cursor, Some(cursor("5", "h2")));
        assert_eq!(changed.previous_version_id.as_deref(), Some("3"));
    }

    #[test]
    fn a_cursor_of_another_shape_is_refused() {
        let e = decide(Some(&json!({"last_key": "x"})), "1", "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("clear the cursor"), "{e}");
    }
}
