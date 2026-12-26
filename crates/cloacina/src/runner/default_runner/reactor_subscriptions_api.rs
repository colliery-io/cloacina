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

//! Reactor-subscription API for the DefaultRunner (COLLIERY-I-0099 / CLOACINA-T-0600).
//!
//! Gives a thin user-facing wrapper over the
//! `ReactorSubscriptionsDAL::subscribe / unsubscribe / list` operations.
//! The unfiltered registration path lives here: "fire the workflow on each
//! reactor fire for this tenant". The optional Python filter callback
//! (`@trigger(reactor=...)`) is a later surface.

use uuid::Uuid;

use crate::dal::DAL;
use crate::dal::unified::ReactorSubscription;
use crate::executor::workflow_executor::WorkflowExecutionError;

use super::DefaultRunner;

/// The default tenant when the caller passes `None`. It is the same as the
/// hobbyist single-tenant default in the rest of the runner stack.
const DEFAULT_TENANT: &str = "public";

impl DefaultRunner {
    /// Subscribes a workflow to the fires of a reactor.
    ///
    /// The reactor poll tick of the unified scheduler dispatches `workflow`
    /// at each future fire of `reactor` for `tenant` (CLOACINA-T-0599). The
    /// workflow gets the boundary cache of the fire as its input context.
    ///
    /// Idempotent: a second call with the same `(reactor, workflow,
    /// tenant)` upserts. The predicate of the later call (if any) replaces
    /// the earlier one.
    ///
    /// # Arguments
    /// * `reactor` - The reactor name (matches `reactor_name` on
    ///   loaded CG declarations).
    /// * `workflow` - The workflow to dispatch.
    /// * `tenant` - Tenant scope. `None` ⇒ `"public"`.
    /// * `predicate` - Optional CEL filter expression (CLOACINA-T-0602).
    ///   `None` keeps the original behaviour: a dispatch at each fire.
    ///   With `Some(_)`, the call validates the expression before any DB
    ///   write. It fails with `ExecutionFailed` if the expression is
    ///   invalid CEL *or* uses a variable outside the bound set
    ///   (CLOACINA-T-0922). Before this check, an identifier with a typo
    ///   compiled and then silently never matched.
    ///
    ///   Variables available in the expression: `payload` (the
    ///   deserialised boundary cache, keys are source names), `reactor`
    ///   (string), `tenant` (string).
    ///
    ///   At dispatch time, the scheduler evaluates it against the payload
    ///   of the fire. `false` skips dispatch and advances the watermark.
    ///   An evaluation *error* also skips dispatch (fail-closed), but it
    ///   HOLDS the watermark, so the scheduler tries the fire again.
    ///   After five errors in a row on the same fire, the scheduler
    ///   dead-letters it onto the subscription row (`predicate_degraded`,
    ///   `last_predicate_error`). The watermark then advances, so the
    ///   subscription continues.
    ///
    /// # Examples
    /// ```ignore
    /// // Fire on every firing — original behaviour.
    /// runner.subscribe_workflow_to_reactor("pricing", "alert", None, None).await?;
    ///
    /// // Fire only when payload.price > 100 in the us-east region.
    /// runner.subscribe_workflow_to_reactor(
    ///     "pricing", "alert", None,
    ///     Some("payload.price > 100 && payload.region == 'us-east'"),
    /// ).await?;
    /// ```
    ///
    /// # Errors
    /// Returns `ExecutionFailed` when `predicate` does not compile or names an unknown
    /// variable.
    /// Returns `ExecutionFailed` when the database write fails.
    pub async fn subscribe_workflow_to_reactor(
        &self,
        reactor: &str,
        workflow: &str,
        tenant: Option<&str>,
        predicate: Option<&str>,
    ) -> Result<Uuid, WorkflowExecutionError> {
        let tenant = tenant.unwrap_or(DEFAULT_TENANT);
        let dal = DAL::new(self.database.clone());
        dal.reactor_subscriptions()
            .subscribe(reactor, workflow, tenant, predicate)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!(
                    "failed to subscribe workflow '{}' to reactor '{}' (tenant={}): {}",
                    workflow, reactor, tenant, e
                ),
            })
    }

    /// Removes a workflow-to-reactor subscription. Returns true if it
    /// deleted a row, false if no subscription matched.
    ///
    /// # Errors
    /// Returns `ExecutionFailed` when the database delete fails.
    pub async fn unsubscribe_workflow_from_reactor(
        &self,
        reactor: &str,
        workflow: &str,
        tenant: Option<&str>,
    ) -> Result<bool, WorkflowExecutionError> {
        let tenant = tenant.unwrap_or(DEFAULT_TENANT);
        let dal = DAL::new(self.database.clone());
        dal.reactor_subscriptions()
            .unsubscribe(reactor, workflow, tenant)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!(
                    "failed to unsubscribe workflow '{}' from reactor '{}' (tenant={}): {}",
                    workflow, reactor, tenant, e
                ),
            })
    }

    /// Lists the enabled reactor subscriptions of a tenant. The `source` of
    /// a row says who made it: `package` (the declaration of a workflow,
    /// which the reconciler writes) or `api` (this API).
    ///
    /// # Errors
    /// Returns `ExecutionFailed` when the database query fails.
    pub async fn list_reactor_subscriptions(
        &self,
        tenant: Option<&str>,
    ) -> Result<Vec<ReactorSubscription>, WorkflowExecutionError> {
        let tenant = tenant.unwrap_or(DEFAULT_TENANT);
        let dal = DAL::new(self.database.clone());
        dal.reactor_subscriptions()
            .list_subscriptions(tenant)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!(
                    "failed to list reactor subscriptions for tenant '{}': {}",
                    tenant, e
                ),
            })
    }
}

/// The writer of declared reactor subscriptions for the reconciler
/// (CLOACINA-T-1224), on the database of the runner. `DefaultRunner` gives
/// it to its registry reconciler.
pub struct DalReactorSubscriptionRegistrar {
    database: crate::database::Database,
}

impl DalReactorSubscriptionRegistrar {
    /// Makes a registrar that writes to `database`.
    pub fn new(database: crate::database::Database) -> Self {
        Self { database }
    }
}

#[async_trait::async_trait]
impl crate::registry::reconciler::ReactorSubscriptionRegistrar for DalReactorSubscriptionRegistrar {
    async fn replace_package_subscriptions(
        &self,
        workflow: &str,
        tenant: &str,
        declared: &[cloacina_workflow_plugin::ReactorSubscriptionDecl],
    ) -> Result<(), String> {
        DAL::new(self.database.clone())
            .reactor_subscriptions()
            .replace_package_subscriptions(workflow, tenant, declared)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn remove_package_subscriptions(
        &self,
        workflow: &str,
        tenant: &str,
    ) -> Result<(), String> {
        DAL::new(self.database.clone())
            .reactor_subscriptions()
            .remove_package_subscriptions(workflow, tenant)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
