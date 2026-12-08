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

//! Unit tests of the tabular writers: each column type written to Parquet
//! and CSV and read back, batching, type errors, and file replacement.

use super::*;
use arrow_array::Array;
use arrow_array::cast::AsArray;
use arrow_array::types::{
    Date32Type, Float64Type, Int64Type, Time64MicrosecondType, TimestampMicrosecondType, UInt64Type,
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

fn all_columns() -> Vec<Column> {
    vec![
        Column::new("b", ColumnType::Bool),
        Column::new("i", ColumnType::Int64),
        Column::new("u", ColumnType::UInt64),
        Column::new("f", ColumnType::Float64),
        Column::new("t", ColumnType::Text),
        Column::new("by", ColumnType::Bytes),
        Column::new("d", ColumnType::Date),
        Column::new("tm", ColumnType::Time),
        Column::new("ts", ColumnType::Timestamp),
        Column::new("tz", ColumnType::TimestampTz),
    ]
}

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 3).unwrap()
}
fn time() -> NaiveTime {
    NaiveTime::from_hms_micro_opt(4, 5, 6, 123_456).unwrap()
}

fn full_row() -> Vec<Cell> {
    vec![
        Cell::Bool(true),
        Cell::Int64(-9_007_199_254_740_993),
        Cell::UInt64(u64::MAX),
        Cell::Float64(2.5),
        Cell::Text("robin, \"sam\"".into()),
        Cell::Bytes(vec![0, 255, 16]),
        Cell::Date(date()),
        Cell::Time(time()),
        Cell::Timestamp(date().and_time(time())),
        Cell::TimestampTz(date().and_time(time()).and_utc()),
    ]
}

fn read_parquet(path: &Path) -> Vec<RecordBatch> {
    let file = File::open(path).unwrap();
    ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap()
        .map(|b| b.unwrap())
        .collect()
}

#[test]
fn each_type_writes_to_parquet_and_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.parquet");
    let mut w = FileWriter::create(&path, Format::Parquet, all_columns()).unwrap();
    w.write_row(full_row()).unwrap();
    w.write_row(vec![Cell::Null; 10]).unwrap();
    assert_eq!(w.finish().unwrap(), 2);

    let batches = read_parquet(&path);
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    let schema = b.schema();
    for (field, col) in schema.fields().iter().zip(all_columns()) {
        assert_eq!(field.name(), &col.name);
        assert_eq!(field.data_type(), &col.ty.arrow(), "{}", col.name);
    }
    assert!(b.column(0).as_boolean().value(0));
    assert_eq!(
        b.column(1).as_primitive::<Int64Type>().value(0),
        -9_007_199_254_740_993
    );
    assert_eq!(b.column(2).as_primitive::<UInt64Type>().value(0), u64::MAX);
    assert_eq!(b.column(3).as_primitive::<Float64Type>().value(0), 2.5);
    assert_eq!(b.column(4).as_string::<i32>().value(0), "robin, \"sam\"");
    assert_eq!(b.column(5).as_binary::<i32>().value(0), &[0, 255, 16]);
    assert_eq!(
        b.column(6).as_primitive::<Date32Type>().value(0),
        days_since_epoch(&date())
    );
    assert_eq!(
        b.column(7).as_primitive::<Time64MicrosecondType>().value(0),
        ((4 * 3600 + 5 * 60 + 6) as i64) * 1_000_000 + 123_456
    );
    let micros = date().and_time(time()).and_utc().timestamp_micros();
    assert_eq!(
        b.column(8)
            .as_primitive::<TimestampMicrosecondType>()
            .value(0),
        micros
    );
    assert_eq!(
        b.column(9)
            .as_primitive::<TimestampMicrosecondType>()
            .value(0),
        micros
    );
    for i in 0..10 {
        assert!(b.column(i).is_null(1), "column {i} row 2 is null");
    }
}

