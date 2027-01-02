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

//! The Glue Data Catalog calls of the members. Each function takes a
//! client, so a test can give its own.
//!
//! The client comes from the SDK's default chain (COLLIERY-I-0697, A2): the
//! region, the credentials and the endpoint are found as the AWS SDK finds
//! them (environment, workload identity, profile, instance metadata). This
//! crate reads no credential variable itself.
//!
//! `new_client` and `client` are the same as in `cloacina-provider-s3`, for
//! the Glue client. There is no shared AWS crate yet.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use aws_sdk_glue::Client;
use aws_sdk_glue::types::{
    Column as GlueColumn, DatabaseInput, PartitionInput, SerDeInfo, StorageDescriptor, Table,
    TableInput,
};
use aws_smithy_types::error::display::DisplayErrorContext;
use cloacina_constructor_contract::ConstructorError;

use crate::spec::{self, Column, Format, err};

fn glue_error(what: &str, e: impl std::error::Error) -> ConstructorError {
    err(format!("glue {what}: {}", DisplayErrorContext(e)))
}

/// A new client. `region` and `endpoint` empty: the default chain decides.
pub async fn new_client(region: &str, endpoint: &str) -> Client {
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
    if !region.is_empty() {
        loader = loader.region(aws_config::Region::new(region.to_string()));
    }
    if !endpoint.is_empty() {
        loader = loader.endpoint_url(endpoint);
    }
    Client::new(&loader.load().await)
}

/// The client of a `region` and `endpoint`, made once for each tokio runtime
/// of the provider load. A client keeps connections that live on the runtime
/// that opened them. The host can stop that runtime, and the next call starts a
/// new one, so the runtime is a part of the key (CLOACINA-T-1407). The SDK caches and refreshes the credentials inside it, so a member does not
/// ask the chain (or STS, under workload identity) on each call.
pub async fn client(region: &str, endpoint: &str) -> Client {
    type Key = (tokio::runtime::Id, String, String);
    static CLIENTS: OnceLock<Mutex<HashMap<Key, Client>>> = OnceLock::new();
    let map = CLIENTS.get_or_init(Default::default);
    let runtime = tokio::runtime::Handle::current().id();
    let key = (runtime, region.to_string(), endpoint.to_string());
    if let Some(c) = map.lock().unwrap().get(&key) {
        return c.clone();
    }
    let c = new_client(region, endpoint).await;
    map.lock().unwrap().entry(key).or_insert(c).clone()
}

/// `Some(s)` for a value that is set, `None` for an empty one. An empty
/// `catalog_id` is the catalog of the account.
fn opt(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

fn to_glue(columns: &[Column]) -> Result<Vec<GlueColumn>, ConstructorError> {
    columns
        .iter()
        .map(|c| {
            GlueColumn::builder()
                .name(&c.name)
                .r#type(&c.ty)
                .set_comment((!c.comment.is_empty()).then(|| c.comment.clone()))
                .build()
                .map_err(|e| err(format!("column `{}`: {e}", c.name)))
        })
        .collect()
}

fn from_glue(columns: &[GlueColumn]) -> Vec<Column> {
    columns
        .iter()
        .map(|c| Column {
            name: c.name().to_string(),
            ty: c.r#type().unwrap_or_default().to_string(),
            comment: c.comment().unwrap_or_default().to_string(),
        })
        .collect()
}

/// The same names and types, in the same order. Glue folds names to lower
/// case; comments do not count.
fn same_columns(a: &[Column], b: &[Column]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.name.eq_ignore_ascii_case(&y.name) && x.ty.eq_ignore_ascii_case(&y.ty))
}

fn same_location(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

// ---- databases ----

/// What `create_database` asks for.
#[derive(Debug, Clone, Default)]
pub struct NewDatabase<'a> {
    pub catalog_id: &'a str,
    pub name: &'a str,
    /// Empty: none.
    pub description: &'a str,
    /// Empty: none.
    pub location_uri: &'a str,
}

