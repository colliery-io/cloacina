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

//! What the tenants file declares, and the state of the file
//! (CLOACINA-T-1513, design CLOACINA-D-0023 section 3.3). **Postgres only.**
//!
//! There is no tenants table: a tenant is a Postgres schema. So the global
//! table `tenant_declarations` keeps one row per declared tenant and one row
//! per declared pool. A tenant or a pool that the file no longer lists is
//! `undeclared`: its row stays, and nothing else changes. Tenant removal
//! deletes the rows of the tenant (`DatabaseAdmin::remove_tenant_fleet_rows`).
//!
//! The global table `tenants_file_state` has one row: the digest and the time
//! of the last applied file, and the errors of the last refused file.

use cloacina::dal::unified::DAL;
use cloacina::error::ValidationError;

use chrono::{DateTime, Utc};
use diesel::prelude::*;

/// The `pool` of the row of the tenant itself.
const TENANT_ROW: &str = "";

/// The id of the one row of `tenants_file_state`.
const STATE_ROW: i32 = 1;

/// Whether the tenants file lists a tenant or a pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclarationStatus {
    /// The last applied file lists it.
    Declared,
    /// A file listed it once; the last applied file does not.
    Undeclared,
}

impl DeclarationStatus {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Undeclared => "undeclared",
        }
    }

    fn parse(s: &str) -> Result<Self, ValidationError> {
        match s {
            "declared" => Ok(Self::Declared),
            "undeclared" => Ok(Self::Undeclared),
            other => Err(ValidationError::DatabaseQuery {
                message: format!("tenant_declarations.status '{other}'"),
            }),
        }
    }
}

/// One row of `tenant_declarations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantDeclarationRow {
    pub tenant_id: String,
    /// `None`: the row of the tenant. `Some`: the row of a pool.
    pub pool: Option<String>,
    pub status: DeclarationStatus,
    /// The digest of the file that last declared it.
    pub file_digest: String,
    /// When a file first declared it.
    pub declared_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

type RowTuple = (String, String, String, String, DateTime<Utc>, DateTime<Utc>);

fn from_tuple(row: RowTuple) -> Result<TenantDeclarationRow, ValidationError> {
    let (tenant_id, pool, status, file_digest, declared_at, updated_at) = row;
    Ok(TenantDeclarationRow {
        tenant_id,
        pool: (pool != TENANT_ROW).then_some(pool),
        status: DeclarationStatus::parse(&status)?,
        file_digest,
        declared_at,
        updated_at,
    })
}

/// The state of the tenants file: the one row of `tenants_file_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantsFileState {
    /// The digest of the last applied file. `None`: the server applied no file.
    pub applied_digest: Option<String>,
    pub applied_at: Option<DateTime<Utc>>,
    /// The errors of the last file read, if the server refused it. `None`:
    /// the server applied the last file it read.
    pub errors: Option<Vec<String>>,
    /// The digest of the refused file of `errors`.
    pub errors_digest: Option<String>,
    pub updated_at: DateTime<Utc>,
}

type StateTuple = (
    Option<String>,
    Option<DateTime<Utc>>,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
);

/// DAL of the declarations of the tenants file and of its state. Postgres
/// only.
pub struct TenantDeclarationsDAL<'a> {
    dal: &'a DAL,
}

