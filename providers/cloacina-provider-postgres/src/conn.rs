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

//! Connection settings from the environment, and one pool per set of settings.
//!
//! A member names a connection, for example `warehouse`. Its settings are
//! environment variables of the agent, `POSTGRES_WAREHOUSE_HOST` and so on
//! (COLLIERY-I-0696, decisions 12 to 20). The pools live for the process: the
//! author struct of a member is made again for each call, so it cannot hold one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use cloacina_constructor_contract::ConstructorError;
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};

/// The pool size when `POSTGRES_<C>_POOL_SIZE` is not set.
pub const DEFAULT_POOL_SIZE: usize = 4;

/// TLS to the server.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SslMode {
    /// No TLS.
    Disable,
    /// TLS, with the server certificate checked against the trusted roots.
    Require,
}

/// The settings of one named connection.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
    pub sslmode: SslMode,
    pub sslrootcert: Option<String>,
    pub pool_size: usize,
}

// No `Debug` derive: the password must not reach a log line.
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("user", &self.user)
            .field("sslmode", &self.sslmode)
            .field("sslrootcert", &self.sslrootcert)
            .field("pool_size", &self.pool_size)
            .finish_non_exhaustive()
    }
}

/// Reads an environment variable. Tests put their values in a map first, so
/// that they do not change the process environment.
fn env_var(name: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(v) = test_env::get(name) {
        return Some(v);
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The prefix of the variables of a connection: `POSTGRES_<NAME>_`.
pub fn prefix(connection: &str) -> Result<String, ConstructorError> {
    if connection.is_empty()
        || !connection
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(ConstructorError::msg(format!(
            "connection `{connection}`: use only letters, digits and `_`"
        )));
    }
    Ok(format!("POSTGRES_{}_", connection.to_ascii_uppercase()))
}

impl Settings {
    /// Reads the settings of `connection` from the environment.
    pub fn from_env(connection: &str) -> Result<Self, ConstructorError> {
        let p = prefix(connection)?;
        let required = |key: &str| {
            let name = format!("{p}{key}");
            env_var(&name).ok_or_else(|| {
                ConstructorError::msg(format!(
                    "connection `{connection}`: the environment variable {name} is not set"
                ))
            })
        };
        let host = required("HOST")?;
        let user = required("USER")?;
        let password = required("PASSWORD")?;

        let port = match env_var(&format!("{p}PORT")) {
            None => 5432,
            Some(v) => v.parse::<u16>().map_err(|_| {
                ConstructorError::msg(format!("{p}PORT: `{v}` is not a port number"))
            })?,
        };
        let database = env_var(&format!("{p}DATABASE")).unwrap_or_else(|| user.clone());
        let sslmode = match env_var(&format!("{p}SSLMODE")).as_deref() {
            None | Some("require") => SslMode::Require,
            Some("disable") => SslMode::Disable,
            Some(other) => {
                return Err(ConstructorError::msg(format!(
                    "{p}SSLMODE: `{other}` is not `require` or `disable`"
                )));
            }
        };
        let sslrootcert = env_var(&format!("{p}SSLROOTCERT"));
        let pool_size = match env_var(&format!("{p}POOL_SIZE")) {
            None => DEFAULT_POOL_SIZE,
            Some(v) => match v.parse::<usize>() {
                Ok(n) if n > 0 => n,
                _ => {
                    return Err(ConstructorError::msg(format!(
                        "{p}POOL_SIZE: `{v}` is not a number above 0"
                    )));
                }
            },
        };
        Ok(Settings {
            host,
            port,
            database,
            user,
            password,
            sslmode,
            sslrootcert,
            pool_size,
        })
    }
}

/// The pool of each set of settings in this process.
fn pools() -> &'static Mutex<HashMap<Settings, Pool>> {
    static POOLS: OnceLock<Mutex<HashMap<Settings, Pool>>> = OnceLock::new();
    POOLS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Gives the pool of `connection`, and makes it on first use.
pub fn pool(connection: &str) -> Result<Pool, ConstructorError> {
    let settings = Settings::from_env(connection)?;
    let mut map = pools().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = map.get(&settings) {
        return Ok(p.clone());
    }
    let p = make_pool(connection, &settings)?;
    map.insert(settings, p.clone());
    Ok(p)
}

fn make_pool(connection: &str, s: &Settings) -> Result<Pool, ConstructorError> {
    let mut pg = tokio_postgres::Config::new();
    pg.host(&s.host)
        .port(s.port)
        .dbname(&s.database)
        .user(&s.user)
        .password(&s.password)
        .application_name("cloacina-provider-postgres");
    let mgr_config = ManagerConfig {
        recycling_method: RecyclingMethod::Verified,
    };
    let manager = match s.sslmode {
        SslMode::Disable => {
            pg.ssl_mode(tokio_postgres::config::SslMode::Disable);
            Manager::from_config(pg, tokio_postgres::NoTls, mgr_config)
        }
        SslMode::Require => {
            pg.ssl_mode(tokio_postgres::config::SslMode::Require);
            let tls = tls_connector(connection, s)?;
            Manager::from_config(pg, tls, mgr_config)
        }
    };
    Pool::builder(manager)
        .max_size(s.pool_size)
        .build()
        .map_err(|e| {
            ConstructorError::msg(format!("connection `{connection}`: make the pool: {e}"))
        })
}

fn tls_connector(
    connection: &str,
    s: &Settings,
) -> Result<tokio_postgres_rustls::MakeRustlsConnect, ConstructorError> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        // A system certificate that rustls cannot read is skipped.
        let _ = roots.add(cert);
    }
    if let Some(path) = &s.sslrootcert {
        let pem = std::fs::read(path).map_err(|e| {
            ConstructorError::msg(format!("connection `{connection}`: read {path}: {e}"))
        })?;
        let mut added = 0;
        for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
            let cert = cert.map_err(|e| {
                ConstructorError::msg(format!("connection `{connection}`: read {path}: {e}"))
            })?;
            roots.add(cert).map_err(|e| {
                ConstructorError::msg(format!("connection `{connection}`: {path}: {e}"))
            })?;
            added += 1;
        }
        if added == 0 {
            return Err(ConstructorError::msg(format!(
                "connection `{connection}`: {path} holds no PEM certificate"
            )));
        }
    }
    // The ring provider is passed by hand: a process default may not be set,
    // and setting one would change the host process (CLOACINA-T-1030).
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ConstructorError::msg(format!("connection `{connection}`: TLS: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_postgres_rustls::MakeRustlsConnect::new(config))
}

#[cfg(test)]
pub mod test_env {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    fn map() -> &'static Mutex<HashMap<String, String>> {
        static MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
        MAP.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub fn get(name: &str) -> Option<String> {
        map().lock().unwrap().get(name).cloned()
    }

    pub fn set(name: &str, value: &str) {
        map()
            .lock()
            .unwrap()
            .insert(name.to_string(), value.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_name_with_other_characters_is_refused() {
        assert!(prefix("ware-house").is_err());
        assert!(prefix("").is_err());
        assert_eq!(prefix("ware_house1").unwrap(), "POSTGRES_WARE_HOUSE1_");
    }

    #[test]
    fn a_missing_variable_is_named() {
        let err = Settings::from_env("t1328_missing").unwrap_err().to_string();
        assert!(err.contains("POSTGRES_T1328_MISSING_HOST"), "{err}");
    }

    #[test]
    fn optional_variables_have_defaults() {
        test_env::set("POSTGRES_T1328_DEFAULTS_HOST", "db.example");
        test_env::set("POSTGRES_T1328_DEFAULTS_USER", "robin");
        test_env::set("POSTGRES_T1328_DEFAULTS_PASSWORD", "pw");
        let s = Settings::from_env("t1328_defaults").unwrap();
        assert_eq!(s.port, 5432);
        assert_eq!(s.database, "robin");
        assert_eq!(s.sslmode, SslMode::Require);
        assert_eq!(s.pool_size, DEFAULT_POOL_SIZE);
        assert!(!format!("{s:?}").contains("pw"));
    }

    #[test]
    fn a_bad_optional_value_is_named() {
        test_env::set("POSTGRES_T1328_BAD_HOST", "h");
        test_env::set("POSTGRES_T1328_BAD_USER", "u");
        test_env::set("POSTGRES_T1328_BAD_PASSWORD", "p");
        test_env::set("POSTGRES_T1328_BAD_SSLMODE", "prefer");
        let err = Settings::from_env("t1328_bad").unwrap_err().to_string();
        assert!(err.contains("POSTGRES_T1328_BAD_SSLMODE"), "{err}");
    }
}
