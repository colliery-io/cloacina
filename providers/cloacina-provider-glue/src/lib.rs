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

//! `cloacina-provider-glue`: Glue Data Catalog members for cloacina
//! workflows (COLLIERY-I-0697, CLOACINA-T-1341). The Data Catalog only:
//! Glue ETL (jobs, crawlers, Glue triggers) is out.
//!
//! - `create_database`, `create_table`: make a database and an external
//!   table; each succeeds when the same one is there already.
//! - `update_table_schema`: sets the columns of a table; the new table
//!   version goes in the context.
//! - `get_table_schema`: reads the columns, partition keys, location,
//!   format and version of a table into the context.
//! - `add_partitions`, `list_partitions`: partitions of a table.
//! - `schema_changed` is a trigger: it fires when a table gets a version
//!   with another schema. Its cursor keeps the version it last saw.
//!
//! Each member has `region`, `endpoint` and `catalog_id` in its config.
//! Credentials come only from the AWS SDK's default chain; the crate reads no
//! credential variable. The provider is native: grants are advisory.

// The macros emit wasm-guest glue that the host build does not use.
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg that the lint flags.
#![allow(unexpected_cfgs)]

pub mod ops;
pub mod spec;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};
use serde_json::{Value, json};

use spec::Column;

fn columns_value(columns: &[Column]) -> Value {
    serde_json::to_value(columns).unwrap_or(Value::Null)
}

/// Puts what a member knows of a table in the context.
fn set_table(set: impl Fn(&str, Value), t: &ops::TableInfo) {
    set("database", Value::from(t.database.as_str()));
    set("table", Value::from(t.name.as_str()));
    set("version_id", Value::from(t.version_id.as_str()));
    set("columns", columns_value(&t.columns));
    set("partition_keys", columns_value(&t.partition_keys));
    set("location", Value::from(t.location.as_str()));
    set(
        "format",
        Value::from(t.format.map(spec::Format::name).unwrap_or_default()),
    );
}

/// Creates a database in the Data Catalog. A database of that name with the
/// same description and location is fine: the task succeeds and `created`
/// is false. One with another description or location fails the task.
///
/// Context out: `database`, `created`.
#[constructor(
    kind = task,
    name = "create_database",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Creates a Glue database; succeeds when the same database is there.",
    author = "cloacina"
)]
pub struct CreateDatabase {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The database name.
    #[config]
    database: String,
    /// A description. Can be empty.
    #[config]
    description: String,
    /// The location of the database, for example `s3://bucket/warehouse/`.
    /// Can be empty.
    #[config]
    location_uri: String,
}

impl CreateDatabase {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let client = ops::client(&self.region, &self.endpoint).await;
        let created = ops::create_database(
            &client,
            &ops::NewDatabase {
                catalog_id: &self.catalog_id,
                name: &self.database,
                description: &self.description,
                location_uri: &self.location_uri,
            },
        )
        .await?;
        self.set("database", self.database.as_str());
        self.set("created", created);
        Ok(())
    }
}

/// Creates an external table over S3: columns, partition keys, location and
/// format (`parquet`, `csv`, `json` or `orc`). A table of that name with the
/// same columns, partition keys, location and format is fine: the task
/// succeeds and `created` is false. One with other settings fails the task.
///
/// `columns` and `partition_keys` are JSON lists:
/// `[{"name": "id", "type": "bigint", "comment": "..."}]` (the comment can
/// be left out). An empty `columns` takes `new_columns` from the context.
///
/// Context out: `created`, and what `get_table_schema` puts.
#[constructor(
    kind = task,
    name = "create_table",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Creates a Glue table over S3 with columns, partition keys, location and format.",
    author = "cloacina"
)]
pub struct CreateTable {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The database of the table.
    #[config]
    database: String,
    /// The table name.
    #[config]
    table: String,
    /// The columns, as a JSON list. Empty: `new_columns` from the context.
    #[config]
    columns: String,
    /// The partition keys, as a JSON list. Empty: no partitions.
    #[config]
    partition_keys: String,
    /// The S3 location of the data, for example `s3://bucket/tables/orders/`.
    #[config]
    location: String,
    /// `parquet`, `csv`, `json` or `orc`.
    #[config]
    format: String,
    /// A description. Can be empty.
    #[config]
    description: String,
    /// The columns of this run, when `columns` is empty.
    #[param(optional)]
    new_columns: Option<Vec<Column>>,
}

