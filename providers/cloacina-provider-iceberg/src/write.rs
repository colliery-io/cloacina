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

//! The write of `append_rows`: JSON rows to one Parquet data file on S3,
//! then one fast-append commit through the catalog (CLOACINA-T-1405). No
//! query engine takes part.
//!
//! The data file writer, the snapshot (manifest, manifest list, summary)
//! and the commit are the `iceberg` crate's own. The commit of the Glue
//! catalog writes the new metadata file and calls Glue `UpdateTable` with
//! the `VersionId` it read, so Glue refuses it when another writer came
//! first.

use std::collections::HashMap;
use std::sync::Arc;

use arrow_array::{
    ArrayRef, BooleanArray, Date32Array, Float32Array, Float64Array, Int32Array, Int64Array,
    RecordBatch, StringArray, TimestampMicrosecondArray,
};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use cloacina_constructor_contract::ConstructorError;
use iceberg::arrow::{UTC_TIME_ZONE, schema_to_arrow_schema};
use iceberg::spec::{DataFileFormat, NestedField, PrimitiveType, Schema, Type};
use iceberg::transaction::{ApplyTransactionAction, Transaction};
use iceberg::writer::base_writer::data_file_writer::DataFileWriterBuilder;
use iceberg::writer::file_writer::ParquetWriterBuilder;
use iceberg::writer::file_writer::location_generator::{
    DefaultFileNameGenerator, DefaultLocationGenerator,
};
use iceberg::writer::file_writer::rolling_writer::RollingFileWriterBuilder;
use iceberg::writer::{IcebergWriter, IcebergWriterBuilder};
use iceberg::{Catalog, ErrorKind};
use parquet::file::properties::WriterProperties;
use serde_json::Value;

use crate::ops;
use crate::spec::err;

/// The key of the snapshot summary that holds the `append_key` of a run.
pub const APPEND_KEY_PROPERTY: &str = "cloacina.append-key";

/// What one `append_rows` run did.
#[derive(Debug, Clone, PartialEq)]
pub struct Appended {
    /// The snapshot of the rows: the new one, or the earlier one that has
    /// the same `append_key`. `None`: no row came in and the table has no
    /// snapshot.
    pub snapshot_id: Option<i64>,
    /// The rows of the input.
    pub row_count: u64,
    /// `false`: this run committed nothing (no row, or a snapshot with the
    /// same `append_key` was there).
    pub committed: bool,
    /// The data files this run wrote (`s3://...`).
    pub data_files: Vec<String>,
    /// The metadata file of the table after the run.
    pub metadata_location: String,
}

/// The column types that `append_rows` writes.
const SUPPORTED: &str =
    "boolean, int, long, float, double, date, timestamp, timestamptz and string";

fn cell_error(row: usize, field: &NestedField, want: &str, got: &Value) -> ConstructorError {
    err(format!(
        "row {row}, column `{}`: the value {got} is not {want}",
        field.name
    ))
}

