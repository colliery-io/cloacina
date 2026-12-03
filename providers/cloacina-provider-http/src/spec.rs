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

//! The rules of the members, as plain functions: they run on the host, so the
//! unit tests check them without a WASM build.

use cloacina_constructor_contract::ConstructorError;
use cloacina_constructor_contract::credentials;
use serde_json::{Value, json};

/// The provider part of a credential name: `HTTP_<CONNECTION>_<KEY>`.
pub const PROVIDER: &str = "http";

fn err(message: impl Into<String>) -> ConstructorError {
    ConstructorError::msg(message.into())
}

/// Replace each `${KEY}` in `text` with the credential `HTTP_<CONNECTION>_<KEY>`,
/// read by `read`. `what` names the field in an error.
///
/// A `$` that is not followed by `{` stays as it is. An error never holds a
/// credential value.
pub fn expand_with(
    text: &str,
    connection: &str,
    what: &str,
    read: &dyn Fn(&str, &str) -> Result<String, ConstructorError>,
) -> Result<String, ConstructorError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find('}')
            .ok_or_else(|| err(format!("{what}: a `${{` has no closing `}}`")))?;
        let key = &after[..end];
        if key.trim().is_empty() {
            return Err(err(format!("{what}: `${{}}` names no key")));
        }
        out.push_str(&read(connection, key)?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// [`expand_with`] that reads the credential from the environment.
pub fn expand(text: &str, connection: &str, what: &str) -> Result<String, ConstructorError> {
    expand_with(text, connection, what, &|connection, key| {
        credentials::read(PROVIDER, connection, key)
    })
}

/// Parse the `headers` config: one `Name: value` per line. Empty lines are
/// skipped. The value is expanded with `expand`.
pub fn parse_headers(
    text: &str,
    expand: &dyn Fn(&str, &str) -> Result<String, ConstructorError>,
) -> Result<Vec<(String, String)>, ConstructorError> {
    let mut headers = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or_else(|| {
            err(format!(
                "headers line {}: write `Name: value` (the line has no `:`)",
                i + 1
            ))
        })?;
        let name = name.trim();
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(err(format!(
                "headers line {}: `{name}` is not a header name",
                i + 1
            )));
        }
        let value = expand(value.trim(), &format!("header `{name}`"))?;
        headers.push((name.to_string(), value));
    }
    Ok(headers)
}

/// A byte of an HTTP token (RFC 9110, section 5.6.2).
fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Parse the `accepted_statuses` config: status codes split by commas or
/// spaces. Empty: none.
pub fn parse_statuses(text: &str) -> Result<Vec<u16>, ConstructorError> {
    text.split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.parse::<u16>() {
            Ok(code) if (100..600).contains(&code) => Ok(code),
            _ => Err(err(format!(
                "accepted_statuses: `{s}` is not a status code from 100 to 599"
            ))),
        })
        .collect()
}

/// `url` with its path and query replaced by `path`. `path` must start with
/// `/`.
pub fn with_path(url: &str, path: &str) -> Result<String, ConstructorError> {
    if !path.starts_with('/') {
        return Err(err("request_path must start with `/`"));
    }
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| err("url must start with http:// or https://"))?;
    let authority = match rest.find(['/', '?', '#']) {
        Some(i) => &rest[..i],
        None => rest,
    };
    Ok(format!("{scheme}://{authority}{path}"))
}

/// The bytes of the `request_body` param: a string is sent as it is, another
/// JSON value is sent as JSON. `null`: `None` (the config body is used).
pub fn body_param(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.as_bytes().to_vec()),
        other => Some(other.to_string().into_bytes()),
    }
}

/// The expected value of `json_value`: JSON text, or a string when the text
/// is not JSON.
pub fn expected_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
}

/// The value at the JSON Pointer `pointer` (RFC 6901) in `body`. `None` when
/// the body is not JSON or the pointer finds nothing.
pub fn value_at(body: &[u8], pointer: &str) -> Option<Value> {
    let doc: Value = serde_json::from_slice(body).ok()?;
    doc.pointer(pointer).cloned()
}

/// Check the `url_matches` config. `json_pointer` must be empty or start with
/// `/`, and one of `status` and `json_pointer` must be set.
pub fn check_match_config(status: u16, json_pointer: &str) -> Result<(), ConstructorError> {
    if status == 0 && json_pointer.is_empty() {
        return Err(err(
            "url_matches: set `status`, `json_pointer`, or both (both are empty)",
        ));
    }
    if status != 0 && !(100..600).contains(&status) {
        return Err(err(format!(
            "url_matches: status {status} is not from 100 to 599 (0: not checked)"
        )));
    }
    if !json_pointer.is_empty() && !json_pointer.starts_with('/') {
        return Err(err(format!(
            "url_matches: json_pointer `{json_pointer}` must start with `/` (RFC 6901), \
             for example `/data/state`"
        )));
    }
    Ok(())
}

/// What one poll decides.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// Fire the workflow.
    pub fire: bool,
    /// The cursor to set, or `None` to keep the cursor.
    pub cursor: Option<Value>,
}

