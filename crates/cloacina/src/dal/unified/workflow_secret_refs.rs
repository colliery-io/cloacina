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

//! The workflow secrets of a tenant (CLOACINA-T-1518, design CLOACINA-D-0023,
//! section 3.6). **Postgres only.**
//!
//! One row per workflow secret in `workflow_secret_refs`, a table of each
//! tenant schema. A row names a Kubernetes Secret and the packages whose
//! tasks get it. No row holds a value. The tenants file reconciler writes
//! the rows. The fleet executor and the actuator read them.
//!
//! Each call names the tenant schema, and the SQL names the table with that
//! schema. So the admin pool, the pool of the tenant and the pool of
//! `public` read the same rows.

use crate::dal::unified::DAL;
use crate::database::connection::validate_schema_name;
use crate::error::ValidationError;

use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel::sql_types::{Array, Bool, Text, Timestamptz};

/// One workflow secret of a tenant. Names only, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowSecretRef {
    /// The name a task reads with `ctx.secret(name)`.
    pub name: String,
    /// The Kubernetes Secret in the tenant namespace.
    pub k8s_secret: String,
    /// The packages whose tasks get the secret.
    pub packages: Vec<String>,
    /// `false`: the tenants file no longer declares the tenant.
    pub declared: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl WorkflowSecretRef {
    /// Whether the tasks of `package` get this secret.
    pub fn permits_package(&self, package: &str) -> bool {
        self.packages.iter().any(|p| p == package)
    }
}

#[derive(QueryableByName)]
struct Row {
    #[diesel(sql_type = Text)]
    name: String,
    #[diesel(sql_type = Text)]
    k8s_secret: String,
    #[diesel(sql_type = Text)]
    packages: String,
    #[diesel(sql_type = Bool)]
    declared: bool,
    #[diesel(sql_type = Timestamptz)]
    created_at: DateTime<Utc>,
    #[diesel(sql_type = Timestamptz)]
    updated_at: DateTime<Utc>,
}