impl CreateTable {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let columns = spec::pick_columns(&self.columns, self.new_columns.as_deref())?;
        let keys = spec::parse_columns(&self.partition_keys, "the config `partition_keys`")?;
        let format = spec::Format::from_name(&self.format)?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let (created, info) = ops::create_table(
            &client,
            &ops::NewTable {
                catalog_id: &self.catalog_id,
                database: &self.database,
                name: &self.table,
                columns: &columns,
                partition_keys: &keys,
                location: &self.location,
                format,
                description: &self.description,
            },
        )
        .await?;
        set_table(|k, v| self.set(k, v), &info);
        self.set("created", created);
        Ok(())
    }
}

/// Sets the columns of a table: the new list replaces the old one. The rest
/// of the table (partition keys, location, format, parameters) stays. Glue
/// keeps the old version; the new version id goes in the context.
///
/// The update names the version it read, so a change made by someone else
/// in between fails the task instead of being lost. Columns that are already
/// these make no new version: `changed` is false.
///
/// Partitions keep the columns they were made with; Athena reads the
/// table's columns.
///
/// Context out: `previous_version_id`, `changed`, and what
/// `get_table_schema` puts (after the update).
#[constructor(
    kind = task,
    name = "update_table_schema",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Sets the columns of a Glue table and puts the new table version in the context.",
    author = "cloacina"
)]
pub struct UpdateTableSchema {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The database of the table.
    #[config]
    database: String,
    /// The table name.
    #[config]
    table: String,
    /// The new columns, as a JSON list. Empty: `new_columns` from the
    /// context.
    #[config]
    columns: String,
    /// The new columns of this run, when `columns` is empty.
    #[param(optional)]
    new_columns: Option<Vec<Column>>,
}

impl UpdateTableSchema {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let columns = spec::pick_columns(&self.columns, self.new_columns.as_deref())?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let up = ops::update_columns(
            &client,
            &self.catalog_id,
            &self.database,
            &self.table,
            &columns,
        )
        .await?;
        set_table(|k, v| self.set(k, v), &up.after);
        self.set("previous_version_id", up.before.version_id.as_str());
        self.set("changed", up.changed);
        Ok(())
    }
}

/// Reads the schema of a table into the context.
///
/// Context out: `database`, `table`, `version_id`, `columns` and
/// `partition_keys` (lists of `{"name", "type", "comment"}`), `location`,
/// `format` (`parquet`, `csv`, `json`, `orc`, or empty for another format).
#[constructor(
    kind = task,
    name = "get_table_schema",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Reads the columns, partition keys, location, format and version of a Glue table.",
    author = "cloacina"
)]
pub struct GetTableSchema {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The database of the table.
    #[config]
    database: String,
    /// The table name.
    #[config]
    table: String,
}

impl GetTableSchema {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let client = ops::client(&self.region, &self.endpoint).await;
        let info = ops::get_table(&client, &self.catalog_id, &self.database, &self.table).await?;
        set_table(|k, v| self.set(k, v), &info);
        Ok(())
    }
}

/// Adds partitions to a table. Each partition gives one value per partition
/// key, in key order: `[["2026-12-03", "eu"], ...]`. A partition gets the
/// table's storage settings and the location
/// `<table location>/<key>=<value>/...`. A partition that is there already
/// is not an error: it is listed in `existing`.
///
/// Context out: `added` and `existing` (lists of value lists),
/// `added_count`.
#[constructor(
    kind = task,
    name = "add_partitions",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Adds partitions to a Glue table, under the table's location.",
    author = "cloacina"
)]
pub struct AddPartitions {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The database of the table.
    #[config]
    database: String,
    /// The table name.
    #[config]
    table: String,
    /// The partitions, as a JSON list of value lists. Empty:
    /// `partition_values` from the context.
    #[config]
    partitions: String,
    /// The partitions of this run, when `partitions` is empty.
    #[param(optional)]
    partition_values: Option<Vec<Vec<String>>>,
}

