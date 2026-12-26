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

//! The package sources of each tenant (CLOACINA-T-1483). **Postgres only.**
//!
//! One row per source in `tenant_package_sources`, a global table. The DAL
//! stores and reads the rows as they are. The caller encrypts the credential
//! before it stores the row, and decrypts it after it reads the row. The DAL
//! never sees a credential in plain text.

use cloacina::dal::unified::DAL;
use cloacina::error::ValidationError;

use chrono::{DateTime, Utc};
use diesel::prelude::*;

/// One stored package source.
#[derive(Clone, PartialEq, Eq)]
pub struct TenantPackageSourceRow {
    pub tenant_id: String,
    pub name: String,
    /// The wire name of the kind (`git_https`, `git_ssh`, `cargo_registry`,
    /// `python_index`).
    pub kind: String,
    /// The JSON object of the fields that are not credentials.
    pub settings: String,
    /// The credentials, encrypted. `None`: the source has none.
    pub encrypted_credential: Option<Vec<u8>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for TenantPackageSourceRow {
    /// Leaves out the encrypted credential.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TenantPackageSourceRow")
            .field("tenant_id", &self.tenant_id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("has_credential", &self.encrypted_credential.is_some())
            .finish()
    }
}

type RowTuple = (
    String,
    String,
    String,
    String,
    Option<Vec<u8>>,
    DateTime<Utc>,
    DateTime<Utc>,
);

fn from_tuple(row: RowTuple) -> TenantPackageSourceRow {
    let (tenant_id, name, kind, settings, encrypted_credential, created_at, updated_at) = row;
    TenantPackageSourceRow {
        tenant_id,
        name,
        kind,
        settings,
        encrypted_credential,
        created_at,
        updated_at,
    }
}

/// DAL of the package sources of each tenant. Postgres only.
pub struct TenantPackageSourcesDAL<'a> {
    dal: &'a DAL,
}

impl<'a> TenantPackageSourcesDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// The sources of `tenant_id`, by name.
    pub async fn list(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<TenantPackageSourceRow>, ValidationError> {
        use cloacina::database::schema::postgres::tenant_package_sources as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        let rows: Vec<RowTuple> = conn
            .interact(move |conn| {
                t::table
                    .filter(t::tenant_id.eq(tenant))
                    .order(t::name.asc())
                    .select((
                        t::tenant_id,
                        t::name,
                        t::kind,
                        t::settings,
                        t::encrypted_credential,
                        t::created_at,
                        t::updated_at,
                    ))
                    .load(conn)
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(rows.into_iter().map(from_tuple).collect())
    }

    /// Write a source: a new row, or a new value of each field of the row of
    /// that name. Returns the row as stored.
    pub async fn put(
        &self,
        tenant_id: &str,
        name: &str,
        kind: &str,
        settings: &str,
        encrypted_credential: Option<Vec<u8>>,
    ) -> Result<TenantPackageSourceRow, ValidationError> {
        use cloacina::database::schema::postgres::tenant_package_sources as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let (tenant, name, kind, settings) = (
            tenant_id.to_string(),
            name.to_string(),
            kind.to_string(),
            settings.to_string(),
        );
        let row: RowTuple = conn
            .interact(move |conn| {
                diesel::insert_into(t::table)
                    .values((
                        t::tenant_id.eq(&tenant),
                        t::name.eq(&name),
                        t::kind.eq(&kind),
                        t::settings.eq(&settings),
                        t::encrypted_credential.eq(&encrypted_credential),
                    ))
                    .on_conflict((t::tenant_id, t::name))
                    .do_update()
                    .set((
                        t::kind.eq(&kind),
                        t::settings.eq(&settings),
                        t::encrypted_credential.eq(&encrypted_credential),
                        t::updated_at.eq(diesel::dsl::now),
                    ))
                    .returning((
                        t::tenant_id,
                        t::name,
                        t::kind,
                        t::settings,
                        t::encrypted_credential,
                        t::created_at,
                        t::updated_at,
                    ))
                    .get_result(conn)
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(from_tuple(row))
    }

    /// Delete the source `name` of `tenant_id`. `Ok(false)`: there was none.
    pub async fn delete(&self, tenant_id: &str, name: &str) -> Result<bool, ValidationError> {
        use cloacina::database::schema::postgres::tenant_package_sources as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let (tenant, name) = (tenant_id.to_string(), name.to_string());
        let deleted = conn
            .interact(move |conn| {
                diesel::delete(t::table.filter(t::tenant_id.eq(tenant).and(t::name.eq(name))))
                    .execute(conn)
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(deleted > 0)
    }
}
