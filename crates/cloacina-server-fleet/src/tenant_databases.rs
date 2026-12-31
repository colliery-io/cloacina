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

//! The database connections of each tenant.

use cloacina::database::Database;

/// The number of connections in the pool of one tenant on one replica
/// (CLOACINA-T-1080: the server role does not change it).
pub const TENANT_POOL_SIZE: u32 = 2;

/// A cache of the database connections of each tenant, for schema isolation.
///
/// Each tenant gets a small connection pool on its PostgreSQL schema. The cache
/// opens the pool at the first request for the tenant. The first open migrates
/// the tenant schema (CLOACINA-T-1093).
pub struct TenantDatabaseCache {
    databases: tokio::sync::RwLock<std::collections::HashMap<String, Database>>,
    database_url: String,
    /// The own pool of `public` (CLOACINA-T-1080). `None`: `public` resolves to
    /// the admin pool that the caller gives to [`Self::resolve`].
    public: Option<Database>,
}

impl TenantDatabaseCache {
    /// Makes an empty cache. `database_url` is the URL that the tenant pools
    /// connect to.
    pub fn new(database_url: String) -> Self {
        Self {
            databases: tokio::sync::RwLock::new(std::collections::HashMap::new()),
            database_url,
            public: None,
        }
    }

    /// Gives this cache with the own pool of `public` (CLOACINA-T-1080). This is
    /// the pool of the server on `public`, with its server role.
    pub fn with_public(mut self, public: Database) -> Self {
        self.public = Some(public);
        self
    }

    /// Gets or makes the `Database` on the schema of the tenant.
    ///
    /// For "public": the own pool of `public`, or the admin database when this
    /// cache has no such pool.
    ///
    /// # Errors
    ///
    /// Returns an error when the migration of the tenant schema fails, or the
    /// open of the tenant pool fails.
    pub async fn resolve(
        &self,
        tenant_id: &str,
        admin_db: &Database,
    ) -> Result<Database, cloacina::database::connection::DatabaseError> {
        if tenant_id == "public" {
            return Ok(self.public.clone().unwrap_or_else(|| admin_db.clone()));
        }

        // Fast path: check read lock
        {
            let cache = self.databases.read().await;
            if let Some(db) = cache.get(tenant_id) {
                return Ok(db.clone());
            }
        }

        // CLOACINA-T-1093: the first open of a tenant on this replica brings
        // its schema to this binary's migrations, before a runner or a route
        // uses it. A failure caches nothing, so the next call tries again.
        crate::startup_migrations::migrate_tenant_on_first_open(admin_db, tenant_id)
            .await
            .map_err(cloacina::database::connection::DatabaseError::Migration)?;

        // Slow path: create and cache. CLOACINA-T-1080: each connection is
        // the admin user and takes the tenant's server role with `SET ROLE`
        // at each checkout, so Postgres refuses a query outside the tenant's
        // tables. The role is made with the tenant and at each migration run
        // of its schema (the first open above included).
        let db = cloacina::database::open_tenant_database(
            &self.database_url,
            tenant_id,
            TENANT_POOL_SIZE,
        )
        .await?;

        let mut cache = self.databases.write().await;
        // Double-check after acquiring write lock
        if let Some(existing) = cache.get(tenant_id) {
            return Ok(existing.clone());
        }
        cache.insert(tenant_id.to_string(), db.clone());
        Ok(db)
    }

    /// CLOACINA-T-0581: removes the cached `Database` of a tenant. The tenant
    /// teardown calls it. After the teardown drops the schema, the cached pool is
    /// stale, and nothing must use it again. Returns `true` if the cache had an
    /// entry.
    pub async fn evict(&self, tenant_id: &str) -> bool {
        let mut cache = self.databases.write().await;
        cache.remove(tenant_id).is_some()
    }
}
