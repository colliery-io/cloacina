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

//! `cloacina-provider-sql-common`: the code that the SQL providers share
//! (CLOACINA-T-1452).
//!
//! - [`new_rows`] makes the SQL of the `new_rows` trigger and its cursor.
//!   The duckdb, mysql and postgres providers use it.
//! - [`settings`] reads the settings of a named connection from the
//!   environment. The mysql and postgres providers use it.
//! - `test_support` (feature `test-support`) holds the TLS test harness and
//!   the variable map that the provider tests use.
//!
//! The crate has no dependency on cloacina core. Errors are text; a provider
//! makes its own error type from the text.

pub mod new_rows;
pub mod settings;

#[cfg(feature = "test-support")]
pub mod test_support;
