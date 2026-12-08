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

//! The encrypted secrets store of each tenant (COLLIERY-I-0132 / CLOACINA-T-0857).
//!
//! A **Secret** is a named object of named fields (a `{field: value}` map),
//! encrypted at rest. It is the encrypted sibling of a parameter. This module
//! holds the store, its database queries, and the create, read, update and
//! delete operations, which give metadata only. Other modules hold the other
//! parts of COLLIERY-I-0132: the resolver of the `ctx.secret()` accessor (D-1), the
//! grants (D-3), and the fleet envelope wrap (D-2). They call
//! [`resolve_secret`](SecretStore::resolve_secret), the INTERNAL decrypt function.
//!
//! ## Envelope encryption (D-7)
//!
//! Each tenant has its own **data key (DEK)**: 32 random bytes that the store
//! makes on first use. A server **KEK** wraps the DEK, and the store keeps it
//! in `tenant_data_keys`. The store serializes the field map of a secret to
//! JSON and encrypts it with the DEK of the tenant (AES-256-GCM,
//! `nonce || ciphertext || tag`). The caller gives the KEK to each method as
//! `kek: &[u8]` (32 bytes), as for the `master_key` parameter of
//! [`crate::security::DbKeyManager`]. Only the server unwraps the DEK. The
//! plaintext DEK and the plaintext field values stay in memory for a short
//! time only.
//!
//! ## What binds the ciphertext (CLOACINA-T-1071)
//!
//! Both encryptions carry AES-GCM associated data. Thus a row copied to a
//! different tenant, or a secret row copied to a different name, does not
//! decrypt:
//!
//! - the wrapped DEK: `cloacina:dek:v1:<org_id>`;
//! - the field map of a secret: `cloacina:secret:v1:<org_id>:<name>`.
//!
//! `v1` marks the format. Rows from before this binding carry no associated
//! data. [`SecretStore::bind_stored_rows`] rewrites the rows of a tenant once,
//! at server start. No other code reads the old form. After the rewrite, the
//! DEK of the tenant unwraps in the bound form, and the store reads its rows
//! in the bound form only.
//!
//! ## Metadata and plaintext (REQ-002 / NFR-001)
//!
//! [`SecretMetadata`] (the result of list and get) holds names, field names
//! and timestamps. It NEVER holds a plaintext or ciphertext value. ONLY
//! [`resolve_secret`](SecretStore::resolve_secret), the internal resolve path,
//! returns plaintext field values.

use crate::crypto::{decrypt_bytes, decrypt_bytes_bound, encrypt_bytes_bound};
use crate::dal::unified::DAL;
use crate::dal::unified::models::{NewSecret, NewTenantDataKey, Secret, TenantDataKey};
use crate::database::schema::unified::{secrets, tenant_data_keys};
use crate::database::universal_types::{UniversalBinary, UniversalTimestamp, UniversalUuid};
use diesel::prelude::*;
use rand::Rng;
use std::collections::BTreeMap;
use thiserror::Error;

/// The size of a tenant data key (DEK) in bytes (AES-256).
const DEK_SIZE: usize = 32;

/// Returns the associated data of the wrapped DEK of a tenant:
/// `cloacina:dek:v1:<org_id>` (CLOACINA-T-1071). Do not change it: a change
/// makes each stored DEK unreadable.
pub fn dek_associated_data(org_id: UniversalUuid) -> Vec<u8> {
    format!("cloacina:dek:v1:{}", org_id.0.hyphenated()).into_bytes()
}

/// Returns the associated data of the field map of a secret:
/// `cloacina:secret:v1:<org_id>:<name>` (CLOACINA-T-1071). The `org_id` has a
/// fixed length, so the name after it has one meaning only. Do not change it,
/// as for [`dek_associated_data`].
pub fn secret_associated_data(org_id: UniversalUuid, name: &str) -> Vec<u8> {
    format!("cloacina:secret:v1:{}:{}", org_id.0.hyphenated(), name).into_bytes()
}

/// What [`SecretStore::bind_stored_rows`] did for one tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindOutcome {
    /// The tenant has no data key: the store never kept a secret for it.
    NoDataKey,
    /// The data key has the binding already: the function read and changed nothing.
    AlreadyBound,
    /// The function rewrote the data key and `secrets` secret rows in the
    /// bound form. `skipped` names the secret rows that did not decrypt in the
    /// old form. The function did not change them.
    Rewritten {
        secrets: usize,
        skipped: Vec<String>,
    },
    /// The data key unwraps in neither form (a different KEK, or a damaged
    /// row). The function did not change the tenant.
    Unreadable,
}

/// Returns the error of a failed unwrap of a DEK in the bound form.
fn dek_not_bound_error() -> SecretError {
    SecretError::Decryption(
        "the tenant's data key does not unwrap for this tenant: it was wrapped under \
         another key, moved from another tenant, or not yet rewritten in the bound form \
         (the server rewrites it at start)"
            .to_string(),
    )
}

/// The errors of the secrets store.
#[derive(Debug, Error)]
pub enum SecretError {
    #[error("Secret not found: {0}")]
    NotFound(String),

    #[error("Secret name already exists for this tenant: {0}")]
    DuplicateName(String),

    #[error("Encryption error: {0}")]
    Encryption(String),

    #[error("Decryption error: {0}")]
    Decryption(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("Database error: {0}")]
    Database(String),
}

