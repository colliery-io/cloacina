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

//! PostgreSQL CRUD operations for the api_keys table.

use chrono::Utc;
use cloacina::database::WriteTransaction;
use diesel::prelude::*;
use uuid::Uuid;

use super::ApiKeyInfo;
use cloacina::dal::unified::DAL;
use cloacina::database::schema::postgres::api_keys;
use cloacina::error::ValidationError;

/// Diesel model to read api_keys rows.
#[derive(Queryable, Debug)]
#[diesel(table_name = api_keys)]
struct ApiKeyRow {
    pub id: Uuid,
    #[allow(dead_code)] // Queryable maps each column of the row; this field is not read.
    pub key_hash: String,
    pub name: String,
    pub permissions: String,
    pub created_at: chrono::NaiveDateTime,
    pub revoked_at: Option<chrono::NaiveDateTime>,
    pub tenant_id: Option<String>,
    pub is_admin: bool,
    pub expires_at: Option<chrono::NaiveDateTime>,
    pub issued_via: Option<String>,
    pub max_priority: Option<i32>,
}

/// Diesel model to insert api_keys rows.
#[derive(Insertable)]
#[diesel(table_name = api_keys)]
struct NewApiKey {
    pub id: Uuid,
    pub key_hash: String,
    pub name: String,
    pub permissions: String,
    pub tenant_id: Option<String>,
    pub is_admin: bool,
    pub expires_at: Option<chrono::NaiveDateTime>,
    pub max_priority: Option<i32>,
}

