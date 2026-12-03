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

//! The rules of `post_message`, as plain functions: they run on the host, so
//! the unit tests check them without a WASM build.

use cloacina_constructor_contract::ConstructorError;
use serde_json::{Value, json};

/// The provider part of a credential name: `SLACK_<CONNECTION>_TOKEN`.
pub const PROVIDER: &str = "slack";

/// The key part of the token's variable name.
pub const TOKEN_KEY: &str = "token";

/// The Slack Web API, used when `api_url` is empty.
pub const DEFAULT_API_URL: &str = "https://slack.com/api";

fn err(message: impl Into<String>) -> ConstructorError {
    ConstructorError::msg(message.into())
}

/// The URL of `chat.postMessage` under `api_url`. Empty: the Slack Web API.
pub fn endpoint(api_url: &str) -> Result<String, ConstructorError> {
    let base = api_url.trim();
    let base = if base.is_empty() {
        DEFAULT_API_URL
    } else {
        base
    };
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(err(format!(
            "api_url `{base}` must start with http:// or https:// (empty: {DEFAULT_API_URL})"
        )));
    }
    Ok(format!("{}/chat.postMessage", base.trim_end_matches('/')))
}

/// The blocks of the `message_blocks` param: a JSON array, or a string that
/// holds a JSON array. `null`: no blocks.
pub fn blocks_param(value: &Value) -> Result<Option<Value>, ConstructorError> {
    let parsed = match value {
        Value::Null => return Ok(None),
        Value::Array(_) => value.clone(),
        Value::String(text) => serde_json::from_str::<Value>(text).map_err(|e| {
            err(format!(
                "message_blocks: the string is not a JSON array of blocks: {e}"
            ))
        })?,
        _ => return Err(err("message_blocks must be a JSON array of blocks")),
    };
    match parsed {
        Value::Array(blocks) if blocks.is_empty() => Ok(None),
        Value::Array(blocks) if blocks.iter().all(Value::is_object) => {
            Ok(Some(Value::Array(blocks)))
        }
        _ => Err(err(
            "message_blocks must be a JSON array of block objects, for example \
             [{\"type\": \"section\", \"text\": {\"type\": \"mrkdwn\", \"text\": \"hello\"}}]",
        )),
    }
}

/// The JSON body of `chat.postMessage`.
///
/// The channel must be set. The text or the blocks must be set: with blocks,
/// Slack shows the text in notifications only.
pub fn message_body(
    channel: &str,
    text: &str,
    blocks: Option<Value>,
) -> Result<Value, ConstructorError> {
    let channel = channel.trim();
    if channel.is_empty() {
        return Err(err(
            "post_message: `channel` is empty; give a channel ID or name",
        ));
    }
    if text.trim().is_empty() && blocks.is_none() {
        return Err(err(
            "post_message: no message: set `text`, the param `message_text`, or the param \
             `message_blocks`",
        ));
    }
    let mut body = json!({ "channel": channel });
    if !text.is_empty() {
        body["text"] = json!(text);
    }
    if let Some(blocks) = blocks {
        body["blocks"] = blocks;
    }
    Ok(body)
}

/// A posted message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    /// The channel ID that Slack gives.
    pub channel: String,
    /// The timestamp of the message: its ID in the channel.
    pub ts: String,
}