/// The metadata of a secret. It **never** holds a plaintext or ciphertext value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretMetadata {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    pub name: String,
    /// The declared field names (plaintext metadata). It does NOT hold the values.
    pub field_names: Vec<String>,
    pub created_at: UniversalTimestamp,
    pub updated_at: UniversalTimestamp,
}

impl SecretMetadata {
    fn from_row(row: &Secret) -> Result<Self, SecretError> {
        let field_names: Vec<String> = serde_json::from_str(&row.field_names)
            .map_err(|e| SecretError::Serialization(e.to_string()))?;
        Ok(Self {
            id: row.id,
            org_id: row.org_id,
            name: row.name.clone(),
            field_names,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// The encrypted secrets store of each tenant. Its design follows
/// [`crate::security::DbKeyManager`].
///
/// It holds no key data. The caller gives the server KEK to each method that needs it.
#[derive(Clone)]
pub struct SecretStore {
    dal: DAL,
}

impl SecretStore {
    /// Creates a secrets store on the given DAL.
    pub fn new(dal: DAL) -> Self {
        Self { dal }
    }

    // ── Field (de)serialization + encryption helpers ─────────────────────────

    /// Serializes the `{field: value}` map to canonical JSON bytes. A `BTreeMap`
    /// gives a fixed field order in the plaintext.
    fn serialize_fields(fields: &BTreeMap<String, String>) -> Result<Vec<u8>, SecretError> {
        serde_json::to_vec(fields).map_err(|e| SecretError::Serialization(e.to_string()))
    }

    /// Returns a JSON array of only the field names (plaintext metadata).
    fn serialize_field_names(fields: &BTreeMap<String, String>) -> Result<String, SecretError> {
        let names: Vec<&String> = fields.keys().collect();
        serde_json::to_string(&names).map_err(|e| SecretError::Serialization(e.to_string()))
    }

    /// Encrypts a serialized field map with the DEK of the tenant, bound to the
    /// tenant and the name of the secret.
    fn encrypt_fields(
        fields: &BTreeMap<String, String>,
        dek: &[u8],
        org_id: UniversalUuid,
        name: &str,
    ) -> Result<Vec<u8>, SecretError> {
        let plaintext = Self::serialize_fields(fields)?;
        encrypt_bytes_bound(&plaintext, dek, &secret_associated_data(org_id, name))
            .map_err(|e| SecretError::Encryption(e.to_string()))
    }

    /// Wraps a DEK with the KEK, bound to the tenant.
    fn wrap_dek(dek: &[u8], kek: &[u8], org_id: UniversalUuid) -> Result<Vec<u8>, SecretError> {
        encrypt_bytes_bound(dek, kek, &dek_associated_data(org_id))
            .map_err(|e| SecretError::Encryption(e.to_string()))
    }

    /// Unwraps a DEK in the bound form only. It does not try the old form.
    fn unwrap_dek(
        wrapped: &[u8],
        kek: &[u8],
        org_id: UniversalUuid,
    ) -> Result<Vec<u8>, SecretError> {
        decrypt_bytes_bound(wrapped, kek, &dek_associated_data(org_id))
            .map_err(|_| dek_not_bound_error())
    }

    // ── Tenant data key (DEK) ────────────────────────────────────────────────

    /// Gets the data key (DEK) of the tenant. On first use, it makes and wraps one.
    ///
    /// It returns the UNWRAPPED 32-byte DEK. The store keeps the DEK wrapped
    /// with the server `kek`, and only the server unwraps it. This function is
    /// internal: callers in this module hold the plaintext DEK for a short time only.
    async fn get_or_create_tenant_dek(
        &self,
        org_id: UniversalUuid,
        kek: &[u8],
    ) -> Result<Vec<u8>, SecretError> {
        // Fast path: an existing wrapped DEK.
        if let Some(row) = self.get_tenant_data_key_row(org_id).await? {
            return Self::unwrap_dek(&row.wrapped_dek.into_inner(), kek, org_id);
        }

        // Generate a fresh DEK and wrap it under the KEK, bound to the tenant.
        let mut dek = vec![0u8; DEK_SIZE];
        rand::rng().fill_bytes(&mut dek);
        let wrapped = Self::wrap_dek(&dek, kek, org_id)?;

        let new_row = NewTenantDataKey {
            id: UniversalUuid::new_v4(),
            org_id,
            wrapped_dek: UniversalBinary::new(wrapped),
            created_at: UniversalTimestamp::now(),
        };

        match self.insert_tenant_data_key(new_row).await {
            Ok(()) => Ok(dek),
            Err(SecretError::DuplicateName(_)) => {
                // Lost a race with a concurrent create: adopt the winner's DEK.
                let row = self
                    .get_tenant_data_key_row(org_id)
                    .await?
                    .ok_or_else(|| SecretError::Database("tenant DEK vanished".to_string()))?;
                Self::unwrap_dek(&row.wrapped_dek.into_inner(), kek, org_id)
            }
            Err(e) => Err(e),
        }
    }

    // ── Public metadata-only CRUD + internal resolve ─────────────────────────

    /// Creates a secret from a `{field: value}` map, encrypted with the DEK of the tenant.
    ///
    /// It returns metadata only. It returns [`SecretError::DuplicateName`] if the
    /// tenant already has a secret with that name.
    pub async fn create_secret(
        &self,
        org_id: UniversalUuid,
        name: &str,
        fields: &BTreeMap<String, String>,
        kek: &[u8],
    ) -> Result<SecretMetadata, SecretError> {
        let dek = self.get_or_create_tenant_dek(org_id, kek).await?;
        let encrypted_fields = Self::encrypt_fields(fields, &dek, org_id, name)?;
        let field_names = Self::serialize_field_names(fields)?;
        let now = UniversalTimestamp::now();

        let new_secret = NewSecret {
            id: UniversalUuid::new_v4(),
            org_id,
            name: name.to_string(),
            field_names,
            encrypted_fields: UniversalBinary::new(encrypted_fields),
            created_at: now,
            updated_at: now,
        };

        self.insert_secret(new_secret).await?;

        // Re-read so the returned metadata reflects exactly what was stored.
        self.get_secret_metadata(org_id, name).await
    }

    /// Rotates the values of a secret in place (D-8 OQ-5: in place, no versions).
    ///
    /// It replaces the encrypted field map with a new one, and sets `updated_at`
    /// to now. The next resolve sees the new value. It returns metadata only.
    pub async fn rotate_secret(
        &self,
        org_id: UniversalUuid,
        name: &str,
        fields: &BTreeMap<String, String>,
        kek: &[u8],
    ) -> Result<SecretMetadata, SecretError> {
        let dek = self.get_or_create_tenant_dek(org_id, kek).await?;
        let encrypted_fields = Self::encrypt_fields(fields, &dek, org_id, name)?;
        let field_names = Self::serialize_field_names(fields)?;
        let now = UniversalTimestamp::now();

        let updated = self
            .update_secret(
                org_id,
                name.to_string(),
                field_names,
                UniversalBinary::new(encrypted_fields),
                now,
            )
            .await?;

        if updated == 0 {
            return Err(SecretError::NotFound(name.to_string()));
        }

        self.get_secret_metadata(org_id, name).await
    }

    /// Lists the metadata of all secrets of a tenant. **No plaintext, no ciphertext.**
    pub async fn list_secrets_metadata(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<SecretMetadata>, SecretError> {
        let rows = self.list_secret_rows(org_id).await?;
        rows.iter().map(SecretMetadata::from_row).collect()
    }

    /// Gets the metadata of one secret by name. **No plaintext, no ciphertext.**
    pub async fn get_secret_metadata(
        &self,
        org_id: UniversalUuid,
        name: &str,
    ) -> Result<SecretMetadata, SecretError> {
        let row = self
            .get_secret_row(org_id, name.to_string())
            .await?
            .ok_or_else(|| SecretError::NotFound(name.to_string()))?;
        SecretMetadata::from_row(&row)
    }

    /// INTERNAL: resolves a secret to its plaintext `{field: value}` map.
    ///
    /// This is the only method that returns plaintext values. The resolver
    /// (D-1), the grants (D-3) and the fleet envelope wrap (D-2) call it. Its
    /// result must never go into the `Context` data, `schedules.params`, logs,
    /// the audit log, or the fires log (NFR-001).
    pub async fn resolve_secret(
        &self,
        org_id: UniversalUuid,
        name: &str,
        kek: &[u8],
    ) -> Result<BTreeMap<String, String>, SecretError> {
        let row = self
            .get_secret_row(org_id, name.to_string())
            .await?
            .ok_or_else(|| SecretError::NotFound(name.to_string()))?;

        let dek = self.get_or_create_tenant_dek(org_id, kek).await?;
        // Bound form only: a row of another tenant or another name fails here.
        let plaintext = decrypt_bytes_bound(
            &row.encrypted_fields.into_inner(),
            &dek,
            &secret_associated_data(org_id, name),
        )
        .map_err(|_| {
            SecretError::Decryption(format!(
                "secret '{name}' does not decrypt for this tenant and name: it was moved \
                 from another tenant or name, or written in the old form"
            ))
        })?;
        serde_json::from_slice(&plaintext).map_err(|e| SecretError::Serialization(e.to_string()))
    }

    /// Rewrites the stored rows of the tenant in the bound form, once
    /// (CLOACINA-T-1071). The server calls it at start for each schema.
    ///
    /// It uses one transaction. On PostgreSQL it first takes the migration lock
    /// (`pg_advisory_xact_lock(MIGRATION_LOCK_KEY)`). Thus replicas that start
    /// together rewrite a tenant once. Then:
    ///
    /// - no DEK row: [`BindOutcome::NoDataKey`];
    /// - the DEK unwraps in the bound form: [`BindOutcome::AlreadyBound`],
    ///   and the function reads no secret row;
    /// - the DEK unwraps in the old form (no associated data):
    ///   [`BindOutcome::Rewritten`]. The function encrypts again each secret
    ///   row that decrypts in the old form, bound to the tenant and its name.
    ///   It does not change the other rows, and names them. Then it wraps the
    ///   DEK again, bound to the tenant;
    /// - the DEK unwraps in neither form: [`BindOutcome::Unreadable`], and
    ///   nothing changes.
    ///
    /// The DEK row is the mark of the tenant: a second run finds it bound and
    /// changes nothing. A run that stops rolls back, and the next run starts
    /// the tenant again. The function never logs or returns a value.
    pub async fn bind_stored_rows(
        &self,
        org_id: UniversalUuid,
        kek: &[u8],
    ) -> Result<BindOutcome, SecretError> {
        #[cfg(feature = "postgres")]
        let take_lock = matches!(self.dal.backend(), crate::database::BackendType::Postgres);
        #[cfg(not(feature = "postgres"))]
        let take_lock = false;
        let kek = kek.to_vec();

        crate::interact_on_backend!(self.dal, |conn| {
            conn.transaction::<BindOutcome, diesel::result::Error, _>(|conn| {
                let crypto_error = |e: crate::crypto::KeyEncryptionError| {
                    diesel::result::Error::QueryBuilderError(e.to_string().into())
                };
                if take_lock {
                    diesel::sql_query("SELECT pg_advisory_xact_lock($1)")
                        .bind::<diesel::sql_types::BigInt, _>(
                            crate::database::migration_lock::MIGRATION_LOCK_KEY,
                        )
                        .execute(conn)?;
                }

                let row: Option<TenantDataKey> = tenant_data_keys::table
                    .filter(tenant_data_keys::org_id.eq(org_id))
                    .first(conn)
                    .optional()?;
                let Some(row) = row else {
                    return Ok(BindOutcome::NoDataKey);
                };
                let dek_row_id = row.id;
                let wrapped = row.wrapped_dek.into_inner();
                let dek_ad = dek_associated_data(org_id);
                if decrypt_bytes_bound(&wrapped, &kek, &dek_ad).is_ok() {
                    return Ok(BindOutcome::AlreadyBound);
                }
                let Ok(dek) = decrypt_bytes(&wrapped, &kek) else {
                    return Ok(BindOutcome::Unreadable);
                };

                let rows: Vec<Secret> = secrets::table
                    .filter(secrets::org_id.eq(org_id))
                    .load(conn)?;
                let mut rewritten = 0usize;
                let mut skipped = Vec::new();
                for secret in rows {
                    let old = secret.encrypted_fields.into_inner();
                    let Ok(plaintext) = decrypt_bytes(&old, &dek) else {
                        skipped.push(secret.name);
                        continue;
                    };
                    let sealed = encrypt_bytes_bound(
                        &plaintext,
                        &dek,
                        &secret_associated_data(org_id, &secret.name),
                    )
                    .map_err(crypto_error)?;
                    diesel::update(secrets::table.filter(secrets::id.eq(secret.id)))
                        .set(secrets::encrypted_fields.eq(UniversalBinary::new(sealed)))
                        .execute(conn)?;
                    rewritten += 1;
                }

                let rewrapped = encrypt_bytes_bound(&dek, &kek, &dek_ad).map_err(crypto_error)?;
                let dek_row = tenant_data_keys::table.filter(tenant_data_keys::id.eq(dek_row_id));
                diesel::update(dek_row)
                    .set(tenant_data_keys::wrapped_dek.eq(UniversalBinary::new(rewrapped)))
                    .execute(conn)?;

                Ok(BindOutcome::Rewritten {
                    secrets: rewritten,
                    skipped,
                })
            })
        })
        .map_err(|e| SecretError::Database(e.to_string()))
    }

    /// Deletes a secret by name.
    pub async fn delete_secret(
        &self,
        org_id: UniversalUuid,
        name: &str,
    ) -> Result<(), SecretError> {
        let deleted = self.delete_secret_row(org_id, name.to_string()).await?;
        if deleted == 0 {
            return Err(SecretError::NotFound(name.to_string()));
        }
        Ok(())
    }

    // ── Backend-agnostic DAL queries (COLLIERY-I-0134) ─────────────────────────
    // Each former `*_postgres`/`*_sqlite` twin pair is collapsed into ONE inline
    // `interact_on_backend!` body here; the call-site error mapping (NotFound via
    // the caller's `.ok_or_else`, UNIQUE-violation via `is_unique_violation`) is
    // preserved verbatim.

    async fn get_tenant_data_key_row(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Option<TenantDataKey>, SecretError> {
        crate::interact_on_backend!(self.dal, |conn| {
            tenant_data_keys::table
                .filter(tenant_data_keys::org_id.eq(org_id))
                .first(conn)
                .optional()
        })
        .map_err(|e| SecretError::Database(e.to_string()))
    }

    async fn insert_tenant_data_key(&self, new_row: NewTenantDataKey) -> Result<(), SecretError> {
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(tenant_data_keys::table)
                .values(&new_row)
                .execute(conn)
        })
        .map_err(|e| {
            if is_unique_violation(&e) {
                SecretError::DuplicateName("tenant_data_key".to_string())
            } else {
                SecretError::Database(e.to_string())
            }
        })?;

        Ok(())
    }

    async fn insert_secret(&self, new_secret: NewSecret) -> Result<(), SecretError> {
        let name = new_secret.name.clone();

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(secrets::table)
                .values(&new_secret)
                .execute(conn)
        })
        .map_err(|e| {
            if is_unique_violation(&e) {
                SecretError::DuplicateName(name.clone())
            } else {
                SecretError::Database(e.to_string())
            }
        })?;

        Ok(())
    }

    async fn update_secret(
        &self,
        org_id: UniversalUuid,
        name: String,
        field_names: String,
        encrypted_fields: UniversalBinary,
        updated_at: UniversalTimestamp,
    ) -> Result<usize, SecretError> {
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                secrets::table
                    .filter(secrets::org_id.eq(org_id))
                    .filter(secrets::name.eq(name)),
            )
            .set((
                secrets::field_names.eq(field_names),
                secrets::encrypted_fields.eq(encrypted_fields),
                secrets::updated_at.eq(updated_at),
            ))
            .execute(conn)
        })
        .map_err(|e| SecretError::Database(e.to_string()))
    }

    async fn get_secret_row(
        &self,
        org_id: UniversalUuid,
        name: String,
    ) -> Result<Option<Secret>, SecretError> {
        crate::interact_on_backend!(self.dal, |conn| {
            secrets::table
                .filter(secrets::org_id.eq(org_id))
                .filter(secrets::name.eq(name))
                .first(conn)
                .optional()
        })
        .map_err(|e| SecretError::Database(e.to_string()))
    }

    async fn list_secret_rows(&self, org_id: UniversalUuid) -> Result<Vec<Secret>, SecretError> {
        crate::interact_on_backend!(self.dal, |conn| {
            secrets::table.filter(secrets::org_id.eq(org_id)).load(conn)
        })
        .map_err(|e| SecretError::Database(e.to_string()))
    }

    async fn delete_secret_row(
        &self,
        org_id: UniversalUuid,
        name: String,
    ) -> Result<usize, SecretError> {
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::delete(
                secrets::table
                    .filter(secrets::org_id.eq(org_id))
                    .filter(secrets::name.eq(name)),
            )
            .execute(conn)
        })
        .map_err(|e| SecretError::Database(e.to_string()))
    }
}

