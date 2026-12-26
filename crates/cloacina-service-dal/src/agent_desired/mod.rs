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

//! Agent desired count — per-tenant self-service provisioning state
//! (CLOACINA-T-0809, COLLIERY-I-0126). **Postgres only.**
//!
//! `desired_count` is the number of agents that a tenant asks for. The tenant
//! sets it through self-service provisioning. The god-set `effective_limit` of
//! CLOACINA-T-0808 (`AgentLimitsDAL`) bounds it. The provision API adds 1 only while
//! the count is under the limit. Deprovision subtracts 1, with a floor of 0.
//! The actuator (CLOACINA-T-0810) and the back-pressure autoscaler (CLOACINA-T-0811) reconcile
//! to this target.
//!
//! No row means 0: the tenant asked for no agents yet.

use cloacina::dal::unified::DAL;
use cloacina::error::ValidationError;

#[cfg(feature = "postgres")]
use diesel::prelude::*;

#[cfg(feature = "postgres")]
#[derive(Queryable)]
#[diesel(table_name = cloacina::database::schema::postgres::agent_desired_counts)]
struct AgentDesiredRow {
    #[allow(dead_code)] // Queryable maps each column of the row; this field is not read.
    pub tenant_id: String,
    pub desired_count: i32,
    #[allow(dead_code)] // Queryable maps each column of the row; this field is not read.
    pub updated_at: chrono::NaiveDateTime,
    /// Wall-clock time of the last scale action of the autoscaler. NULL means
    /// that only the manual `set_desired` wrote the row. `set_desired_autoscaled`
    /// stamps it with SQL `now()`. The control loop reads it to gate the
    /// cooldown across replicas (CLOACINA-A-0008 refinement).
    // Queryable maps each column of the row; only the `test-support` method
    // `list_all_with_last` reads this field.
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub last_autoscaled_at: Option<chrono::NaiveDateTime>,
}

/// DAL for per-tenant desired agent count. Postgres only.
pub struct AgentDesiredDAL<'a> {
    dal: &'a DAL,
}

impl<'a> AgentDesiredDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// The desired agent count of the tenant (`0` if the tenant has no row).
    /// This is the target that the actuator and the autoscaler reconcile to.
    #[cfg(feature = "postgres")]
    pub async fn get_desired(&self, tenant_id: &str) -> Result<u32, ValidationError> {
        use cloacina::database::schema::postgres::agent_desired_counts as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let tenant = tenant_id.to_string();
        let row: Option<AgentDesiredRow> = conn
            .interact(move |conn| t::table.find(tenant).first(conn).optional())
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(row.map(|r| r.desired_count.max(0) as u32).unwrap_or(0))
    }

    /// Lists the desired agent count of each tenant as `(tenant_id, desired_count)`
    /// pairs. The reconcile loop of the fleet actuator (CLOACINA-T-0810) uses it.
    /// The loop moves the actual count to the desired count for each tenant.
    /// The function clamps a negative count to `0`.
    #[cfg(feature = "postgres")]
    pub async fn list_all(&self) -> Result<Vec<(String, u32)>, ValidationError> {
        use cloacina::database::schema::postgres::agent_desired_counts as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let rows: Vec<AgentDesiredRow> = conn
            .interact(move |conn| t::table.load(conn))
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(rows
            .into_iter()
            .map(|r| (r.tenant_id, r.desired_count.max(0) as u32))
            .collect())
    }

    /// Sets (or replaces) the desired agent count of the tenant. Upserts on
    /// `tenant_id`. The column default sets `updated_at`; Rust does not write it.
    ///
    /// This is the **manual** write (provision and deprovision API). It does not
    /// change `last_autoscaled_at`, so manual scaling does NOT arm the
    /// autoscaler cooldown. The autoscaler uses
    /// [`set_desired_autoscaled`](Self::set_desired_autoscaled) instead.
    #[cfg(feature = "postgres")]
    pub async fn set_desired(
        &self,
        tenant_id: &str,
        desired_count: u32,
    ) -> Result<(), ValidationError> {
        use cloacina::database::schema::postgres::agent_desired_counts as t;
        let tenant = tenant_id.to_string();
        let desired = desired_count as i32;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        conn.interact(move |conn| {
            diesel::insert_into(t::table)
                .values((t::tenant_id.eq(&tenant), t::desired_count.eq(desired)))
                .on_conflict(t::tenant_id)
                .do_update()
                .set(t::desired_count.eq(desired))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }

    /// The write of the **autoscaler**. It sets the desired agent count of the
    /// tenant AND sets `last_autoscaled_at = now()`. The time comes from SQL
    /// `now()`, as for `updated_at`, not from Rust. Upserts on `tenant_id`.
    ///
    /// This timestamp makes the back-pressure cooldown (CLOACINA-T-0811) hold across
    /// replicas. The loop reads `last_autoscaled_at` back and gates
    /// `should_act_at`. Thus the leader of a later tick still obeys a recent
    /// scale action of a peer (CLOACINA-A-0008 refinement). Manual
    /// provision/deprovision uses [`set_desired`](Self::set_desired) instead and
    /// does NOT arm this cooldown.
    #[cfg(feature = "postgres")]
    pub async fn set_desired_autoscaled(
        &self,
        tenant_id: &str,
        desired_count: u32,
    ) -> Result<(), ValidationError> {
        use cloacina::database::schema::postgres::agent_desired_counts as t;
        let tenant = tenant_id.to_string();
        let desired = desired_count as i32;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        conn.interact(move |conn| {
            diesel::insert_into(t::table)
                .values((
                    t::tenant_id.eq(&tenant),
                    t::desired_count.eq(desired),
                    t::last_autoscaled_at.eq(diesel::dsl::now),
                ))
                .on_conflict(t::tenant_id)
                .do_update()
                .set((
                    t::desired_count.eq(desired),
                    t::last_autoscaled_at.eq(diesel::dsl::now),
                ))
                .execute(conn)
        })
        .await
        .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(())
    }
}

#[cfg(feature = "test-support")]
impl<'a> AgentDesiredDAL<'a> {
    /// Like [`list_all`](Self::list_all), but also returns each tenant's
    /// `last_autoscaled_at` (the wall-clock of its last autoscaler scale action,
    /// `None` if the autoscaler never acted). The back-pressure control loop
    /// (CLOACINA-T-0811) uses this to gate the cooldown across replicas. The leader can
    /// change at each tick, so a later leader can skip a cooldown in memory.
    /// The timestamp in the database holds for each leader (CLOACINA-A-0008).
    #[cfg(feature = "postgres")]
    pub async fn list_all_with_last(
        &self,
    ) -> Result<Vec<(String, u32, Option<chrono::NaiveDateTime>)>, ValidationError> {
        use cloacina::database::schema::postgres::agent_desired_counts as t;
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let rows: Vec<AgentDesiredRow> = conn
            .interact(move |conn| t::table.load(conn))
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.tenant_id,
                    r.desired_count.max(0) as u32,
                    r.last_autoscaled_at,
                )
            })
            .collect())
    }
}
