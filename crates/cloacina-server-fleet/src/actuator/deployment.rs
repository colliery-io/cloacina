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

//! The identity of a deployment (CLOACINA-T-1761): the database of the server.
//!
//! The Docker actuator writes it in the label [`LABEL_DEPLOYMENT`] of each
//! container that it starts, and it lists only the containers with its own
//! identity. Thus two servers with two databases can use one Docker daemon. The
//! Kubernetes actuator writes the label on each tenant namespace
//! ([`super::namespaces`]). The
//! replicas of one deployment share the database, so they share the identity.

use cloacina::database::Database;

use super::ActuatorError;

/// The label that names the deployment of a container or a tenant namespace.
pub const LABEL_DEPLOYMENT: &str = "cloacina.deployment";

/// The identity of the deployment of `database`: `<system identifier of the
/// PostgreSQL cluster>-<oid of the database>`. The database gives the two, and
/// each role can read them. A restart does not change them. The
/// restore of a dump to a different place gives a different identity.
///
/// # Errors
///
/// Returns `ActuatorError::Substrate` when the database is not PostgreSQL, or
/// when the read fails.
pub async fn deployment_identity(database: &Database) -> Result<String, ActuatorError> {
    #[cfg(feature = "postgres")]
    return read_identity(database).await.map_err(|e| {
        ActuatorError::Substrate(format!("the identity of the database was not read: {e}"))
    });

    #[cfg(not(feature = "postgres"))]
    {
        let _ = database;
        Err(ActuatorError::Substrate(
            "the fleet actuator needs a PostgreSQL database".to_string(),
        ))
    }
}

#[cfg(feature = "postgres")]
async fn read_identity(database: &Database) -> Result<String, String> {
    use diesel::RunQueryDsl;

    #[derive(diesel::QueryableByName)]
    struct Identity {
        #[diesel(sql_type = diesel::sql_types::Text)]
        identity: String,
    }

    let conn = database
        .get_postgres_connection()
        .await
        .map_err(|e| e.to_string())?;
    conn.interact(|conn| {
        diesel::sql_query(
            "SELECT concat((SELECT system_identifier FROM pg_control_system()), '-', \
             (SELECT oid FROM pg_database WHERE datname = current_database())) AS identity",
        )
        .get_result::<Identity>(conn)
    })
    .await
    .map_err(|e| e.to_string())?
    .map(|row| row.identity)
    .map_err(|e| e.to_string())
}
