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

//! The secrets support of the server (COLLIERY-I-0132 / CLOACINA-T-0862).
//!
//! The tenant secrets need two parts. The CRUD routes and the fleet delivery
//! path share them, so that they agree on identity:
//!
//! 1. [`tenant_org_id`]: the one map from a tenant (its schema name) to an
//!    `org_id`. The [`SecretStore`] keys each row by an `org_id`. But the
//!    server knows a tenant by its schema name. There is no tenants table with
//!    a UUID primary key: a tenant *is* a Postgres schema (see
//!    `routes/tenants.rs`). The function is in `cloacina::security`
//!    (CLOACINA-A-0018). The secrets routes, [`ServerFleetSecretResolverFactory`]
//!    and the trusted keys of package signing all call it there.
//!
//! 2. [`ServerFleetSecretResolverFactory`]: the concrete
//!    [`FleetSecretResolverFactory`](crate::fleet_executor::FleetSecretResolverFactory)
//!    (CLOACINA-T-0861 handoff). For a `(tenant, package)` scope, it builds a
//!    [`SecretStoreResolver`] of the tenant. The resolver uses the schema of
//!    the tenant, the derived `org_id` and the server KEK. Thus a fleet task
//!    that refers to a `$secret` resolves it. While the factory was `None`,
//!    such a task failed closed.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;

use cloacina::SecretResolver;
use cloacina::database::Database;
use cloacina::security::{SecretAllow, SecretStore, SecretStoreResolver, tenant_org_id};

use crate::TenantDatabaseCache;
use crate::fleet_executor::FleetSecretResolverFactory;

/// The concrete [`FleetSecretResolverFactory`] on the tenant secrets
/// (CLOACINA-T-0862; it turns on the CLOACINA-T-0861 seam).
///
/// It builds a [`SecretStoreResolver`] of a tenant on demand. The resolver
/// uses the own schema of the tenant (through [`TenantDatabaseCache`]), its
/// derived `org_id` and the server KEK (`CLOACINA_SECRET_KEK`). `None` when
/// the KEK has no value. Then the deployment has no secrets, so a dispatch
/// that refers to a secret fails closed. It never leaks a plaintext.
///
/// **Grant scope (CLOACINA-T-1081):** the resolver covers only the tenant
/// (`org_id`), the outer boundary. `SecretAllow::List` limits it further to the
/// grant of the task. The grant is the secrets that its package declares in
/// the stored metadata document, through the bindings of the execution. The
/// fleet executor computes the grant. Before it asks here, it refuses a
/// dispatch that names a secret outside the grant.
#[derive(Clone)]
pub struct ServerFleetSecretResolverFactory {
    /// The admin (public schema) database. `TenantDatabaseCache::resolve` makes
    /// the schema handles of each tenant from it.
    admin_db: Database,
    /// The shared cache of the `Database` of each tenant schema. The routes use the same cache.
    tenant_databases: Arc<TenantDatabaseCache>,
}

impl ServerFleetSecretResolverFactory {
    pub fn new(admin_db: Database, tenant_databases: Arc<TenantDatabaseCache>) -> Self {
        Self {
            admin_db,
            tenant_databases,
        }
    }
}

/// The secret resolver of a tenant for the IN-PROCESS thread executor of a
/// runner (CLOACINA-T-0890). The runner gets it when the server makes the
/// runner. Thus `context.secret(...)` resolves when tasks run locally (the
/// `"default"` executor), not on the fleet. Returns `None` when
/// `CLOACINA_SECRET_KEK` has no value. The executor then fails closed with
/// the clear "secrets backend not configured" error.
///
/// It has the same parts as the fleet factory: the tenant database, then a
/// SecretStore, then a SecretStoreResolver on the `org_id` of the tenant. For each
/// task, the runner limits it to the secrets that the package of the task
/// declares (`SecretGrantMode::Declared`, CLOACINA-T-1081).
pub fn runner_secret_resolver(tenant: &str, db: &Database) -> Option<Arc<dyn SecretResolver>> {
    let kek = SecretStoreResolver::kek_from_env().ok()?;
    let store = SecretStore::new(cloacina::dal::DAL::new(db.clone()));
    Some(SecretStoreResolver::new(store, tenant_org_id(tenant), kek).into_arc())
}

