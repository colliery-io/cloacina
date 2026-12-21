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

//! The sign-in methods of the connect page of the UI (CLOACINA-T-1522).
//!
//! The operator lists the methods in `CLOACINA_UI_LOGIN_METHODS`, in the
//! order of the tabs. `GET /v1/auth/methods` gives the list to the UI. The
//! list chooses what the UI shows. It does not turn off a sign-in route.

use serde::{Deserialize, Serialize};

/// One sign-in method of the connect page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum LoginMethod {
    /// The OpenID Connect (OIDC) sign-in through the identity provider.
    Sso,
    /// A local account: a username and a password.
    Password,
    /// An API key.
    Key,
}

impl LoginMethod {
    /// The name of the method in the setting and on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            LoginMethod::Sso => "sso",
            LoginMethod::Password => "password",
            LoginMethod::Key => "key",
        }
    }
}

/// The tabs when the operator sets no list: the tabs of the page before
/// the setting.
pub const DEFAULT_LOGIN_METHODS: [LoginMethod; 3] =
    [LoginMethod::Password, LoginMethod::Key, LoginMethod::Sso];

/// The tab that the page opens on when the operator sets no list.
pub const DEFAULT_LOGIN_METHOD: LoginMethod = LoginMethod::Key;

/// Read a list of sign-in methods, for example `sso,password`. The names
/// are `sso`, `password` and `key`, separated by commas. An unknown name,
/// an empty entry or a name listed twice is an error.
///
/// # Errors
///
/// Returns a message when the list is empty, when an entry is empty or unknown,
/// or when the list names a method twice.
pub fn parse_login_methods(text: &str) -> Result<Vec<LoginMethod>, String> {
    if text.trim().is_empty() {
        return Err("the list of sign-in methods is empty; use sso, password, key".into());
    }
    let mut methods = Vec::new();
    for entry in text.split(',') {
        let name = entry.trim().to_ascii_lowercase();
        let method = match name.as_str() {
            "sso" => LoginMethod::Sso,
            "password" => LoginMethod::Password,
            "key" => LoginMethod::Key,
            "" => {
                return Err(format!(
                    "'{text}' has an empty entry; use sso, password, key"
                ));
            }
            _ => {
                return Err(format!(
                    "'{}' is not a sign-in method; use sso, password, key",
                    entry.trim()
                ));
            }
        };
        if methods.contains(&method) {
            return Err(format!("'{}' is listed twice", method.as_str()));
        }
        methods.push(method);
    }
    Ok(methods)
}

/// The answer of `GET /v1/auth/methods`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuthMethodsResponse {
    /// The sign-in methods that the connect page shows, in the order of
    /// the tabs. `sso` is not in the list when the server has no OIDC
    /// sign-in.
    pub methods: Vec<LoginMethod>,
    /// The tab that the page opens on. `null` when the list is empty.
    pub default: Option<LoginMethod>,
}

impl AuthMethodsResponse {
    /// The answer for the list of the operator (`None`: no list set) and
    /// for a server with or without OIDC sign-in.
    pub fn new(configured: Option<&[LoginMethod]>, oidc_configured: bool) -> Self {
        let listed = configured.unwrap_or(&DEFAULT_LOGIN_METHODS);
        let methods: Vec<LoginMethod> = listed
            .iter()
            .copied()
            .filter(|m| oidc_configured || *m != LoginMethod::Sso)
            .collect();
        let default = match configured {
            None => Some(DEFAULT_LOGIN_METHOD),
            Some(_) => methods.first().copied(),
        };
        Self { methods, default }
    }
}

#[cfg(test)]
mod tests {
    use super::LoginMethod::{Key, Password, Sso};
    use super::*;

    #[test]
    fn parse_reads_the_list_in_order() {
        assert_eq!(
            parse_login_methods("sso,password").unwrap(),
            [Sso, Password]
        );
        assert_eq!(
            parse_login_methods(" key , SSO,password ").unwrap(),
            [Key, Sso, Password]
        );
        assert_eq!(parse_login_methods("password").unwrap(), [Password]);
    }

    #[test]
    fn parse_refuses_a_bad_list_with_a_clear_message() {
        let e = parse_login_methods("sso,ldap").unwrap_err();
        assert!(
            e.contains("'ldap'") && e.contains("sso, password, key"),
            "{e}"
        );
        let e = parse_login_methods("sso,,key").unwrap_err();
        assert!(e.contains("empty"), "{e}");
        let e = parse_login_methods("key,sso,key").unwrap_err();
        assert!(e.contains("'key'") && e.contains("twice"), "{e}");
        let e = parse_login_methods("  ").unwrap_err();
        assert!(e.contains("empty"), "{e}");
    }

    #[test]
    fn with_no_list_the_answer_is_the_tabs_of_before() {
        let a = AuthMethodsResponse::new(None, true);
        assert_eq!(a.methods, [Password, Key, Sso]);
        assert_eq!(a.default, Some(Key));
    }

    #[test]
    fn without_oidc_the_answer_leaves_out_sso() {
        let a = AuthMethodsResponse::new(None, false);
        assert_eq!(a.methods, [Password, Key]);
        assert_eq!(a.default, Some(Key));

        let a = AuthMethodsResponse::new(Some(&[Sso, Password]), false);
        assert_eq!(a.methods, [Password]);
        assert_eq!(a.default, Some(Password));

        let a = AuthMethodsResponse::new(Some(&[Sso]), false);
        assert!(a.methods.is_empty());
        assert_eq!(a.default, None);
    }

    #[test]
    fn with_a_list_the_first_method_is_the_default() {
        let a = AuthMethodsResponse::new(Some(&[Sso, Password]), true);
        assert_eq!(a.methods, [Sso, Password]);
        assert_eq!(a.default, Some(Sso));

        // Any method can be hidden, `key` too.
        let a = AuthMethodsResponse::new(Some(&[Password]), true);
        assert_eq!(a.methods, [Password]);
        assert_eq!(a.default, Some(Password));
    }

    #[test]
    fn the_answer_uses_the_names_of_the_setting() {
        let a = AuthMethodsResponse::new(Some(&[Sso, Key]), true);
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            serde_json::json!({"methods": ["sso", "key"], "default": "sso"})
        );
    }
}
