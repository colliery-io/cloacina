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

//! Writes rows to a Parquet or a CSV file (CLOACINA-T-1329).
//!
//! A provider gives the columns, then the rows one at a time, then calls
//! [`FileWriter::finish`]. The writer holds at most one batch of rows in
//! memory ([`BATCH_ROWS`]), so a large result does not have to fit in memory.
//!
//! The writer writes to a temporary file in the same directory and renames it
//! to the path in `finish`. A writer dropped before `finish`, or a failed
//! write, leaves no file at the path.
//!
//! # Column types
//!
//! | [`ColumnType`] | Parquet (Arrow) type | CSV text |
//! |---|---|---|
//! | `Bool` | `Boolean` | `true`, `false` |
//! | `Int64` | `Int64` | decimal digits |
//! | `UInt64` | `UInt64` | decimal digits |
//! | `Float64` | `Float64` | Rust's shortest form (`2.5`, `NaN`, `inf`) |
//! | `Text` | `Utf8` | the text |
//! | `Bytes` | `Binary` | hex with a `\x` prefix |
//! | `Date` | `Date32` | `YYYY-MM-DD` |
//! | `Time` | `Time64(Microsecond)` | `HH:MM:SS[.ffffff]` |
//! | `Timestamp` | `Timestamp(Microsecond, none)` | `YYYY-MM-DDTHH:MM:SS[.ffffff]` |
//! | `TimestampTz` | `Timestamp(Microsecond, "UTC")` | RFC 3339 in UTC, `...Z` |
//!
//! A decimal and a JSON value have no type of their own. A provider writes
//! them as `Text`, so the value keeps each digit. [`Cell::Null`] fits every
//! column; in CSV it is an empty field. In Parquet, times keep microseconds,
//! and the writer cuts a finer part. In CSV, the fraction of a time keeps
//! 3, 6 or 9 digits, as the value needs.

#![warn(missing_docs)]

use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arrow_array::{
    ArrayRef, BinaryArray, BooleanArray, Date32Array, Float64Array, Int64Array, RecordBatch,
    StringArray, Time64MicrosecondArray, TimestampMicrosecondArray, UInt64Array,
};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat, Timelike, Utc};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

/// The rows the Parquet writer holds before it writes them as one batch.
pub const BATCH_ROWS: usize = 8192;

/// The rows of one Parquet row group.
pub const ROW_GROUP_ROWS: usize = 65_536;

/// The type of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnType {
    /// `true` or `false`.
    Bool,
    /// A signed 64-bit integer.
    Int64,
    /// An unsigned 64-bit integer.
    UInt64,
    /// A 64-bit float.
    Float64,
    /// UTF-8 text. A decimal or a JSON value goes in a `Text` column.
    Text,
    /// Raw bytes.
    Bytes,
    /// A date with no time.
    Date,
    /// A time of day with no date.
    Time,
    /// A date and time with no timezone.
    Timestamp,
    /// A date and time in UTC.
    TimestampTz,
}

impl ColumnType {
    fn arrow(self) -> DataType {
        match self {
            ColumnType::Bool => DataType::Boolean,
            ColumnType::Int64 => DataType::Int64,
            ColumnType::UInt64 => DataType::UInt64,
            ColumnType::Float64 => DataType::Float64,
            ColumnType::Text => DataType::Utf8,
            ColumnType::Bytes => DataType::Binary,
            ColumnType::Date => DataType::Date32,
            ColumnType::Time => DataType::Time64(TimeUnit::Microsecond),
            ColumnType::Timestamp => DataType::Timestamp(TimeUnit::Microsecond, None),
            ColumnType::TimestampTz => {
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
            }
        }
    }
}

/// One column: its name and its type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// The name of the column. The writer writes it as the header of a CSV file
    /// and as the field name of a Parquet file.
    pub name: String,
    /// The type of the column. Each cell of the column must fit it, or be
    /// `Null`.
    pub ty: ColumnType,
}

