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

//! The settings of each tenant (CLOACINA-T-1372). **Postgres only.**
//!
//! One row per tenant in `tenant_settings`, a global table. A tenant with no
//! row has the defaults. A tenant admin, or a platform admin, sets them.
//!
//! - `refuse_dirty_packages`: the upload refuses a package whose
//!   `[metadata] source` has `dirty = true`. Default false.

use crate::dal::unified::DAL;
use crate::error::ValidationError;

use diesel::prelude::*;

/// The settings of one tenant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TenantSettings {
    /// Refuse at upload a package packed from a working tree with changes
    /// that were not committed.
    pub refuse_dirty_packages: bool,
}

/// DAL of the settings of each tenant. Postgres only.
pub struct TenantSettingsDAL<'a> {
    dal: &'a DAL,
}

impl<'a> TenantSettingsDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// The settings of `tenant_id`: its row, or the defaults when it has none.
    pub async fn get(&self, tenant_id: &str) -> Result<TenantSettings, ValidationError> {
        use crate::database::schema::postgres::tenant_settings as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        let refuse: Option<bool> = conn
            .interact(move |conn| {
                t::table
                    .find(tenant)
                    .select(t::refuse_dirty_packages)
                    .first(conn)
                    .optional()
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(refuse
            .map(|refuse_dirty_packages| TenantSettings {
                refuse_dirty_packages,
            })
            .unwrap_or_default())
    }

    /// Set `refuse_dirty_packages` of `tenant_id`. Writes the row if the
    /// tenant has none.
    pub async fn set_refuse_dirty_packages(
        &self,
        tenant_id: &str,
        refuse: bool,
    ) -> Result<(), ValidationError> {
        use crate::database::schema::postgres::tenant_settings as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        conn.interact(move |conn| {
            diesel::insert_into(t::table)
                .values((
                    t::tenant_id.eq(&tenant),
                    t::refuse_dirty_packages.eq(refuse),
                ))
                .on_conflict(t::tenant_id)
                .do_update()
                .set((
                    t::refuse_dirty_packages.eq(refuse),
                    t::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }
}
