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

//! `cloacina-provider-athena`: Athena members for cloacina workflows
//! (COLLIERY-I-0697, CLOACINA-T-1340).
//!
//! - `run_query` starts a query and waits for it. The result stays on S3;
//!   the context gets its S3 path, the query id, the state and the bytes the
//!   query scanned.
//! - `query_returns_rows` is a trigger: each poll runs its query, and it
//!   fires when the query returns a row.
//!
//! Each member has `region`, `endpoint`, `workgroup`, `database`,
//! `output_location`, `query` and `timeout_secs` in its config. Credentials
//! come only from the AWS SDK's default chain; the crate reads no credential
//! variable. The provider is native: grants are advisory.

// The macros emit wasm-guest glue that the host build does not use.
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg that the lint flags.
#![allow(unexpected_cfgs)]

pub mod ops;
pub mod spec;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};
use serde_json::Value;

/// Puts what a member knows of a query that succeeded in the context.
fn set_done(set: impl Fn(&str, Value), done: ops::Done) {
    set("query_execution_id", Value::from(done.id));
    set("state", Value::from(done.state));
    set("data_scanned_bytes", Value::from(done.data_scanned_bytes));
    set("result_location", Value::from(done.result_location));
    set("result_bucket", Value::from(done.result_bucket));
    // `object_key` too, so a `get_object` node of `cloacina-provider-s3`
    // with an empty `key` and an empty `prefix` reads the result.
    set("object_key", Value::from(done.result_key.clone()));
    set("result_key", Value::from(done.result_key));
}

/// Runs a query and waits for it to end. The result stays on S3.
///
/// Context out: `query_execution_id`, `state`, `data_scanned_bytes`,
/// `result_location` (`s3://bucket/key`), `result_bucket`, `result_key`, and
/// `object_key` (the same as `result_key`).
///
/// A query that fails or is cancelled fails the task with Athena's reason. A
/// query that has not ended after `timeout_secs` is stopped, and the task
/// fails.
#[constructor(
    kind = task,
    name = "run_query",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Runs an Athena query, waits for it, and puts the S3 path of its result in the context.",
    author = "cloacina"
)]
pub struct RunQuery {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Athena. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The workgroup. Empty: `primary`.
    #[config]
    workgroup: String,
    /// The database of the query. Empty: the query names it, or `default`.
    #[config]
    database: String,
    /// The S3 URI for the result, for example `s3://bucket/athena/`. Empty:
    /// the output location of the workgroup.
    #[config]
    output_location: String,
    /// The query. Empty: the context gives `query_text`.
    #[config]
    query: String,
    /// How long the task waits for the query, in seconds. Then it stops the
    /// query and fails.
    #[config]
    timeout_secs: u64,
    /// The query of this run, when `query` is empty.
    #[param(optional)]
    query_text: Option<String>,
}

impl RunQuery {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let sql = spec::pick_query(self.query_text.as_deref(), &self.query)?;
        let timeout = spec::timeout(self.timeout_secs)?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let done = ops::run(
            &client,
            &ops::Query {
                sql: &sql,
                workgroup: &self.workgroup,
                database: &self.database,
                output_location: &self.output_location,
            },
            timeout,
        )
        .await?;
        set_done(|k, v| self.set(k, v), done);
        Ok(())
    }
}

/// Runs its query on each poll, and fires when the query returns a row. It
/// reads the first page of the result only (the header row and one row).
///
/// Each poll is one Athena query, and Athena charges for the data each query
/// scans. Set the poll interval and the query with that in mind.
///
/// The fire context gets what `run_query` puts in the context. The trigger
/// keeps no cursor: a query that returns rows fires on each poll.
#[constructor(
    kind = trigger,
    name = "query_returns_rows",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Runs an Athena query on each poll and fires when it returns a row.",
    author = "cloacina"
)]
pub struct QueryReturnsRows {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// An endpoint URL for Athena. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The workgroup. Empty: `primary`.
    #[config]
    workgroup: String,
    /// The database of the query. Empty: the query names it, or `default`.
    #[config]
    database: String,
    /// The S3 URI for the result. Empty: the output location of the workgroup.
    #[config]
    output_location: String,
    /// The query.
    #[config]
    query: String,
    /// How long a poll waits for the query, in seconds. Then it stops the
    /// query, and the poll fails.
    #[config]
    timeout_secs: u64,
}

impl QueryReturnsRows {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        let sql = spec::pick_query(None, &self.query)?;
        let timeout = spec::timeout(self.timeout_secs)?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let done = ops::run(
            &client,
            &ops::Query {
                sql: &sql,
                workgroup: &self.workgroup,
                database: &self.database,
                output_location: &self.output_location,
            },
            timeout,
        )
        .await?;
        let (rows, labels) = ops::first_page(&client, &done.id, spec::TRIGGER_PAGE_ROWS).await?;
        if !spec::has_data_row(&rows, &labels) {
            return Ok(false);
        }
        set_done(|k, v| self.set(k, v), done);
        Ok(true)
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [RunQuery],
    trigger = [QueryReturnsRows],
);
