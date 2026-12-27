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

//! The tests of the constructor runtime and of the providers, in one test
//! program: each program links wasmtime, which takes most of its build time
//! (CLOACINA-T-1672). Run the tests of one file with its name as the filter:
//!
//! ```sh
//! cargo test -p cloacina --features constructors-wasm --test constructors constructor_provider_http::
//! ```
//!
//! The tests share one process. A test that changes a setting of the process
//! (`set_provider_search_path`, the extra CA bundle) goes into a program of its
//! own beside this folder: `constructor_runtime_pin_wasm.rs` is one. An
//! environment variable must have a name that only one test uses.
#![cfg(feature = "constructors-wasm")]

mod constructor_accumulator_wasm;
mod constructor_macro_wasm;
mod constructor_provider_async_wasm;
mod constructor_provider_athena_native;
mod constructor_provider_glue_native;
mod constructor_provider_http;
mod constructor_provider_http_base;
mod constructor_provider_iceberg_native;
mod constructor_provider_native;
mod constructor_provider_native_package;
mod constructor_provider_old_sync_wasm;
mod constructor_provider_package_wasm;
mod constructor_provider_pagerduty;
mod constructor_provider_postgres_native;
mod constructor_provider_s3_native;
mod constructor_provider_slack;
mod constructor_reactor_scheduler_wasm;
mod constructor_reactor_wasm;
mod constructor_seed_library_wasm;
mod constructor_trigger_macro_wasm;
mod constructor_trigger_wasm;
mod macro_manifest;
