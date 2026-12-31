/*
 *  Copyright 2025-2026 Colliery Software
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

//! The wrapper types of the Python API of the `cloaca` wheel.
//!
//! These types wrap the Rust API of Cloacina for Python users:
//! - `PyDefaultRunner`, `PyWorkflowResult`, `PyTaskResult`: workflow execution.
//! - `PyDefaultRunnerConfig`: the runner configuration.
//! - `PyDatabaseAdmin`, `PyTenantConfig`, `PyTenantCredentials`: admin.
//! - `PyTriggerResult`: trigger results.
//! - `PyRetryPolicy`, `PyBackoffStrategy`, `PyRetryCondition`: the retry
//!   configuration.

#[cfg(feature = "postgres")]
pub mod admin;
pub mod context;
pub mod runner;
pub mod trigger;
pub mod value_objects;

#[cfg(feature = "postgres")]
pub use admin::{PyDatabaseAdmin, PyTenantConfig, PyTenantCredentials};
pub use context::PyDefaultRunnerConfig;
pub use runner::{PyDefaultRunner, PyTaskResult, PyWorkflowResult};
pub use trigger::PyTriggerResult;
pub use value_objects::{PyBackoffStrategy, PyRetryCondition, PyRetryPolicy, PyRetryPolicyBuilder};