impl Row {
    fn into_ref(self) -> Result<WorkflowSecretRef, ValidationError> {
        let packages: Vec<String> =
            serde_json::from_str(&self.packages).map_err(|e| ValidationError::DatabaseQuery {
                message: format!(
                    "workflow secret '{}': the package list is not a JSON list: {e}",
                    self.name
                ),
            })?;
        Ok(WorkflowSecretRef {
            name: self.name,
            k8s_secret: self.k8s_secret,
            packages,
            declared: self.declared,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// DAL of the workflow secrets of one tenant schema. Postgres only.
pub struct WorkflowSecretRefsDAL<'a> {
    dal: &'a DAL,
    schema: String,
}

impl<'a> WorkflowSecretRefsDAL<'a> {
    pub fn new(dal: &'a DAL, schema: &str) -> Self {
        Self {
            dal,
            schema: schema.to_string(),
        }
    }

    /// The table, named with its schema. An invalid schema name is an
    /// error: the name goes into the SQL text. The tenant `public` keeps its
    /// tables in the schema `public`, which the tenant name rules reserve, so
    /// this function accepts that one reserved name.
    fn table(&self) -> Result<String, ValidationError> {
        if self.schema == "public" {
            return Ok("\"public\".workflow_secret_refs".to_string());
        }
        let schema =
            validate_schema_name(&self.schema).map_err(|e| ValidationError::DatabaseQuery {
                message: e.to_string(),
            })?;
        Ok(format!("\"{schema}\".workflow_secret_refs"))
    }

    async fn run<T, F>(&self, f: F) -> Result<T, ValidationError>
    where
        T: Send + 'static,
        F: FnOnce(&mut diesel::PgConnection) -> Result<T, diesel::result::Error> + Send + 'static,
    {
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        Ok(conn
            .interact(f)
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??)
    }

    /// True on a SQLite database: it has no tenants and no table.
    fn no_table(&self) -> bool {
        #[cfg(feature = "sqlite")]
        {
            matches!(self.dal.backend(), crate::database::BackendType::Sqlite)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            false
        }
    }

    /// Every workflow secret of the tenant, by name. None on SQLite.
    pub async fn list(&self) -> Result<Vec<WorkflowSecretRef>, ValidationError> {
        if self.no_table() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT name, k8s_secret, packages, declared, created_at, updated_at \
             FROM {} ORDER BY name",
            self.table()?
        );
        let rows: Vec<Row> = self
            .run(move |conn| diesel::sql_query(sql).load(conn))
            .await?;
        rows.into_iter().map(Row::into_ref).collect()
    }

    /// The workflow secrets of the tenant among `names`. None on SQLite.
    pub async fn get_many(
        &self,
        names: &[String],
    ) -> Result<Vec<WorkflowSecretRef>, ValidationError> {
        if names.is_empty() || self.no_table() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT name, k8s_secret, packages, declared, created_at, updated_at \
             FROM {} WHERE name = ANY($1) ORDER BY name",
            self.table()?
        );
        let names = names.to_vec();
        let rows: Vec<Row> = self
            .run(move |conn| {
                diesel::sql_query(sql)
                    .bind::<Array<Text>, _>(names)
                    .load(conn)
            })
            .await?;
        rows.into_iter().map(Row::into_ref).collect()
    }

    /// Write the row of `name`, declared. Returns `false` when the row had
    /// these values already: then the call writes nothing.
    pub async fn upsert(
        &self,
        name: &str,
        k8s_secret: &str,
        packages: &[String],
    ) -> Result<bool, ValidationError> {
        let packages =
            serde_json::to_string(packages).map_err(|e| ValidationError::DatabaseQuery {
                message: e.to_string(),
            })?;
        let sql = format!(
            "INSERT INTO {table} AS r (name, k8s_secret, packages, declared) \
             VALUES ($1, $2, $3, true) \
             ON CONFLICT (name) DO UPDATE SET k8s_secret = EXCLUDED.k8s_secret, \
             packages = EXCLUDED.packages, declared = true, updated_at = now() \
             WHERE r.k8s_secret IS DISTINCT FROM EXCLUDED.k8s_secret \
             OR r.packages IS DISTINCT FROM EXCLUDED.packages OR NOT r.declared",
            table = self.table()?
        );
        let (name, k8s_secret) = (name.to_string(), k8s_secret.to_string());
        let changed = self
            .run(move |conn| {
                diesel::sql_query(sql)
                    .bind::<Text, _>(name)
                    .bind::<Text, _>(k8s_secret)
                    .bind::<Text, _>(packages)
                    .execute(conn)
            })
            .await?;
        Ok(changed > 0)
    }

    /// Delete the row of `name`. Returns `false` when there was none.
    pub async fn delete(&self, name: &str) -> Result<bool, ValidationError> {
        let sql = format!("DELETE FROM {} WHERE name = $1", self.table()?);
        let name = name.to_string();
        let deleted = self
            .run(move |conn| diesel::sql_query(sql).bind::<Text, _>(name).execute(conn))
            .await?;
        Ok(deleted > 0)
    }

    /// Mark every row of the tenant not declared: the tenants file no
    /// longer lists the tenant. The rows stay. Returns how many changed.
    pub async fn undeclare_all(&self) -> Result<usize, ValidationError> {
        let sql = format!(
            "UPDATE {} SET declared = false, updated_at = now() WHERE declared",
            self.table()?
        );
        self.run(move |conn| diesel::sql_query(sql).execute(conn))
            .await
    }
}

#[cfg(test)]
mod table_name_tests {
    use super::*;

    fn table_of(schema: &str) -> Result<String, ValidationError> {
        let db = crate::database::Database::new(":memory:", "", 1);
        let dal = DAL::new(db);
        WorkflowSecretRefsDAL::new(&dal, schema).table()
    }

    /// The tenant `public` keeps its tables in the schema `public`, and the
    /// reconcile of its agent pool reads them. The Helm e2e of the 0.14.0 PR
    /// found the fault: each tick failed with a reserved-schema-name error.
    #[test]
    fn the_public_tenant_has_a_table() {
        assert_eq!(
            table_of("public").unwrap(),
            "\"public\".workflow_secret_refs"
        );
    }

    #[test]
    fn a_tenant_schema_has_a_table() {
        assert_eq!(table_of("acme").unwrap(), "\"acme\".workflow_secret_refs");
    }

    #[test]
    fn a_system_schema_or_a_bad_name_is_refused() {
        for name in ["pg_catalog", "information_schema", "pg_temp", "a;drop", ""] {
            assert!(table_of(name).is_err(), "{name} must be refused");
        }
    }
}
