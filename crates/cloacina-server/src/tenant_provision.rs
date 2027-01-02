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

//! The steps that make a new tenant (CLOACINA-T-1514).
//!
//! The `POST /v1/tenants` route calls [`provision_tenant`]. A caller with no
//! request can call it too, for example the tenants-file reconciler. It takes
//! the server state and the tenant's name, and no request part.
//!
//! The steps, in order:
//!
//! 1. Read the tenant schemas. Refuse a name whose Kubernetes namespace is
//!    the namespace of another tenant (CLOACINA-T-1070).
//! 2. [`DatabaseAdmin::create_tenant`]: the schema, the database user and its
//!    grants, the tenant's migrations, the build role and the server role.
//!    One transaction under the migration lock does all of them.
//! 3. Set the initial desired agent count (CLOACINA-T-0812). Best effort: the
//!    function logs a failure, and the tenant create still succeeds.
//! 4. Make the tenant's builder key (CLOACINA-T-1779), when the server has a
//!    KEK. Best effort: a build makes it too.
//! 5. Start the tenant's runner (CLOACINA-T-1031). Best effort: the runner
//!    pass retries.
//!
//! The function writes no audit row. The route notes its row for the
//! request (`routes/audit.rs::note`). A caller with no request writes its own
//! row with `routes/audit.rs::record_as`.

use tracing::{info, warn};

use cloacina::database::{AdminError, DatabaseAdmin, TenantConfig, TenantCredentials};

use crate::AppState;
use crate::routes::tenants::initial_desired_count;
use cloacina_service_dal::ServiceDal;

/// Why the function made no tenant.
#[derive(Debug)]
pub enum ProvisionError {
    /// The function could not read the tenant schemas.
    ListTenants(AdminError),
    /// Another tenant, `other`, has the Kubernetes namespace of this name.
    NamespaceTaken {
        /// The tenant that has the namespace.
        other: String,
    },
    /// [`DatabaseAdmin::create_tenant`] failed: the tenant exists, the name
    /// is not valid, or a database error.
    Create(AdminError),
}

/// Make the tenant `name`. `password` is the password of the tenant's
/// database user; `None` makes the server generate one. `description` goes
/// to the log only.
///
/// Returns the credentials of the new tenant. See the module doc for the
/// steps.
// Cognitive complexity 36 (limit 25), 8 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn provision_tenant(
    state: &AppState,
    name: &str,
    password: Option<String>,
    description: Option<&str>,
) -> Result<TenantCredentials, ProvisionError> {
    let admin = DatabaseAdmin::new(state.database.clone());

    // CLOACINA-T-1070: a name whose Kubernetes namespace is another tenant's
    // is refused, so two tenants never share a namespace, its agent-key
    // Secret or its Deployments.
    let existing = admin
        .list_tenant_schemas()
        .await
        .map_err(ProvisionError::ListTenants)?;
    if let Some(other) =
        crate::actuator::kubernetes::namespace_holder(name, existing.iter().map(String::as_str))
    {
        return Err(ProvisionError::NamespaceTaken {
            other: other.to_string(),
        });
    }

    let config = TenantConfig {
        // Per CLOACINA-T-0594: schema_name == username == public name.
        // Keeps the public API ergonomic. If we ever need divergence,
        // the canonical name stays the request `name` field.
        schema_name: name.to_string(),
        username: name.to_string(),
        password: password.unwrap_or_default(),
    };
    let credentials = admin
        .create_tenant(config)
        .await
        .map_err(ProvisionError::Create)?;
    info!(tenant = %name, description = ?description, "Created tenant");

    // CLOACINA-T-0812: auto-provision initial agent(s) so a fresh tenant
    // comes up with working compute automatically. We only set the
    // desired count here; the T-0811 control loop + T-0810 actuator
    // bring the agents up. The write is BEST-EFFORT: if it fails we log
    // a warning and STILL return tenant-created success — auto-provision
    // bookkeeping must not fail tenant creation, and the control loop
    // also reconciles the row on a later tick anyway.
    let initial = initial_desired_count(state.initial_agents, state.default_max_agents);
    if initial > 0 {
        let dal = cloacina::dal::DAL::new(state.database.clone());
        match dal
            .agent_desired()
            .set_desired(&credentials.schema_name, initial)
            .await
        {
            Err(e) => {
                warn!(
                    tenant = %credentials.schema_name,
                    initial = initial,
                    error = %e,
                    "auto-provision: failed to set initial desired_count (best-effort; \
                     tenant creation still succeeds — control loop will reconcile later)"
                );
            }
            _ => {
                info!(
                    tenant = %credentials.schema_name,
                    initial = initial,
                    "auto-provisioned initial agent desired_count"
                );
            }
        }
    }

    if let Some(kek) = crate::package_sources::server_kek() {
        crate::builder_keys::make_for(&state.database, &credentials.schema_name, &kek).await;
    }

    // CLOACINA-T-1031: start the tenant's runner now, so its reconciler
    // and its schedulers run before any call for the tenant. Best
    // effort: the runner pass makes it on a later tick.
    if let Err(e) = crate::tenant_runner_cache::ensure_runner(state, &credentials.schema_name).await
    {
        warn!(
            tenant = %credentials.schema_name,
            error = %e,
            "tenant runner not started at create; the runner pass retries"
        );
    }

    Ok(credentials)
}
