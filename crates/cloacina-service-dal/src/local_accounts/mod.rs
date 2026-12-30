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

//! Local accounts — self-managed username/password login (CLOACINA-T-0795).
//! **Postgres only.**
//!
//! The minimal credential entity behind "IdP or self-manage": `username +
//! argon2id password hash + tenant + role + active/disabled status`. The
//! account record IS the identity→tenant/role mapping, so local login bypasses
//! the OIDC allowlist. The DAL never stores the plaintext password, only the
//! argon2id PHC string. Local login (CLOACINA-T-0796) verifies a password and resolves
//! the account to a `ResolvedPrincipal`. Account management (CLOACINA-T-0797) needs a
//! tenant admin.

use cloacina::dal::unified::DAL;
use cloacina::database::WriteTransaction;
use cloacina::error::ValidationError;

use argon2::password_hash::phc::PasswordHash;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};

#[cfg(feature = "postgres")]
use diesel::prelude::*;
#[cfg(feature = "postgres")]
use uuid::Uuid;

/// Hash a password with argon2id (random salt; returns a PHC string).
pub(crate) fn hash_password(plaintext: &str) -> Result<String, ValidationError> {
    // argon2 0.6 draws the random salt itself.
    Argon2::default()
        .hash_password(plaintext.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| ValidationError::ConnectionPool(format!("password hash: {e}")))
}

/// Verify a password against a stored argon2id PHC string. Returns `false` on
/// any parse/verify failure (never leaks the reason).
pub(crate) fn verify_password(plaintext: &str, phc: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(parsed) => Argon2::default()
            .verify_password(plaintext.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// A throwaway argon2id hash of a random secret, built once per process with
/// exactly the parameters [`hash_password`] uses (CLOACINA-T-0923).
///
/// For an unknown username, the login verifies the password against this hash.
/// Thus the "no such user" path costs the same argon2 work as the "wrong
/// password" path. This closes a timing side-channel that can enumerate
/// accounts, however uniform the HTTP error body is. Nothing ever matches the
/// hash: its input is a fresh UUID that the function drops at once.
fn decoy_password_hash() -> &'static str {
    static DECOY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DECOY.get_or_init(|| hash_password(&uuid::Uuid::new_v4().to_string()).unwrap_or_default())
}

/// Public view of a local account (never includes the password hash).
#[derive(Debug, Clone)]
pub struct LocalAccount {
    pub id: uuid::Uuid,
    pub username: String,
    pub tenant_id: Option<String>,
    pub role: String,
    pub status: String,
}

impl LocalAccount {
    /// True when the account may log in.
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
}

#[cfg(feature = "postgres")]
#[derive(Queryable)]
#[diesel(table_name = cloacina::database::schema::postgres::local_accounts)]
struct LocalAccountRow {
    pub id: Uuid,
    pub username: String,
    pub password_hash: String,
    pub tenant_id: Option<String>,
    pub role: String,
    pub status: String,
    #[allow(dead_code)] // Queryable maps each column of the row; this field is not read.
    pub created_at: chrono::NaiveDateTime,
}

#[cfg(feature = "postgres")]
#[derive(Insertable)]
#[diesel(table_name = cloacina::database::schema::postgres::local_accounts)]
struct NewLocalAccount {
    pub id: Uuid,
    pub username: String,
    pub password_hash: String,
    pub tenant_id: Option<String>,
    pub role: String,
    pub status: String,
}

#[cfg(feature = "postgres")]
fn to_account(row: &LocalAccountRow) -> LocalAccount {
    LocalAccount {
        id: row.id,
        username: row.username.clone(),
        tenant_id: row.tenant_id.clone(),
        role: row.role.clone(),
        status: row.status.clone(),
    }
}

/// A verified local-login result: the account + whether the password matched.
#[derive(Debug, Clone)]
pub enum LoginOutcome {
    /// Password verified and the account is active.
    Ok(LocalAccount),
    /// Unknown user, wrong password, or disabled account. Callers MUST return
    /// the same opaque error for all three (no user enumeration).
    Denied,
}

/// The column that [`LocalAccountDAL::set_status`] or
/// [`LocalAccountDAL::set_password`] writes.
#[cfg(feature = "postgres")]
enum AccountChange {
    /// The new status.
    Status(String),
    /// The argon2id PHC string of the new password.
    PasswordHash(String),
}

/// DAL for local accounts. Postgres only.
pub struct LocalAccountDAL<'a> {
    dal: &'a DAL,
}

