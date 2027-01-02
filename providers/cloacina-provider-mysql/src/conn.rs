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
//!
//! The worker of a pool lives on the runtime that made the pool. The host can
//! stop that runtime, and the next call starts a new one. So each runtime has
//! its own pools (CLOACINA-T-1407).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use cloacina_constructor_contract::ConstructorError;
use cloacina_provider_sql_common::settings::{self, Driver};
use mysql_async::{OptsBuilder, Pool, PoolConstraints, PoolOpts, SslOpts};

pub use cloacina_provider_sql_common::settings::{DEFAULT_POOL_SIZE, SslMode};

/// The MySQL database of the settings: `MYSQL_<CONNECTION>_*`, port 3306.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MySql;

impl Driver for MySql {
    const ENV: &'static str = "MYSQL";
    const DEFAULT_PORT: u16 = 3306;
}

/// The settings of one named connection.
pub type Settings = settings::Settings<MySql>;

/// The runtime of a pool, and its settings.
type Key = (tokio::runtime::Id, Settings);

/// The pool of each set of settings, for each runtime of this process.
fn pools() -> &'static Mutex<HashMap<Key, Pool>> {
    static POOLS: OnceLock<Mutex<HashMap<Key, Pool>>> = OnceLock::new();
    POOLS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Gives the pool of `connection`, and makes it on first use.
pub fn pool(connection: &str) -> Result<Pool, ConstructorError> {
    let settings = Settings::from_env(connection)?;
    let key = (tokio::runtime::Handle::current().id(), settings);
    let mut map = pools().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = map.get(&key) {
        return Ok(p.clone());
    }
    let p = make_pool(connection, &key.1)?;
    map.insert(key, p.clone());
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
pub use cloacina_provider_sql_common::test_support::test_env;

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_provider_sql_common::settings::prefix;

    #[test]
    fn a_connection_name_with_other_characters_is_refused() {
        assert!(prefix::<MySql>("ware-house").is_err());
        assert!(prefix::<MySql>("").is_err());
        assert_eq!(
            prefix::<MySql>("ware_house1").unwrap(),
            "MYSQL_WARE_HOUSE1_"
        );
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
            let p = prefix::<MySql>(conn).unwrap();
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
