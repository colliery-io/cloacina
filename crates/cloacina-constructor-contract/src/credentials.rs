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

//! Credentials from the environment (CLOACINA-T-1334).
//!
//! A provider member reads its secrets from the environment of the agent
//! (COLLIERY-I-0696, decisions 12, 13 and 19). Each provider sets its own
//! naming rule. The shared rule here is `<PROVIDER>_<CONNECTION>_<KEY>`, in
//! upper case: for example, the provider `slack`, the connection `alerts` and
//! the key `token` give `SLACK_ALERTS_TOKEN`.
//!
//! A WASM member sees only the variables that its `env` grant names. A
//! variable without a grant looks the same as a missing variable. [`read`]
//! fails, and its message names the variable and the `env` grant.
//!
//! [`read`]: <crate::credentials::read>
//!
//! ```
//! use cloacina_constructor_contract::credentials;
//!
//! assert_eq!(
//!     credentials::var_name("slack", "alerts", "token").unwrap(),
//!     "SLACK_ALERTS_TOKEN"
//! );
//! ```

use crate::ConstructorError;

/// The variable name for a credential: `<PROVIDER>_<CONNECTION>_<KEY>`, in
/// upper case. In each part, a `-`, a `.` or a space becomes `_`.
///
/// Fails when a part is empty. Also fails when a part has a character other
/// than an ASCII letter, a digit, `_`, `-`, `.` or a space.
///
/// # Errors
///
/// Returns a [`ConstructorError`] when a part is empty, or has a character that
/// the rule above does not allow.
pub fn var_name(provider: &str, connection: &str, key: &str) -> Result<String, ConstructorError> {
    let parts = [
        ("provider", provider),
        ("connection", connection),
        ("key", key),
    ];
    let mut name = String::new();
    for (what, part) in parts {
        let part = part.trim();
        if part.is_empty() {
            return Err(ConstructorError::msg(format!(
                "credential {what} name is empty"
            )));
        }
        if !name.is_empty() {
            name.push('_');
        }
        for c in part.chars() {
            match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => name.push(c.to_ascii_uppercase()),
                '-' | '.' | ' ' => name.push('_'),
                other => {
                    return Err(ConstructorError::msg(format!(
                        "credential {what} name `{part}` has the character `{other}`; \
                         use letters, digits, `_`, `-` or `.`"
                    )));
                }
            }
        }
    }
    Ok(name)
}

/// Read the credential `<PROVIDER>_<CONNECTION>_<KEY>` from the environment.
///
/// Fails when the variable is missing, has no grant, is empty, or is not
/// UTF-8. The message names the variable. It never holds the value.
///
/// # Errors
///
/// Returns the error of [`var_name`] when the name is not valid. Else
/// returns the errors of [`read_var`].
pub fn read(provider: &str, connection: &str, key: &str) -> Result<String, ConstructorError> {
    let name = var_name(provider, connection, key)?;
    read_var(&name)
}

/// Read the credential in the variable `name` from the environment.
///
/// The same as [`read`], for a provider whose naming rule is different.
///
/// # Errors
///
/// Returns a [`ConstructorError`] that names the variable when the
/// environment does not have it, or when it is empty or not UTF-8.
pub fn read_var(name: &str) -> Result<String, ConstructorError> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) => Err(ConstructorError::msg(format!(
            "credential variable `{name}` is empty"
        ))),
        Err(std::env::VarError::NotPresent) => Err(ConstructorError::msg(format!(
            "credential variable `{name}` is not set: set it in the agent's environment, \
             and name it in the member's `env` grant"
        ))),
        Err(std::env::VarError::NotUnicode(_)) => Err(ConstructorError::msg(format!(
            "credential variable `{name}` is not UTF-8"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_upper_case_with_underscores() {
        assert_eq!(
            var_name("slack", "alerts", "token").unwrap(),
            "SLACK_ALERTS_TOKEN"
        );
        assert_eq!(
            var_name("pagerduty", "on-call.eu", "routing_key").unwrap(),
            "PAGERDUTY_ON_CALL_EU_ROUTING_KEY"
        );
        assert_eq!(
            var_name("http", "Api 2", "token").unwrap(),
            "HTTP_API_2_TOKEN"
        );
    }

    #[test]
    fn an_empty_part_or_a_bad_character_fails() {
        let empty = var_name("slack", " ", "token").unwrap_err().to_string();
        assert!(empty.contains("connection name is empty"), "{empty}");
        let bad = var_name("slack", "a=b", "token").unwrap_err().to_string();
        assert!(bad.contains("`=`"), "{bad}");
    }

    #[test]
    fn a_missing_variable_fails_with_its_name() {
        let err = read("cloacina-test", "no-such-connection", "token")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`CLOACINA_TEST_NO_SUCH_CONNECTION_TOKEN`"),
            "{err}"
        );
        assert!(err.contains("`env` grant"), "{err}");
    }
}