/// One column of the batch, from the value of `field` in each row.
fn column(
    field: &NestedField,
    p: &PrimitiveType,
    rows: &[&serde_json::Map<String, Value>],
) -> Result<ArrayRef, ConstructorError> {
    // The value of each row, or `None` for null and for no key.
    let cells: Vec<Option<&Value>> = rows
        .iter()
        .map(|r| r.get(&field.name).filter(|v| !v.is_null()))
        .collect();
    if field.required
        && let Some(row) = cells.iter().position(Option::is_none)
    {
        return Err(err(format!(
            "row {row}: the required column `{}` has no value",
            field.name
        )));
    }
    // Reads each cell with `read`; a value it refuses fails with `want`.
    fn read<'a, T>(
        cells: &[Option<&'a Value>],
        field: &NestedField,
        want: &str,
        read: impl Fn(&'a Value) -> Option<T>,
    ) -> Result<Vec<Option<T>>, ConstructorError> {
        cells
            .iter()
            .enumerate()
            .map(|(row, c)| match c {
                None => Ok(None),
                Some(v) => read(v)
                    .map(Some)
                    .ok_or_else(|| cell_error(row, field, want, v)),
            })
            .collect()
    }
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or_default();
    Ok(match p {
        PrimitiveType::Boolean => Arc::new(BooleanArray::from(read(
            &cells,
            field,
            "a boolean",
            Value::as_bool,
        )?)),
        PrimitiveType::Int => Arc::new(Int32Array::from(read(
            &cells,
            field,
            "a 32-bit integer",
            |v| v.as_i64().and_then(|n| i32::try_from(n).ok()),
        )?)),
        PrimitiveType::Long => Arc::new(Int64Array::from(read(
            &cells,
            field,
            "a 64-bit integer",
            Value::as_i64,
        )?)),
        PrimitiveType::Float => {
            Arc::new(Float32Array::from(read(&cells, field, "a number", |v| {
                v.as_f64().map(|n| n as f32)
            })?))
        }
        PrimitiveType::Double => Arc::new(Float64Array::from(read(
            &cells,
            field,
            "a number",
            Value::as_f64,
        )?)),
        PrimitiveType::String => Arc::new(StringArray::from(read(
            &cells,
            field,
            "a string",
            Value::as_str,
        )?)),
        PrimitiveType::Date => Arc::new(Date32Array::from(read(
            &cells,
            field,
            "a date string (`2026-12-06`)",
            |v| {
                let d = NaiveDate::parse_from_str(v.as_str()?, "%Y-%m-%d").ok()?;
                i32::try_from(d.signed_duration_since(epoch).num_days()).ok()
            },
        )?)),
        PrimitiveType::Timestamp => Arc::new(TimestampMicrosecondArray::from(read(
            &cells,
            field,
            "a timestamp string with no zone (`2026-12-06T10:15:00.5`)",
            |v| {
                let t = NaiveDateTime::parse_from_str(v.as_str()?, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
                Some(t.and_utc().timestamp_micros())
            },
        )?)),
        PrimitiveType::Timestamptz => Arc::new(
            TimestampMicrosecondArray::from(read(
                &cells,
                field,
                "an RFC 3339 timestamp string (`2026-12-06T10:15:00Z`)",
                |v| {
                    Some(
                        DateTime::parse_from_rfc3339(v.as_str()?)
                            .ok()?
                            .timestamp_micros(),
                    )
                },
            )?)
            .with_timezone(UTC_TIME_ZONE),
        ),
        other => {
            return Err(err(format!(
                "column `{}` has the type {other}; append_rows writes {SUPPORTED} columns only",
                field.name
            )));
        }
    })
}

/// Makes one Arrow batch of `rows` for a table of `schema`. Each row is a
/// JSON object from column name to value. A row can leave out an optional
/// column. A key that is not a column, a value of the wrong type, and a
/// column of a type that is not in [`SUPPORTED`] each fail.
pub fn rows_to_batch(schema: &Schema, rows: &[Value]) -> Result<RecordBatch, ConstructorError> {
    let fields = schema.as_struct().fields();
    let mut objects = Vec::with_capacity(rows.len());
    for (row, v) in rows.iter().enumerate() {
        let Some(o) = v.as_object() else {
            return Err(err(format!(
                "row {row} is not a JSON object of column names and values: {v}"
            )));
        };
        if let Some(k) = o.keys().find(|k| !fields.iter().any(|f| &f.name == *k)) {
            return Err(err(format!("row {row}: the table has no column `{k}`")));
        }
        objects.push(o);
    }
    let mut columns = Vec::with_capacity(fields.len());
    for field in fields {
        let Type::Primitive(p) = field.field_type.as_ref() else {
            return Err(err(format!(
                "column `{}` has the type {}; append_rows writes {SUPPORTED} columns only",
                field.name, field.field_type
            )));
        };
        columns.push(column(field, p, &objects)?);
    }
    let arrow = schema_to_arrow_schema(schema).map_err(|e| err(format!("arrow schema: {e}")))?;
    RecordBatch::try_new(Arc::new(arrow), columns).map_err(|e| err(format!("arrow batch: {e}")))
}

fn failed(database: &str, table: &str, what: &str, e: impl std::fmt::Display) -> ConstructorError {
    err(format!(
        "iceberg append to `{database}`.`{table}`: {what}: {e}"
    ))
}

/// Appends `rows` to a table: one Parquet data file, then one snapshot.
///
/// - No row: nothing is written and nothing is committed.
/// - `append_key`: the snapshot gets it in its summary
///   ([`APPEND_KEY_PROPERTY`]). When a snapshot of the table has the key
///   already, nothing is written: the result names that snapshot. So a
///   second attempt of a run does not append its rows again.
/// - A commit that another writer wins is tried again by the `iceberg`
///   crate, on the new state of the table (the table properties
///   `commit.retry.*`; 4 more tries by default). When each try loses, the
///   call fails with a message that has "commit conflict": the table has no
///   snapshot of this run, and the data file stays in S3 with no snapshot.
pub async fn append(
    catalog: &dyn Catalog,
    database: &str,
    table: &str,
    rows: &[Value],
    append_key: Option<&str>,
) -> Result<Appended, ConstructorError> {
    let t = ops::load_table(catalog, database, table).await?;
    let m = t.metadata();
    let nothing = |snapshot_id: Option<i64>| Appended {
        snapshot_id,
        row_count: rows.len() as u64,
        committed: false,
        data_files: Vec::new(),
        metadata_location: t.metadata_location().unwrap_or_default().to_string(),
    };
    if let Some(key) = append_key {
        let earlier = m.snapshots().find(|s| {
            s.summary()
                .additional_properties
                .get(APPEND_KEY_PROPERTY)
                .is_some_and(|k| k == key)
        });
        if let Some(s) = earlier {
            return Ok(nothing(Some(s.snapshot_id())));
        }
    }
    if rows.is_empty() {
        return Ok(nothing(m.current_snapshot_id()));
    }
    if !m.default_partition_spec().is_unpartitioned() {
        return Err(err(format!(
            "iceberg table `{database}`.`{table}` has partitions; append_rows writes tables with no partition only"
        )));
    }
    let schema = m.current_schema().clone();
    let batch = rows_to_batch(&schema, rows)
        .map_err(|e| failed(database, table, "the rows do not match the table", e))?;

    let locations = DefaultLocationGenerator::new(m)
        .map_err(|e| failed(database, table, "data location", e))?;
    // One name per run: writers do not share a counter.
    let names = DefaultFileNameGenerator::new(
        format!("cloacina-{}", uuid::Uuid::new_v4()),
        None,
        DataFileFormat::Parquet,
    );
    let parquet = ParquetWriterBuilder::new(WriterProperties::default(), schema);
    let rolling = RollingFileWriterBuilder::new_with_default_file_size(
        parquet,
        t.file_io().clone(),
        locations,
        names,
    );
    let mut writer = DataFileWriterBuilder::new(rolling)
        .build(None)
        .await
        .map_err(|e| failed(database, table, "data file writer", e))?;
    writer
        .write(batch)
        .await
        .map_err(|e| failed(database, table, "write the data file", e))?;
    let files = writer
        .close()
        .await
        .map_err(|e| failed(database, table, "close the data file", e))?;
    let data_files: Vec<String> = files.iter().map(|f| f.file_path().to_string()).collect();

    let tx = Transaction::new(&t);
    let mut action = tx.fast_append().add_data_files(files);
    if let Some(key) = append_key {
        action = action.set_snapshot_properties(HashMap::from([(
            APPEND_KEY_PROPERTY.to_string(),
            key.to_string(),
        )]));
    }
    let tx = action
        .apply(tx)
        .map_err(|e| failed(database, table, "append", e))?;
    let orphans = data_files.join(", ");
    let after = tx.commit(catalog).await.map_err(|e| {
        if e.kind() == ErrorKind::CatalogCommitConflicts {
            failed(
                database,
                table,
                &format!(
                    "commit conflict: a different writer committed first, on each try. \
                     The table has no snapshot of this run. These data files stay in S3 \
                     and are in no snapshot: {orphans}"
                ),
                e,
            )
        } else {
            failed(
                database,
                table,
                &format!(
                    "the commit failed. Read the table before a new try: the error does \
                     not tell if the snapshot is there. The data files of this run: {orphans}"
                ),
                e,
            )
        }
    })?;
    Ok(Appended {
        snapshot_id: after.metadata().current_snapshot_id(),
        row_count: rows.len() as u64,
        committed: true,
        data_files,
        metadata_location: after.metadata_location().unwrap_or_default().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::Array;
    use serde_json::json;

    fn schema(fields: Vec<NestedField>) -> Schema {
        Schema::builder()
            .with_fields(fields.into_iter().map(Arc::new).collect::<Vec<_>>())
            .build()
            .unwrap()
    }

    fn p(t: PrimitiveType) -> Type {
        Type::Primitive(t)
    }

    #[test]
    fn rows_of_each_supported_type_make_one_batch() {
        let s = schema(vec![
            NestedField::required(1, "id", p(PrimitiveType::Long)),
            NestedField::optional(2, "name", p(PrimitiveType::String)),
            NestedField::optional(3, "ok", p(PrimitiveType::Boolean)),
            NestedField::optional(4, "n", p(PrimitiveType::Int)),
            NestedField::optional(5, "f", p(PrimitiveType::Float)),
            NestedField::optional(6, "d", p(PrimitiveType::Double)),
            NestedField::optional(7, "day", p(PrimitiveType::Date)),
            NestedField::optional(8, "at", p(PrimitiveType::Timestamp)),
            NestedField::optional(9, "at_tz", p(PrimitiveType::Timestamptz)),
        ]);
        let rows = vec![
            json!({
                "id": 1, "name": "Robin", "ok": true, "n": 7, "f": 1.5, "d": 2,
                "day": "1970-01-11", "at": "1970-01-01T00:00:01.5",
                "at_tz": "1970-01-01T01:00:00+01:00"
            }),
            // Optional columns: left out, or null.
            json!({"id": 2, "name": null}),
        ];
        let b = rows_to_batch(&s, &rows).unwrap();
        assert_eq!((b.num_rows(), b.num_columns()), (2, 9));
        let col = |i: usize| b.column(i).clone();
        let ids = col(0);
        let ids = ids.as_any().downcast_ref::<Int64Array>().unwrap();
        assert_eq!((ids.value(0), ids.value(1)), (1, 2));
        let names = col(1);
        let names = names.as_any().downcast_ref::<StringArray>().unwrap();
        assert_eq!(names.value(0), "Robin");
        assert!(names.is_null(1));
        let d = col(5);
        assert_eq!(
            d.as_any().downcast_ref::<Float64Array>().unwrap().value(0),
            2.0
        );
        let day = col(6);
        assert_eq!(
            day.as_any().downcast_ref::<Date32Array>().unwrap().value(0),
            10
        );
        let at = col(7);
        let at = at
            .as_any()
            .downcast_ref::<TimestampMicrosecondArray>()
            .unwrap();
        assert_eq!(at.value(0), 1_500_000);
        let tz = col(8);
        let tz = tz
            .as_any()
            .downcast_ref::<TimestampMicrosecondArray>()
            .unwrap();
        assert_eq!(tz.value(0), 0);
        for i in 2..9 {
            assert!(col(i).is_null(1), "column {i} of the second row is null");
        }
    }

    #[test]
    fn rows_that_do_not_match_the_table_are_refused() {
        let s = schema(vec![
            NestedField::required(1, "id", p(PrimitiveType::Long)),
            NestedField::optional(2, "n", p(PrimitiveType::Int)),
            NestedField::optional(3, "day", p(PrimitiveType::Date)),
        ]);
        let refuse = |rows: Value| {
            rows_to_batch(&s, rows.as_array().unwrap())
                .unwrap_err()
                .to_string()
        };
        let e = refuse(json!([{"id": 1}, {"n": 2}]));
        assert!(
            e.contains("row 1: the required column `id` has no value"),
            "{e}"
        );
        let e = refuse(json!([{"id": 1, "nmae": "x"}]));
        assert!(e.contains("row 0: the table has no column `nmae`"), "{e}");
        let e = refuse(json!([{"id": "1"}]));
        assert!(
            e.contains("row 0, column `id`: the value \"1\" is not a 64-bit integer"),
            "{e}"
        );
        let e = refuse(json!([{"id": 1.5}]));
        assert!(e.contains("is not a 64-bit integer"), "{e}");
        let e = refuse(json!([{"id": 1, "n": 4_000_000_000_i64}]));
        assert!(
            e.contains("column `n`") && e.contains("32-bit integer"),
            "{e}"
        );
        let e = refuse(json!([{"id": 1, "day": "06/12/2026"}]));
        assert!(
            e.contains("column `day`") && e.contains("a date string"),
            "{e}"
        );
        let e = refuse(json!([[1, 2]]));
        assert!(e.contains("row 0 is not a JSON object"), "{e}");
    }

    #[test]
    fn a_column_of_a_type_that_is_not_supported_is_refused() {
        let s = schema(vec![
            NestedField::required(1, "id", p(PrimitiveType::Long)),
            NestedField::optional(2, "raw", p(PrimitiveType::Binary)),
        ]);
        let e = rows_to_batch(&s, &[json!({"id": 1})])
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("column `raw` has the type binary") && e.contains("columns only"),
            "{e}"
        );
        let s = schema(vec![NestedField::optional(
            1,
            "tags",
            Type::List(iceberg::spec::ListType::new(Arc::new(
                NestedField::list_element(2, p(PrimitiveType::String), true),
            ))),
        )]);
        let e = rows_to_batch(&s, &[json!({})]).unwrap_err().to_string();
        assert!(e.contains("column `tags` has the type list"), "{e}");
    }
}
