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

//! The agent fleet of the Cloacina API server.
//!
//! Do not depend on this crate. It is a part of `cloacina-server`, which has
//! the same version and uses these modules at its own paths. It has no API
//! promise.
//!
//! # Modules
//!
//! - [`fleet_executor`], [`fleet_coordinator`], [`agent_registry`],
//!   [`fleet_sweep`], [`fleet_poll_dispatcher`], [`reactor_assigner`] and
//!   [`delivery_sink`]: work sent to the agent fleet, and the roster of agents.
//! - [`actuator`] and [`autoscaler`]: the size of each tenant's agent pools,
//!   and the build Jobs. [`placement_check`] finds the pools that no node can
//!   run.
//! - [`package_sources`] and [`secrets`]: the credentials of a build and the
//!   secrets of a task.
//! - [`tenant_databases`] and [`startup_migrations`]: the connections and the
//!   migrations of each tenant schema.
//! - [`task_output`]: the size limit of a task's output.

#![warn(missing_docs)]
#![warn(clippy::missing_errors_doc)]

pub mod actuator;
pub mod agent_registry;
pub mod autoscaler;
pub mod builder_keys;
pub mod delivery_sink;
pub mod fleet_coordinator;
pub mod fleet_executor;
pub mod fleet_poll_dispatcher;
pub mod fleet_sweep;
pub mod package_needs;
pub mod package_sources;
pub mod placement_check;
pub mod reactor_assigner;
pub mod secrets;
pub mod startup_migrations;
pub mod task_output;
pub mod tenant_databases;
