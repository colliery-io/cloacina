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

//! The rules of the members that need no Athena: the query text, the
//! timeout, the result location on S3, the states of a query, the delay
//! between two status calls, and the header row of a result page.

use std::time::Duration;

use cloacina_constructor_contract::ConstructorError;

/// The first delay between two status calls of a running query.
pub const POLL_FIRST: Duration = Duration::from_millis(250);

/// The longest delay between two status calls of a running query.
pub const POLL_MAX: Duration = Duration::from_secs(2);

/// The rows that `query_returns_rows` asks for: the header row and one row.
pub const TRIGGER_PAGE_ROWS: i32 = 2;

fn err(msg: impl Into<String>) -> ConstructorError {
    ConstructorError::msg(msg.into())
}

/// The query of a run: the config when it is set, else `query_text` from the
/// context. A query set in the config is not changed by the context.
pub fn pick_query(param: Option<&str>, config: &str) -> Result<String, ConstructorError> {
    if !config.trim().is_empty() {
        return Ok(config.to_string());
    }
    match param {
        Some(q) if !q.trim().is_empty() => Ok(q.to_string()),
        _ => Err(err(
            "no query: the config `query` is empty and the context has no `query_text`",
        )),
    }
}

/// The time a member waits for a query: at least 1 second.
pub fn timeout(timeout_secs: u64) -> Result<Duration, ConstructorError> {
    if timeout_secs == 0 {
        return Err(err("timeout_secs must be 1 or more"));
    }
    Ok(Duration::from_secs(timeout_secs))
}

/// Checks `output_location`: empty (the workgroup's location), or an
/// `s3://bucket/...` URI.
pub fn check_output_location(location: &str) -> Result<(), ConstructorError> {
    if location.is_empty() || split_s3_uri(location).is_some() {
        return Ok(());
    }
    Err(err(format!(
        "output_location `{location}` is not an S3 URI such as `s3://bucket/athena/`"
    )))
}

/// The bucket and the key of an `s3://bucket/key` URI. The key can be empty.
pub fn split_s3_uri(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("s3://")?;
    let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
    if bucket.is_empty() {
        return None;
    }
    Some((bucket, key))
}

/// The state of a query, as Athena gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    /// A state this crate does not know. The member waits on it.
    Other(String),
}

impl State {
    /// The state from Athena's name of it.
    pub fn from_name(name: &str) -> State {
        match name {
            "QUEUED" => State::Queued,
            "RUNNING" => State::Running,
            "SUCCEEDED" => State::Succeeded,
            "FAILED" => State::Failed,
            "CANCELLED" => State::Cancelled,
            other => State::Other(other.to_string()),
        }
    }

    /// Athena's name of the state, as the members put it in the context.
    pub fn name(&self) -> &str {
        match self {
            State::Queued => "QUEUED",
            State::Running => "RUNNING",
            State::Succeeded => "SUCCEEDED",
            State::Failed => "FAILED",
            State::Cancelled => "CANCELLED",
            State::Other(n) => n,
        }
    }

    /// True when the query has ended: succeeded, failed or cancelled.
    pub fn is_final(&self) -> bool {
        matches!(self, State::Succeeded | State::Failed | State::Cancelled)
    }
}

/// The error of a query that failed or was cancelled, with Athena's reason.
pub fn ended_error(id: &str, state: &State, reason: Option<&str>) -> ConstructorError {
    let reason = reason
        .filter(|r| !r.is_empty())
        .unwrap_or("Athena gave no reason");
    err(format!("athena query {id} {}: {reason}", state.name()))
}

/// The error of a query that did not end before the timeout.
pub fn timeout_error(
    id: &str,
    timeout: Duration,
    state: &State,
    stopped: Result<(), ConstructorError>,
) -> ConstructorError {
    let stop = match stopped {
        Ok(()) => "it was stopped".to_string(),
        Err(e) => format!("the stop failed: {e}"),
    };
    err(format!(
        "athena query {id} did not end in {} s (state {}); {stop}",
        timeout.as_secs(),
        state.name()
    ))
}

/// The delay before status call number `attempt` + 1: 250 ms, doubled after
/// each call, at most 2 s.
pub fn poll_delay(attempt: u32) -> Duration {
    POLL_FIRST
        .saturating_mul(1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX))
        .min(POLL_MAX)
}

