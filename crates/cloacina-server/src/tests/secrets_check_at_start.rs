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

//! The start check of stored secrets (CLOACINA-T-1139). The server reads the
//! bound form only. The check names each schema whose data key does not
//! unwrap in the bound form, and changes no row. The tests need Postgres, like
//! the other server tests.

use super::*;

use crate::startup_migrations::{TenantSchemas, check_secrets_at_start};
use cloacina::database::{DatabaseAdmin, TenantConfig};
use cloacina::security::{SecretError, SecretStore, tenant_org_id};
use diesel::prelude::*;

/// Writes the data key of the tenant and one secret in the old form (no
/// associated data), as the code before CLOACINA-T-1071 did.
fn write_old_form_rows(schema: &str, org: &str, kek: &[u8]) {
    let dek = [3u8; 32];
    let wrapped = cloacina::crypto::encrypt_bytes(&dek, kek).expect("wrap");
    let sealed = cloacina::crypto::encrypt_bytes(br#"{"token":"t"}"#, &dek).expect("seal");
    let mut conn = PgConnection::establish(TEST_DB_URL).expect("connect");
    diesel::sql_query(format!(
        "INSERT INTO {schema}.tenant_data_keys (org_id, wrapped_dek) VALUES ($1::uuid, $2)"
    ))
    .bind::<diesel::sql_types::Text, _>(org)
    .bind::<diesel::sql_types::Binary, _>(&wrapped)
    .execute(&mut conn)
    .expect("old-form data key");
    diesel::sql_query(format!(
        "INSERT INTO {schema}.secrets (org_id, name, field_names, encrypted_fields) \
         VALUES ($1::uuid, 'api', '[\"token\"]', $2)"
    ))
    .bind::<diesel::sql_types::Text, _>(org)
    .bind::<diesel::sql_types::Binary, _>(&sealed)
    .execute(&mut conn)
    .expect("old-form secret");
}

fn unique(label: &str) -> String {
    format!(
        "t1139_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

/// A tenant in the old form and a tenant in the bound form. The check names
/// the old one only, and the server refuses its secret.
#[tokio::test]
#[serial]
async fn the_start_check_names_a_tenant_in_the_old_form() {
    let cleanup = Cleanup::new();
    let admin_db = cloacina::Database::new(TEST_DB_URL, "cloacina", 1);
    admin_db.run_migrations().await.expect("public migrations");
    let old = cleanup.tenant(&unique("old"));
    let bound = cleanup.tenant(&unique("bound"));
    for tenant in [&old, &bound] {
        DatabaseAdmin::new(admin_db.clone())
            .create_tenant(TenantConfig {
                schema_name: tenant.clone(),
                username: tenant.clone(),
                password: String::new(),
            })
            .await
            .expect("create tenant");
    }
    let kek = [7u8; 32];
    write_old_form_rows(&old, &tenant_org_id(&old).0.to_string(), &kek);
    let bound_db =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 1, Some(&bound))
            .expect("tenant pool");
    let mut fields = std::collections::BTreeMap::new();
    fields.insert("token".to_string(), "t".to_string());
    SecretStore::new(cloacina::dal::DAL::new(bound_db.clone()))
        .create_secret(tenant_org_id(&bound), "api", &fields, &kek)
        .await
        .expect("bound secret");

    let checked = check_secrets_at_start(
        &admin_db,
        TEST_DB_URL,
        TenantSchemas::Named(&[old.clone(), bound.clone()]),
        &kek,
    )
    .await;

    let old_db = cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 1, Some(&old))
        .expect("tenant pool");
    let read = SecretStore::new(cloacina::dal::DAL::new(old_db.clone()))
        .resolve_secret(tenant_org_id(&old), "api", &kek)
        .await;
    old_db.close();
    bound_db.close();
    for tenant in [&old, &bound] {
        let _ = DatabaseAdmin::new(admin_db.clone())
            .remove_tenant(tenant, tenant)
            .await;
    }
    admin_db.close();

    let checked = checked.expect("the check runs");
    assert_eq!(checked.schemas, 3, "public and the two tenants");
    assert!(
        checked.unreadable.contains(&old),
        "{:?} names the old tenant",
        checked.unreadable
    );
    assert!(
        !checked.unreadable.contains(&bound),
        "{:?} does not name the bound tenant",
        checked.unreadable
    );
    assert!(
        matches!(read, Err(SecretError::Decryption(_))),
        "the old-form secret is refused: {read:?}"
    );
}