/// Creates a database. Gives `true` when it made it, `false` when it was
/// there with the same description and location. A database that is there
/// with another description or location is an error.
pub async fn create_database(
    client: &Client,
    d: &NewDatabase<'_>,
) -> Result<bool, ConstructorError> {
    if d.name.trim().is_empty() {
        return Err(err("the config `database` is empty"));
    }
    let input = DatabaseInput::builder()
        .name(d.name)
        .set_description(opt(d.description))
        .set_location_uri(opt(d.location_uri))
        .build()
        .map_err(|e| err(format!("database `{}`: {e}", d.name)))?;
    let out = client
        .create_database()
        .set_catalog_id(opt(d.catalog_id))
        .database_input(input)
        .send()
        .await;
    let e = match out {
        Ok(_) => return Ok(true),
        Err(e) => e,
    };
    if !e
        .as_service_error()
        .is_some_and(|s| s.is_already_exists_exception())
    {
        return Err(glue_error(&format!("create_database {}", d.name), e));
    }
    let got = client
        .get_database()
        .set_catalog_id(opt(d.catalog_id))
        .name(d.name)
        .send()
        .await
        .map_err(|e| glue_error(&format!("get_database {}", d.name), e))?;
    let db = got
        .database()
        .ok_or_else(|| err(format!("glue get_database {}: no database", d.name)))?;
    let mut diffs = Vec::new();
    let have_desc = db.description().unwrap_or_default();
    if have_desc != d.description {
        diffs.push(format!(
            "description {have_desc:?}, want {:?}",
            d.description
        ));
    }
    let have_loc = db.location_uri().unwrap_or_default();
    if !same_location(have_loc, d.location_uri) {
        diffs.push(format!(
            "location_uri {have_loc:?}, want {:?}",
            d.location_uri
        ));
    }
    if diffs.is_empty() {
        Ok(false)
    } else {
        Err(err(format!(
            "the database {} exists with other settings: {}",
            d.name,
            diffs.join("; ")
        )))
    }
}

// ---- tables ----

/// A table as the members see it.
#[derive(Debug, Clone)]
pub struct TableInfo {
    pub database: String,
    pub name: String,
    /// Glue's version id of the table; empty when Glue gave none.
    pub version_id: String,
    pub columns: Vec<Column>,
    pub partition_keys: Vec<Column>,
    pub location: String,
    /// The format, when the table has one of the formats this provider
    /// makes.
    pub format: Option<Format>,
    pub table_type: String,
    /// The table as Glue gave it, to copy into an update.
    pub raw: Table,
}

impl TableInfo {
    fn from_table(database: &str, t: Table) -> TableInfo {
        let sd = t.storage_descriptor();
        let format = sd.and_then(|sd| {
            Format::of_table(
                sd.serde_info()
                    .and_then(|s| s.serialization_library())
                    .unwrap_or_default(),
                sd.input_format().unwrap_or_default(),
            )
        });
        TableInfo {
            database: database.to_string(),
            name: t.name().to_string(),
            version_id: t.version_id().unwrap_or_default().to_string(),
            columns: sd.map(|sd| from_glue(sd.columns())).unwrap_or_default(),
            partition_keys: from_glue(t.partition_keys()),
            location: sd
                .and_then(|sd| sd.location())
                .unwrap_or_default()
                .to_string(),
            format,
            table_type: t.table_type().unwrap_or_default().to_string(),
            raw: t,
        }
    }

    /// `database.table`.
    pub fn full_name(&self) -> String {
        format!("{}.{}", self.database, self.name)
    }

    /// The hash of the schema: columns and partition keys.
    pub fn schema_hash(&self) -> String {
        spec::schema_hash(&self.columns, &self.partition_keys)
    }
}

/// Reads a table.
pub async fn get_table(
    client: &Client,
    catalog_id: &str,
    database: &str,
    table: &str,
) -> Result<TableInfo, ConstructorError> {
    let out = client
        .get_table()
        .set_catalog_id(opt(catalog_id))
        .database_name(database)
        .name(table)
        .send()
        .await
        .map_err(|e| glue_error(&format!("get_table {database}.{table}"), e))?;
    let t = out
        .table
        .ok_or_else(|| err(format!("glue get_table {database}.{table}: no table")))?;
    Ok(TableInfo::from_table(database, t))
}

/// What `create_table` asks for.
#[derive(Debug, Clone)]
pub struct NewTable<'a> {
    pub catalog_id: &'a str,
    pub database: &'a str,
    pub name: &'a str,
    pub columns: &'a [Column],
    pub partition_keys: &'a [Column],
    pub location: &'a str,
    pub format: Format,
    /// Empty: none.
    pub description: &'a str,
}

fn storage(t: &NewTable<'_>) -> Result<StorageDescriptor, ConstructorError> {
    let f = t.format;
    let mut serde = SerDeInfo::builder().serialization_library(f.serde_library());
    for (k, v) in f.serde_parameters() {
        serde = serde.parameters(k, v);
    }
    Ok(StorageDescriptor::builder()
        .set_columns(Some(to_glue(t.columns)?))
        .location(t.location)
        .input_format(f.input_format())
        .output_format(f.output_format())
        .serde_info(serde.build())
        .build())
}

