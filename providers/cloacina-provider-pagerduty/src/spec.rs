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

//! The rules of `trigger_incident` and `resolve_incident`, as plain
//! functions: they run on the host, so the unit tests check them without a
//! WASM build.

use cloacina_constructor_contract::ConstructorError;
use cloacina_constructor_contract::http::status_error;
use serde_json::{Value, json};

/// The provider part of a credential name:
/// `PAGERDUTY_<CONNECTION>_ROUTING_KEY`.
pub const PROVIDER: &str = "pagerduty";

/// The key part of the routing key's variable name.
pub const ROUTING_KEY: &str = "routing_key";

/// The Events API v2 endpoint, used when `events_url` is empty.
pub const DEFAULT_EVENTS_URL: &str = "https://events.pagerduty.com/v2/enqueue";

/// The severities of the Events API v2.
pub const SEVERITIES: [&str; 4] = ["critical", "error", "warning", "info"];

/// The longest summary that PagerDuty keeps, in characters.
pub const SUMMARY_LIMIT: usize = 1024;

/// The longest dedup key that PagerDuty accepts, in characters.
pub const DEDUP_KEY_LIMIT: usize = 255;

fn err(message: impl Into<String>) -> ConstructorError {
    ConstructorError::msg(message.into())
}

/// The events URL. Empty: the Events API v2 of PagerDuty.
pub fn events_url(config: &str) -> Result<String, ConstructorError> {
    let url = config.trim();
    if url.is_empty() {
        return Ok(DEFAULT_EVENTS_URL.to_string());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(err(format!(
            "events_url `{url}` must start with http:// or https:// (empty: {DEFAULT_EVENTS_URL})"
        )));
    }
    Ok(url.to_string())
}

/// The dedup key: the param when it is set and not empty, else the config.
/// `None` when both are empty.
pub fn dedup_key(config: &str, param: Option<&str>) -> Result<Option<String>, ConstructorError> {
    let key = match param.map(str::trim) {
        Some(p) if !p.is_empty() => p,
        _ => config.trim(),
    };
    if key.is_empty() {
        return Ok(None);
    }
    if key.chars().count() > DEDUP_KEY_LIMIT {
        return Err(err(format!(
            "the dedup key has more than {DEDUP_KEY_LIMIT} characters"
        )));
    }
    Ok(Some(key.to_string()))
}

/// The body of a trigger event.
///
/// `summary`, `source` and `severity` must be set. A summary longer than
/// [`SUMMARY_LIMIT`] characters is cut. `details` must be a JSON object; it
/// becomes `payload.custom_details`.
pub fn trigger_event(
    routing_key: &str,
    summary: &str,
    source: &str,
    severity: &str,
    dedup_key: Option<&str>,
    details: Option<&Value>,
) -> Result<Value, ConstructorError> {
    let summary = summary.trim();
    if summary.is_empty() {
        return Err(err(
            "trigger_incident: the summary is empty: set `summary` or the param `incident_summary`",
        ));
    }
    let summary: String = summary.chars().take(SUMMARY_LIMIT).collect();
    let source = source.trim();
    if source.is_empty() {
        return Err(err(
            "trigger_incident: `source` is empty; give the host or service of the problem",
        ));
    }
    let severity = severity.trim().to_ascii_lowercase();
    if !SEVERITIES.contains(&severity.as_str()) {
        return Err(err(format!(
            "trigger_incident: severity `{severity}` is not one of {}",
            SEVERITIES.join(", ")
        )));
    }
    let mut payload = json!({
        "summary": summary,
        "source": source,
        "severity": severity,
    });
    match details {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) if map.is_empty() => {}
        Some(object @ Value::Object(_)) => payload["custom_details"] = object.clone(),
        Some(_) => {
            return Err(err(
                "trigger_incident: the param `incident_details` must be a JSON object",
            ));
        }
    }
    let mut event = json!({
        "routing_key": routing_key,
        "event_action": "trigger",
        "payload": payload,
    });
    if let Some(key) = dedup_key {
        event["dedup_key"] = json!(key);
    }
    Ok(event)
}

/// The body of a resolve event. The dedup key must be set.
pub fn resolve_event(
    routing_key: &str,
    dedup_key: Option<&str>,
) -> Result<Value, ConstructorError> {
    let key = dedup_key.ok_or_else(|| {
        err("resolve_incident: no dedup key: set `dedup_key` or the param `incident_dedup_key`")
    })?;
    Ok(json!({
        "routing_key": routing_key,
        "dedup_key": key,
        "event_action": "resolve",
    }))
}

