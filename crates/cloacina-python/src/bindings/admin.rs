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

//! The Python bindings for database administration.
//!
//! With this module, Python code can do the admin operations of a PostgreSQL
//! deployment with more than one tenant.

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

use cloacina::{AdminError, Database, DatabaseAdmin, TenantConfig, TenantCredentials};

/// The Python wrapper of `TenantConfig`.
#[pyclass(name = "TenantConfig")]
pub struct PyTenantConfig {
    /// The wrapped Rust `TenantConfig`.
    pub inner: TenantConfig,
}

#[pymethods]
impl PyTenantConfig {
    /// With `password=None` (the default), `create_tenant` makes a password.
    #[new]
    #[pyo3(signature = (schema_name, username, password = None))]
    pub fn new(schema_name: String, username: String, password: Option<String>) -> Self {
        Self {
            inner: TenantConfig {
                schema_name,
                username,
                password: password.unwrap_or_default(),
            },
        }
    }

    /// The name of the database schema of the tenant.
    #[getter]
    pub fn schema_name(&self) -> String {
        self.inner.schema_name.clone()
    }

    /// The database user name of the tenant.
    #[getter]
    pub fn username(&self) -> String {
        self.inner.username.clone()
    }

    /// The password of the tenant user. An empty string means that `create_tenant` makes a
    /// password.
    #[getter]
    pub fn password(&self) -> String {
        self.inner.password.clone()
    }

    /// Gives the string form of the configuration. The password shows as `***`.
    pub fn __repr__(&self) -> String {
        format!(
            "TenantConfig(schema_name='{}', username='{}', password='***')",
            self.inner.schema_name, self.inner.username
        )
    }
}

/// The Python wrapper of `TenantCredentials`.
#[pyclass(name = "TenantCredentials")]
pub struct PyTenantCredentials {
    /// The wrapped Rust `TenantCredentials`.
    pub inner: TenantCredentials,
}

#[pymethods]
impl PyTenantCredentials {
    /// The database user name of the tenant.
    #[getter]
    pub fn username(&self) -> String {
        self.inner.username.clone()
    }

    /// The password of the tenant user.
    #[getter]
    pub fn password(&self) -> String {
        self.inner.password.clone()
    }

    /// The name of the database schema of the tenant.
    #[getter]
    pub fn schema_name(&self) -> String {
        self.inner.schema_name.clone()
    }

    /// The connection string that the tenant uses to connect to the database.
    #[getter]
    pub fn connection_string(&self) -> String {
        self.inner.connection_string.clone()
    }

    /// Gives the string form of the credentials. The password and the connection string show as
    /// `***`.
    pub fn __repr__(&self) -> String {
        format!(
            "TenantCredentials(username='{}', schema_name='{}', password='***', connection_string='***')",
            self.inner.username, self.inner.schema_name
        )
    }
}