impl Column {
    /// A column with this name and this type.
    pub fn new(name: impl Into<String>, ty: ColumnType) -> Self {
        Column {
            name: name.into(),
            ty,
        }
    }
}

/// One value of a row.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    /// No value. It fits every column. In CSV it is an empty field.
    Null,
    /// A value of a `Bool` column.
    Bool(bool),
    /// A value of an `Int64` column.
    Int64(i64),
    /// A value of a `UInt64` column.
    UInt64(u64),
    /// A value of a `Float64` column.
    Float64(f64),
    /// A value of a `Text` column.
    Text(String),
    /// A value of a `Bytes` column.
    Bytes(Vec<u8>),
    /// A value of a `Date` column.
    Date(NaiveDate),
    /// A value of a `Time` column.
    Time(NaiveTime),
    /// A value of a `Timestamp` column.
    Timestamp(NaiveDateTime),
    /// A value of a `TimestampTz` column.
    TimestampTz(DateTime<Utc>),
}

impl Cell {
    fn fits(&self, ty: ColumnType) -> bool {
        matches!(
            (self, ty),
            (Cell::Null, _)
                | (Cell::Bool(_), ColumnType::Bool)
                | (Cell::Int64(_), ColumnType::Int64)
                | (Cell::UInt64(_), ColumnType::UInt64)
                | (Cell::Float64(_), ColumnType::Float64)
                | (Cell::Text(_), ColumnType::Text)
                | (Cell::Bytes(_), ColumnType::Bytes)
                | (Cell::Date(_), ColumnType::Date)
                | (Cell::Time(_), ColumnType::Time)
                | (Cell::Timestamp(_), ColumnType::Timestamp)
                | (Cell::TimestampTz(_), ColumnType::TimestampTz)
        )
    }

    fn kind(&self) -> &'static str {
        match self {
            Cell::Null => "null",
            Cell::Bool(_) => "Bool",
            Cell::Int64(_) => "Int64",
            Cell::UInt64(_) => "UInt64",
            Cell::Float64(_) => "Float64",
            Cell::Text(_) => "Text",
            Cell::Bytes(_) => "Bytes",
            Cell::Date(_) => "Date",
            Cell::Time(_) => "Time",
            Cell::Timestamp(_) => "Timestamp",
            Cell::TimestampTz(_) => "TimestampTz",
        }
    }

    /// The CSV text of the value. `None` is an empty field.
    fn csv_text(&self) -> Option<String> {
        Some(match self {
            Cell::Null => return None,
            Cell::Bool(b) => b.to_string(),
            Cell::Int64(n) => n.to_string(),
            Cell::UInt64(n) => n.to_string(),
            Cell::Float64(f) => f.to_string(),
            Cell::Text(s) => s.clone(),
            Cell::Bytes(b) => hex(b),
            Cell::Date(d) => d.format("%Y-%m-%d").to_string(),
            Cell::Time(t) => t.format("%H:%M:%S%.f").to_string(),
            Cell::Timestamp(t) => t.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
            Cell::TimestampTz(t) => t.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + 2 * bytes.len());
    s.push_str("\\x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// The file format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// An Apache Parquet file, with Snappy compression.
    Parquet,
    /// A CSV file with a header row.
    Csv,
}

impl FromStr for Format {
    type Err = TabularError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "parquet" => Ok(Format::Parquet),
            "csv" => Ok(Format::Csv),
            _ => Err(TabularError(format!(
                "format `{s}` is not `parquet` or `csv`"
            ))),
        }
    }
}

/// An error of the writer. The text names the path, the column or the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabularError(pub String);

impl fmt::Display for TabularError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TabularError {}

enum Inner {
    Parquet {
        writer: ArrowWriter<File>,
        schema: SchemaRef,
        buffer: Vec<Vec<Cell>>,
    },
    Csv(csv::Writer<File>),
}

/// Writes rows to one file. See the crate docs.
pub struct FileWriter {
    path: PathBuf,
    tmp: PathBuf,
    columns: Vec<Column>,
    inner: Option<Inner>,
    rows: u64,
}