/// Creates an external table. Gives `true` and the table when it made it;
/// `false` and the table when it was there with the same columns, partition
/// keys, location and format. A table that is there with other settings is
/// an error: `update_table_schema` changes the columns.
pub async fn create_table(
    client: &Client,
    t: &NewTable<'_>,
) -> Result<(bool, TableInfo), ConstructorError> {
    if t.database.trim().is_empty() || t.name.trim().is_empty() {
        return Err(err("the config `database` and `table` must be set"));
    }
    if t.columns.is_empty() {
        return Err(err("a table needs at least one column"));
    }
    spec::check_columns(t.partition_keys, "the config `partition_keys`")?;
    spec::check_no_overlap(t.columns, t.partition_keys)?;
    spec::check_location(t.location)?;
    let input = TableInput::builder()
        .name(t.name)
        .set_description(opt(t.description))
        .table_type("EXTERNAL_TABLE")
        .parameters("classification", t.format.name())
        .parameters("EXTERNAL", "TRUE")
        .storage_descriptor(storage(t)?)
        .set_partition_keys(Some(to_glue(t.partition_keys)?))
        .build()
        .map_err(|e| err(format!("table `{}`: {e}", t.name)))?;
    let out = client
        .create_table()
        .set_catalog_id(opt(t.catalog_id))
        .database_name(t.database)
        .table_input(input)
        .send()
        .await;
    let full = format!("{}.{}", t.database, t.name);
    let created = match out {
        Ok(_) => true,
        Err(e)
            if e.as_service_error()
                .is_some_and(|s| s.is_already_exists_exception()) =>
        {
            false
        }
        Err(e) => return Err(glue_error(&format!("create_table {full}"), e)),
    };
    let info = get_table(client, t.catalog_id, t.database, t.name).await?;
    if created {
        return Ok((true, info));
    }
    let mut diffs = Vec::new();
    if !same_columns(&info.columns, t.columns) {
        diffs.push("columns");
    }
    if !same_columns(&info.partition_keys, t.partition_keys) {
        diffs.push("partition keys");
    }
    if !same_location(&info.location, t.location) {
        diffs.push("location");
    }
    if info.format != Some(t.format) {
        diffs.push("format");
    }
    if diffs.is_empty() {
        Ok((false, info))
    } else {
        Err(err(format!(
            "the table {full} exists with other {}; update_table_schema changes its columns",
            diffs.join(", ")
        )))
    }
}

/// The table input of an update: the table as Glue gave it, with the new
/// columns. Glue's read-only fields (create time, version id, ...) are left
/// out.
fn update_input(t: &Table, columns: &[Column]) -> Result<TableInput, ConstructorError> {
    let mut sd = t
        .storage_descriptor()
        .cloned()
        .unwrap_or_else(|| StorageDescriptor::builder().build());
    sd.columns = Some(to_glue(columns)?);
    TableInput::builder()
        .name(t.name())
        .set_description(t.description().map(str::to_string))
        .set_owner(t.owner().map(str::to_string))
        .retention(t.retention())
        .storage_descriptor(sd)
        .set_partition_keys(Some(t.partition_keys().to_vec()))
        .set_view_original_text(t.view_original_text().map(str::to_string))
        .set_view_expanded_text(t.view_expanded_text().map(str::to_string))
        .set_table_type(t.table_type().map(str::to_string))
        .set_parameters(t.parameters().cloned())
        .set_target_table(t.target_table().cloned())
        .build()
        .map_err(|e| err(format!("table `{}`: {e}", t.name())))
}

/// What `update_columns` did.
#[derive(Debug, Clone)]
pub struct Updated {
    /// The table before the update.
    pub before: TableInfo,
    /// The table after the update (the same as `before` when the columns
    /// were already these).
    pub after: TableInfo,
    pub changed: bool,
}

/// Sets the columns of a table. The rest of the table stays. The update
/// names the version it read, so a change made by someone else in between
/// fails the call instead of being lost. Columns that are already these
/// (names, types and comments) make no new version.
pub async fn update_columns(
    client: &Client,
    catalog_id: &str,
    database: &str,
    table: &str,
    columns: &[Column],
) -> Result<Updated, ConstructorError> {
    let before = get_table(client, catalog_id, database, table).await?;
    spec::check_no_overlap(columns, &before.partition_keys)?;
    if before.columns == columns {
        return Ok(Updated {
            after: before.clone(),
            before,
            changed: false,
        });
    }
    let input = update_input(&before.raw, columns)?;
    client
        .update_table()
        .set_catalog_id(opt(catalog_id))
        .database_name(database)
        .table_input(input)
        .set_version_id((!before.version_id.is_empty()).then(|| before.version_id.clone()))
        .send()
        .await
        .map_err(|e| {
            let what = format!(
                "update_table {} (from version {})",
                before.full_name(),
                before.version_id
            );
            glue_error(&what, e)
        })?;
    let after = get_table(client, catalog_id, database, table).await?;
    Ok(Updated {
        before,
        after,
        changed: true,
    })
}