impl<'a> LocalAccountDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Create a local account (tenant-admin op, CLOACINA-T-0797). Hashes the password
    /// with argon2id. `role` is within the tenant; `status` starts `active`.
    #[cfg(feature = "postgres")]
    pub async fn create(
        &self,
        username: &str,
        password: &str,
        tenant_id: Option<&str>,
        role: &str,
    ) -> Result<LocalAccount, ValidationError> {
        let password_hash = hash_password(password)?;
        let row = NewLocalAccount {
            id: Uuid::new_v4(),
            username: username.to_string(),
            password_hash,
            tenant_id: tenant_id.map(|s| s.to_string()),
            role: role.to_string(),
            status: "active".to_string(),
        };
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let inserted: LocalAccountRow = conn
            .interact(move |conn| {
                diesel::insert_into(cloacina::database::schema::postgres::local_accounts::table)
                    .values(&row)
                    .get_result(conn)
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(to_account(&inserted))
    }

    /// Authenticate a login. Verifies the password against the account in
    /// `tenant_id` (constant work whether or not the user exists, to limit
    /// enumeration). Returns [`LoginOutcome::Denied`] for unknown/wrong/disabled.
    #[cfg(feature = "postgres")]
    pub async fn authenticate(
        &self,
        username: &str,
        password: &str,
        tenant_id: Option<&str>,
    ) -> Result<LoginOutcome, ValidationError> {
        use cloacina::database::schema::postgres::local_accounts;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let uname = username.to_string();
        let tenant = tenant_id.map(|s| s.to_string());
        let row: Option<LocalAccountRow> = conn
            .interact(move |conn| {
                let mut q = local_accounts::table
                    .filter(local_accounts::username.eq(uname))
                    .into_boxed();
                q = match tenant {
                    Some(t) => q.filter(local_accounts::tenant_id.eq(Some(t))),
                    None => q.filter(local_accounts::tenant_id.is_null()),
                };
                q.first(conn).optional()
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

        match row {
            Some(r) if verify_password(password, &r.password_hash) && r.status == "active" => {
                Ok(LoginOutcome::Ok(to_account(&r)))
            }
            Some(_) => Ok(LoginOutcome::Denied),
            None => {
                // CLOACINA-T-0923: an unknown username used to return without
                // hashing anything, so "no such user" answered in microseconds
                // while "wrong password" paid the full argon2id cost — a clean
                // timing oracle for user enumeration that no amount of
                // uniform-error-body care could close. Burn an equivalent
                // verification against a fixed decoy hash so both paths cost
                // the same argon2 work.
                let _ = verify_password(password, decoy_password_hash());
                Ok(LoginOutcome::Denied)
            }
        }
    }

    /// Fetch an account by id (any status). `/auth/refresh` (CLOACINA-T-0794) uses it to
    /// check that the account is still `active` before it re-mints a key. The
    /// priority authority uses it to find the role limit of a setter.
    #[cfg(feature = "postgres")]
    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<LocalAccount>, ValidationError> {
        use cloacina::database::schema::postgres::local_accounts;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let row: Option<LocalAccountRow> = conn
            .interact(move |conn| local_accounts::table.find(id).first(conn).optional())
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(row.as_ref().map(to_account))
    }

    /// List accounts in a tenant (no hashes). Tenant-admin view (CLOACINA-T-0797).
    #[cfg(feature = "postgres")]
    pub async fn list_for_tenant(
        &self,
        tenant_id: Option<&str>,
    ) -> Result<Vec<LocalAccount>, ValidationError> {
        use cloacina::database::schema::postgres::local_accounts;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.map(|s| s.to_string());
        let rows: Vec<LocalAccountRow> = conn
            .interact(move |conn| {
                let q = local_accounts::table.order(local_accounts::created_at.desc());
                match tenant {
                    Some(t) => q.filter(local_accounts::tenant_id.eq(Some(t))).load(conn),
                    None => q.filter(local_accounts::tenant_id.is_null()).load(conn),
                }
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(rows.iter().map(to_account).collect())
    }

    /// Set the status of an account in `tenant`. The disable route sets
    /// `disabled`, so the account can no longer log in or refresh. Returns true
    /// if a row changed. An id of another tenant matches no row.
    #[cfg(feature = "postgres")]
    pub async fn set_status(
        &self,
        id: Uuid,
        tenant: &str,
        status: &str,
    ) -> Result<bool, ValidationError> {
        self.update_account(id, tenant, AccountChange::Status(status.to_string()))
            .await
    }

    /// Disable an account and revoke the keys that its logins minted, in one
    /// transaction (CLOACINA-T-1423). The keys are the live keys whose
    /// `issued_via` is `local:<id>`. `None` when no account of the
    /// tenant has the id; then nothing changes. Otherwise the number of keys
    /// revoked. The caller sends the key revocation notice, so the other
    /// servers drop the keys from their key cache.
    #[cfg(feature = "postgres")]
    pub async fn disable_and_revoke_keys(
        &self,
        id: Uuid,
        tenant: &str,
    ) -> Result<Option<usize>, ValidationError> {
        use cloacina::database::schema::postgres::{api_keys, local_accounts};
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant.to_string();
        let issued_via = format!("local:{id}");
        let now = chrono::Utc::now().naive_utc();
        let revoked = conn
            .interact(move |conn| {
                conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                    // Scoped to (id AND tenant), as `set_status` is.
                    let n = diesel::update(
                        local_accounts::table
                            .filter(local_accounts::id.eq(id))
                            .filter(local_accounts::tenant_id.eq(Some(tenant))),
                    )
                    .set(local_accounts::status.eq("disabled"))
                    .execute(conn)?;
                    if n == 0 {
                        return Ok(None);
                    }
                    let keys = diesel::update(
                        api_keys::table
                            .filter(api_keys::issued_via.eq(Some(issued_via)))
                            .filter(api_keys::revoked_at.is_null()),
                    )
                    .set(api_keys::revoked_at.eq(Some(now)))
                    .execute(conn)?;
                    Ok(Some(keys))
                })
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(revoked)
    }

    /// Reset the password of an account in `tenant` (admin-reset-only, OQ-12).
    /// Hashes the new password with argon2id. Returns true if a row changed.
    #[cfg(feature = "postgres")]
    pub async fn set_password(
        &self,
        id: Uuid,
        tenant: &str,
        new_password: &str,
    ) -> Result<bool, ValidationError> {
        let hash = hash_password(new_password)?;
        self.update_account(id, tenant, AccountChange::PasswordHash(hash))
            .await
    }

    /// Writes `change` on the account `id` of `tenant`. Returns true if a row
    /// changed. The update filters on the id AND the tenant. Thus a tenant
    /// admin can only change the accounts of its own tenant. An id of another
    /// tenant matches no row: false, and the route answers 404.
    #[cfg(feature = "postgres")]
    async fn update_account(
        &self,
        id: Uuid,
        tenant: &str,
        change: AccountChange,
    ) -> Result<bool, ValidationError> {
        use cloacina::database::schema::postgres::local_accounts;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant.to_string();
        let n: usize = conn
            .interact(move |conn| {
                let account = local_accounts::table
                    .filter(local_accounts::id.eq(id))
                    .filter(local_accounts::tenant_id.eq(Some(tenant)));
                match change {
                    AccountChange::Status(status) => diesel::update(account)
                        .set(local_accounts::status.eq(status))
                        .execute(conn),
                    AccountChange::PasswordHash(hash) => diesel::update(account)
                        .set(local_accounts::password_hash.eq(hash))
                        .execute(conn),
                }
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hash that a build before the crypto crate upgrade (CLOACINA-T-0963)
    /// wrote. The test pins it, so that a dependency upgrade cannot make the
    /// stored passwords unreadable.
    const ARGON2_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$qQ9KbJArHa/1rkOGvTuFtQ$m936iDe0xF7jXmqPVnelEOGqSWIww8vcSjQgiImS61c";

    #[test]
    fn password_hash_from_earlier_build_verifies() {
        assert!(verify_password("correct horse battery staple", ARGON2_PHC));
        assert!(!verify_password("wrong password", ARGON2_PHC));
    }

    #[test]
    fn hash_then_verify_roundtrip() {
        let phc = hash_password("hunter2-correct-horse").expect("hash");
        assert!(phc.starts_with("$argon2"), "PHC string: {phc}");
        assert!(verify_password("hunter2-correct-horse", &phc));
    }

    #[test]
    fn wrong_password_rejected() {
        let phc = hash_password("right").unwrap();
        assert!(!verify_password("wrong", &phc));
    }

    #[test]
    fn malformed_hash_rejected() {
        assert!(!verify_password("anything", "not-a-phc-string"));
    }

    #[test]
    fn distinct_salts_per_hash() {
        // Same password hashes differently (random salt) but both verify.
        let a = hash_password("same").unwrap();
        let b = hash_password("same").unwrap();
        assert_ne!(a, b);
        assert!(verify_password("same", &a) && verify_password("same", &b));
    }
}
