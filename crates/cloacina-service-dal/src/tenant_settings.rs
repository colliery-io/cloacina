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
//! row has the defaults.
//!
//! - `refuse_dirty_packages`: the upload refuses a package whose
//!   `[metadata] source` has `dirty = true`. Default false. A tenant admin, or
//!   a platform admin, sets it.
//! - `max_priority`: the best priority that the work of the tenant can have
//!   (CLOACINA-T-1813). Default 0, which is no limit. Only a platform admin
//!   sets it.

use cloacina::dal::unified::DAL;
use cloacina::error::ValidationError;

use diesel::prelude::*;

/// The settings of one tenant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TenantSettings {
    /// Refuse at upload a package packed from a working tree with
    /// uncommitted changes.
    pub refuse_dirty_packages: bool,
    /// The best priority that the work of the tenant can have, 0 to 10. 0 is
    /// no limit.
    pub max_priority: u8,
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
        use cloacina::database::schema::postgres::tenant_settings as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        let row: Option<(bool, i16)> = conn
            .interact(move |conn| {
                t::table
                    .find(tenant)
                    .select((t::refuse_dirty_packages, t::max_priority))
                    .first(conn)
                    .optional()
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(row
            .map(|(refuse_dirty_packages, max_priority)| TenantSettings {
                refuse_dirty_packages,
                max_priority: cloacina_api_types::clamp_priority(max_priority.into()),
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
        use cloacina::database::schema::postgres::tenant_settings as t;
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

    /// Set the best priority that the work of `tenant_id` can have
    /// (CLOACINA-T-1813). 0 is no limit. Writes the row if the tenant has none.
    pub async fn set_max_priority(
        &self,
        tenant_id: &str,
        max_priority: u8,
    ) -> Result<(), ValidationError> {
        use cloacina::database::schema::postgres::tenant_settings as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        let max_priority = i16::from(max_priority);
        conn.interact(move |conn| {
            diesel::insert_into(t::table)
                .values((t::tenant_id.eq(&tenant), t::max_priority.eq(max_priority)))
                .on_conflict(t::tenant_id)
                .do_update()
                .set((
                    t::max_priority.eq(max_priority),
                    t::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }
}
