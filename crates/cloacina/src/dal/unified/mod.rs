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

//! Unified Data Access Layer with runtime backend selection
//!
//! This module gives one DAL implementation for the PostgreSQL and SQLite
//! backends. It selects the backend at runtime from the database connection
//! type.
//!
//! # Architecture
//!
//! The unified DAL uses the `MultiConnection` feature of Diesel to select the
//! backend at runtime. Each DAL operation calls the code of the backend that
//! the connection type names.
//!
//! # Example
//!
//! ```rust,ignore
//! use cloacina::dal::unified::DAL;
//! use cloacina::database::Database;
//!
//! // Create database with runtime backend detection
//! let db = Database::new("postgres://localhost/mydb", "mydb", 10);
//! let dal = DAL::new(db);
//!
//! // Operations automatically use the correct backend
//! let contexts = dal.context().list().await?;
//! ```

use crate::database::{AnyPool, BackendType, Database};

// Sub-modules for each entity type
// The modules that are `pub` only with `server-internal` have no doc lint:
// that feature is for the server only and has no API promise
// (CLOACINA-T-1635).
#[cfg_attr(
    feature = "server-internal",
    allow(missing_docs, clippy::missing_errors_doc)
)]
#[cfg_attr(feature = "server-internal", visibility::make(pub))]
pub(crate) mod audit_events;
pub mod checkpoint;
pub mod context;
#[cfg_attr(
    feature = "server-internal",
    allow(missing_docs, clippy::missing_errors_doc)
)]
#[cfg_attr(feature = "server-internal", visibility::make(pub))]
pub(crate) mod delivery_outbox;
pub mod execution_event;
// The row structs copy the Diesel tables column by column, so the doc lint
// is off here (CLOACINA-T-1458 note n-2, CLOACINA-T-1635).
#[allow(missing_docs)]
pub mod models;
#[cfg_attr(
    feature = "server-internal",
    allow(missing_docs, clippy::missing_errors_doc)
)]
#[cfg_attr(feature = "server-internal", visibility::make(pub))]
pub(crate) mod priority_grants;
#[cfg(any(feature = "postgres", feature = "server-internal"))]
#[cfg_attr(
    feature = "server-internal",
    allow(missing_docs, clippy::missing_errors_doc)
)]
#[cfg_attr(feature = "server-internal", visibility::make(pub))]
pub(crate) mod reactor_owner_addresses;
pub mod reactor_subscriptions;
pub mod recovery_event;
pub mod schedule;
pub mod schedule_execution;
pub mod task_execution;
pub mod task_execution_metadata;
pub mod workflow_execution;
pub mod workflow_packages;
pub mod workflow_registry_storage;

// Re-export DAL components
pub(crate) use audit_events::AuditEventDAL;
pub(crate) use checkpoint::CheckpointDAL;
pub(crate) use context::ContextDAL;
pub(crate) use delivery_outbox::DeliveryOutboxDAL;
pub(crate) use execution_event::ExecutionEventDAL;
#[cfg_attr(feature = "server-internal", visibility::make(pub))]
pub(crate) use priority_grants::PrioritySetter;
pub(crate) use priority_grants::{PriorityGrantDAL, PriorityGrantRow};
pub use reactor_subscriptions::ReactorSubscription;
pub(crate) use reactor_subscriptions::{ReactorFiring, ReactorSubscriptionsDAL};
pub(crate) use reactor_subscriptions::{compile_predicate, truncate_predicate_text};
pub(crate) use recovery_event::RecoveryEventDAL;
pub(crate) use schedule::ScheduleDAL;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use schedule_execution::RecoveryClaimResult;
pub use schedule_execution::{
    RecoveryHeartbeatResult, ScheduleExecutionDAL, ScheduleExecutionStats,
};
pub(crate) use task_execution::TaskExecutionDAL;
pub(crate) use task_execution_metadata::TaskExecutionMetadataDAL;
pub(crate) use workflow_execution::WorkflowExecutionDAL;
pub(crate) use workflow_packages::WorkflowPackagesDAL;
pub use workflow_registry_storage::UnifiedRegistryStorage;

/// The unified Data Access Layer struct.
///
/// This struct gives access to all database operations through one
/// interface for the PostgreSQL and SQLite backends.
///
/// # Thread Safety
///
/// The `DAL` struct is `Clone`, and threads can share it safely.
/// Each clone uses the same database connection pool.
#[derive(Clone, Debug)]
pub struct DAL {
    /// The database instance with connection pool
    pub database: Database,
}

impl DAL {
    /// Creates a new unified DAL instance.
    ///
    /// # Arguments
    ///
    /// * `database` - A Database instance configured for either PostgreSQL or SQLite
    ///
    /// # Returns
    ///
    /// A new DAL instance ready for database operations.
    pub fn new(database: Database) -> Self {
        DAL { database }
    }

    /// Returns the backend type for this DAL instance.
    pub fn backend(&self) -> BackendType {
        self.database.backend()
    }

    /// Returns a reference to the underlying database.
    pub fn database(&self) -> &Database {
        &self.database
    }

    /// Value of the `tenant` metric label for this DAL (CLOACINA-T-1024).
    /// It is the schema of the database of this DAL. With no schema, it is
    /// `public` (the default PostgreSQL schema, and SQLite). A server runs one
    /// runner per tenant schema in one process. Thus a metric that a runner
    /// sets needs this label to keep the tenants apart.
    pub fn tenant_label(&self) -> &str {
        self.database.schema().unwrap_or("public")
    }