/// True when a first result page has a data row. The first row of the
/// result of a SELECT names the columns; it is not a data row. A row is that
/// header when its values are the column labels.
pub fn has_data_row(rows: &[Vec<Option<String>>], labels: &[String]) -> bool {
    match rows.first() {
        None => false,
        Some(first) => {
            let is_header = !labels.is_empty()
                && first.len() == labels.len()
                && first
                    .iter()
                    .zip(labels)
                    .all(|(v, l)| v.as_deref() == Some(l.as_str()));
            if is_header { rows.len() > 1 } else { true }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_query_wins_and_the_context_fills_an_empty_one() {
        assert_eq!(
            pick_query(Some("SELECT 2"), "SELECT 1").unwrap(),
            "SELECT 1"
        );
        assert_eq!(pick_query(Some("SELECT 2"), "").unwrap(), "SELECT 2");
        assert_eq!(pick_query(Some("SELECT 2"), "  ").unwrap(), "SELECT 2");
        let e = pick_query(None, "").unwrap_err().to_string();
        assert!(e.contains("query_text"), "{e}");
        assert!(pick_query(Some(" "), "").is_err());
    }

    #[test]
    fn the_timeout_is_one_second_or_more() {
        assert!(timeout(0).is_err());
        assert_eq!(timeout(30).unwrap(), Duration::from_secs(30));
    }

    #[test]
    fn the_output_location_is_an_s3_uri() {
        assert!(check_output_location("").is_ok());
        assert!(check_output_location("s3://b/athena/").is_ok());
        assert!(check_output_location("s3://b").is_ok());
        for bad in ["b/athena/", "s3://", "s3:///x", "https://b/x"] {
            assert!(check_output_location(bad).is_err(), "{bad} must be refused");
        }
        assert_eq!(
            split_s3_uri("s3://b/athena/id.csv"),
            Some(("b", "athena/id.csv"))
        );
        assert_eq!(split_s3_uri("s3://b"), Some(("b", "")));
    }

    #[test]
    fn the_states_are_read_and_ended_ones_are_final() {
        for name in [
            "QUEUED",
            "RUNNING",
            "SUCCEEDED",
            "FAILED",
            "CANCELLED",
            "NEW",
        ] {
            assert_eq!(State::from_name(name).name(), name);
        }
        assert!(!State::Queued.is_final());
        assert!(!State::Running.is_final());
        assert!(!State::Other("NEW".into()).is_final());
        assert!(State::Succeeded.is_final());
        assert!(State::Failed.is_final());
        assert!(State::Cancelled.is_final());
    }

    #[test]
    fn an_ended_query_fails_with_athenas_reason() {
        let e = ended_error("q1", &State::Failed, Some("TABLE_NOT_FOUND: t")).to_string();
        assert!(e.contains("q1 FAILED: TABLE_NOT_FOUND: t"), "{e}");
        let e = ended_error("q1", &State::Cancelled, None).to_string();
        assert!(e.contains("CANCELLED: Athena gave no reason"), "{e}");
    }

    #[test]
    fn the_poll_delay_doubles_up_to_two_seconds() {
        assert_eq!(poll_delay(0), Duration::from_millis(250));
        assert_eq!(poll_delay(1), Duration::from_millis(500));
        assert_eq!(poll_delay(2), Duration::from_secs(1));
        assert_eq!(poll_delay(3), Duration::from_secs(2));
        assert_eq!(poll_delay(40), Duration::from_secs(2));
    }

    fn row(values: &[&str]) -> Vec<Option<String>> {
        values.iter().map(|v| Some(v.to_string())).collect()
    }

    #[test]
    fn the_header_row_is_not_a_data_row() {
        let labels = vec!["id".to_string(), "name".to_string()];
        assert!(!has_data_row(&[], &labels));
        assert!(!has_data_row(&[row(&["id", "name"])], &labels));
        assert!(has_data_row(
            &[row(&["id", "name"]), row(&["2", "b"])],
            &labels
        ));
        // No header (for example SHOW TABLES): each row is data.
        assert!(has_data_row(&[row(&["orders"])], &["tab_name".into()]));
        // A NULL value is not a label.
        assert!(has_data_row(&[vec![None, Some("name".into())]], &labels));
    }
}