impl<'a> TenantDeclarationsDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    async fn conn(
        &self,
    ) -> Result<deadpool::managed::Object<deadpool_diesel::postgres::Manager>, ValidationError>
    {
        self.dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))
    }

    /// Mark the tenant (`pool` `None`) or one of its pools declared by the
    /// file of `file_digest`. Writes the row if there is none. `declared_at`
    /// keeps the time of the first declaration.
    pub async fn declare(
        &self,
        tenant_id: &str,
        pool: Option<&str>,
        file_digest: &str,
    ) -> Result<(), ValidationError> {
        use cloacina::database::schema::postgres::tenant_declarations as t;
        let conn = self.conn().await?;
        let (tenant, pool, digest) = (
            tenant_id.to_string(),
            pool.unwrap_or(TENANT_ROW).to_string(),
            file_digest.to_string(),
        );
        let declared = DeclarationStatus::Declared.as_str();
        conn.interact(move |conn| {
            diesel::insert_into(t::table)
                .values((
                    t::tenant_id.eq(&tenant),
                    t::pool.eq(&pool),
                    t::status.eq(declared),
                    t::file_digest.eq(&digest),
                ))
                .on_conflict((t::tenant_id, t::pool))
                .do_update()
                .set((
                    t::status.eq(declared),
                    t::file_digest.eq(&digest),
                    t::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }

    /// Mark the tenant (`pool` `None`) or one of its pools undeclared.
    /// `Ok(false)`: no declared row of that name, so nothing changed.
    pub async fn undeclare(
        &self,
        tenant_id: &str,
        pool: Option<&str>,
    ) -> Result<bool, ValidationError> {
        use cloacina::database::schema::postgres::tenant_declarations as t;
        let conn = self.conn().await?;
        let (tenant, pool) = (
            tenant_id.to_string(),
            pool.unwrap_or(TENANT_ROW).to_string(),
        );
        let changed = conn
            .interact(move |conn| {
                diesel::update(
                    t::table.filter(
                        t::tenant_id
                            .eq(tenant)
                            .and(t::pool.eq(pool))
                            .and(t::status.eq(DeclarationStatus::Declared.as_str())),
                    ),
                )
                .set((
                    t::status.eq(DeclarationStatus::Undeclared.as_str()),
                    t::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(changed > 0)
    }

    /// The row of the tenant (`pool` `None`) or of one of its pools.
    pub async fn get(
        &self,
        tenant_id: &str,
        pool: Option<&str>,
    ) -> Result<Option<TenantDeclarationRow>, ValidationError> {
        use cloacina::database::schema::postgres::tenant_declarations as t;
        let conn = self.conn().await?;
        let (tenant, pool) = (
            tenant_id.to_string(),
            pool.unwrap_or(TENANT_ROW).to_string(),
        );
        let row: Option<RowTuple> = conn
            .interact(move |conn| {
                t::table
                    .find((tenant, pool))
                    .select((
                        t::tenant_id,
                        t::pool,
                        t::status,
                        t::file_digest,
                        t::declared_at,
                        t::updated_at,
                    ))
                    .first(conn)
                    .optional()
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        row.map(from_tuple).transpose()
    }

    /// Every row, declared and undeclared, by tenant and then by pool. The
    /// row of a tenant comes before the rows of its pools.
    pub async fn list(&self) -> Result<Vec<TenantDeclarationRow>, ValidationError> {
        use cloacina::database::schema::postgres::tenant_declarations as t;
        let conn = self.conn().await?;
        let rows: Vec<RowTuple> = conn
            .interact(move |conn| {
                t::table
                    .order((t::tenant_id.asc(), t::pool.asc()))
                    .select((
                        t::tenant_id,
                        t::pool,
                        t::status,
                        t::file_digest,
                        t::declared_at,
                        t::updated_at,
                    ))
                    .load(conn)
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        rows.into_iter().map(from_tuple).collect()
    }

    /// The state of the file. `None`: the server has not read a file yet.
    pub async fn file_state(&self) -> Result<Option<TenantsFileState>, ValidationError> {
        use cloacina::database::schema::postgres::tenants_file_state as s;
        let conn = self.conn().await?;
        let row: Option<StateTuple> = conn
            .interact(move |conn| {
                s::table
                    .find(STATE_ROW)
                    .select((
                        s::applied_digest,
                        s::applied_at,
                        s::errors,
                        s::errors_digest,
                        s::updated_at,
                    ))
                    .first(conn)
                    .optional()
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        let Some((applied_digest, applied_at, errors, errors_digest, updated_at)) = row else {
            return Ok(None);
        };
        let errors = errors
            .map(|json| {
                serde_json::from_str::<Vec<String>>(&json).map_err(|e| {
                    ValidationError::DatabaseQuery {
                        message: format!("tenants_file_state.errors: {e}"),
                    }
                })
            })
            .transpose()?;
        Ok(Some(TenantsFileState {
            applied_digest,
            applied_at,
            errors,
            errors_digest,
            updated_at,
        }))
    }

    /// Record that the server applied the file of `digest` now. Clears the
    /// errors.
    pub async fn record_file_applied(&self, digest: &str) -> Result<(), ValidationError> {
        use cloacina::database::schema::postgres::tenants_file_state as s;
        let conn = self.conn().await?;
        let digest = digest.to_string();
        let none: Option<String> = None;
        conn.interact(move |conn| {
            diesel::insert_into(s::table)
                .values((
                    s::id.eq(STATE_ROW),
                    s::applied_digest.eq(&digest),
                    s::applied_at.eq(diesel::dsl::now),
                ))
                .on_conflict(s::id)
                .do_update()
                .set((
                    s::applied_digest.eq(&digest),
                    s::applied_at.eq(diesel::dsl::now),
                    s::errors.eq(&none),
                    s::errors_digest.eq(&none),
                    s::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }

    /// Record that the server refused the file of `digest`, with `errors`.
    /// The last applied file stays as it is.
    pub async fn record_file_errors(
        &self,
        digest: &str,
        errors: &[String],
    ) -> Result<(), ValidationError> {
        use cloacina::database::schema::postgres::tenants_file_state as s;
        let conn = self.conn().await?;
        let digest = digest.to_string();
        let json = serde_json::to_string(errors).map_err(|e| ValidationError::DatabaseQuery {
            message: format!("errors: {e}"),
        })?;
        conn.interact(move |conn| {
            diesel::insert_into(s::table)
                .values((
                    s::id.eq(STATE_ROW),
                    s::errors.eq(&json),
                    s::errors_digest.eq(&digest),
                ))
                .on_conflict(s::id)
                .do_update()
                .set((
                    s::errors.eq(&json),
                    s::errors_digest.eq(&digest),
                    s::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }
}
