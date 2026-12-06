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
//! commits snapshots with Parquet data files on S3, for the emulator
//! tests and the certify harness. Not for workflows.

use std::collections::HashMap;

use iceberg::spec::{NestedField, PrimitiveType, Schema, Type};
use iceberg::table::Table;
use iceberg::{Catalog, NamespaceIdent, TableCreation};
use iceberg_catalog_glue::GlueCatalog;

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
    let fields = vec![
        NestedField::required(1, "id", Type::Primitive(PrimitiveType::Long)),
        NestedField::optional(2, "name", Type::Primitive(PrimitiveType::String)),
    ];
    create_table(catalog, database, table, location, fields).await
}

/// Makes the database if it is not there, and a table of `fields` at
/// `location`. A table that is there is dropped first.
pub async fn create_table(
    catalog: &GlueCatalog,
    database: &str,
    table: &str,
    location: &str,
    fields: Vec<NestedField>,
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
        .with_fields(fields.into_iter().map(Into::into).collect::<Vec<_>>())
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

/// Appends `rows` as one snapshot, with the write of `append_rows`
/// ([`crate::write::append`]). Gives the table after the commit.
pub async fn append_rows(
    catalog: &GlueCatalog,
    database: &str,
    table: &str,
    rows: &[(i64, &str)],
) -> R<Table> {
    let rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|(id, name)| serde_json::json!({"id": id, "name": name}))
        .collect();
    crate::write::append(catalog, database, table, &rows, None)
        .await
        .map_err(|x| x.to_string())?;
    let id = ops::ident(database, table).map_err(|x| x.to_string())?;
    catalog.load_table(&id).await.map_err(e("load table"))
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