    /// Returns the connection pool.
    pub fn pool(&self) -> AnyPool {
        self.database.pool()
    }

    /// Returns the reactor owner-address DAL (CLOACINA-T-0851 / CLOACINA-A-0012
    /// Amendment 3). It is a routing hint only: only the advisory lock
    /// decides ownership. It works on both backends, so tests can check the
    /// takeover race without PostgreSQL.
    #[cfg(any(feature = "postgres", feature = "server-internal"))]
    #[cfg_attr(feature = "server-internal", visibility::make(pub))]
    pub(crate) fn reactor_owner_addresses(
        &self,
    ) -> reactor_owner_addresses::ReactorOwnerAddressesDAL<'_> {
        reactor_owner_addresses::ReactorOwnerAddressesDAL::new(self)
    }

    /// Returns a checkpoint DAL for computation graph state persistence.
    pub fn checkpoint(&self) -> CheckpointDAL<'_> {
        CheckpointDAL::new(self)
    }

    /// Returns a context DAL for context operations.
    pub fn context(&self) -> ContextDAL<'_> {
        ContextDAL::new(self)
    }

    /// Returns a workflow execution DAL for workflow execution operations.
    pub fn workflow_execution(&self) -> WorkflowExecutionDAL<'_> {
        WorkflowExecutionDAL::new(self)
    }

    /// Returns a task execution DAL for task operations.
    pub fn task_execution(&self) -> TaskExecutionDAL<'_> {
        TaskExecutionDAL::new(self)
    }

    /// Returns a task execution metadata DAL for metadata operations.
    pub fn task_execution_metadata(&self) -> TaskExecutionMetadataDAL<'_> {
        TaskExecutionMetadataDAL::new(self)
    }

    /// Returns a delivery outbox DAL: the durable push channel between
    /// services. Each row names one recipient, and the DAL tracks its ack.
    #[cfg_attr(feature = "server-internal", visibility::make(pub))]
    pub(crate) fn delivery_outbox(&self) -> DeliveryOutboxDAL<'_> {
        DeliveryOutboxDAL::new(self)
    }

    /// Returns the audit-event DAL (CLOACINA-T-1024): who did what, when, in
    /// which tenant. Use it on the admin database.
    #[cfg_attr(feature = "server-internal", visibility::make(pub))]
    pub(crate) fn audit_events(&self) -> AuditEventDAL<'_> {
        AuditEventDAL::new(self)
    }

    /// Returns a recovery event DAL for recovery operations.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn recovery_event(&self) -> RecoveryEventDAL<'_> {
        RecoveryEventDAL::new(self)
    }

    /// Returns an execution event DAL for execution event operations.
    pub fn execution_event(&self) -> ExecutionEventDAL<'_> {
        ExecutionEventDAL::new(self)
    }

    /// Returns a unified schedule DAL for schedule operations.
    pub fn schedule(&self) -> ScheduleDAL<'_> {
        ScheduleDAL::new(self)
    }

    /// Returns a unified schedule execution DAL for schedule execution operations.
    pub fn schedule_execution(&self) -> ScheduleExecutionDAL<'_> {
        ScheduleExecutionDAL::new(self)
    }

    /// Returns the DAL of who set the priority of a package or a schedule
    /// (CLOACINA-T-1123).
    #[cfg_attr(feature = "server-internal", visibility::make(pub))]
    pub(crate) fn priority_grants(&self) -> PriorityGrantDAL<'_> {
        PriorityGrantDAL::new(self)
    }

    /// Returns a workflow packages DAL for package operations.
    pub fn workflow_packages(&self) -> WorkflowPackagesDAL<'_> {
        WorkflowPackagesDAL::new(self)
    }

    /// Returns a reactor subscriptions DAL for reactor-triggered workflow
    /// fan-out (COLLIERY-I-0099 / CLOACINA-T-0598).
    pub fn reactor_subscriptions(&self) -> ReactorSubscriptionsDAL<'_> {
        ReactorSubscriptionsDAL::new(self)
    }

    /// Creates a workflow registry implementation with the given storage backend.
    ///
    /// # Arguments
    ///
    /// * `storage` - A storage backend implementing `RegistryStorage`
    ///
    /// # Panics
    ///
    /// Panics if the function cannot create the workflow registry.
    /// Use [`try_workflow_registry`](Self::try_workflow_registry) for fallible construction.
    pub fn workflow_registry<S: crate::registry::traits::RegistryStorage + 'static>(
        &self,
        storage: S,
    ) -> crate::registry::workflow_registry::WorkflowRegistryImpl<S> {
        self.try_workflow_registry(storage)
            .expect("Failed to create workflow registry")
    }

    /// Creates a workflow registry implementation with the given storage backend.
    ///
    /// This is the fallible version of [`workflow_registry`](Self::workflow_registry).
    ///
    /// # Arguments
    ///
    /// * `storage` - A storage backend implementing `RegistryStorage`
    ///
    /// # Errors
    ///
    /// Returns an error if the function cannot initialize the workflow registry.
    pub fn try_workflow_registry<S: crate::registry::traits::RegistryStorage + 'static>(
        &self,
        storage: S,
    ) -> Result<
        crate::registry::workflow_registry::WorkflowRegistryImpl<S>,
        crate::registry::error::RegistryError,
    > {
        crate::registry::workflow_registry::WorkflowRegistryImpl::new(
            storage,
            self.database.clone(),
        )
    }
}
