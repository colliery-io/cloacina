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

//! The settings of a named connection, from the environment.
//!
//! A member names a connection, for example `warehouse`. Its settings are
//! environment variables of the agent: for MySQL, `MYSQL_WAREHOUSE_HOST` and
//! so on (COLLIERY-I-0696, decisions 12 to 20). A [`Driver`] gives the word
//! at the start of the names and the default port.

use std::marker::PhantomData;

/// The pool size when `<WORD>_<C>_POOL_SIZE` is not set.
pub const DEFAULT_POOL_SIZE: usize = 4;

/// The database of a provider: the word of its variables and its port.
pub trait Driver {
    /// The first word of the variable names, for example `MYSQL`.
    const ENV: &'static str;
    /// The port when `<WORD>_<C>_PORT` is not set.
    const DEFAULT_PORT: u16;
}

/// TLS to the server.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SslMode {
    /// No TLS.
    Disable,
    /// TLS, with the server certificate checked against the trusted roots.
    Require,
}

/// The settings of one named connection of the database `D`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Settings<D> {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
    pub sslmode: SslMode,
    pub sslrootcert: Option<String>,
    pub pool_size: usize,
    driver: PhantomData<D>,
}

// No `Debug` derive: the password must not reach a log line.
impl<D> std::fmt::Debug for Settings<D> {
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

/// Reads an environment variable; an empty value is not set. With the
/// feature `test-support`, a value in the test map comes first, so that tests
/// do not change the process environment.
fn env_var(name: &str) -> Option<String> {
    #[cfg(feature = "test-support")]
    if let Some(v) = crate::test_support::test_env::get(name) {
        return Some(v);
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The prefix of the variables of a connection: `<WORD>_<NAME>_`.
///
/// # Errors
///
/// The name has a character that is not a letter, a digit or `_`, or is empty.
pub fn prefix<D: Driver>(connection: &str) -> Result<String, String> {
    if connection.is_empty()
        || !connection
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!(
            "connection `{connection}`: use only letters, digits and `_`"
        ));
    }
    Ok(format!("{}_{}_", D::ENV, connection.to_ascii_uppercase()))
}

impl<D: Driver> Settings<D> {
    /// Reads the settings of `connection` from the environment.
    ///
    /// # Errors
    ///
    /// A bad connection name, a required variable that is not set, or a value
    /// that is not valid. The text names the variable.
    pub fn from_env(connection: &str) -> Result<Self, String> {
        let p = prefix::<D>(connection)?;
        let required = |key: &str| {
            let name = format!("{p}{key}");
            env_var(&name).ok_or_else(|| {
                format!("connection `{connection}`: the environment variable {name} is not set")
            })
        };
        let host = required("HOST")?;
        let user = required("USER")?;
        let password = required("PASSWORD")?;

        let port = match env_var(&format!("{p}PORT")) {
            None => D::DEFAULT_PORT,
            Some(v) => v
                .parse::<u16>()
                .map_err(|_| format!("{p}PORT: `{v}` is not a port number"))?,
        };
        let database = env_var(&format!("{p}DATABASE")).unwrap_or_else(|| user.clone());
        let sslmode = match env_var(&format!("{p}SSLMODE")).as_deref() {
            None | Some("require") => SslMode::Require,
            Some("disable") => SslMode::Disable,
            Some(other) => {
                return Err(format!(
                    "{p}SSLMODE: `{other}` is not `require` or `disable`"
                ));
            }
        };
        let sslrootcert = env_var(&format!("{p}SSLROOTCERT"));
        let pool_size = match env_var(&format!("{p}POOL_SIZE")) {
            None => DEFAULT_POOL_SIZE,
            Some(v) => match v.parse::<usize>() {
                Ok(n) if n > 0 => n,
                _ => return Err(format!("{p}POOL_SIZE: `{v}` is not a number above 0")),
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
            driver: PhantomData,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct Demo;

    impl Driver for Demo {
        const ENV: &'static str = "DEMO";
        const DEFAULT_PORT: u16 = 1234;
    }

    #[test]
    fn the_prefix_has_the_word_of_the_driver() {
        assert_eq!(prefix::<Demo>("ware_house1").unwrap(), "DEMO_WARE_HOUSE1_");
        assert!(prefix::<Demo>("ware-house").is_err());
        assert!(prefix::<Demo>("").is_err());
    }

    #[test]
    fn a_missing_variable_is_named() {
        let err = Settings::<Demo>::from_env("t1452_none").unwrap_err();
        assert_eq!(
            err,
            "connection `t1452_none`: the environment variable DEMO_T1452_NONE_HOST is not set"
        );
    }
}
