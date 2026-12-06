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

//! `cloacina-provider-iceberg`: Apache Iceberg tables in the Glue catalog,
//! for cloacina workflows (COLLIERY-I-0697, A5, CLOACINA-T-1342).
//!
//! - `list_snapshots`: puts the snapshots of a table in the context, with a
//!   cap.
//! - `append_rows`: writes the rows of the context to one Parquet data file
//!   and commits one snapshot. No query engine takes part.
//! - `new_snapshot` is a trigger: it fires when the table's current snapshot
//!   comes after the one in its cursor.
//!
//! Each member has `region`, `endpoint`, `catalog_id`, `warehouse`,
//! `database` and `table` in its config. Credentials come only from the AWS
//! SDK's default chain; the crate reads no credential variable. The provider
//! is native: grants are advisory.

// The macros emit wasm-guest glue that the host build does not use.
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg that the lint flags.
#![allow(unexpected_cfgs)]

#[cfg(feature = "fixture")]
pub mod fixture;
pub mod ops;
pub mod spec;
pub mod storage;
pub mod write;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};
use serde_json::{Value, json};

use spec::SnapshotInfo;

fn snapshot_value(s: &SnapshotInfo) -> Value {
    serde_json::to_value(s).unwrap_or(Value::Null)
}

/// Lists the snapshots of a table, oldest first (by sequence number, not
/// id), at most `max_snapshots`. More snapshots than that fail the task (the
/// list is not cut): raise the cap or expire old snapshots.
///
/// Context out: `database`, `table`, `snapshots` (a list of
/// `{"snapshot_id", "parent_snapshot_id", "sequence_number",
/// "timestamp_ms", "timestamp", "operation", "summary"}`), `snapshot_count`,
/// `current_snapshot_id` (null for a table with no snapshot),
/// `metadata_location`.
#[constructor(
    kind = task,
    name = "list_snapshots",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Lists the snapshots of an Iceberg table in the Glue catalog, with a cap.",
    author = "cloacina"
)]
pub struct ListSnapshots {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue and S3. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The warehouse, for example `s3://bucket/warehouse`. Can be empty:
    /// reads do not use it.
    #[config]
    warehouse: String,
    /// The Glue database of the table.
    #[config]
    database: String,
    /// The table name.
    #[config]
    table: String,
    /// The most snapshots the context takes: 1 to 100000.
    #[config]
    max_snapshots: u64,
}

impl ListSnapshots {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let max = spec::max_snapshots(self.max_snapshots)?;
        let cfg = ops::CatalogConfig {
            region: self.region.clone(),
            endpoint: self.endpoint.clone(),
            catalog_id: self.catalog_id.clone(),
            warehouse: self.warehouse.clone(),
        };
        let t = ops::read_snapshots(&cfg, &self.database, &self.table).await?;
        spec::check_cap(
            t.snapshots.len(),
            max,
            &format!("{}.{}", self.database, self.table),
        )?;
        let list: Vec<Value> = t.snapshots.iter().map(snapshot_value).collect();
        self.set("database", self.database.as_str());
        self.set("table", self.table.as_str());
        self.set("snapshot_count", list.len() as u64);
        self.set("snapshots", list);
        self.set(
            "current_snapshot_id",
            json!(t.current.as_ref().map(|s| s.snapshot_id)),
        );
        self.set("metadata_location", t.metadata_location.as_str());
        Ok(())
    }
}

/// Appends the rows of the context to a table: one Parquet data file on
/// S3, then one snapshot (a fast append) through the Glue catalog. Athena
/// takes no part.
///
/// `rows` is a list of objects from column name to value, for example
/// `[{"id": 1, "name": "Robin"}]`. The columns of the table can be boolean,
/// int, long, float, double, date, timestamp, timestamptz and string; a
/// table with a column of a different type, or with partitions, is refused.
/// A row can leave out an optional column. No row: nothing is committed.
///
/// A run is not idempotent by itself: a second attempt commits the rows
/// again. With `append_key` in the context, the snapshot keeps the key in
/// its summary (`cloacina.append-key`), and a run whose key is in a
/// snapshot of the table commits nothing and gives that snapshot.
///
/// A commit that another writer wins is tried again on the new state of the
/// table (table properties `commit.retry.*`). When each try loses, the task
/// fails with "commit conflict"; the table has no snapshot of the run, and
/// its data file stays in S3 with no snapshot.
///
/// Context out: `database`, `table`, `snapshot_id`, `row_count`,
/// `committed`, `data_files`, `metadata_location`.
#[constructor(
    kind = task,
    name = "append_rows",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Appends rows to an Iceberg table in the Glue catalog: one data file, one snapshot, no Athena.",
    author = "cloacina"
)]
pub struct AppendRows {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue and S3. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The warehouse, for example `s3://bucket/warehouse`. Can be empty:
    /// the data file goes under the location of the table.
    #[config]
    warehouse: String,
    /// The Glue database of the table.
    #[config]
    database: String,
    /// The table name.
    #[config]
    table: String,
    /// The rows to append: a list of objects from column name to value.
    #[param(optional)]
    rows: Option<Value>,
    /// A key of this run. A snapshot that has it stops a second append.
    #[param(optional)]
    append_key: Option<String>,
}