#[test]
fn each_type_writes_to_csv_with_a_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.csv");
    let mut w = FileWriter::create(&path, Format::Csv, all_columns()).unwrap();
    w.write_row(full_row()).unwrap();
    w.write_row(vec![Cell::Null; 10]).unwrap();
    assert_eq!(w.finish().unwrap(), 2);

    let mut r = csv::Reader::from_path(&path).unwrap();
    let header: Vec<String> = r.headers().unwrap().iter().map(String::from).collect();
    assert_eq!(
        header,
        ["b", "i", "u", "f", "t", "by", "d", "tm", "ts", "tz"]
    );
    let rows: Vec<Vec<String>> = r
        .records()
        .map(|rec| rec.unwrap().iter().map(String::from).collect())
        .collect();
    assert_eq!(
        rows[0],
        [
            "true",
            "-9007199254740993",
            "18446744073709551615",
            "2.5",
            "robin, \"sam\"",
            "\\x00ff10",
            "2026-12-03",
            "04:05:06.123456",
            "2026-12-03T04:05:06.123456",
            "2026-12-03T04:05:06.123456Z",
        ]
    );
    assert!(rows[1].iter().all(|f| f.is_empty()));
}

#[test]
fn rows_past_one_batch_are_all_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("many.parquet");
    let n = BATCH_ROWS * 2 + 7;
    let mut w = FileWriter::create(
        &path,
        Format::Parquet,
        vec![Column::new("n", ColumnType::Int64)],
    )
    .unwrap();
    for i in 0..n {
        w.write_row(vec![Cell::Int64(i as i64)]).unwrap();
    }
    assert_eq!(w.finish().unwrap(), n as u64);
    let batches = read_parquet(&path);
    let values: Vec<i64> = batches
        .iter()
        .flat_map(|b| b.column(0).as_primitive::<Int64Type>().values().to_vec())
        .collect();
    assert_eq!(values, (0..n as i64).collect::<Vec<_>>());
}

#[test]
fn a_value_of_the_wrong_type_names_the_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.parquet");
    let mut w = FileWriter::create(
        &path,
        Format::Parquet,
        vec![
            Column::new("id", ColumnType::Int64),
            Column::new("name", ColumnType::Text),
        ],
    )
    .unwrap();
    w.write_row(vec![Cell::Int64(1), Cell::Text("a".into())])
        .unwrap();
    let err = w
        .write_row(vec![Cell::Int64(2), Cell::Int64(3)])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("row 2") && err.contains("`name`") && err.contains("Text"),
        "{err}"
    );
    let err = w.write_row(vec![Cell::Int64(2)]).unwrap_err().to_string();
    assert!(err.contains("1 values for 2 columns"), "{err}");
}

#[test]
fn an_unfinished_writer_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.csv");
    {
        let mut w = FileWriter::create(
            &path,
            Format::Csv,
            vec![Column::new("n", ColumnType::Int64)],
        )
        .unwrap();
        w.write_row(vec![Cell::Int64(1)]).unwrap();
    }
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no temporary file stays"
    );
}

#[test]
fn a_missing_directory_names_the_path() {
    let err = match FileWriter::create(
        Path::new("/no/such/dir/t1329.csv"),
        Format::Csv,
        vec![Column::new("n", ColumnType::Int64)],
    ) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("created a file in a missing directory"),
    };
    assert!(err.contains("/no/such/dir/t1329.csv"), "{err}");
}

#[test]
fn a_finished_file_replaces_an_older_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("again.csv");
    std::fs::write(&path, "old").unwrap();
    let mut w = FileWriter::create(
        &path,
        Format::Csv,
        vec![Column::new("n", ColumnType::Int64)],
    )
    .unwrap();
    w.write_row(vec![Cell::Int64(7)]).unwrap();
    w.finish().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "n\n7\n");
}

#[test]
fn the_format_parses_from_text() {
    assert_eq!("parquet".parse::<Format>().unwrap(), Format::Parquet);
    assert_eq!("CSV".parse::<Format>().unwrap(), Format::Csv);
    assert!("json".parse::<Format>().is_err());
}
