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

//! Reactor-subscription API for the DefaultRunner (CLOACI-I-0100 / T-0600).
//!
//! Surfaces a thin user-facing wrapper over the
//! `ReactorSubscriptionsDAL::subscribe / unsubscribe / list` operations.
//! The unfiltered registration path — "fire workflow on every reactor
//! firing for this tenant" — lives here. The optional Python filter
//! callback (`@trigger(reactor=...)`) is a follow-up surface.

use uuid::Uuid;

use crate::dal::DAL;
use crate::dal::unified::ReactorSubscription;
use crate::executor::workflow_executor::WorkflowExecutionError;

use super::DefaultRunner;

/// Default tenant used when the caller passes `None`. Matches the
/// hobbyist single-tenant default used elsewhere in the runner stack.
const DEFAULT_TENANT: &str = "public";

impl DefaultRunner {
    /// Subscribe a workflow to a reactor's firings.
    ///
    /// Each future fire of `reactor` (for `tenant`) will dispatch
    /// `workflow` via the unified scheduler's reactor poll tick
    /// (CLOACI-T-0599). The dispatched workflow receives the boundary
    /// cache from the firing as its input context.
    ///
    /// Idempotent: calling twice with the same `(reactor, workflow,
    /// tenant)` upserts; the later call's predicate (if any) replaces
    /// the earlier one's.
    ///
    /// # Arguments
    /// * `reactor` - The reactor name (matches `reactor_name` on
    ///   loaded CG declarations).
    /// * `workflow` - The workflow to dispatch.
    /// * `tenant` - Tenant scope. `None` ⇒ `"public"`.
    /// * `predicate` - Optional CEL filter expression (CLOACI-T-0602).
    ///   `None` keeps the original fire-on-every-firing behaviour. When
    ///   `Some(_)`, the expression is validated at subscribe time and
    ///   rejected with `ExecutionFailed` before any DB write if it is
    ///   invalid CEL *or* references a variable outside the bound set
    ///   (CLOACI-T-0922 — a typo'd identifier used to compile fine and
    ///   then silently never match).
    ///
    ///   Variables available in the expression: `payload` (the
    ///   deserialised boundary cache, keys are source names), `reactor`
    ///   (string), `tenant` (string).
    ///
    ///   At dispatch time the scheduler evaluates it against the firing
    ///   payload. `false` skips dispatch and advances the watermark. An
    ///   evaluation *error* also skips dispatch (fail-closed) but HOLDS
    ///   the watermark so the firing is retried; after five consecutive
    ///   failures on the same firing it is dead-lettered onto the
    ///   subscription row (`predicate_degraded`, `last_predicate_error`)
    ///   and the watermark advances so the subscription resumes.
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

    /// Remove a workflow-to-reactor subscription. Returns true if a
    /// row was deleted, false if no subscription matched.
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

    /// List enabled reactor subscriptions for a tenant. A row's `source` says
    /// who made it: `package` (a workflow's declaration, written by the
    /// reconciler) or `api` (this API).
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

/// The reconciler's writer of declared reactor subscriptions
/// (CLOACINA-T-1224), on the runner's database. `DefaultRunner` wires it into
/// its registry reconciler.
pub struct DalReactorSubscriptionRegistrar {
    database: crate::database::Database,
}

impl DalReactorSubscriptionRegistrar {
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
