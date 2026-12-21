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
use cloacina_provider_sql_common::settings::{self, Driver};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};

pub use cloacina_provider_sql_common::settings::{DEFAULT_POOL_SIZE, SslMode};

/// The Postgres database of the settings: `POSTGRES_<CONNECTION>_*`, port 5432.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Postgres;

impl Driver for Postgres {
    const ENV: &'static str = "POSTGRES";
    const DEFAULT_PORT: u16 = 5432;
}

/// The settings of one named connection.
pub type Settings = settings::Settings<Postgres>;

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
pub use cloacina_provider_sql_common::test_support::test_env;

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_provider_sql_common::settings::prefix;

    #[test]
    fn a_connection_name_with_other_characters_is_refused() {
        assert!(prefix::<Postgres>("ware-house").is_err());
        assert!(prefix::<Postgres>("").is_err());
        assert_eq!(
            prefix::<Postgres>("ware_house1").unwrap(),
            "POSTGRES_WARE_HOUSE1_"
        );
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

    #[test]
    fn each_required_variable_is_named() {
        test_env::set("POSTGRES_T1452_REQ_HOST", "h");
        let err = Settings::from_env("t1452_req").unwrap_err().to_string();
        assert!(err.contains("POSTGRES_T1452_REQ_USER"), "{err}");
        assert!(err.contains("connection `t1452_req`"), "{err}");
        test_env::set("POSTGRES_T1452_REQ_USER", "u");
        let err = Settings::from_env("t1452_req").unwrap_err().to_string();
        assert!(err.contains("POSTGRES_T1452_REQ_PASSWORD"), "{err}");
    }

    #[test]
    fn a_bad_connection_name_is_refused_before_a_variable_is_read() {
        let err = Settings::from_env("ware-house").unwrap_err().to_string();
        assert!(err.contains("use only letters, digits and `_`"), "{err}");
    }

    #[test]
    fn set_variables_replace_the_defaults() {
        test_env::set("POSTGRES_T1452_SET_HOST", "db.example");
        test_env::set("POSTGRES_T1452_SET_USER", "robin");
        test_env::set("POSTGRES_T1452_SET_PASSWORD", "pw");
        test_env::set("POSTGRES_T1452_SET_PORT", "6000");
        test_env::set("POSTGRES_T1452_SET_DATABASE", "sales");
        test_env::set("POSTGRES_T1452_SET_SSLMODE", "disable");
        test_env::set("POSTGRES_T1452_SET_SSLROOTCERT", "/certs/ca.pem");
        test_env::set("POSTGRES_T1452_SET_POOL_SIZE", "9");
        let s = Settings::from_env("t1452_set").unwrap();
        assert_eq!(s.host, "db.example");
        assert_eq!(s.user, "robin");
        assert_eq!(s.password, "pw");
        assert_eq!(s.port, 6000);
        assert_eq!(s.database, "sales");
        assert_eq!(s.sslmode, SslMode::Disable);
        assert_eq!(s.sslrootcert.as_deref(), Some("/certs/ca.pem"));
        assert_eq!(s.pool_size, 9);
    }

    #[test]
    fn a_bad_port_or_pool_size_is_named() {
        for (conn, key, value, text) in [
            (
                "t1452_port",
                "PORT",
                "70000",
                "`70000` is not a port number",
            ),
            (
                "t1452_pool0",
                "POOL_SIZE",
                "0",
                "`0` is not a number above 0",
            ),
            (
                "t1452_poolx",
                "POOL_SIZE",
                "x",
                "`x` is not a number above 0",
            ),
        ] {
            let p = prefix::<Postgres>(conn).unwrap();
            test_env::set(&format!("{p}HOST"), "h");
            test_env::set(&format!("{p}USER"), "u");
            test_env::set(&format!("{p}PASSWORD"), "p");
            test_env::set(&format!("{p}{key}"), value);
            let err = Settings::from_env(conn).unwrap_err().to_string();
            assert!(err.contains(&format!("{p}{key}: {text}")), "{err}");
        }
    }

    #[test]
    fn sslmode_require_is_read() {
        test_env::set("POSTGRES_T1452_TLS_HOST", "h");
        test_env::set("POSTGRES_T1452_TLS_USER", "u");
        test_env::set("POSTGRES_T1452_TLS_PASSWORD", "p");
        test_env::set("POSTGRES_T1452_TLS_SSLMODE", "require");
        let s = Settings::from_env("t1452_tls").unwrap();
        assert_eq!(s.sslmode, SslMode::Require);
        assert_eq!(s.sslrootcert, None);
    }
}
