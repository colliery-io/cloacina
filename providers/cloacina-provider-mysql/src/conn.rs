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
//! environment variables of the agent, `MYSQL_WAREHOUSE_HOST` and so on
//! (COLLIERY-I-0696, decisions 12 to 20). The pools live for the process: the
//! author struct of a member is made again for each call, so it cannot hold one.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use cloacina_constructor_contract::ConstructorError;
use mysql_async::{OptsBuilder, Pool, PoolConstraints, PoolOpts, SslOpts};

/// The pool size when `MYSQL_<C>_POOL_SIZE` is not set.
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

/// The prefix of the variables of a connection: `MYSQL_<NAME>_`.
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
    Ok(format!("MYSQL_{}_", connection.to_ascii_uppercase()))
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
            None => 3306,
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
    let constraints = PoolConstraints::new(0, s.pool_size).ok_or_else(|| {
        ConstructorError::msg(format!("connection `{connection}`: bad pool size"))
    })?;
    let ssl = match s.sslmode {
        SslMode::Disable => None,
        SslMode::Require => {
            let mut ssl = SslOpts::default();
            if let Some(path) = &s.sslrootcert {
                if !std::path::Path::new(path).is_file() {
                    return Err(ConstructorError::msg(format!(
                        "connection `{connection}`: {path} is not a file"
                    )));
                }
                ssl = ssl.with_root_certs(vec![std::path::PathBuf::from(path).into()]);
            }
            Some(ssl)
        }
    };
    let opts = OptsBuilder::default()
        .ip_or_hostname(s.host.clone())
        .tcp_port(s.port)
        .user(Some(s.user.clone()))
        .pass(Some(s.password.clone()))
        .db_name(Some(s.database.clone()))
        .ssl_opts(ssl)
        // TIMESTAMP values cross the connection in UTC.
        .setup(vec!["SET time_zone = '+00:00'".to_string()])
        .pool_opts(PoolOpts::default().with_constraints(constraints));
    Ok(Pool::new(opts))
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
        assert_eq!(prefix("ware_house1").unwrap(), "MYSQL_WARE_HOUSE1_");
    }

    #[test]
    fn a_missing_variable_is_named() {
        let err = Settings::from_env("t1332_missing").unwrap_err().to_string();
        assert!(err.contains("MYSQL_T1332_MISSING_HOST"), "{err}");
    }

    #[test]
    fn optional_variables_have_defaults() {
        test_env::set("MYSQL_T1332_DEFAULTS_HOST", "db.example");
        test_env::set("MYSQL_T1332_DEFAULTS_USER", "robin");
        test_env::set("MYSQL_T1332_DEFAULTS_PASSWORD", "pw");
        let s = Settings::from_env("t1332_defaults").unwrap();
        assert_eq!(s.port, 3306);
        assert_eq!(s.database, "robin");
        assert_eq!(s.sslmode, SslMode::Require);
        assert_eq!(s.pool_size, DEFAULT_POOL_SIZE);
        assert!(!format!("{s:?}").contains("pw"));
    }

    #[test]
    fn a_bad_optional_value_is_named() {
        test_env::set("MYSQL_T1332_BAD_HOST", "h");
        test_env::set("MYSQL_T1332_BAD_USER", "u");
        test_env::set("MYSQL_T1332_BAD_PASSWORD", "p");
        test_env::set("MYSQL_T1332_BAD_SSLMODE", "prefer");
        let err = Settings::from_env("t1332_bad").unwrap_err().to_string();
        assert!(err.contains("MYSQL_T1332_BAD_SSLMODE"), "{err}");
    }

    #[test]
    fn each_required_variable_is_named() {
        test_env::set("MYSQL_T1452_REQ_HOST", "h");
        let err = Settings::from_env("t1452_req").unwrap_err().to_string();
        assert!(err.contains("MYSQL_T1452_REQ_USER"), "{err}");
        assert!(err.contains("connection `t1452_req`"), "{err}");
        test_env::set("MYSQL_T1452_REQ_USER", "u");
        let err = Settings::from_env("t1452_req").unwrap_err().to_string();
        assert!(err.contains("MYSQL_T1452_REQ_PASSWORD"), "{err}");
    }

    #[test]
    fn a_bad_connection_name_is_refused_before_a_variable_is_read() {
        let err = Settings::from_env("ware-house").unwrap_err().to_string();
        assert!(err.contains("use only letters, digits and `_`"), "{err}");
    }

    #[test]
    fn set_variables_replace_the_defaults() {
        test_env::set("MYSQL_T1452_SET_HOST", "db.example");
        test_env::set("MYSQL_T1452_SET_USER", "robin");
        test_env::set("MYSQL_T1452_SET_PASSWORD", "pw");
        test_env::set("MYSQL_T1452_SET_PORT", "6000");
        test_env::set("MYSQL_T1452_SET_DATABASE", "sales");
        test_env::set("MYSQL_T1452_SET_SSLMODE", "disable");
        test_env::set("MYSQL_T1452_SET_SSLROOTCERT", "/certs/ca.pem");
        test_env::set("MYSQL_T1452_SET_POOL_SIZE", "9");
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
            let p = prefix(conn).unwrap();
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
        test_env::set("MYSQL_T1452_TLS_HOST", "h");
        test_env::set("MYSQL_T1452_TLS_USER", "u");
        test_env::set("MYSQL_T1452_TLS_PASSWORD", "p");
        test_env::set("MYSQL_T1452_TLS_SSLMODE", "require");
        let s = Settings::from_env("t1452_tls").unwrap();
        assert_eq!(s.sslmode, SslMode::Require);
        assert_eq!(s.sslrootcert, None);
    }
}
