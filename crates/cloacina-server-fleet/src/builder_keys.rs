/*
 *  Copyright 2027 Colliery Software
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

//! The builder key of each tenant on a server (CLOACINA-T-1779).
//!
//! The server makes the key of a tenant when it starts, when it makes the
//! tenant, or at the latest before a build. `CLOACINA_SECRET_KEK` encrypts it.
//! The build Jobs of the tenant get it ([`crate::actuator::compiler`]).

use tracing::{info, warn};

use cloacina::database::{AdminError, Database, DatabaseAdmin};
use cloacina::security::{BuilderKeyStore, tenant_org_id};

/// The builder keys on the admin database `admin` of the server.
pub fn store(admin: &Database) -> BuilderKeyStore {
    BuilderKeyStore::new(cloacina::dal::DAL::new(admin.clone()))
}

/// Makes the builder key of `public` and of each tenant that has none. A key
/// that does not open with `kek` gets a new one in its place: the operator
/// changed or lost the server key. The public key of the old one stays
/// trusted.
///
/// A failure for one tenant goes to the log and does not stop the others. The
/// next build of that tenant tries again.
///
/// # Errors
///
/// Returns an error when the list of the tenants fails.
pub async fn make_at_start(admin: &Database, kek: &[u8]) -> Result<(), AdminError> {
    let tenants = DatabaseAdmin::new(admin.clone())
        .list_migrated_tenant_schemas()
        .await?;
    let count = tenants.len() + 1;
    for tenant in std::iter::once("public".to_string()).chain(tenants) {
        make_for(admin, &tenant, kek).await;
    }
    info!(tenants = count, "builder keys checked");
    Ok(())
}

/// Makes the builder key of `tenant` when it has none that opens with `kek`.
/// A failure goes to the log only.
pub async fn make_for(admin: &Database, tenant: &str, kek: &[u8]) {
    match store(admin)
        .ensure_readable(tenant_org_id(tenant), kek)
        .await
    {
        Ok((_, None)) => {}
        Ok((key, Some(old))) => warn!(
            tenant = %tenant,
            old_fingerprint = %old,
            fingerprint = %key.fingerprint(),
            "the builder key did not open with this CLOACINA_SECRET_KEK: the tenant has a new \
             one. The builds of the old key stay trusted"
        ),
        Err(error) => warn!(
            tenant = %tenant,
            %error,
            "no builder key made; the next build of the tenant tries again"
        ),
    }
}