impl AddPartitions {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let client = ops::client(&self.region, &self.endpoint).await;
        let info = ops::get_table(&client, &self.catalog_id, &self.database, &self.table).await?;
        let values = spec::pick_partition_values(
            &self.partitions,
            self.partition_values.as_deref(),
            &info.partition_keys,
        )?;
        let added = ops::add_partitions(&client, &self.catalog_id, &info, &values).await?;
        self.set("added_count", added.added.len() as u64);
        self.set("added", json!(added.added));
        self.set("existing", json!(added.existing));
        Ok(())
    }
}

/// Lists the partitions of a table that match `expression`, at most
/// `max_partitions`. More partitions than that fail the task (the list is
/// not cut): narrow the expression or raise the cap.
///
/// Context out: `partitions` (a list of `{"values", "location"}`),
/// `partition_count`.
#[constructor(
    kind = task,
    name = "list_partitions",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Lists the partitions of a Glue table, with a cap.",
    author = "cloacina"
)]
pub struct ListPartitions {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The database of the table.
    #[config]
    database: String,
    /// The table name.
    #[config]
    table: String,
    /// A Glue partition filter, for example `dt >= '2026-12-01'`. Empty: all.
    #[config]
    expression: String,
    /// The most partitions the context takes: 1 to 100000.
    #[config]
    max_partitions: u64,
}

impl ListPartitions {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let max = spec::max_partitions(self.max_partitions)?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let parts = ops::list_partitions(
            &client,
            &self.catalog_id,
            &self.database,
            &self.table,
            &self.expression,
            max,
        )
        .await?;
        let list: Vec<Value> = parts
            .iter()
            .map(|p| json!({ "values": p.values, "location": p.location }))
            .collect();
        self.set("partition_count", list.len() as u64);
        self.set("partitions", list);
        Ok(())
    }
}

/// Fires when a table gets a version with another schema: other column
/// names or types, or other partition keys. The cursor keeps the version id
/// it last saw and a hash of that version's schema:
/// `{"version_id": "4", "schema": "<16 hex digits>"}`.
///
/// - The first poll (no cursor) stores the current version and does not
///   fire: the schema the table has when the trigger starts is not a change.
/// - A new version with the same schema (a new description, parameters or
///   location) moves the cursor and does not fire.
/// - Versions between two polls are not looked at one by one: the trigger
///   compares the version it last saw with the current one.
///
/// The fire context gets `previous_version_id` and what `get_table_schema`
/// puts.
#[constructor(
    kind = trigger,
    name = "schema_changed",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires when a Glue table gets a version with another schema.",
    author = "cloacina"
)]
pub struct SchemaChanged {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The database of the table.
    #[config]
    database: String,
    /// The table to watch.
    #[config]
    table: String,
}

impl SchemaChanged {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        let client = ops::client(&self.region, &self.endpoint).await;
        let info = ops::get_table(&client, &self.catalog_id, &self.database, &self.table).await?;
        let stored = self.cursor();
        let d = spec::decide(stored.as_ref(), &info.version_id, &info.schema_hash())?;
        if let Some(c) = d.cursor {
            self.set_cursor(c);
        }
        if !d.fire {
            return Ok(false);
        }
        set_table(|k, v| self.set(k, v), &info);
        self.set(
            "previous_version_id",
            d.previous_version_id.unwrap_or_default(),
        );
        Ok(true)
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [
        CreateDatabase,
        CreateTable,
        UpdateTableSchema,
        GetTableSchema,
        AddPartitions,
        ListPartitions
    ],
    trigger = [SchemaChanged],
);
