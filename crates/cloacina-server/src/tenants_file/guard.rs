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

//! The API refuses writes to the fields that the tenants file declares
//! (CLOACINA-T-1516, design CLOACINA-D-0023, section 3.4).
//!
//! [`guard`] is the one rule. Each write route calls it before it writes.
//! The reconciler does not call it: it writes through the DAL and
//! `routes/pools.rs::store_pool`, not through the routes.
//!
//! The guard reads the table `tenant_declarations`. Every replica reads the
//! same table, so the answer does not depend on the replica. A tenant or a
//! pool with no row, or with an `undeclared` row, is API-managed.
//!
//! The answer is `409 declared_in_tenants_file`. The guard refuses platform
//! admins too: the file is the source of truth.

use axum::http::StatusCode;
use cloacina::dal::DAL;
use cloacina_api_types::{DEFAULT_AGENT_POOL, ManagedBy};
use cloacina_service_dal::tenant_declarations::{DeclarationStatus, TenantDeclarationRow};

use crate::AppState;
use crate::routes::error::ApiError;
use cloacina_service_dal::ServiceDal;

/// The code of the refusal.
pub const DECLARED_IN_TENANTS_FILE: &str = "declared_in_tenants_file";

/// A write that the guard checks.
#[derive(Debug, Clone, Copy)]
pub enum Write<'a> {
    /// A write to the tenant itself: create, delete, the agent limit, the
    /// settings. The guard refuses it when the file declares the tenant.
    Tenant(&'a str),
    /// `PUT` of a pool. The guard refuses it when the file declares the
    /// pool. It also refuses a new pool when the file declares the tenant:
    /// the file lists the pools of the tenant. A pool that exists and that
    /// no file declares stays writable.
    SetPool {
        /// The tenant of the pool.
        tenant: &'a str,
        /// The name of the pool.
        pool: &'a str,
    },
    /// `DELETE` of a pool. The guard refuses it when the file declares the
    /// pool.
    DeletePool {
        /// The tenant of the pool.
        tenant: &'a str,
        /// The name of the pool.
        pool: &'a str,
    },
    /// A write to a stored secret. The guard refuses it when the file
    /// declares a workflow secret of that name for the tenant.
    Secret {
        /// The tenant of the secret.
        tenant: &'a str,
        /// The name of the secret.
        name: &'a str,
    },
}

/// `Ok(())` when the API may do `write`; else the `409` that says why.
///
/// # Errors
///
/// Returns a `409` with the code [`DECLARED_IN_TENANTS_FILE`] when the file
/// declares the subject of the write. Returns a different `ApiError` when a
/// read of the database fails.
pub async fn guard(state: &AppState, write: Write<'_>) -> Result<(), ApiError> {
    match write {
        Write::Tenant(tenant) => {
            if is_declared(state, tenant, None).await? {
                return Err(refusal(&format!("the tenant '{tenant}'")));
            }
        }
        Write::SetPool { tenant, pool } => {
            if is_declared(state, tenant, Some(pool)).await? {
                return Err(refusal(&pool_subject(tenant, pool)));
            }
            if is_declared(state, tenant, None).await? && !pool_exists(state, tenant, pool).await? {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    DECLARED_IN_TENANTS_FILE,
                    format!(
                        "the tenant '{tenant}' is declared in the tenants file, and the file \
                         lists its pools; add the pool '{pool}' in the file{}",
                        file_place()
                    ),
                ));
            }
        }
        Write::DeletePool { tenant, pool } => {
            if is_declared(state, tenant, Some(pool)).await? {
                return Err(refusal(&pool_subject(tenant, pool)));
            }
        }
        Write::Secret { tenant, name } => {
            if is_declared_workflow_secret(state, tenant, name).await? {
                return Err(refusal(&format!(
                    "the secret '{name}' of the tenant '{tenant}'"
                )));
            }
        }
    }
    Ok(())
}

/// Each row of `tenant_declarations`, for the `managed_by` of the answers.
///
/// # Errors
///
/// Returns an internal `ApiError` when the read of the rows fails.
pub async fn declaration_rows(state: &AppState) -> Result<Vec<TenantDeclarationRow>, ApiError> {
    DAL::new(state.database.clone())
        .tenant_declarations()
        .list()
        .await
        .map_err(|e| ApiError::internal_logged("failed to read the tenants file declarations", e))
}

/// Who manages the tenant (`pool` `None`) or one of its pools, by `rows`.
pub fn managed_by(rows: &[TenantDeclarationRow], tenant: &str, pool: Option<&str>) -> ManagedBy {
    let declared = rows.iter().any(|r| {
        r.tenant_id == tenant
            && r.pool.as_deref() == pool
            && r.status == DeclarationStatus::Declared
    });
    if declared {
        ManagedBy::File
    } else {
        ManagedBy::Api
    }
}