fn to_info(row: ApiKeyRow) -> ApiKeyInfo {
    ApiKeyInfo {
        id: row.id,
        name: row.name,
        permissions: row.permissions,
        created_at: row.created_at.and_utc(),
        revoked: row.revoked_at.is_some(),
        tenant_id: row.tenant_id,
        is_admin: row.is_admin,
        expires_at: row.expires_at.map(|t| t.and_utc()),
        issued_via: row.issued_via,
        max_priority: row.max_priority.map(cloacina_api_types::clamp_priority),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create_key(
    dal: &DAL,
    key_hash: &str,
    name: &str,
    tenant_id: Option<&str>,
    is_admin: bool,
    role: &str,
    expires_at: Option<chrono::DateTime<Utc>>,
    max_priority: Option<u8>,
) -> Result<ApiKeyInfo, ValidationError> {
    super::check_key_scope(tenant_id, role)?;
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let id = Uuid::new_v4();
    let new_key = NewApiKey {
        id,
        key_hash: key_hash.to_string(),
        name: name.to_string(),
        permissions: role.to_string(),
        tenant_id: tenant_id.map(|s| s.to_string()),
        is_admin,
        expires_at: expires_at.map(|t| t.naive_utc()),
        max_priority: max_priority.map(i32::from),
    };

    let row: ApiKeyRow = conn
        .interact(move |conn| {
            diesel::insert_into(api_keys::table)
                .values(&new_key)
                .get_result(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(to_info(row))
}

/// Insertable for a minted key (CLOACINA-T-0792): short TTL, with a provenance tag.
#[derive(Insertable)]
#[diesel(table_name = api_keys)]
struct MintApiKey {
    pub id: Uuid,
    pub key_hash: String,
    pub name: String,
    pub permissions: String,
    pub tenant_id: Option<String>,
    pub is_admin: bool,
    pub expires_at: Option<chrono::NaiveDateTime>,
    pub issued_via: Option<String>,
    pub max_priority: Option<i32>,
}

/// CLOACINA-T-0792: mints a key with a short TTL and a provenance tag (OIDC or
/// local login). It is like `create_key`, but it also sets `expires_at` and
/// `issued_via`. `is_admin` is always false: a minted key is never god-mode.
/// The minted row is an ordinary `api_keys` row. `validate_hash` and the
/// bearer path treat it as any other row. They refuse it after `expires_at`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn mint_key(
    dal: &DAL,
    key_hash: &str,
    name: &str,
    tenant_id: Option<&str>,
    role: &str,
    expires_at: chrono::DateTime<Utc>,
    issued_via: &str,
    max_priority: Option<u8>,
) -> Result<ApiKeyInfo, ValidationError> {
    super::check_key_scope(tenant_id, role)?;
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let new_key = MintApiKey {
        id: Uuid::new_v4(),
        key_hash: key_hash.to_string(),
        name: name.to_string(),
        permissions: role.to_string(),
        tenant_id: tenant_id.map(|s| s.to_string()),
        is_admin: false,
        expires_at: Some(expires_at.naive_utc()),
        issued_via: Some(issued_via.to_string()),
        max_priority: max_priority.map(i32::from),
    };

    let row: ApiKeyRow = conn
        .interact(move |conn| {
            diesel::insert_into(api_keys::table)
                .values(&new_key)
                .get_result(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(to_info(row))
}

pub(super) async fn validate_hash(
    dal: &DAL,
    key_hash: &str,
) -> Result<Option<ApiKeyInfo>, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let hash = key_hash.to_string();
    // CLOACINA-T-0792: reject expired minted keys (NULL expiry = never expires).
    let now = Utc::now().naive_utc();
    let result: Option<ApiKeyRow> = conn
        .interact(move |conn| {
            api_keys::table
                .filter(api_keys::key_hash.eq(&hash))
                .filter(api_keys::revoked_at.is_null())
                .filter(
                    api_keys::expires_at
                        .is_null()
                        .or(api_keys::expires_at.gt(now)),
                )
                .first(conn)
                .optional()
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(result.map(to_info))
}

/// CLOACINA-T-1083: true when the key of this hash has no `revoked_at` and its
/// expiry has passed.
pub(super) async fn is_expired_hash(dal: &DAL, key_hash: &str) -> Result<bool, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let hash = key_hash.to_string();
    let now = Utc::now().naive_utc();
    let result: Option<ApiKeyRow> = conn
        .interact(move |conn| {
            api_keys::table
                .filter(api_keys::key_hash.eq(&hash))
                .filter(api_keys::revoked_at.is_null())
                .filter(api_keys::expires_at.le(now))
                .first(conn)
                .optional()
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(result.is_some())
}

#[cfg(feature = "test-support")]
pub(super) async fn has_any_keys(dal: &DAL) -> Result<bool, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let result: Option<ApiKeyRow> = conn
        .interact(move |conn| {
            api_keys::table
                .filter(api_keys::revoked_at.is_null())
                .first(conn)
                .optional()
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(result.is_some())
}

pub(super) async fn list_keys(dal: &DAL) -> Result<Vec<ApiKeyInfo>, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let results: Vec<ApiKeyRow> = conn
        .interact(move |conn| {
            api_keys::table
                .order(api_keys::created_at.desc())
                .load(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(results.into_iter().map(to_info).collect())
}

/// CLOACINA-T-0784: lists the keys of one tenant (tenant-admin view).
/// It includes revoked rows, as `list_keys` does. The caller shows the
/// `revoked` flag.
pub(super) async fn list_keys_for_tenant(
    dal: &DAL,
    tenant_id: &str,
) -> Result<Vec<ApiKeyInfo>, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let tenant_owned = tenant_id.to_string();
    let results: Vec<ApiKeyRow> = conn
        .interact(move |conn| {
            api_keys::table
                .filter(api_keys::tenant_id.eq(Some(tenant_owned)))
                .order(api_keys::created_at.desc())
                .load(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(results.into_iter().map(to_info).collect())
}

/// CLOACINA-T-0784: fetches the info of one key by id. The tenant revoke path
/// uses it. Before the revoke, that path checks that the key belongs to the
/// tenant of the caller. Returns `None` if no key has the id.
pub(super) async fn get_key(dal: &DAL, id: Uuid) -> Result<Option<ApiKeyInfo>, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let result: Option<ApiKeyRow> = conn
        .interact(move |conn| api_keys::table.find(id).first(conn).optional())
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(result.map(to_info))
}

/// CLOACINA-T-0581: revokes each key of `tenant_id` that has no `revoked_at` yet.
/// Returns the number of updated rows. Tenant teardown calls it to close
/// the auth surface before it drops the schema.
pub(super) async fn revoke_keys_for_tenant(
    dal: &DAL,
    tenant_id: &str,
) -> Result<usize, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let now = Utc::now().naive_utc();
    let tenant_owned = tenant_id.to_string();
    let rows: usize = conn
        .interact(move |conn| {
            diesel::update(
                api_keys::table
                    .filter(api_keys::tenant_id.eq(Some(tenant_owned)))
                    .filter(api_keys::revoked_at.is_null()),
            )
            .set(api_keys::revoked_at.eq(Some(now)))
            .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(rows)
}

/// CLOACINA-T-1065: true when a live platform admin key exists (unrevoked,
/// unexpired, `is_admin`). The bootstrap runs when none does.
pub(super) async fn has_live_platform_admin_key(dal: &DAL) -> Result<bool, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let now = Utc::now().naive_utc();
    let found: Option<Uuid> = conn
        .interact(move |conn| {
            api_keys::table
                .filter(api_keys::is_admin.eq(true))
                .filter(api_keys::revoked_at.is_null())
                .filter(
                    api_keys::expires_at
                        .is_null()
                        .or(api_keys::expires_at.gt(now)),
                )
                .select(api_keys::id)
                .first(conn)
                .optional()
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(found.is_some())
}

/// CLOACINA-T-1065: revokes a key, but never the last live platform admin
/// key. One transaction locks the live platform admin rows, so two revokes
/// at once cannot remove the last two.
pub(super) async fn revoke_key_keeping_platform_admin(
    dal: &DAL,
    id: Uuid,
) -> Result<super::RevokeOutcome, ValidationError> {
    use super::RevokeOutcome;
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let now = Utc::now().naive_utc();
    let outcome = conn
        .interact(move |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let live_admins: Vec<Uuid> = api_keys::table
                    .filter(api_keys::is_admin.eq(true))
                    .filter(api_keys::revoked_at.is_null())
                    .filter(
                        api_keys::expires_at
                            .is_null()
                            .or(api_keys::expires_at.gt(now)),
                    )
                    .select(api_keys::id)
                    .for_update()
                    .load(conn)?;
                if live_admins == [id] {
                    return Ok(RevokeOutcome::LastPlatformAdmin);
                }
                let rows = revoke_with_renewed(conn, id, now)?;
                Ok(if rows > 0 {
                    RevokeOutcome::Revoked
                } else {
                    RevokeOutcome::NotFound
                })
            })
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(outcome)
}

/// Revokes the key `id` and each agent key renewed from it (CLOACINA-T-1488).
/// Without the second part, a stolen key could outlive its revoke through a
/// renewal. Gives the number of rows for `id` itself: 0 or 1. Call it in a
/// transaction.
fn revoke_with_renewed(
    conn: &mut diesel::PgConnection,
    id: Uuid,
    now: chrono::NaiveDateTime,
) -> diesel::QueryResult<usize> {
    let renewed = format!("{}{id}", super::RENEWED_AGENT_KEY);
    diesel::update(
        api_keys::table
            .filter(api_keys::issued_via.eq(renewed))
            .filter(api_keys::revoked_at.is_null()),
    )
    .set(api_keys::revoked_at.eq(Some(now)))
    .execute(conn)?;
    diesel::update(
        api_keys::table
            .find(id)
            .filter(api_keys::revoked_at.is_null()),
    )
    .set(api_keys::revoked_at.eq(Some(now)))
    .execute(conn)
}

pub(super) async fn revoke_key(dal: &DAL, id: Uuid) -> Result<bool, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let now = Utc::now().naive_utc();
    let rows: usize = conn
        .interact(move |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                revoke_with_renewed(conn, id, now)
            })
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(rows > 0)
}

/// CLOACINA-T-1123: sets or clears the highest priority that a key may set.
/// Returns false when no key has the id, or when that key has a `revoked_at`.
pub(super) async fn set_max_priority(
    dal: &DAL,
    id: Uuid,
    max_priority: Option<u8>,
) -> Result<bool, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let value = max_priority.map(i32::from);
    let rows: usize = conn
        .interact(move |conn| {
            diesel::update(
                api_keys::table
                    .find(id)
                    .filter(api_keys::revoked_at.is_null()),
            )
            .set(api_keys::max_priority.eq(value))
            .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(rows > 0)
}

/// CLOACINA-T-1123: the keys minted for one login identity (`issued_via`,
/// e.g. `oidc:<issuer>:<sub>`), revoked ones too, newest first.
pub(super) async fn keys_issued_via(
    dal: &DAL,
    issued_via: &str,
) -> Result<Vec<ApiKeyInfo>, ValidationError> {
    let conn = dal
        .database
        .get_postgres_connection()
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;

    let issued_via = issued_via.to_string();
    let rows: Vec<ApiKeyRow> = conn
        .interact(move |conn| {
            api_keys::table
                .filter(api_keys::issued_via.eq(issued_via))
                .order(api_keys::created_at.desc())
                .load(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;

    Ok(rows.into_iter().map(to_info).collect())
}
