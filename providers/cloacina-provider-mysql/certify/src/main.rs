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

//! The certify harness and consumer fixture of `cloacina-provider-mysql`
//! (CLOACINA-T-1332). It follows the harness of the postgres provider.
//!
//! This file holds the workflows. The steps that run them are shared with the
//! other SQL providers: `certify/harness.rs` of `cloacina-provider-sql-common`.
//!
//! Needs a MySQL: `MYSQL_TEST_HOST` and `MYSQL_TEST_PORT`, by default the
//! `angreal services` database on 127.0.0.1:13306. The harness sets the
//! `MYSQL_CERTIFY_*` variables itself. Exit 0 earns the compat claim.

// `#[workflow]` emits `cfg(feature = "packaged")` arms; this crate has none.
#![allow(unexpected_cfgs)]

use cloacina::{Context, TaskError, task, trigger, workflow};
use serde_json::{Value, json};

// The shared steps of the SQL provider harnesses (CLOACINA-T-1452).
#[path = "../../../cloacina-provider-sql-common/certify/harness.rs"]
mod harness;
use harness::{FLAG_FIRES, NEW_ORDER_FIRES};

const PROVIDER: &str = "cloacina-provider-mysql";

#[workflow(name = "setup", description = "Make the tables")]
pub mod setup {
    use super::*;

    constructor!(
        id = "drop_orders",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "DROP TABLE IF EXISTS certify_my_orders" },
    );
    constructor!(
        id = "drop_flags",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "DROP TABLE IF EXISTS certify_my_flags" },
        dependencies = ["drop_orders"],
    );
    constructor!(
        id = "create_orders",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "CREATE TABLE certify_my_orders (id BIGINT PRIMARY KEY, customer TEXT, total DECIMAL(10,2))"
        },
        dependencies = ["drop_flags"],
    );
    constructor!(
        id = "create_flags",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "CREATE TABLE certify_my_flags (id BIGINT PRIMARY KEY)" },
        dependencies = ["create_orders"],
    );
}

#[workflow(name = "etl", description = "Insert, read back and write to a file")]
pub mod etl {
    use super::*;

    #[task(id = "seed", dependencies = [])]
    pub async fn seed(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert(
            "sql_params",
            json!([1, "robin", "10.50", 2, "sam", "20.00", 3, "jamie", "30.25"]),
        )?;
        Ok(())
    }

    constructor!(
        id = "insert_orders",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "INSERT INTO certify_my_orders VALUES (?, ?, ?), (?, ?, ?), (?, ?, ?)"
        },
        dependencies = ["seed"],
    );

    /// The next members take one parameter, the smallest id to read.
    #[task(id = "params_for_reads", dependencies = ["insert_orders"])]
    pub async fn params_for_reads(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("sql_params", json!([2]))?;
        Ok(())
    }

    constructor!(
        id = "read_orders",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "query",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "SELECT id, customer, total FROM certify_my_orders WHERE id >= ? ORDER BY id",
            max_rows = 100
        },
        dependencies = ["params_for_reads"],
    );

    constructor!(
        id = "export_orders",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "query_to_file",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "SELECT id, customer, total FROM certify_my_orders WHERE id >= ? ORDER BY id",
            format = "parquet",
            path = "/tmp/cloacina-certify-mysql-unused.parquet"
        },
        dependencies = ["read_orders"],
    );
}

#[workflow(name = "add_order", description = "Insert one order from the context")]
pub mod add_order {
    use super::*;

    constructor!(
        id = "insert_one",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = {
            connection = "certify",
            sql = "INSERT INTO certify_my_orders VALUES (?, ?, ?)"
        },
    );
}

#[workflow(name = "raise_flag", description = "Insert a flag row")]
pub mod raise_flag {
    use super::*;

    constructor!(
        id = "insert_flag",
        from = "cloacina-provider-mysql@0.1.0",
        constructor = "execute",
        runtime = "native",
        config = { connection = "certify", sql = "INSERT INTO certify_my_flags VALUES (1)" },
    );
}

#[workflow(name = "on_flag", description = "Fired by rows_present")]
pub mod on_flag {
    use super::*;

    #[task(id = "count_flag", dependencies = [])]
    pub async fn count_flag(context: &mut Context<Value>) -> Result<(), TaskError> {
        if context.get("row_count") == Some(&json!(1)) {
            *FLAG_FIRES.lock().unwrap() += 1;
        }
        Ok(())
    }
}

#[workflow(name = "on_new_orders", description = "Fired by new_rows")]
pub mod on_new_orders {
    use super::*;

    #[task(id = "record_orders", dependencies = [])]
    pub async fn record_orders(context: &mut Context<Value>) -> Result<(), TaskError> {
        let ids: Vec<i64> = context
            .get("rows")
            .and_then(|r| r.as_array())
            .map(|rows| rows.iter().filter_map(|r| r["id"].as_i64()).collect())
            .unwrap_or_default();
        NEW_ORDER_FIRES.lock().unwrap().push(ids);
        Ok(())
    }
}

#[trigger(
    on = "on_flag",
    poll_interval = "200ms",
    from = "cloacina-provider-mysql@0.1.0",
    constructor = "rows_present",
    runtime = "native",
    config = { connection = "certify", sql = "SELECT id FROM certify_my_flags", max_rows = 10 },
)]
pub struct FlagRaised;

// `filter`, `start` and `max_rows` take their defaults (CLOACINA-T-1355).
#[trigger(
    on = "on_new_orders",
    poll_interval = "200ms",
    from = "cloacina-provider-mysql@0.1.0",
    constructor = "new_rows",
    runtime = "native",
    config = {
        connection = "certify",
        table = "certify_my_orders",
        column = "id",
        select = "id, customer, total"
    },
)]
pub struct NewOrders;

fn main() {
    // Set the connection variables before any thread starts.
    let host = std::env::var("MYSQL_TEST_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("MYSQL_TEST_PORT").unwrap_or_else(|_| "13306".into());
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("MYSQL_CERTIFY_HOST", host);
        std::env::set_var("MYSQL_CERTIFY_PORT", port);
        std::env::set_var("MYSQL_CERTIFY_USER", "cloacina");
        std::env::set_var("MYSQL_CERTIFY_PASSWORD", "cloacina");
        std::env::set_var("MYSQL_CERTIFY_DATABASE", "cloacina");
        std::env::set_var("MYSQL_CERTIFY_SSLMODE", "disable");
    }
    harness::certify_provider(PROVIDER);
}