/// When the file stopped listing the tenant, if it did (RFC 3339).
pub fn undeclared_at(rows: &[TenantDeclarationRow], tenant: &str) -> Option<String> {
    rows.iter()
        .find(|r| {
            r.tenant_id == tenant && r.pool.is_none() && r.status == DeclarationStatus::Undeclared
        })
        .map(|r| r.updated_at.to_rfc3339())
}

async fn is_declared(state: &AppState, tenant: &str, pool: Option<&str>) -> Result<bool, ApiError> {
    let row = DAL::new(state.database.clone())
        .tenant_declarations()
        .get(tenant, pool)
        .await
        .map_err(|e| {
            ApiError::internal_logged("failed to read the tenants file declarations", e)
        })?;
    Ok(row.is_some_and(|r| r.status == DeclarationStatus::Declared))
}

/// Every tenant has `default`; another pool exists when it has a row.
async fn pool_exists(state: &AppState, tenant: &str, pool: &str) -> Result<bool, ApiError> {
    if pool == DEFAULT_AGENT_POOL {
        return Ok(true);
    }
    DAL::new(state.database.clone())
        .agent_pools()
        .get(tenant, pool)
        .await
        .map(|row| row.is_some())
        .map_err(|e| ApiError::internal_logged("failed to read agent pools", e))
}

/// Whether `name` is a workflow secret that the tenants file declares for
/// `tenant` now (CLOACINA-T-1518). A row that the file no longer declares
/// does not count: `POST .../secrets` refuses its name with
/// `workflow_secret_exists`, as for any workflow secret.
async fn is_declared_workflow_secret(
    state: &AppState,
    tenant: &str,
    name: &str,
) -> Result<bool, ApiError> {
    DAL::new(state.database.clone())
        .workflow_secret_refs(tenant)
        .get_many(&[name.to_string()])
        .await
        .map(|refs| refs.iter().any(|r| r.declared))
        .map_err(|e| ApiError::internal_logged("failed to read the workflow secrets", e))
}

fn pool_subject(tenant: &str, pool: &str) -> String {
    format!("the pool '{pool}' of the tenant '{tenant}'")
}

/// ` (PATH)` when this server reads a tenants file, else nothing.
fn file_place() -> String {
    crate::tenants_file::watch::configured()
        .map(|c| format!(" ({})", c.path.display()))
        .unwrap_or_default()
}

/// The `409` for `subject` ("the tenant 'payments'").
fn refusal(subject: &str) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        DECLARED_IN_TENANTS_FILE,
        format!(
            "{subject} is declared in the tenants file; change it in the file{}, or take it \
             out of the file to manage it here",
            file_place()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn row(tenant: &str, pool: Option<&str>, status: DeclarationStatus) -> TenantDeclarationRow {
        TenantDeclarationRow {
            tenant_id: tenant.to_string(),
            pool: pool.map(str::to_string),
            status,
            file_digest: "d".to_string(),
            declared_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn managed_by_reads_only_declared_rows() {
        let rows = vec![
            row("a", None, DeclarationStatus::Declared),
            row("a", Some("etl"), DeclarationStatus::Declared),
            row("a", Some("old"), DeclarationStatus::Undeclared),
            row("b", None, DeclarationStatus::Undeclared),
        ];
        assert_eq!(managed_by(&rows, "a", None), ManagedBy::File);
        assert_eq!(managed_by(&rows, "a", Some("etl")), ManagedBy::File);
        assert_eq!(managed_by(&rows, "a", Some("old")), ManagedBy::Api);
        assert_eq!(managed_by(&rows, "a", Some("default")), ManagedBy::Api);
        assert_eq!(managed_by(&rows, "b", None), ManagedBy::Api);
        assert_eq!(managed_by(&rows, "c", None), ManagedBy::Api);
        assert!(undeclared_at(&rows, "a").is_none());
        assert!(undeclared_at(&rows, "b").is_some());
        assert!(undeclared_at(&rows, "c").is_none());
    }

    #[test]
    fn the_refusal_names_the_subject_and_the_file() {
        let e = refusal(&pool_subject("payments", "etl"));
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(e.code, DECLARED_IN_TENANTS_FILE);
        assert!(
            e.message
                .starts_with("the pool 'etl' of the tenant 'payments' is declared in the tenants file; change it in the file"),
            "{}",
            e.message
        );
        assert!(
            e.message
                .ends_with("take it out of the file to manage it here")
        );
    }
}