/// Read the answer of `chat.postMessage`. `label` is `<METHOD> <host>` for
/// the error message.
///
/// Slack answers HTTP 200 with `"ok": false` for most errors. That fails with
/// Slack's error code (and the `needed` scope, when Slack names one).
pub fn read_answer(label: &str, body: &[u8]) -> Result<Posted, ConstructorError> {
    let answer: Value = serde_json::from_slice(body)
        .map_err(|_| err(format!("{label}: the answer of Slack is not JSON")))?;
    match answer.get("ok").and_then(Value::as_bool) {
        Some(true) => {}
        Some(false) => {
            let code = answer
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("no error code");
            let mut message = format!("{label}: Slack error `{code}`");
            if let Some(needed) = answer.get("needed").and_then(Value::as_str) {
                message.push_str(&format!(" (needed scope: {needed})"));
            }
            return Err(err(message));
        }
        None => {
            return Err(err(format!(
                "{label}: the answer of Slack has no `ok` field"
            )));
        }
    }
    let field = |name: &str| {
        answer
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| err(format!("{label}: the answer of Slack has no `{name}`")))
    };
    Ok(Posted {
        channel: field("channel")?,
        ts: field("ts")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_constructor_contract::credentials;

    #[test]
    fn the_endpoint_is_under_the_api_url() {
        assert_eq!(
            endpoint("").unwrap(),
            "https://slack.com/api/chat.postMessage"
        );
        assert_eq!(
            endpoint("http://127.0.0.1:18736/api/").unwrap(),
            "http://127.0.0.1:18736/api/chat.postMessage"
        );
        let e = endpoint("slack.com/api").unwrap_err();
        assert!(e.to_string().contains("must start with http"), "{e}");
    }

    #[test]
    fn the_token_variable_is_slack_connection_token() {
        assert_eq!(
            credentials::var_name(PROVIDER, "alerts-eu", TOKEN_KEY).unwrap(),
            "SLACK_ALERTS_EU_TOKEN"
        );
        let e = credentials::read(PROVIDER, "t1336-unset", TOKEN_KEY).unwrap_err();
        assert!(e.to_string().contains("SLACK_T1336_UNSET_TOKEN"), "{e}");
    }

    #[test]
    fn blocks_are_an_array_or_a_string_of_an_array() {
        let block = json!({"type": "divider"});
        assert_eq!(blocks_param(&Value::Null).unwrap(), None);
        assert_eq!(blocks_param(&json!([block])).unwrap(), Some(json!([block])));
        assert_eq!(
            blocks_param(&json!(r#"[{"type": "divider"}]"#)).unwrap(),
            Some(json!([block]))
        );
        assert_eq!(blocks_param(&json!([])).unwrap(), None);
        assert!(blocks_param(&json!({"type": "divider"})).is_err());
        assert!(blocks_param(&json!("not json")).is_err());
        assert!(blocks_param(&json!([1, 2])).is_err());
    }

    #[test]
    fn the_body_has_channel_text_and_blocks() {
        assert_eq!(
            message_body("C123", "hello", None).unwrap(),
            json!({"channel": "C123", "text": "hello"})
        );
        let blocks = json!([{"type": "divider"}]);
        assert_eq!(
            message_body(" #ops ", "", Some(blocks.clone())).unwrap(),
            json!({"channel": "#ops", "blocks": blocks})
        );
    }

    #[test]
    fn a_body_needs_a_channel_and_a_message() {
        let e = message_body("", "hello", None).unwrap_err();
        assert!(e.to_string().contains("`channel` is empty"), "{e}");
        let e = message_body("C123", "  ", None).unwrap_err();
        assert!(e.to_string().contains("no message"), "{e}");
    }

    #[test]
    fn an_ok_answer_gives_the_channel_and_the_ts() {
        let posted = read_answer(
            "POST https://slack.com",
            br#"{"ok": true, "channel": "C123", "ts": "1503435956.000247", "message": {}}"#,
        )
        .unwrap();
        assert_eq!(
            posted,
            Posted {
                channel: "C123".into(),
                ts: "1503435956.000247".into()
            }
        );
    }

    #[test]
    fn an_error_answer_fails_with_the_slack_error_code() {
        let e = read_answer(
            "POST https://slack.com",
            br#"{"ok": false, "error": "channel_not_found"}"#,
        )
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            "POST https://slack.com: Slack error `channel_not_found`"
        );
        let e = read_answer(
            "POST https://slack.com",
            br#"{"ok": false, "error": "missing_scope", "needed": "chat:write"}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("(needed scope: chat:write)"), "{e}");
    }

    #[test]
    fn an_answer_that_is_not_slack_json_fails() {
        assert!(read_answer("l", b"<html>").is_err());
        assert!(read_answer("l", br#"{"channel": "C1"}"#).is_err());
        let e = read_answer("l", br#"{"ok": true, "channel": "C1"}"#).unwrap_err();
        assert!(e.to_string().contains("no `ts`"), "{e}");
    }
}