/// Read the answer of the Events API. Gives the dedup key that PagerDuty
/// returns. `label` is `<METHOD> <host>` for the error message.
///
/// - 429: fails with the `Retry-After` wait; no retry, or with
///   `retry_on_429` a retry after that wait (CLOACINA-T-1354).
/// - Another status from 400 to 499: PagerDuty rejected the event. Fails with
///   PagerDuty's `message` and `errors`.
/// - 500 to 599: fails with the status and a body excerpt.
/// - 2xx: the body must have `"status": "success"` and a `dedup_key`.
pub fn read_answer(
    label: &str,
    status: u16,
    retry_after: Option<&str>,
    body: &[u8],
    retry_on_429: bool,
) -> Result<String, ConstructorError> {
    let answer: Option<Value> = serde_json::from_slice(body).ok();
    if (400..500).contains(&status)
        && status != 429
        && let Some(message) = answer.as_ref().and_then(rejection)
    {
        return Err(err(format!(
            "{label}: PagerDuty rejected the event (HTTP {status}): {message}"
        )));
    }
    if let Some(e) = status_error(label, status, retry_after, body) {
        return Err(e.into_constructor_error(retry_on_429));
    }
    let answer =
        answer.ok_or_else(|| err(format!("{label}: the answer of PagerDuty is not JSON")))?;
    let state = answer.get("status").and_then(Value::as_str).unwrap_or("");
    if state != "success" {
        let message = rejection(&answer).unwrap_or_else(|| format!("status `{state}`"));
        return Err(err(format!(
            "{label}: PagerDuty did not accept the event: {message}"
        )));
    }
    answer
        .get("dedup_key")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            err(format!(
                "{label}: the answer of PagerDuty has no `dedup_key`"
            ))
        })
}