/// Decide a poll of `url_matches`.
///
/// - `once = false`: fire on each poll that matches; the cursor is not used.
/// - `once = true`: fire when the condition starts to match. The cursor
///   `{"matched": <bool>}` holds the result of the last poll; a poll that does
///   not match re-arms the trigger.
pub fn decide(matched: bool, once: bool, cursor: Option<&Value>) -> Decision {
    if !once {
        return Decision {
            fire: matched,
            cursor: None,
        };
    }
    let was = cursor
        .and_then(|c| c.get("matched"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Decision {
        fire: matched && !was,
        cursor: Some(json!({ "matched": matched })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(connection: &str, key: &str) -> Result<String, ConstructorError> {
        match (connection, key) {
            ("ops", "TOKEN") => Ok("t-123".into()),
            _ => Err(err(format!(
                "credential variable `HTTP_{}_{}` is not set",
                connection.to_uppercase(),
                key.to_uppercase()
            ))),
        }
    }

    fn fake_expand(text: &str, what: &str) -> Result<String, ConstructorError> {
        expand_with(text, "ops", what, &fake)
    }

    #[test]
    fn a_placeholder_is_replaced_by_the_credential() {
        assert_eq!(fake_expand("Bearer ${TOKEN}", "h").unwrap(), "Bearer t-123");
        assert_eq!(fake_expand("a $b ${TOKEN}$", "h").unwrap(), "a $b t-123$");
        assert_eq!(fake_expand("no keys", "h").unwrap(), "no keys");
    }

    #[test]
    fn a_missing_credential_is_named_and_a_bad_placeholder_fails() {
        let e = fake_expand("${MISSING}", "header `x`").unwrap_err();
        assert!(e.to_string().contains("HTTP_OPS_MISSING"), "{e}");
        let e = fake_expand("${TOKEN", "url").unwrap_err();
        assert!(e.to_string().contains("url: a `${` has no closing"), "{e}");
        let e = fake_expand("${}", "url").unwrap_err();
        assert!(e.to_string().contains("names no key"), "{e}");
    }

    #[test]
    fn the_real_expand_names_the_variable() {
        // No such variable in the test environment.
        let e = expand("${T1335_UNSET_KEY}", "nowhere", "h").unwrap_err();
        assert!(
            e.to_string().contains("HTTP_NOWHERE_T1335_UNSET_KEY"),
            "{e}"
        );
    }

    #[test]
    fn headers_are_one_per_line() {
        let h = parse_headers(
            "Accept: application/json\n\n  Authorization: Bearer ${TOKEN}  \nX-Empty:",
            &fake_expand,
        )
        .unwrap();
        assert_eq!(
            h,
            vec![
                ("Accept".into(), "application/json".into()),
                ("Authorization".into(), "Bearer t-123".into()),
                ("X-Empty".into(), String::new()),
            ]
        );
        assert!(parse_headers("", &fake_expand).unwrap().is_empty());
    }

    #[test]
    fn a_bad_header_line_fails_with_its_line() {
        let e = parse_headers("Accept: a\nno colon", &fake_expand).unwrap_err();
        assert!(e.to_string().contains("headers line 2"), "{e}");
        let e = parse_headers("Bad Name: v", &fake_expand).unwrap_err();
        assert!(e.to_string().contains("not a header name"), "{e}");
    }

    #[test]
    fn statuses_are_a_comma_list() {
        assert_eq!(parse_statuses("").unwrap(), Vec::<u16>::new());
        assert_eq!(parse_statuses("404, 409 410").unwrap(), vec![404, 409, 410]);
        assert!(parse_statuses("40x").is_err());
        assert!(parse_statuses("99").is_err());
    }

    #[test]
    fn the_path_param_replaces_path_and_query() {
        assert_eq!(
            with_path("http://127.0.0.1:8080/a/b?x=1", "/c?y=2").unwrap(),
            "http://127.0.0.1:8080/c?y=2"
        );
        assert_eq!(
            with_path("https://api.example.com", "/v1").unwrap(),
            "https://api.example.com/v1"
        );
        assert!(with_path("https://api.example.com", "v1").is_err());
        assert!(with_path("api.example.com", "/v1").is_err());
    }

    #[test]
    fn the_body_param_sends_a_string_as_is_and_json_as_json() {
        assert_eq!(body_param(&json!("plain")), Some(b"plain".to_vec()));
        assert_eq!(body_param(&json!({"a": 1})), Some(br#"{"a":1}"#.to_vec()));
        assert_eq!(body_param(&Value::Null), None);
    }

    #[test]
    fn json_value_is_json_text_or_a_string() {
        assert_eq!(expected_value("true"), json!(true));
        assert_eq!(expected_value("3"), json!(3));
        assert_eq!(expected_value("\"ready\""), json!("ready"));
        assert_eq!(expected_value("ready"), json!("ready"));
    }

    #[test]
    fn a_json_pointer_finds_a_value() {
        let body = br#"{"data": {"state": "ready", "items": [1, 2]}}"#;
        assert_eq!(value_at(body, "/data/state"), Some(json!("ready")));
        assert_eq!(value_at(body, "/data/items/1"), Some(json!(2)));
        assert_eq!(value_at(body, "/data/missing"), None);
        assert_eq!(value_at(b"<html>", "/data"), None);
    }

    #[test]
    fn the_match_config_needs_a_condition() {
        assert!(check_match_config(0, "").is_err());
        assert!(check_match_config(200, "").is_ok());
        assert!(check_match_config(0, "/state").is_ok());
        assert!(check_match_config(0, "state").is_err());
        assert!(check_match_config(700, "").is_err());
    }

    #[test]
    fn with_no_once_each_match_fires_and_the_cursor_is_kept() {
        assert_eq!(
            decide(true, false, None),
            Decision {
                fire: true,
                cursor: None
            }
        );
        assert!(!decide(false, false, Some(&json!({"matched": true}))).fire);
    }

    #[test]
    fn with_once_only_the_first_match_fires_until_a_miss() {
        let first = decide(true, true, None);
        assert!(first.fire);
        assert_eq!(first.cursor, Some(json!({"matched": true})));
        let again = decide(true, true, first.cursor.as_ref());
        assert!(!again.fire);
        let miss = decide(false, true, again.cursor.as_ref());
        assert!(!miss.fire);
        assert_eq!(miss.cursor, Some(json!({"matched": false})));
        assert!(decide(true, true, miss.cursor.as_ref()).fire);
    }
}
