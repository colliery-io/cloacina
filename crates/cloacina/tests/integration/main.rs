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

// This file is intentionally left empty.
// It serves as the entry point for integration tests in this directory.
//
// The test fixtures use Arc<Mutex<TestFixture>> with std::sync::Mutex
// because they're shared across tests. The MutexGuard is held across
// .await points (initialize, reset_database) which is safe here because
// tests run serially via #[serial].
#![allow(clippy::await_holding_lock)]
#![allow(unexpected_cfgs)]

pub mod accumulator_dropped_events;
pub mod computation_graph;
pub mod context;
pub mod dal;
pub mod database;
pub mod error;
pub mod error_paths;
pub mod event_dedup;
pub mod executor;
pub mod fidius_validation;
pub mod graph_cache_input_errors;
pub mod graph_library_lifetime;
pub mod invoked_graph_outputs;
pub mod logging;
pub mod models;
pub mod packaged_async_tasks;
#[cfg(feature = "sqlite")]
pub mod packaged_new_version_schedules;
pub mod packaged_polling_accumulator;
#[cfg(feature = "sqlite")]
pub mod packaged_priority;
pub mod packaged_task_logs;
pub mod packaging;
pub mod packaging_inspection;
pub mod primitive_only_packaging;
pub mod reactor_restart;
pub mod registry_simple_functional_test;
pub mod registry_storage_tests;
pub mod registry_workflow_registry_tests;
pub mod runner_configurable_registry_tests;
pub mod scheduler;
pub mod signing;
// It opens a SQLite database; the Postgres lane builds without `sqlite`. The
// `sqlite_` prefix puts its tests in the SQLite lane's name filter.
#[cfg(feature = "sqlite")]
pub mod sqlite_poll_trigger_load_window;
// It opens a SQLite database; the Postgres lane builds without `sqlite`. The
// `sqlite_` prefix puts its tests in the SQLite lane's name filter.
#[cfg(feature = "sqlite")]
pub mod sqlite_runner_graph_supervision;
// It opens a SQLite database; the Postgres lane builds without `sqlite`. The
// `sqlite_` prefix puts its tests in the SQLite lane's name filter.
#[cfg(feature = "sqlite")]
pub mod sqlite_runner_reactor_subscription;
// It opens a SQLite database; the Postgres lane builds without `sqlite`. The
// `sqlite_` prefix puts its tests in the SQLite lane's name filter.
#[cfg(feature = "sqlite")]
pub mod sqlite_runner_run_versions;
// It opens a SQLite database; the Postgres lane builds without `sqlite`. The
// `sqlite_` prefix puts its tests in the SQLite lane's name filter.
#[cfg(feature = "sqlite")]
pub mod sqlite_stream_accumulator_state;
pub mod task;
pub mod unified_workflow;
pub mod workflow;

#[path = "../fixtures.rs"]
mod fixtures;