impl AppendRows {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let rows = spec::pick_rows(self.rows.as_ref())?;
        let key = spec::pick_append_key(self.append_key.as_deref());
        let cfg = ops::CatalogConfig {
            region: self.region.clone(),
            endpoint: self.endpoint.clone(),
            catalog_id: self.catalog_id.clone(),
            warehouse: self.warehouse.clone(),
        };
        let catalog = ops::catalog(&cfg).await?;
        let done = write::append(catalog.as_ref(), &self.database, &self.table, rows, key).await?;
        self.set("database", self.database.as_str());
        self.set("table", self.table.as_str());
        self.set("snapshot_id", json!(done.snapshot_id));
        self.set("row_count", done.row_count);
        self.set("committed", done.committed);
        self.set("data_files", done.data_files);
        self.set("metadata_location", done.metadata_location.as_str());
        Ok(())
    }
}

/// Fires when the table's current snapshot comes after the one in the
/// cursor: a higher sequence number (in a format version 1 table, a later
/// time). Snapshot ids are random, so they do not give the order. The cursor
/// keeps the snapshot it last saw:
/// `{"snapshot_id": 123, "sequence_number": 4, "timestamp_ms": 1764770000000}`.
///
/// - The first poll (no cursor) stores the current snapshot and does not
///   fire: the snapshots a table has when the trigger starts are not new. A
///   table with no snapshot stores `"snapshot_id": null`; its first snapshot
///   fires.
/// - Several commits between two polls make one fire, for the current
///   snapshot; `new_snapshot_ids` lists each of them.
/// - A rollback to an older snapshot moves the cursor and does not fire.
///
/// The fire context gets `database`, `table`, the fields of the current
/// snapshot (`snapshot_id`, `parent_snapshot_id`, `sequence_number`,
/// `timestamp_ms`, `timestamp`, `operation`, `summary`),
/// `previous_snapshot_id` (null when the table had none), and
/// `new_snapshot_ids` (oldest first).
#[constructor(
    kind = trigger,
    name = "new_snapshot",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires when an Iceberg table in the Glue catalog gets a new snapshot.",
    author = "cloacina"
)]
pub struct NewSnapshot {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Glue and S3. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The catalog (an AWS account id). Empty: the catalog of the account.
    #[config]
    catalog_id: String,
    /// The warehouse, for example `s3://bucket/warehouse`. Can be empty:
    /// reads do not use it.
    #[config]
    warehouse: String,
    /// The Glue database of the table.
    #[config]
    database: String,
    /// The table to watch.
    #[config]
    table: String,
}

impl NewSnapshot {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        let cfg = ops::CatalogConfig {
            region: self.region.clone(),
            endpoint: self.endpoint.clone(),
            catalog_id: self.catalog_id.clone(),
            warehouse: self.warehouse.clone(),
        };
        let t = ops::read_snapshots(&cfg, &self.database, &self.table).await?;
        let stored = self.cursor();
        let d = spec::decide(stored.as_ref(), &t.snapshots, t.current.as_ref())?;
        if let Some(c) = d.cursor {
            self.set_cursor(c);
        }
        if !d.fire {
            return Ok(false);
        }
        let Some(current) = t.current else {
            return Ok(false);
        };
        if let Value::Object(fields) = snapshot_value(&current) {
            for (k, v) in fields {
                self.set(&k, v);
            }
        }
        self.set("database", self.database.as_str());
        self.set("table", self.table.as_str());
        self.set("previous_snapshot_id", json!(d.previous_snapshot_id));
        let ids: Vec<i64> = d.new_snapshots.iter().map(|s| s.snapshot_id).collect();
        self.set("new_snapshot_ids", ids);
        Ok(true)
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [ListSnapshots, AppendRows],
    trigger = [NewSnapshot],
);
