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

//! The route handlers and middleware of the API server.

pub mod agent;
pub mod audit;
pub mod auth;
pub mod authz;
pub mod backfills;
pub mod compiler;
pub mod delivery_ws;
pub mod error;
pub mod execution_context;
pub mod executions;
pub mod fleet;
pub mod health_graphs;
pub mod instances;
pub mod json_body;
pub mod keys;
pub mod limits;
pub mod local_auth;
pub mod login_methods;
pub mod oidc_auth;
pub mod package_sources;
mod pending_reason;
pub mod pools;
pub mod secrets;
pub mod session;
pub mod tenant_settings;
pub mod tenants;
pub mod tenants_file;
pub mod triggers;
pub mod trusted_keys;
pub mod workflows;
pub mod ws;
