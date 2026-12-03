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

//! Feature `fixture`: makes an Iceberg table in the Glue catalog and
//! commits snapshots with real Parquet data files on S3, for the emulator
//! tests and the certify harness. Not for workflows.

use std::collections::HashMap;
use std::sync::Arc;

use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
use iceberg::spec::{DataFileFormat, NestedField, PrimitiveType, Schema, Type};
use iceberg::table::Table;
use iceberg::transaction::{ApplyTransactionAction, Transaction};
use iceberg::writer::base_writer::data_file_writer::DataFileWriterBuilder;
use iceberg::writer::file_writer::ParquetWriterBuilder;
use iceberg::writer::file_writer::location_generator::{
    DefaultFileNameGenerator, DefaultLocationGenerator,
};
use iceberg::writer::file_writer::rolling_writer::RollingFileWriterBuilder;
use iceberg::writer::{IcebergWriter, IcebergWriterBuilder};
use iceberg::{Catalog, NamespaceIdent, TableCreation};
use iceberg_catalog_glue::GlueCatalog;
use parquet::file::properties::WriterProperties;

use crate::ops;

type R<T> = Result<T, String>;

fn e(what: &str) -> impl Fn(iceberg::Error) -> String + '_ {
    move |x| format!("{what}: {x}")
}

/// Makes the database if it is not there, and the table `orders` (`id`
/// long, `name` string) at `location`. A table that is there is dropped
/// first, so a run starts with no snapshot.
pub async fn create_orders_table(
    catalog: &GlueCatalog,
    database: &str,
    table: &str,
    location: &str,
) -> R<Table> {
    let ns = NamespaceIdent::new(database.to_string());
    if !catalog
        .namespace_exists(&ns)
        .await
        .map_err(e("namespace"))?
    {
        catalog
            .create_namespace(&ns, HashMap::new())
            .await
            .map_err(e("create namespace"))?;
    }
    let id = ops::ident(database, table).map_err(|x| x.to_string())?;
    if catalog.table_exists(&id).await.map_err(e("table exists"))? {
        catalog.drop_table(&id).await.map_err(e("drop table"))?;
    }
    let schema = Schema::builder()
        .with_fields(vec![
            NestedField::required(1, "id", Type::Primitive(PrimitiveType::Long)).into(),
            NestedField::optional(2, "name", Type::Primitive(PrimitiveType::String)).into(),
        ])
        .build()
        .map_err(e("schema"))?;
    let creation = TableCreation::builder()
        .name(table.to_string())
        .location(location.to_string())
        .schema(schema)
        .build();
    catalog
        .create_table(&ns, creation)
        .await
        .map_err(e("create table"))
}

/// Writes one Parquet data file with `rows` and commits it as a new
/// snapshot (a fast append). Gives the table after the commit.
pub async fn append_rows(
    catalog: &GlueCatalog,
    database: &str,
    table: &str,
    rows: &[(i64, &str)],
) -> R<Table> {
    let id = ops::ident(database, table).map_err(|x| x.to_string())?;
    let t = catalog.load_table(&id).await.map_err(e("load table"))?;
    let schema = t.metadata().current_schema().clone();
    let arrow = Arc::new(iceberg::arrow::schema_to_arrow_schema(&schema).map_err(e("arrow"))?);
    let ids: ArrayRef = Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.0)));
    let names: ArrayRef = Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.1)));
    let batch = RecordBatch::try_new(arrow, vec![ids, names]).map_err(|x| x.to_string())?;

    let locations = DefaultLocationGenerator::new(t.metadata()).map_err(e("location"))?;
    // One name prefix per append: the generator counts from 0 each time.
    let prefix = format!(
        "cloacina-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    );
    let names = DefaultFileNameGenerator::new(prefix, None, DataFileFormat::Parquet);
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
        .map_err(e("writer"))?;
    writer.write(batch).await.map_err(e("write"))?;
    let files = writer.close().await.map_err(e("close"))?;

    let tx = Transaction::new(&t);
    let tx = tx
        .fast_append()
        .add_data_files(files)
        .apply(tx)
        .map_err(e("append"))?;
    tx.commit(catalog).await.map_err(e("commit"))
}

/// Makes the bucket of an `s3://bucket/...` location if it is not there.
pub async fn ensure_bucket(location: &str) -> R<()> {
    let (bucket, _) = crate::storage::split_path(location).map_err(|x| x.to_string())?;
    let sdk = ops::sdk_config("", "").await;
    let s3 = ops::s3_client(&sdk, sdk.endpoint_url().unwrap_or_default());
    match s3.create_bucket().bucket(bucket).send().await {
        Ok(_) => Ok(()),
        Err(x) => {
            let text = format!("{x:?}");
            if text.contains("BucketAlreadyOwnedByYou") || text.contains("BucketAlreadyExists") {
                Ok(())
            } else {
                Err(format!("create bucket {bucket}: {text}"))
            }
        }
    }
}