impl FileWriter {
    /// Starts a file at `path`. The directory must exist.
    ///
    /// # Errors
    ///
    /// Returns a [`TabularError`] when `columns` is empty, when `path` has no
    /// file name, or when the writer cannot start the temporary file.
    pub fn create(path: &Path, format: Format, columns: Vec<Column>) -> Result<Self, TabularError> {
        let err = |e: &dyn fmt::Display| TabularError(format!("write {}: {e}", path.display()));
        if columns.is_empty() {
            return Err(err(&"there are no columns"));
        }
        let tmp = tmp_path(path).ok_or_else(|| err(&"the path has no file name"))?;
        let file = File::create(&tmp).map_err(|e| err(&e))?;
        let inner = match format {
            Format::Parquet => {
                let schema: SchemaRef = Arc::new(Schema::new(
                    columns
                        .iter()
                        .map(|c| Field::new(&c.name, c.ty.arrow(), true))
                        .collect::<Vec<_>>(),
                ));
                let props = WriterProperties::builder()
                    .set_compression(Compression::SNAPPY)
                    .set_max_row_group_row_count(Some(ROW_GROUP_ROWS))
                    .build();
                let writer =
                    ArrowWriter::try_new(file, schema.clone(), Some(props)).map_err(|e| {
                        let _ = std::fs::remove_file(&tmp);
                        err(&e)
                    })?;
                Inner::Parquet {
                    writer,
                    schema,
                    buffer: Vec::with_capacity(BATCH_ROWS),
                }
            }
            Format::Csv => {
                let mut w = csv::Writer::from_writer(file);
                if let Err(e) = w.write_record(columns.iter().map(|c| c.name.as_str())) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err(&e));
                }
                Inner::Csv(w)
            }
        };
        Ok(FileWriter {
            path: path.to_path_buf(),
            tmp,
            columns,
            inner: Some(inner),
            rows: 0,
        })
    }

    /// The path of the finished file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes one row. Each cell must fit its column's type, or be `Null`.
    ///
    /// # Errors
    ///
    /// Returns a [`TabularError`] when the row has the wrong number of cells,
    /// when a cell does not fit its column, or when the write fails.
    pub fn write_row(&mut self, row: Vec<Cell>) -> Result<(), TabularError> {
        if row.len() != self.columns.len() {
            return Err(TabularError(format!(
                "row {}: {} values for {} columns",
                self.rows + 1,
                row.len(),
                self.columns.len()
            )));
        }
        for (cell, col) in row.iter().zip(&self.columns) {
            if !cell.fits(col.ty) {
                return Err(TabularError(format!(
                    "row {}: column `{}` is {:?}, and the value is {}",
                    self.rows + 1,
                    col.name,
                    col.ty,
                    cell.kind()
                )));
            }
        }
        let path = self.path.display().to_string();
        match self.inner.as_mut().expect("writer used after finish") {
            Inner::Parquet { buffer, .. } => {
                buffer.push(row);
                if buffer.len() >= BATCH_ROWS {
                    self.flush_batch()?;
                }
            }
            Inner::Csv(w) => {
                let fields: Vec<String> = row
                    .iter()
                    .map(|c| c.csv_text().unwrap_or_default())
                    .collect();
                w.write_record(&fields)
                    .map_err(|e| TabularError(format!("write {path}: {e}")))?;
            }
        }
        self.rows += 1;
        Ok(())
    }

    fn flush_batch(&mut self) -> Result<(), TabularError> {
        let path = self.path.display().to_string();
        let Some(Inner::Parquet {
            writer,
            schema,
            buffer,
        }) = self.inner.as_mut()
        else {
            return Ok(());
        };
        if buffer.is_empty() {
            return Ok(());
        }
        let arrays: Vec<ArrayRef> = self
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| column_array(c.ty, buffer.iter().map(|r| &r[i])))
            .collect();
        let batch = RecordBatch::try_new(schema.clone(), arrays)
            .map_err(|e| TabularError(format!("write {path}: {e}")))?;
        writer
            .write(&batch)
            .map_err(|e| TabularError(format!("write {path}: {e}")))?;
        buffer.clear();
        Ok(())
    }

    /// Writes the last rows, closes the file and renames it to the path.
    /// Gives the count of rows written.
    ///
    /// # Errors
    ///
    /// Returns a [`TabularError`] when the writer cannot write the last rows,
    /// close the file or rename it.
    pub fn finish(mut self) -> Result<u64, TabularError> {
        self.flush_batch()?;
        let path = self.path.display().to_string();
        match self.inner.take().expect("writer used after finish") {
            Inner::Parquet { writer, .. } => {
                writer
                    .close()
                    .map_err(|e| TabularError(format!("write {path}: {e}")))?;
            }
            Inner::Csv(mut w) => {
                use std::io::Write;
                w.flush()
                    .map_err(|e| TabularError(format!("write {path}: {e}")))?;
                let file = w
                    .into_inner()
                    .map_err(|e| TabularError(format!("write {path}: {e}")))?;
                (&file)
                    .flush()
                    .map_err(|e| TabularError(format!("write {path}: {e}")))?;
            }
        }
        std::fs::rename(&self.tmp, &self.path)
            .map_err(|e| TabularError(format!("write {path}: {e}")))?;
        Ok(self.rows)
    }
}

