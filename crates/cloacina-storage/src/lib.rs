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

//! # Cloacina storage
//!
//! The storage layer of the workflow engine [`cloacina`]. It has the database
//! connections (PostgreSQL and SQLite), the migrations, the data access layer,
//! the database models and the error types.
//!
//! Do not depend on this crate. Depend on [`cloacina`]: it has the public
//! modules of this crate at its own paths (`cloacina::dal`,
//! `cloacina::database`, `cloacina::models`, `cloacina::error`,
//! `cloacina::context`). The two crates have the same version. Some
//! items have the attribute `doc(hidden)`: they are for the crates of Cloacina
//! only, and semver does not cover them.
//!
//! ## Modules
//!
//! - [`database`]: connections, migrations and admin of the database.
//! - [`dal`]: the data access layer over both backends.
//! - [`models`]: the database models.
//! - [`context`]: the conversion of a context to and from its row.
//! - [`error`]: the error types of the engine.
//! - [`registry`]: the errors, the storage trait and the package metadata of
//!   the package registry.
//! - [`trigger`]: the trigger error and the stored trigger cursor.
//! - [`tenant_org`]: the id of a tenant in the key and signature tables.
//! - [`error_details`]: the failure text of a task, with its details.
//! - `run_alerts` (feature `server-internal`): run-finished notices for the
//!   alert webhook of the server.
//!
//! ## Features
//!
//! The features `postgres` and `sqlite` select the backends. `auth`,
//! `server-internal` and `test-support` are the features of the same name of
//! `cloacina`, which turns them on here.
//!
//! [`cloacina`]: https://docs.rs/cloacina

#![warn(missing_docs)]
#![warn(clippy::missing_errors_doc)]

pub mod context;
pub mod dal;
pub mod database;
pub mod error;
pub mod error_details;
pub mod models;
pub mod registry;
#[cfg_attr(feature = "server-internal", visibility::make(pub))]
pub(crate) mod run_alerts;
pub mod tenant_org;
pub mod trigger;

pub use database::connection::Database;
pub use database::{UniversalBool, UniversalTimestamp, UniversalUuid};

#[cfg(test)]
fn init_test_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("debug")
        .with_test_writer()
        .try_init();
}
