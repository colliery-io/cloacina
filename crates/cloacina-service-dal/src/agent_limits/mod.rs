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

//! Agent capacity limits — per-tenant exceptions to the global default
//! (CLOACINA-T-0808, COLLIERY-I-0126). **Postgres only.**
//!
//! The global default (`CLOACINA_DEFAULT_MAX_AGENTS`) is server config. This DAL
//! stores ONLY the per-tenant overrides that an admin grants. `effective_limit`
//! gives the override if one exists, else the default. The provision API
//! (CLOACINA-T-0809) and the back-pressure autoscaler (CLOACINA-T-0811) clamp to this hard
//! ceiling. Only a god admin can set an exception. A tenant can read its own
//! effective limit.

use cloacina::dal::unified::DAL;
use cloacina::error::ValidationError;

#[cfg(feature = "postgres")]
use diesel::prelude::*;

#[cfg(feature = "postgres")]
#[derive(Queryable)]
#[diesel(table_name = cloacina::database::schema::postgres::agent_capacity_limits)]
struct AgentLimitRow {
    #[allow(dead_code)] // Queryable maps each column of the row; this field is not read.
    pub tenant_id: String,
    pub max_agents: i32,
    #[allow(dead_code)] // Queryable maps each column of the row; this field is not read.
    pub created_at: chrono::NaiveDateTime,
    #[allow(dead_code)] // Queryable maps each column of the row; this field is not read.
    pub updated_at: chrono::NaiveDateTime,
}

/// DAL for per-tenant agent-capacity limits. Postgres only.
pub struct AgentLimitsDAL<'a> {
    dal: &'a DAL,
}

impl<'a> AgentLimitsDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Set (or replace) the agent-capacity exception of a tenant (god-only op,
    /// CLOACINA-T-0808). It upserts on `tenant_id`. The column defaults set `created_at`
    /// and `updated_at` on insert. A replace changes only `max_agents`.
    #[cfg(feature = "postgres")]
    pub async fn set_tenant_limit(
        &self,
        tenant_id: &str,
        max_agents: u32,
    ) -> Result<(), ValidationError> {
        use cloacina::database::schema::postgres::agent_capacity_limits as t;
        let tenant = tenant_id.to_string();
        let max = max_agents as i32;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        conn.interact(move |conn| {
            diesel::insert_into(t::table)
                .values((t::tenant_id.eq(&tenant), t::max_agents.eq(max)))
                .on_conflict(t::tenant_id)
                .do_update()
                .set(t::max_agents.eq(max))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }

    /// The exception of the tenant, if one exists (`None` → the default applies).
    #[cfg(feature = "postgres")]
    pub async fn get_tenant_limit(&self, tenant_id: &str) -> Result<Option<u32>, ValidationError> {
        use cloacina::database::schema::postgres::agent_capacity_limits as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        let row: Option<AgentLimitRow> = conn
            .interact(move |conn| t::table.find(tenant).first(conn).optional())
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(row.map(|r| r.max_agents.max(0) as u32))
    }

    /// Remove the exception of a tenant, so the default applies again. Returns
    /// true if the call deletes a row.
    #[cfg(feature = "postgres")]
    pub async fn clear_tenant_limit(&self, tenant_id: &str) -> Result<bool, ValidationError> {
        use cloacina::database::schema::postgres::agent_capacity_limits as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        let n: usize = conn
            .interact(move |conn| diesel::delete(t::table.find(tenant)).execute(conn))
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(n > 0)
    }

    /// The effective limit for a tenant: the exception if one exists, else
    /// `default`. The provision API and the autoscaler enforce this value.
    #[cfg(feature = "postgres")]
    pub async fn effective_limit(
        &self,
        tenant_id: &str,
        default: u32,
    ) -> Result<u32, ValidationError> {
        Ok(self.get_tenant_limit(tenant_id).await?.unwrap_or(default))
    }
}
