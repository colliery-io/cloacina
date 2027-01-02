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

//! The `org_id` of a tenant (CLOACINA-A-0018).
//!
//! A tenant is a schema name. No table holds the tenants. The tables that key
//! rows by an `org_id` (the secrets tables, `trusted_keys`) use the id that
//! this module makes from the name of the tenant. Secrets and package signing
//! both call [`tenant_org_id`], so they agree.

use crate::database::universal_types::UniversalUuid;

/// The fixed UUIDv5 namespace that turns a tenant name into an `org_id`. Do
/// not change it: a change gives each tenant a new `org_id`, and the tenant
/// then loses its secrets and its trusted keys.
const TENANT_ORG_NAMESPACE: uuid::Uuid =
    uuid::Uuid::from_u128(0xC10AC1A5_0133_5EC0_BABE_000000000000u128);

/// Returns the `org_id` of a tenant, from its schema name.
///
/// The result is the UUIDv5 of the name under `TENANT_ORG_NAMESPACE`. The
/// same name gives the same id in each process, with no lookup table.
pub fn tenant_org_id(tenant_id: &str) -> UniversalUuid {
    UniversalUuid(uuid::Uuid::new_v5(
        &TENANT_ORG_NAMESPACE,
        tenant_id.as_bytes(),
    ))
}

/// The owners whose trusted keys count for the packages of a tenant
/// (CLOACINA-A-0018). The tenant comes first, then the verification org of the
/// server, if there is one.
pub fn author_org_ids(tenant_id: &str, server_org: Option<UniversalUuid>) -> Vec<UniversalUuid> {
    let tenant_org = tenant_org_id(tenant_id);
    std::iter::once(tenant_org)
        .chain(server_org.filter(|org| *org != tenant_org))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_org_id_is_deterministic_and_distinct() {
        assert_eq!(tenant_org_id("acme"), tenant_org_id("acme"));
        assert_eq!(tenant_org_id("public"), tenant_org_id("public"));
        assert_ne!(tenant_org_id("acme"), tenant_org_id("beta"));
        assert_ne!(tenant_org_id("acme"), tenant_org_id("public"));
    }

    /// The secrets tables and `trusted_keys` keep these ids, so the
    /// derivation must not change. This is the id of `public` since the
    /// first version of the function.
    #[test]
    fn tenant_org_id_of_a_name_is_fixed() {
        assert_eq!(
            tenant_org_id("public").0.to_string(),
            "4c7dea93-767a-5ad9-8519-aa870631cb8e"
        );
    }
}