#[async_trait]
impl FleetSecretResolverFactory for ServerFleetSecretResolverFactory {
    async fn resolver_for(
        &self,
        tenant: &str,
        package: &str,
        allowed: &BTreeSet<String>,
    ) -> Option<Arc<dyn SecretResolver>> {
        // No KEK ⇒ secrets are not configured on this deployment → fail closed.
        let kek = match SecretStoreResolver::kek_from_env() {
            Ok(kek) => kek,
            Err(e) => {
                tracing::warn!(
                    tenant = %tenant,
                    package = %package,
                    error = %e,
                    "fleet secret resolver: server KEK unavailable — cannot resolve secrets \
                     for this dispatch (failing closed, no plaintext fallback)"
                );
                return None;
            }
        };

        // Resolve the tenant's own schema-scoped database (tenant isolation).
        let tenant_db = match self.tenant_databases.resolve(tenant, &self.admin_db).await {
            Ok(db) => db,
            Err(e) => {
                tracing::warn!(
                    tenant = %tenant,
                    error = %e,
                    "fleet secret resolver: could not open tenant database — failing closed"
                );
                return None;
            }
        };

        let store = SecretStore::new(cloacina::dal::DAL::new(tenant_db));
        let org_id = tenant_org_id(tenant);
        // Tenant-scoped and gated to the task's grant (see the note on the
        // struct).
        let allow = SecretAllow::List(allowed.iter().cloned().collect());
        let resolver = SecretStoreResolver::new_gated(store, org_id, kek, allow);
        Some(resolver.into_arc())
    }
}

/// The audit action of a refused request for a secret (CLOACINA-T-1081).
pub const ACTION_SECRET_REFUSED: &str = "secret.refused";

/// Writes an audit row for each secret that a task asked for and that its
/// package does not declare (CLOACINA-T-1081). The server registers it once
/// at start with [`cloacina::security::register_secret_refusal_recorder`].
/// The row names the secret, never a value.
pub struct AuditSecretRefusalRecorder {
    /// The admin (public schema) database. `audit_events` is there.
    admin_db: Database,
}

impl AuditSecretRefusalRecorder {
    pub fn new(admin_db: Database) -> Self {
        Self { admin_db }
    }
}

/// The audit row of a refusal.
pub fn refusal_audit_row(
    refusal: &cloacina::security::SecretRefusal,
) -> cloacina::dal::unified::audit_events::NewAuditEvent {
    cloacina::dal::unified::audit_events::NewAuditEvent {
        tenant_id: Some(refusal.tenant.clone()),
        actor_key_id: "server".to_string(),
        actor_key_name: "server".to_string(),
        actor_identity: None,
        action: ACTION_SECRET_REFUSED.to_string(),
        target_kind: "secret".to_string(),
        target: Some(refusal.secret.clone()),
        outcome: cloacina::dal::unified::audit_events::OUTCOME_DENIED.to_string(),
        detail: serde_json::json!({
            "package": refusal.package,
            "version": refusal.version,
            "task": refusal.task,
            "workflow_execution_id": refusal.workflow_execution_id,
            "task_execution_id": refusal.task_execution_id,
            "path": refusal.path,
            "reason": refusal.message,
        }),
    }
}

#[async_trait]
impl cloacina::security::SecretRefusalRecorder for AuditSecretRefusalRecorder {
    async fn record(&self, refusal: &cloacina::security::SecretRefusal) {
        let dal = cloacina::dal::DAL::new(self.admin_db.clone());
        if let Err(e) = dal.audit_events().insert(refusal_audit_row(refusal)).await {
            metrics::counter!("cloacina_audit_write_errors_total").increment(1);
            tracing::warn!(
                tenant = %refusal.tenant,
                package = %refusal.package,
                error = %e,
                "audit: the row of a refused secret could not be written"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    // Full end-to-end coverage of the factory (`resolver_for` resolving a stored
    // secret + tenant isolation) lives in the postgres integration lane
    // (`lib.rs mod tests::secret_factory_*`) since the server crate is
    // postgres-only for tests. The composition the factory performs —
    // `tenant_org_id` → `SecretStore::new` → `SecretStoreResolver::new` — is
    // additionally proven piecewise by the `cloacina` crate's own
    // `SecretStoreResolver` tests (metadata-only reads, tenant isolation, grant
    // gating) under sqlite.

    use super::*;

    /// CLOACINA-T-1081: the audit row of a refused secret names the secret,
    /// the package and the task, in the tenant, with outcome `denied`.
    #[test]
    fn a_refused_secret_has_an_audit_row_with_names_only() {
        let refusal = cloacina::security::SecretRefusal {
            tenant: "acme".into(),
            package: "pkg_a".into(),
            version: Some("1.0.0".into()),
            task: "acme::pkg_a::wf::t1".into(),
            workflow_execution_id: "run-1".into(),
            task_execution_id: "task-1".into(),
            secret: "b_secret".into(),
            path: "fleet",
            message: "b_secret: package `pkg_a` does not declare it".into(),
        };
        let row = refusal_audit_row(&refusal);
        assert_eq!(row.tenant_id.as_deref(), Some("acme"));
        assert_eq!(row.action, ACTION_SECRET_REFUSED);
        assert_eq!(row.target_kind, "secret");
        assert_eq!(row.target.as_deref(), Some("b_secret"));
        assert_eq!(row.outcome, "denied");
        assert_eq!(row.actor_key_id, "server");
        assert_eq!(row.detail["package"], "pkg_a");
        assert_eq!(row.detail["version"], "1.0.0");
        assert_eq!(row.detail["task"], "acme::pkg_a::wf::t1");
        assert_eq!(row.detail["path"], "fleet");
    }
}
