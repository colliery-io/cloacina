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
//!    [`FleetSecretResolverFactory`]
//!    (CLOACINA-T-0861 handoff). For a `(tenant, package)` scope, it builds a
//!    [`SecretStoreResolver`] of the tenant. The resolver uses the schema of
//!    the tenant, the derived `org_id` and the server KEK. Thus a fleet task
//!    that refers to a `$secret` resolves it. While the factory was `None`,
//!    such a task failed closed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;

use cloacina::SecretResolver;
use cloacina::SecretResolverError;
use cloacina::database::Database;
use cloacina::security::read_workflow_secret;
use cloacina::security::{SecretAllow, SecretStore, SecretStoreResolver, tenant_org_id};

use crate::TenantDatabaseCache;
use crate::fleet_executor::FleetSecretResolverFactory;
use cloacina_service_dal::ServiceDal;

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
/// `"default"` executor), not on the fleet. For each task, the runner limits
/// it to the secrets that the package of the task declares
/// (`SecretGrantMode::Declared`, CLOACINA-T-1081).
///
/// CLOACINA-T-1518: the resolver always exists. Thus a workflow secret of the
/// tenants file resolves with no `CLOACINA_SECRET_KEK`.
/// [`RunnerSecretResolver`] reads a workflow secret from its mounted files.
/// It reads a stored secret through the secret store of the tenant when the
/// server has the KEK.
pub fn runner_secret_resolver(tenant: &str, db: &Database) -> Option<Arc<dyn SecretResolver>> {
    let stored = SecretStoreResolver::kek_from_env().ok().map(|kek| {
        let store = SecretStore::new(cloacina::dal::DAL::new(db.clone()));
        SecretStoreResolver::new(store, tenant_org_id(tenant), kek).into_arc()
    });
    Some(Arc::new(RunnerSecretResolver {
        db: db.clone(),
        stored,
        root: cloacina::security::workflow_secrets_root(),
    }))
}

/// The secrets of a task that runs in the server process (CLOACINA-T-1518).
///
/// - A workflow secret of the tenant (`workflow_secret_refs`): only for a
///   task of a package that the tenants file names. The resolver reads
///   `<root>/<name>/` on this server's own filesystem. With no files there,
///   the task fails with the message the agent gives. The server never asks
///   the Kubernetes API for a value.
/// - Any other name: the stored secret, through the tenant's secret store.
///   With no `CLOACINA_SECRET_KEK`, an error that says so.
pub struct RunnerSecretResolver {
    /// The pool of the tenant schema (or of `public`).
    db: Database,
    /// The stored secrets of the tenant. `None`: no KEK.
    stored: Option<Arc<dyn SecretResolver>>,
    /// The root of the workflow secret files.
    root: std::path::PathBuf,
}

impl RunnerSecretResolver {
    /// A resolver over `db` with the stored secrets `stored` and the
    /// workflow secret files below `root`. Only the tests use it.
    #[cfg(test)]
    pub fn new(
        db: Database,
        stored: Option<Arc<dyn SecretResolver>>,
        root: std::path::PathBuf,
    ) -> Self {
        Self { db, stored, root }
    }

    async fn resolve_scoped(
        &self,
        name: &str,
        package: Option<&str>,
    ) -> Result<BTreeMap<String, String>, SecretResolverError> {
        let dal = cloacina::dal::DAL::new(self.db.clone());
        let schema = dal.tenant_label().to_string();
        let refs = dal
            .workflow_secret_refs(&schema)
            .get_many(&[name.to_string()])
            .await
            .map_err(|e| {
                tracing::warn!(secret.name = %name, error = %e, "workflow secrets not read");
                SecretResolverError::Backend(format!(
                    "the workflow secrets of the tenant could not be read for '{name}'"
                ))
            })?;
        if let Some(reference) = refs.first() {
            return match package {
                Some(package) if reference.permits_package(package) => {
                    let read = read_workflow_secret(&self.root, name);
                    tracing::info!(
                        secret.name = %name,
                        package = %package,
                        outcome = if read.is_ok() { "read" } else { "missing" },
                        "workflow secret for a task in the server process"
                    );
                    read.map_err(|e| SecretResolverError::Backend(e.to_string()))
                }
                Some(package) => Err(SecretResolverError::NotGranted(workflow_secret_refusal(
                    name, package,
                ))),
                None => Err(SecretResolverError::NotGranted(format!(
                    "{name}: a workflow secret of the tenants file is handed only to the tasks \
                     of the packages it names"
                ))),
            };
        }
        match &self.stored {
            Some(stored) => stored.resolve(name).await,
            None => Err(SecretResolverError::Backend(
                "secrets are not configured on this server (CLOACINA_SECRET_KEK unset)".to_string(),
            )),
        }
    }
}

impl std::fmt::Debug for RunnerSecretResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerSecretResolver")
            .field("stored", &self.stored.is_some())
            .field("root", &self.root)
            .finish()
    }
}

#[async_trait]
impl SecretResolver for RunnerSecretResolver {
    async fn resolve(&self, name: &str) -> Result<BTreeMap<String, String>, SecretResolverError> {
        self.resolve_scoped(name, None).await
    }

    async fn resolve_for_package(
        &self,
        name: &str,
        package: &str,
    ) -> Result<BTreeMap<String, String>, SecretResolverError> {
        self.resolve_scoped(name, Some(package)).await
    }
}

/// The text of the refusal of the workflow secret `name` to a task of
/// `package`. Names only.
pub fn workflow_secret_refusal(name: &str, package: &str) -> String {
    format!(
        "{name}: a workflow secret of the tenants file; package `{package}` is not in its \
         packages, so its tasks do not get it"
    )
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