/// Gives True when the URL is a PostgreSQL connection string.
fn is_postgres_url(url: &str) -> bool {
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

/// The Python wrapper of `DatabaseAdmin`.
///
/// This class works only with PostgreSQL databases. SQLite has no database
/// schemas and no user management.
#[pyclass(name = "DatabaseAdmin")]
pub struct PyDatabaseAdmin {
    /// The wrapped Rust `DatabaseAdmin`.
    pub inner: DatabaseAdmin,
    /// The same pool as `inner`, to close it on drop.
    database: Database,
}

/// The pool closes a connection in a blocking task, and that needs a tokio
/// runtime. Python drops the object on a thread with no runtime, so the
/// function gives it one (CLOACINA-T-1715).
impl Drop for PyDatabaseAdmin {
    fn drop(&mut self) {
        if tokio::runtime::Handle::try_current().is_ok() {
            self.database.close();
            return;
        }
        match tokio::runtime::Builder::new_current_thread().build() {
            Ok(runtime) => {
                let _guard = runtime.enter();
                self.database.close();
            }
            Err(e) => tracing::warn!("DatabaseAdmin: no runtime to close the pool: {e}"),
        }
    }
}

#[pymethods]
impl PyDatabaseAdmin {
    /// Creates a `DatabaseAdmin` from a PostgreSQL URL.
    ///
    /// The URL must name the database in its path. The pool has 10 connections.
    ///
    /// # Errors
    ///
    /// Returns a `RuntimeError` when the URL does not start with `postgres://` or `postgresql://`.
    /// Returns a `RuntimeError` when the URL does not parse, or when its path has no database name.
    /// Returns a `RuntimeError` when `Database::try_new_with_schema` fails.
    #[new]
    pub fn new(database_url: String) -> PyResult<Self> {
        // Runtime check for PostgreSQL
        if !is_postgres_url(&database_url) {
            return Err(PyRuntimeError::new_err(
                "DatabaseAdmin requires a PostgreSQL connection. \
                 SQLite does not support database schemas or user management. \
                 Use a PostgreSQL URL like 'postgres://user:pass@host/db'",
            ));
        }

        // Parse the database URL to extract components
        let url = url::Url::parse(&database_url)
            .map_err(|e| PyRuntimeError::new_err(format!("Invalid database URL: {}", e)))?;

        let database_name = url.path().trim_start_matches('/');
        if database_name.is_empty() {
            return Err(PyRuntimeError::new_err(
                "Database name is required in URL path",
            ));
        }

        // Build connection string with all components
        let username = url.username();
        let password = url.password().unwrap_or("");
        let host = url.host_str().unwrap_or("localhost");
        let port = url.port().unwrap_or(5432);

        let connection_string = if password.is_empty() {
            format!("{}://{}@{}:{}", url.scheme(), username, host, port)
        } else {
            format!(
                "{}://{}:{}@{}:{}",
                url.scheme(),
                username,
                password,
                host,
                port
            )
        };

        // CLOACINA-T-1206: an error, not a panic.
        let database = Database::try_new_with_schema(&connection_string, database_name, 10, None)
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        Ok(Self {
            inner: DatabaseAdmin::new(database.clone()),
            database,
        })
    }

    /// Creates a tenant from `config`, and gives its credentials.
    ///
    /// # Errors
    ///
    /// Returns a `RuntimeError` when `DatabaseAdmin::create_tenant` fails.
    pub fn create_tenant(
        &self,
        py: Python<'_>,
        config: &PyTenantConfig,
    ) -> PyResult<PyTenantCredentials> {
        let tenant_config = TenantConfig {
            schema_name: config.inner.schema_name.clone(),
            username: config.inner.username.clone(),
            password: config.inner.password.clone(),
        };

        // COLLIERY-I-0135: drive the async admin call through the one GIL-safe
        // bridge (releases the GIL before blocking) — previously this held the
        // GIL across the await on a fresh runtime.
        let credentials =
            crate::gil::py_block_on(py, async { self.inner.create_tenant(tenant_config).await })
                .map_err(|e: AdminError| {
                    PyRuntimeError::new_err(format!("Failed to create tenant: {}", e))
                })?;

        Ok(PyTenantCredentials { inner: credentials })
    }

    /// Removes the tenant that has the schema `schema_name` and the user `username`.
    ///
    /// # Errors
    ///
    /// Returns a `RuntimeError` when `DatabaseAdmin::remove_tenant` fails.
    pub fn remove_tenant(
        &self,
        py: Python<'_>,
        schema_name: String,
        username: String,
    ) -> PyResult<()> {
        // COLLIERY-I-0135: GIL-safe bridge (see create_tenant).
        crate::gil::py_block_on(py, async {
            self.inner.remove_tenant(&schema_name, &username).await
        })
        .map_err(|e: AdminError| {
            PyRuntimeError::new_err(format!("Failed to remove tenant: {}", e))
        })?;

        Ok(())
    }

    /// Gives the string form of the admin object: `DatabaseAdmin()`.
    pub fn __repr__(&self) -> String {
        "DatabaseAdmin()".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tenant_config_new() {
        let config = PyTenantConfig::new(
            "test_schema".to_string(),
            "test_user".to_string(),
            Some("test_pass".to_string()),
        );
        assert_eq!(config.schema_name(), "test_schema");
        assert_eq!(config.username(), "test_user");
        assert_eq!(config.password(), "test_pass");
    }

    #[test]
    fn test_tenant_config_default_password() {
        let config = PyTenantConfig::new("schema".to_string(), "user".to_string(), None);
        assert_eq!(config.password(), "");
    }

    /// CLOACINA-T-1219: Python can build a `TenantConfig` without a password.
    #[test]
    fn test_tenant_config_password_defaults_from_python() {
        Python::initialize();
        Python::attach(|py| {
            let class = py.get_type::<PyTenantConfig>();
            let config = class.call1(("schema", "user")).unwrap();
            let password: String = config.getattr("password").unwrap().extract().unwrap();
            assert_eq!(password, "");
        });
    }

    #[test]
    fn test_tenant_config_repr() {
        let config = PyTenantConfig::new(
            "my_schema".to_string(),
            "my_user".to_string(),
            Some("secret".to_string()),
        );
        let repr = config.__repr__();
        assert!(repr.contains("my_schema"));
        assert!(repr.contains("my_user"));
        assert!(repr.contains("***")); // password masked
        assert!(!repr.contains("secret")); // actual password not shown
    }

    #[test]
    fn test_is_postgres_url() {
        assert!(is_postgres_url("postgres://user:pass@localhost/db"));
        assert!(is_postgres_url("postgresql://user:pass@localhost/db"));
        assert!(!is_postgres_url("sqlite:///tmp/test.db"));
        assert!(!is_postgres_url("mysql://localhost/db"));
    }

    #[test]
    fn test_database_admin_rejects_sqlite() {
        let result = PyDatabaseAdmin::new("sqlite:///tmp/test.db".to_string());
        assert!(result.is_err());
    }

    #[test]
    fn test_database_admin_rejects_invalid_url() {
        let result = PyDatabaseAdmin::new("not a url".to_string());
        assert!(result.is_err());
    }

    #[test]
    fn test_database_admin_rejects_missing_db_name() {
        let result = PyDatabaseAdmin::new("postgres://user:pass@localhost/".to_string());
        assert!(result.is_err());
    }
}