/// `message: error; error` from an answer of PagerDuty.
fn rejection(answer: &Value) -> Option<String> {
    let message = answer.get("message").and_then(Value::as_str);
    let errors: Vec<&str> = answer
        .get("errors")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    match (message, errors.is_empty()) {
        (Some(m), true) => Some(m.to_string()),
        (Some(m), false) => Some(format!("{m}: {}", errors.join("; "))),
        (None, false) => Some(errors.join("; ")),
        (None, true) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_constructor_contract::credentials;

    const LABEL: &str = "POST https://events.pagerduty.com";

    #[test]
    fn the_events_url_defaults_to_the_events_api() {
        assert_eq!(events_url("").unwrap(), DEFAULT_EVENTS_URL);
        assert_eq!(
            events_url(" http://127.0.0.1:18737/v2/enqueue ").unwrap(),
            "http://127.0.0.1:18737/v2/enqueue"
        );
        assert!(events_url("events.pagerduty.com").is_err());
    }

    #[test]
    fn the_routing_key_variable_is_pagerduty_connection_routing_key() {
        assert_eq!(
            credentials::var_name(PROVIDER, "db-oncall", ROUTING_KEY).unwrap(),
            "PAGERDUTY_DB_ONCALL_ROUTING_KEY"
        );
        let e = credentials::read(PROVIDER, "t1337-unset", ROUTING_KEY).unwrap_err();
        assert!(
            e.to_string().contains("PAGERDUTY_T1337_UNSET_ROUTING_KEY"),
            "{e}"
        );
    }

    #[test]
    fn the_param_dedup_key_replaces_the_config() {
        assert_eq!(dedup_key("", None).unwrap(), None);
        assert_eq!(dedup_key(" cfg ", None).unwrap(), Some("cfg".into()));
        assert_eq!(dedup_key("cfg", Some("p")).unwrap(), Some("p".into()));
        assert_eq!(dedup_key("cfg", Some(" ")).unwrap(), Some("cfg".into()));
        assert!(dedup_key(&"k".repeat(256), None).is_err());
    }

    #[test]
    fn a_trigger_event_has_the_payload_and_the_dedup_key() {
        let event = trigger_event(
            "rk",
            "Disk full",
            "db-1",
            "Critical",
            Some("disk-db-1"),
            Some(&json!({"free": "0%"})),
        )
        .unwrap();
        assert_eq!(
            event,
            json!({
                "routing_key": "rk",
                "event_action": "trigger",
                "dedup_key": "disk-db-1",
                "payload": {
                    "summary": "Disk full",
                    "source": "db-1",
                    "severity": "critical",
                    "custom_details": {"free": "0%"}
                }
            })
        );
        let event = trigger_event("rk", "s", "src", "info", None, None).unwrap();
        assert!(event.get("dedup_key").is_none());
        assert!(event["payload"].get("custom_details").is_none());
    }

    #[test]
    fn a_trigger_event_checks_its_fields() {
        let e = trigger_event("rk", " ", "src", "info", None, None).unwrap_err();
        assert!(e.to_string().contains("summary is empty"), "{e}");
        let e = trigger_event("rk", "s", "", "info", None, None).unwrap_err();
        assert!(e.to_string().contains("`source` is empty"), "{e}");
        let e = trigger_event("rk", "s", "src", "high", None, None).unwrap_err();
        assert!(
            e.to_string().contains("critical, error, warning, info"),
            "{e}"
        );
        let e = trigger_event("rk", "s", "src", "info", None, Some(&json!([1]))).unwrap_err();
        assert!(e.to_string().contains("incident_details"), "{e}");
        let long = "x".repeat(2000);
        let event = trigger_event("rk", &long, "src", "info", None, None).unwrap();
        assert_eq!(
            event["payload"]["summary"].as_str().unwrap().len(),
            SUMMARY_LIMIT
        );
    }

    #[test]
    fn a_resolve_event_needs_a_dedup_key() {
        assert_eq!(
            resolve_event("rk", Some("k-1")).unwrap(),
            json!({"routing_key": "rk", "dedup_key": "k-1", "event_action": "resolve"})
        );
        let e = resolve_event("rk", None).unwrap_err();
        assert!(e.to_string().contains("no dedup key"), "{e}");
    }

    #[test]
    fn a_success_answer_gives_the_dedup_key() {
        let body = br#"{"status": "success", "message": "Event processed", "dedup_key": "k-9"}"#;
        assert_eq!(read_answer(LABEL, 202, None, body, false).unwrap(), "k-9");
    }

    #[test]
    fn a_rejected_event_fails_with_the_message_of_pagerduty() {
        let body = br#"{"status": "invalid event", "message": "Event object is invalid", "errors": ["'payload.summary' is missing or blank"]}"#;
        let e = read_answer(LABEL, 400, None, body, false).unwrap_err();
        assert_eq!(
            e.to_string(),
            "POST https://events.pagerduty.com: PagerDuty rejected the event (HTTP 400): \
             Event object is invalid: 'payload.summary' is missing or blank"
        );
        // A 4xx with no PagerDuty JSON: the status and an excerpt.
        let e = read_answer(LABEL, 404, None, b"not found", false).unwrap_err();
        assert!(e.to_string().contains("HTTP 404: not found"), "{e}");
    }

    #[test]
    fn a_429_names_the_wait_and_a_5xx_the_status() {
        let e = read_answer(
            LABEL,
            429,
            Some("60"),
            br#"{"message": "slow down"}"#,
            false,
        )
        .unwrap_err();
        assert!(
            e.to_string().contains("wait 60 seconds (Retry-After: 60)"),
            "{e}"
        );
        // CLOACINA-T-1354: no retry by default; a retry after the wait with
        // `retry_on_429`.
        use cloacina_constructor_contract::RetryHint;
        assert_eq!(e.retry_hint, Some(RetryHint::Never));
        let e = read_answer(LABEL, 429, Some("60"), b"", true).unwrap_err();
        assert_eq!(e.retry_hint, Some(RetryHint::After { secs: 60 }));
        let e = read_answer(LABEL, 503, None, b"maintenance", false).unwrap_err();
        assert_eq!(e.retry_hint, None);
        assert!(e.to_string().contains("HTTP 503: maintenance"), "{e}");
    }

    #[test]
    fn a_2xx_that_is_not_success_fails() {
        let e = read_answer(LABEL, 202, None, br#"{"status": "queued"}"#, false).unwrap_err();
        assert!(e.to_string().contains("did not accept"), "{e}");
        let e = read_answer(LABEL, 202, None, br#"{"status": "success"}"#, false).unwrap_err();
        assert!(e.to_string().contains("no `dedup_key`"), "{e}");
        assert!(read_answer(LABEL, 202, None, b"ok", false).is_err());
    }
}