// ---- partitions ----

/// A partition: its values (one per partition key) and its S3 location.
#[derive(Debug, Clone, PartialEq)]
pub struct Partition {
    pub values: Vec<String>,
    pub location: String,
}

/// What `add_partitions` did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Added {
    pub added: Vec<Vec<String>>,
    /// Partitions that were there already: not an error.
    pub existing: Vec<Vec<String>>,
}

/// Adds partitions to a table. Each gets the table's storage settings and
/// the location `<table location>/<key>=<value>/...`. A partition that is
/// there already is reported in `existing`; any other refusal is an error.
pub async fn add_partitions(
    client: &Client,
    catalog_id: &str,
    table: &TableInfo,
    values: &[Vec<String>],
) -> Result<Added, ConstructorError> {
    let base = table
        .raw
        .storage_descriptor()
        .cloned()
        .unwrap_or_else(|| StorageDescriptor::builder().build());
    let mut out = Added::default();
    for chunk in values.chunks(spec::PARTITION_BATCH) {
        let inputs = chunk
            .iter()
            .map(|v| {
                let mut sd = base.clone();
                sd.location = Some(spec::partition_location(
                    &table.location,
                    &table.partition_keys,
                    v,
                ));
                PartitionInput::builder()
                    .set_values(Some(v.clone()))
                    .storage_descriptor(sd)
                    .build()
            })
            .collect::<Vec<_>>();
        let res = client
            .batch_create_partition()
            .set_catalog_id(opt(catalog_id))
            .database_name(&table.database)
            .table_name(&table.name)
            .set_partition_input_list(Some(inputs))
            .send()
            .await
            .map_err(|e| glue_error(&format!("batch_create_partition {}", table.full_name()), e))?;
        let mut existing = Vec::new();
        for e in res.errors() {
            let values = e.partition_values().to_vec();
            let detail = e.error_detail();
            let code = detail.and_then(|d| d.error_code()).unwrap_or_default();
            if code == "AlreadyExistsException" {
                existing.push(values);
            } else {
                let msg = detail.and_then(|d| d.error_message()).unwrap_or_default();
                return Err(err(format!(
                    "glue batch_create_partition {}: the partition {values:?} was refused: {code}: {msg}",
                    table.full_name()
                )));
            }
        }
        for v in chunk {
            if existing.contains(v) {
                out.existing.push(v.clone());
            } else {
                out.added.push(v.clone());
            }
        }
    }
    Ok(out)
}

/// Lists the partitions of a table that match `expression` (Glue's filter
/// syntax, for example `dt >= '2026-12-01'`; empty: all), at most `max`.
/// More than `max` is an error, not a cut list.
pub async fn list_partitions(
    client: &Client,
    catalog_id: &str,
    database: &str,
    table: &str,
    expression: &str,
    max: usize,
) -> Result<Vec<Partition>, ConstructorError> {
    let full = format!("{database}.{table}");
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let page = (max + 1 - out.len()).min(1000) as i32;
        let res = client
            .get_partitions()
            .set_catalog_id(opt(catalog_id))
            .database_name(database)
            .table_name(table)
            .set_expression(opt(expression))
            .max_results(page)
            .set_next_token(token.take())
            .send()
            .await
            .map_err(|e| glue_error(&format!("get_partitions {full}"), e))?;
        let parts = res.partitions();
        for p in parts {
            out.push(Partition {
                values: p.values().to_vec(),
                location: p
                    .storage_descriptor()
                    .and_then(|sd| sd.location())
                    .unwrap_or_default()
                    .to_string(),
            });
        }
        if out.len() > max {
            return Err(spec::over_cap(&full, max));
        }
        match res.next_token() {
            Some(t) if !t.is_empty() && !parts.is_empty() => token = Some(t.to_string()),
            _ => return Ok(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1407: a client keeps connections that live on the runtime
    /// that opened them, so each runtime gets its own client.
    #[test]
    fn each_runtime_gets_its_own_client() {
        fn on_a_new_runtime() -> (Client, Client) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            // Makes clients only: no call goes to this endpoint.
            let make = || client("us-east-1", "https://192.0.2.10:1407");
            rt.block_on(async { (make().await, make().await) })
        }
        // The clones of one client share their config.
        let (a1, a2) = on_a_new_runtime();
        assert!(
            std::ptr::eq(a1.config(), a2.config()),
            "one client for one runtime"
        );
        let (b1, _) = on_a_new_runtime();
        assert!(
            !std::ptr::eq(a1.config(), b1.config()),
            "a new runtime gets a new client"
        );
    }
}