/// Returns `true` when an insert error is a uniqueness violation, and not a different database error.
fn is_unique_violation(e: &diesel::result::Error) -> bool {
    let s = e.to_string();
    s.contains("duplicate") || s.contains("UNIQUE")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    // ── Helper to build a fresh DAL per test ─────────────────────────────────

    #[cfg(feature = "sqlite")]
    async fn unique_dal() -> DAL {
        let url = format!(
            "file:secret_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    #[cfg(feature = "sqlite")]
    fn kek() -> [u8; 32] {
        [7u8; 32]
    }

    #[cfg(feature = "sqlite")]
    fn sample_fields() -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("host".to_string(), "db.internal".to_string());
        m.insert("user".to_string(), "svc".to_string());
        m.insert("password".to_string(), "s3cr3t-p@ss".to_string());
        m
    }

    // ── Tests ────────────────────────────────────────────────────────────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_create_and_list_metadata_no_plaintext() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        let fields = sample_fields();

        let meta = store
            .create_secret(org, "db_prod", &fields, &kek())
            .await
            .unwrap();

        assert_eq!(meta.name, "db_prod");
        assert_eq!(meta.org_id, org);
        // field_names sorted (BTreeMap order): host, password, user
        assert_eq!(meta.field_names, vec!["host", "password", "user"]);

        // Metadata must not carry any plaintext value.
        let plaintext_secret = "s3cr3t-p@ss";
        let debug = format!("{:?}", meta);
        assert!(
            !debug.contains(plaintext_secret),
            "plaintext value leaked into SecretMetadata Debug: {debug}"
        );

        let listed = store.list_secrets_metadata(org).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "db_prod");
        let listed_debug = format!("{:?}", listed);
        assert!(
            !listed_debug.contains(plaintext_secret),
            "plaintext value leaked into list metadata"
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_ciphertext_at_rest_differs_from_plaintext() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        let fields = sample_fields();

        store
            .create_secret(org, "db_prod", &fields, &kek())
            .await
            .unwrap();

        // Read the raw ciphertext column directly and prove no plaintext is present.
        let row = store
            .get_secret_row(org, "db_prod".to_string())
            .await
            .unwrap()
            .unwrap();
        let raw = row.encrypted_fields.into_inner();
        let needle = b"s3cr3t-p@ss";
        assert!(
            !raw.windows(needle.len()).any(|w| w == needle),
            "plaintext password found in encrypted_fields at rest"
        );
        // The plaintext field names must not appear as the raw values either.
        assert_ne!(raw, serde_json::to_vec(&fields).unwrap());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_resolve_roundtrips_map() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        let fields = sample_fields();

        store
            .create_secret(org, "db_prod", &fields, &kek())
            .await
            .unwrap();

        let resolved = store.resolve_secret(org, "db_prod", &kek()).await.unwrap();
        assert_eq!(resolved, fields);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_rotate_changes_value() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();

        store
            .create_secret(org, "db_prod", &sample_fields(), &kek())
            .await
            .unwrap();

        let mut new_fields = BTreeMap::new();
        new_fields.insert("host".to_string(), "db.internal".to_string());
        new_fields.insert("user".to_string(), "svc".to_string());
        new_fields.insert("password".to_string(), "rotated-value".to_string());

        store
            .rotate_secret(org, "db_prod", &new_fields, &kek())
            .await
            .unwrap();

        let resolved = store.resolve_secret(org, "db_prod", &kek()).await.unwrap();
        assert_eq!(resolved.get("password").unwrap(), "rotated-value");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_wrong_kek_fails_resolve() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();

        store
            .create_secret(org, "db_prod", &sample_fields(), &kek())
            .await
            .unwrap();

        let wrong_kek = [9u8; 32];
        let result = store.resolve_secret(org, "db_prod", &wrong_kek).await;
        assert!(matches!(result, Err(SecretError::Decryption(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_tenant_isolation() {
        let store = SecretStore::new(unique_dal().await);
        let org_a = UniversalUuid::new_v4();
        let org_b = UniversalUuid::new_v4();

        store
            .create_secret(org_a, "db_prod", &sample_fields(), &kek())
            .await
            .unwrap();

        // Tenant B cannot see or resolve tenant A's secret.
        let b_list = store.list_secrets_metadata(org_b).await.unwrap();
        assert!(b_list.is_empty());

        let b_get = store.get_secret_metadata(org_b, "db_prod").await;
        assert!(matches!(b_get, Err(SecretError::NotFound(_))));

        let b_resolve = store.resolve_secret(org_b, "db_prod", &kek()).await;
        assert!(matches!(b_resolve, Err(SecretError::NotFound(_))));

        // Same name in both tenants is allowed and independent.
        let mut b_fields = BTreeMap::new();
        b_fields.insert("token".to_string(), "b-token".to_string());
        store
            .create_secret(org_b, "db_prod", &b_fields, &kek())
            .await
            .unwrap();
        let b_resolved = store
            .resolve_secret(org_b, "db_prod", &kek())
            .await
            .unwrap();
        assert_eq!(b_resolved.get("token").unwrap(), "b-token");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_duplicate_name_rejected() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();

        store
            .create_secret(org, "db_prod", &sample_fields(), &kek())
            .await
            .unwrap();
        let result = store
            .create_secret(org, "db_prod", &sample_fields(), &kek())
            .await;
        assert!(matches!(result, Err(SecretError::DuplicateName(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_delete_secret() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();

        store
            .create_secret(org, "db_prod", &sample_fields(), &kek())
            .await
            .unwrap();
        store.delete_secret(org, "db_prod").await.unwrap();

        let got = store.get_secret_metadata(org, "db_prod").await;
        assert!(matches!(got, Err(SecretError::NotFound(_))));

        // Deleting again is a NotFound.
        let again = store.delete_secret(org, "db_prod").await;
        assert!(matches!(again, Err(SecretError::NotFound(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_rotate_missing_secret_not_found() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();

        let result = store
            .rotate_secret(org, "missing", &sample_fields(), &kek())
            .await;
        assert!(matches!(result, Err(SecretError::NotFound(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_tenant_dek_reused_across_secrets() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();

        // Two secrets under the same tenant should both resolve — i.e. share one DEK.
        store
            .create_secret(org, "s1", &sample_fields(), &kek())
            .await
            .unwrap();
        let mut f2 = BTreeMap::new();
        f2.insert("api_key".to_string(), "abc123".to_string());
        store.create_secret(org, "s2", &f2, &kek()).await.unwrap();

        assert_eq!(
            store.resolve_secret(org, "s1", &kek()).await.unwrap(),
            sample_fields()
        );
        assert_eq!(store.resolve_secret(org, "s2", &kek()).await.unwrap(), f2);

        // Exactly one tenant DEK row exists.
        let dek_row = store.get_tenant_data_key_row(org).await.unwrap();
        assert!(dek_row.is_some());
    }

    // ── Rows moved between tenants (CLOACINA-T-1071) ─────────────────────────
    //
    // Two databases stand for two tenant schemas. A person with database
    // write copies rows from one to the other and sets the `org_id` the other
    // tenant's reads use.

    /// Copies the data key row of tenant A into the database of tenant B, as the row of B.
    #[cfg(feature = "sqlite")]
    async fn copy_dek_row(
        from: &SecretStore,
        org_a: UniversalUuid,
        to: &SecretStore,
        org_b: UniversalUuid,
    ) {
        let row = from.get_tenant_data_key_row(org_a).await.unwrap().unwrap();
        to.insert_tenant_data_key(NewTenantDataKey {
            id: UniversalUuid::new_v4(),
            org_id: org_b,
            wrapped_dek: row.wrapped_dek,
            created_at: row.created_at,
        })
        .await
        .unwrap();
    }

    /// Copies the secret row `name` of tenant A into the database of tenant B,
    /// as the secret `as_name` of B.
    #[cfg(feature = "sqlite")]
    async fn copy_secret_row(
        from: &SecretStore,
        org_a: UniversalUuid,
        name: &str,
        to: &SecretStore,
        org_b: UniversalUuid,
        as_name: &str,
    ) {
        let row = from
            .get_secret_row(org_a, name.to_string())
            .await
            .unwrap()
            .unwrap();
        to.insert_secret(NewSecret {
            id: UniversalUuid::new_v4(),
            org_id: org_b,
            name: as_name.to_string(),
            field_names: row.field_names,
            encrypted_fields: row.encrypted_fields,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
        .await
        .unwrap();
    }

    /// The defect of CLOACINA-T-1071. Copy the data key and the secret of
    /// tenant A into the schema of tenant B, with the `org_id` of B. They
    /// must not decrypt for B.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_secret_moved_to_another_tenant_does_not_decrypt() {
        let store_a = SecretStore::new(unique_dal().await);
        let store_b = SecretStore::new(unique_dal().await);
        let org_a = UniversalUuid::new_v4();
        let org_b = UniversalUuid::new_v4();
        store_a
            .create_secret(org_a, "db_prod", &sample_fields(), &kek())
            .await
            .unwrap();

        copy_dek_row(&store_a, org_a, &store_b, org_b).await;
        copy_secret_row(&store_a, org_a, "db_prod", &store_b, org_b, "db_prod").await;

        let moved = store_b.resolve_secret(org_b, "db_prod", &kek()).await;
        assert!(
            matches!(moved, Err(SecretError::Decryption(_))),
            "a row moved from tenant A decrypted under tenant B: ok = {}",
            moved.is_ok()
        );
    }

    /// The data key of tenant A, copied into the schema of tenant B as the key
    /// of B, does not unwrap there. B cannot read or write with it.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_data_key_moved_to_another_tenant_does_not_unwrap() {
        let store_a = SecretStore::new(unique_dal().await);
        let store_b = SecretStore::new(unique_dal().await);
        let org_a = UniversalUuid::new_v4();
        let org_b = UniversalUuid::new_v4();
        store_a
            .create_secret(org_a, "db_prod", &sample_fields(), &kek())
            .await
            .unwrap();

        copy_dek_row(&store_a, org_a, &store_b, org_b).await;

        let write = store_b
            .create_secret(org_b, "new", &sample_fields(), &kek())
            .await;
        assert!(matches!(write, Err(SecretError::Decryption(_))));
        assert!(matches!(
            store_b.get_or_create_tenant_dek(org_b, &kek()).await,
            Err(SecretError::Decryption(_))
        ));
    }

    /// A value decrypts only with its own tenant and name. The row of `x`,
    /// copied as `y` in the same tenant, does not decrypt as `y`.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_value_decrypts_with_its_own_tenant_and_name_only() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        store
            .create_secret(org, "x", &sample_fields(), &kek())
            .await
            .unwrap();
        copy_secret_row(&store, org, "x", &store, org, "y").await;

        assert_eq!(
            store.resolve_secret(org, "x", &kek()).await.unwrap(),
            sample_fields()
        );
        assert!(matches!(
            store.resolve_secret(org, "y", &kek()).await,
            Err(SecretError::Decryption(_))
        ));
    }

    #[test]
    fn the_associated_data_names_the_tenant_and_the_name() {
        let org = UniversalUuid(uuid::Uuid::from_u128(1));
        assert_eq!(
            dek_associated_data(org),
            b"cloacina:dek:v1:00000000-0000-0000-0000-000000000001".to_vec()
        );
        assert_eq!(
            secret_associated_data(org, "db:prod"),
            b"cloacina:secret:v1:00000000-0000-0000-0000-000000000001:db:prod".to_vec()
        );
        let other = UniversalUuid(uuid::Uuid::from_u128(2));
        assert_ne!(dek_associated_data(org), dek_associated_data(other));
        assert_ne!(
            secret_associated_data(org, "a"),
            secret_associated_data(other, "a")
        );
        assert_ne!(
            secret_associated_data(org, "a"),
            secret_associated_data(org, "b")
        );
    }

    // ── The rewrite of old rows (CLOACINA-T-1071) ────────────────────────────

    /// Writes a secret as the code before CLOACINA-T-1071 did. The KEK wraps
    /// the DEK, and the DEK encrypts the field map, with no associated data.
    #[cfg(feature = "sqlite")]
    async fn legacy_create_secret(
        store: &SecretStore,
        org_id: UniversalUuid,
        name: &str,
        fields: &BTreeMap<String, String>,
        kek: &[u8],
    ) {
        use crate::crypto::encrypt_bytes;
        let dek = match store.get_tenant_data_key_row(org_id).await.unwrap() {
            Some(row) => decrypt_bytes(&row.wrapped_dek.into_inner(), kek).unwrap(),
            None => {
                let mut dek = vec![0u8; DEK_SIZE];
                rand::rng().fill_bytes(&mut dek);
                store
                    .insert_tenant_data_key(NewTenantDataKey {
                        id: UniversalUuid::new_v4(),
                        org_id,
                        wrapped_dek: UniversalBinary::new(encrypt_bytes(&dek, kek).unwrap()),
                        created_at: UniversalTimestamp::now(),
                    })
                    .await
                    .unwrap();
                dek
            }
        };
        let plaintext = serde_json::to_vec(fields).unwrap();
        let now = UniversalTimestamp::now();
        store
            .insert_secret(NewSecret {
                id: UniversalUuid::new_v4(),
                org_id,
                name: name.to_string(),
                field_names: SecretStore::serialize_field_names(fields).unwrap(),
                encrypted_fields: UniversalBinary::new(encrypt_bytes(&plaintext, &dek).unwrap()),
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
    }

    /// Returns the stored bytes of a tenant: the wrapped DEK and each secret row.
    #[cfg(feature = "sqlite")]
    async fn stored_bytes(store: &SecretStore, org_id: UniversalUuid) -> Vec<Vec<u8>> {
        let mut bytes = Vec::new();
        if let Some(row) = store.get_tenant_data_key_row(org_id).await.unwrap() {
            bytes.push(row.wrapped_dek.into_inner());
        }
        let mut rows = store.list_secret_rows(org_id).await.unwrap();
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        bytes.extend(rows.into_iter().map(|r| r.encrypted_fields.into_inner()));
        bytes
    }

    #[cfg(feature = "sqlite")]
    fn other_fields() -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("api_key".to_string(), "abc123".to_string());
        m
    }

    /// The store does not read rows of the old code before the rewrite. The
    /// rewrite occurs once, and then the store reads the rows. A second run
    /// changes nothing.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_rewrite_converts_old_rows_and_a_second_run_changes_nothing() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        legacy_create_secret(&store, org, "s1", &sample_fields(), &kek()).await;
        legacy_create_secret(&store, org, "s2", &other_fields(), &kek()).await;

        // No old-form read outside the rewrite.
        assert!(matches!(
            store.resolve_secret(org, "s1", &kek()).await,
            Err(SecretError::Decryption(_))
        ));

        let first = store.bind_stored_rows(org, &kek()).await.unwrap();
        assert_eq!(
            first,
            BindOutcome::Rewritten {
                secrets: 2,
                skipped: vec![]
            }
        );
        assert_eq!(
            store.resolve_secret(org, "s1", &kek()).await.unwrap(),
            sample_fields()
        );
        assert_eq!(
            store.resolve_secret(org, "s2", &kek()).await.unwrap(),
            other_fields()
        );

        let before = stored_bytes(&store, org).await;
        let second = store.bind_stored_rows(org, &kek()).await.unwrap();
        assert_eq!(second, BindOutcome::AlreadyBound);
        assert_eq!(stored_bytes(&store, org).await, before);

        // A tenant written by the new code needs no rewrite either.
        let fresh = UniversalUuid::new_v4();
        store
            .create_secret(fresh, "s", &sample_fields(), &kek())
            .await
            .unwrap();
        assert_eq!(
            store.bind_stored_rows(fresh, &kek()).await.unwrap(),
            BindOutcome::AlreadyBound
        );
        assert_eq!(
            store
                .bind_stored_rows(UniversalUuid::new_v4(), &kek())
                .await
                .unwrap(),
            BindOutcome::NoDataKey
        );
    }

    /// A start that stops after the first tenant. The next start rewrites the
    /// second tenant, and does not change the first.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_rewrite_stopped_halfway_finishes_on_the_next_start() {
        let store = SecretStore::new(unique_dal().await);
        let org_a = UniversalUuid::new_v4();
        let org_b = UniversalUuid::new_v4();
        legacy_create_secret(&store, org_a, "s", &sample_fields(), &kek()).await;
        legacy_create_secret(&store, org_b, "s", &other_fields(), &kek()).await;

        // The first start rewrites tenant A, then stops.
        assert!(matches!(
            store.bind_stored_rows(org_a, &kek()).await.unwrap(),
            BindOutcome::Rewritten { secrets: 1, .. }
        ));
        let a_after_first = stored_bytes(&store, org_a).await;
        assert!(matches!(
            store.resolve_secret(org_b, "s", &kek()).await,
            Err(SecretError::Decryption(_))
        ));

        // The next start goes over both tenants.
        assert_eq!(
            store.bind_stored_rows(org_a, &kek()).await.unwrap(),
            BindOutcome::AlreadyBound
        );
        assert!(matches!(
            store.bind_stored_rows(org_b, &kek()).await.unwrap(),
            BindOutcome::Rewritten { secrets: 1, .. }
        ));
        assert_eq!(stored_bytes(&store, org_a).await, a_after_first);
        assert_eq!(
            store.resolve_secret(org_a, "s", &kek()).await.unwrap(),
            sample_fields()
        );
        assert_eq!(
            store.resolve_secret(org_b, "s", &kek()).await.unwrap(),
            other_fields()
        );
    }

    /// A data key that unwraps in neither form leaves the tenant unchanged. A
    /// later run with the correct KEK rewrites it.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_tenant_whose_data_key_does_not_unwrap_is_left_unchanged() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        legacy_create_secret(&store, org, "s", &sample_fields(), &kek()).await;
        let before = stored_bytes(&store, org).await;

        assert_eq!(
            store.bind_stored_rows(org, &[9u8; 32]).await.unwrap(),
            BindOutcome::Unreadable
        );
        assert_eq!(stored_bytes(&store, org).await, before);

        assert!(matches!(
            store.bind_stored_rows(org, &kek()).await.unwrap(),
            BindOutcome::Rewritten { secrets: 1, .. }
        ));
    }

    /// The rewrite does not change a secret row that does not decrypt in the
    /// old form, and names it. It rewrites the other rows of the tenant.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_secret_row_that_does_not_decrypt_is_skipped_and_named() {
        use crate::crypto::encrypt_bytes;
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        legacy_create_secret(&store, org, "good", &sample_fields(), &kek()).await;
        legacy_create_secret(&store, org, "bad", &other_fields(), &kek()).await;
        let damaged = encrypt_bytes(b"{}", &[3u8; 32]).unwrap();
        store
            .update_secret(
                org,
                "bad".to_string(),
                "[]".to_string(),
                UniversalBinary::new(damaged.clone()),
                UniversalTimestamp::now(),
            )
            .await
            .unwrap();

        assert_eq!(
            store.bind_stored_rows(org, &kek()).await.unwrap(),
            BindOutcome::Rewritten {
                secrets: 1,
                skipped: vec!["bad".to_string()]
            }
        );
        assert_eq!(
            store.resolve_secret(org, "good", &kek()).await.unwrap(),
            sample_fields()
        );
        let bad = store
            .get_secret_row(org, "bad".to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bad.encrypted_fields.into_inner(), damaged);
    }

    /// After the rewrite, the store refuses an old-form row that comes back,
    /// for example from a backup. A later run does not read it either.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_old_form_row_put_back_after_the_rewrite_is_refused() {
        let store = SecretStore::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        legacy_create_secret(&store, org, "s", &sample_fields(), &kek()).await;
        let old_row = store
            .get_secret_row(org, "s".to_string())
            .await
            .unwrap()
            .unwrap();
        store.bind_stored_rows(org, &kek()).await.unwrap();

        store
            .update_secret(
                org,
                "s".to_string(),
                old_row.field_names,
                old_row.encrypted_fields,
                UniversalTimestamp::now(),
            )
            .await
            .unwrap();

        assert!(matches!(
            store.resolve_secret(org, "s", &kek()).await,
            Err(SecretError::Decryption(_))
        ));
        assert_eq!(
            store.bind_stored_rows(org, &kek()).await.unwrap(),
            BindOutcome::AlreadyBound
        );
        assert!(matches!(
            store.resolve_secret(org, "s", &kek()).await,
            Err(SecretError::Decryption(_))
        ));
    }
}