impl Drop for FileWriter {
    fn drop(&mut self) {
        // Not finished: remove the temporary file, so no partial file stays.
        if self.inner.take().is_some() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// A temporary name in the same directory, so the rename does not cross a
/// file system.
fn tmp_path(path: &Path) -> Option<PathBuf> {
    static N: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name()?.to_string_lossy();
    let n = N.fetch_add(1, Ordering::Relaxed);
    Some(path.with_file_name(format!(".{name}.tmp-{}-{n}", std::process::id())))
}

fn micros_of_day(t: &NaiveTime) -> i64 {
    t.num_seconds_from_midnight() as i64 * 1_000_000 + (t.nanosecond() as i64 / 1_000) % 1_000_000
}

fn days_since_epoch(d: &NaiveDate) -> i32 {
    (*d - NaiveDate::from_ymd_opt(1970, 1, 1).unwrap()).num_days() as i32
}

/// Builds one Arrow column. `write_row` checks each cell against the type first.
fn column_array<'a>(ty: ColumnType, cells: impl Iterator<Item = &'a Cell>) -> ArrayRef {
    macro_rules! build {
        ($arr:ty, $variant:ident, $map:expr) => {{
            let v: Vec<_> = cells
                .map(|c| match c {
                    Cell::$variant(x) => Some($map(x)),
                    _ => None,
                })
                .collect();
            Arc::new(<$arr>::from(v)) as ArrayRef
        }};
    }
    match ty {
        ColumnType::Bool => build!(BooleanArray, Bool, |x: &bool| *x),
        ColumnType::Int64 => build!(Int64Array, Int64, |x: &i64| *x),
        ColumnType::UInt64 => build!(UInt64Array, UInt64, |x: &u64| *x),
        ColumnType::Float64 => build!(Float64Array, Float64, |x: &f64| *x),
        ColumnType::Text => build!(StringArray, Text, String::as_str),
        ColumnType::Bytes => build!(BinaryArray, Bytes, Vec::<u8>::as_slice),
        ColumnType::Date => build!(Date32Array, Date, days_since_epoch),
        ColumnType::Time => build!(Time64MicrosecondArray, Time, micros_of_day),
        ColumnType::Timestamp => {
            build!(TimestampMicrosecondArray, Timestamp, |x: &NaiveDateTime| x
                .and_utc()
                .timestamp_micros())
        }
        ColumnType::TimestampTz => {
            let v: Vec<_> = cells
                .map(|c| match c {
                    Cell::TimestampTz(x) => Some(x.timestamp_micros()),
                    _ => None,
                })
                .collect();
            Arc::new(TimestampMicrosecondArray::from(v).with_timezone("UTC")) as ArrayRef
        }
    }
}

#[cfg(test)]
mod tests;
