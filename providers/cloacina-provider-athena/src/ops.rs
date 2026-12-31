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

//! The Athena calls of the members. Each function takes a client, so a test
//! can give its own.
//!
//! The client comes from the SDK's default chain (COLLIERY-I-0697, A2): the
//! region, the credentials and the endpoint are found as the AWS SDK finds
//! them (environment, workload identity, profile, instance metadata). This
//! crate reads no credential variable itself.
//!
//! `new_client` and `client` are the same as in `cloacina-provider-s3`, for
//! the Athena client. There is no shared AWS crate yet.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use aws_sdk_athena::Client;
use aws_sdk_athena::types::{QueryExecutionContext, ResultConfiguration};
use aws_smithy_types::error::display::DisplayErrorContext;
use cloacina_constructor_contract::ConstructorError;

use crate::spec::{self, State};

fn athena_error(what: &str, e: impl std::error::Error) -> ConstructorError {
    ConstructorError::msg(format!("athena {what}: {}", DisplayErrorContext(e)))
}

/// A new client. `region` and `endpoint` empty: the default chain decides.
pub async fn new_client(region: &str, endpoint: &str) -> Client {
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
    if !region.is_empty() {
        loader = loader.region(aws_config::Region::new(region.to_string()));
    }
    if !endpoint.is_empty() {
        loader = loader.endpoint_url(endpoint);
    }
    Client::new(&loader.load().await)
}

/// The client of a `region` and `endpoint`, made once for each tokio runtime
/// of the provider load. A client keeps connections that live on the runtime
/// that opened them. The host can stop that runtime, and the next call starts a
/// new one, so the runtime is a part of the key (CLOACINA-T-1407). The SDK caches and refreshes the credentials inside it, so a member does not
/// ask the chain (or STS, under workload identity) on each call.
pub async fn client(region: &str, endpoint: &str) -> Client {
    type Key = (tokio::runtime::Id, String, String);
    static CLIENTS: OnceLock<Mutex<HashMap<Key, Client>>> = OnceLock::new();
    let map = CLIENTS.get_or_init(Default::default);
    let runtime = tokio::runtime::Handle::current().id();
    let key = (runtime, region.to_string(), endpoint.to_string());
    if let Some(c) = map.lock().unwrap().get(&key) {
        return c.clone();
    }
    let c = new_client(region, endpoint).await;
    map.lock().unwrap().entry(key).or_insert(c).clone()
}

/// What runs a query: the query text and where it runs.
#[derive(Debug, Clone, Default)]
pub struct Query<'a> {
    pub sql: &'a str,
    /// Empty: the workgroup `primary`.
    pub workgroup: &'a str,
    /// Empty: the query names its database, or Athena uses `default`.
    pub database: &'a str,
    /// Empty: the output location of the workgroup.
    pub output_location: &'a str,
}

/// Starts a query. Gives its id.
pub async fn start(client: &Client, q: &Query<'_>) -> Result<String, ConstructorError> {
    let mut req = client.start_query_execution().query_string(q.sql);
    if !q.workgroup.is_empty() {
        req = req.work_group(q.workgroup);
    }
    if !q.database.is_empty() {
        req = req.query_execution_context(
            QueryExecutionContext::builder()
                .database(q.database)
                .build(),
        );
    }
    if !q.output_location.is_empty() {
        req = req.result_configuration(
            ResultConfiguration::builder()
                .output_location(q.output_location)
                .build(),
        );
    }
    let out = req
        .send()
        .await
        .map_err(|e| athena_error("start_query_execution", e))?;
    out.query_execution_id()
        .map(str::to_string)
        .ok_or_else(|| ConstructorError::msg("athena start_query_execution gave no query id"))
}

/// The status of a query at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub state: State,
    /// Athena's reason for the state: the error message of a failed query,
    /// else the state change reason.
    pub reason: Option<String>,
    pub data_scanned_bytes: Option<i64>,
    /// The S3 URI of the result file.
    pub output_location: Option<String>,
}

/// The two calls the wait loop needs, so a test can give its own.
pub trait Executions {
    fn snapshot(&self, id: &str)
    -> impl Future<Output = Result<Snapshot, ConstructorError>> + Send;
    fn stop(&self, id: &str) -> impl Future<Output = Result<(), ConstructorError>> + Send;
}

impl Executions for Client {
    async fn snapshot(&self, id: &str) -> Result<Snapshot, ConstructorError> {
        let out = self
            .get_query_execution()
            .query_execution_id(id)
            .send()
            .await
            .map_err(|e| athena_error(&format!("get_query_execution {id}"), e))?;
        let qe = out
            .query_execution()
            .ok_or_else(|| ConstructorError::msg(format!("athena query {id}: no execution")))?;
        let status = qe.status();
        let state = status
            .and_then(|s| s.state())
            .map(|s| State::from_name(s.as_str()))
            .unwrap_or_else(|| State::Other("UNKNOWN".into()));
        let reason = status.and_then(|s| {
            s.athena_error()
                .and_then(|a| a.error_message())
                .or(s.state_change_reason())
                .map(str::to_string)
        });
        Ok(Snapshot {
            state,
            reason,
            data_scanned_bytes: qe.statistics().and_then(|s| s.data_scanned_in_bytes()),
            output_location: qe
                .result_configuration()
                .and_then(|r| r.output_location())
                .map(str::to_string),
        })
    }

    async fn stop(&self, id: &str) -> Result<(), ConstructorError> {
        self.stop_query_execution()
            .query_execution_id(id)
            .send()
            .await
            .map_err(|e| athena_error(&format!("stop_query_execution {id}"), e))?;
        Ok(())
    }
}

/// Waits until query `id` ends. Gives the last status of a query that
/// succeeded. A failed or cancelled query is an error with Athena's reason.
/// When `timeout` passes first, the query is stopped and the call fails.
pub async fn wait<E: Executions>(
    executions: &E,
    id: &str,
    timeout: Duration,
) -> Result<Snapshot, ConstructorError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut attempt = 0;
    loop {
        let snap = executions.snapshot(id).await?;
        match snap.state {
            State::Succeeded => return Ok(snap),
            State::Failed | State::Cancelled => {
                return Err(spec::ended_error(id, &snap.state, snap.reason.as_deref()));
            }
            _ => {}
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let stopped = executions.stop(id).await;
            return Err(spec::timeout_error(id, timeout, &snap.state, stopped));
        }
        tokio::time::sleep(spec::poll_delay(attempt).min(deadline - now)).await;
        attempt += 1;
    }
}

/// Reads the first page of the result of query `id`, at most `max_rows`
/// rows. Gives the rows and the column labels.
pub async fn first_page(
    client: &Client,
    id: &str,
    max_rows: i32,
) -> Result<(Vec<Vec<Option<String>>>, Vec<String>), ConstructorError> {
    let out = client
        .get_query_results()
        .query_execution_id(id)
        .max_results(max_rows)
        .send()
        .await
        .map_err(|e| athena_error(&format!("get_query_results {id}"), e))?;
    let Some(rs) = out.result_set() else {
        return Ok((Vec::new(), Vec::new()));
    };
    let rows = rs
        .rows()
        .iter()
        .map(|r| {
            r.data()
                .iter()
                .map(|d| d.var_char_value().map(str::to_string))
                .collect()
        })
        .collect();
    let labels = rs
        .result_set_metadata()
        .map(|m| {
            m.column_info()
                .iter()
                .map(|c| c.label().unwrap_or(c.name()).to_string())
                .collect()
        })
        .unwrap_or_default();
    Ok((rows, labels))
}

/// What a member puts in the context about a query that succeeded.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub id: String,
    pub state: String,
    pub data_scanned_bytes: i64,
    /// The S3 URI of the result file, or empty when Athena gave none.
    pub result_location: String,
    pub result_bucket: String,
    pub result_key: String,
}

impl Done {
    pub fn new(id: String, snap: &Snapshot) -> Done {
        let location = snap.output_location.clone().unwrap_or_default();
        let (bucket, key) = spec::split_s3_uri(&location).unwrap_or(("", ""));
        Done {
            id,
            state: snap.state.name().to_string(),
            data_scanned_bytes: snap.data_scanned_bytes.unwrap_or(0),
            result_bucket: bucket.to_string(),
            result_key: key.to_string(),
            result_location: location,
        }
    }
}

/// Starts a query and waits for it (`wait`).
pub async fn run(
    client: &Client,
    q: &Query<'_>,
    timeout: Duration,
) -> Result<Done, ConstructorError> {
    spec::check_output_location(q.output_location)?;
    let id = start(client, q).await?;
    let snap = wait(client, &id, timeout).await?;
    Ok(Done::new(id, &snap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Gives the states in order, then the last one again; counts the stops.
    struct Fake {
        states: Vec<State>,
        calls: AtomicUsize,
        stops: AtomicUsize,
    }

    impl Fake {
        fn new(states: Vec<State>) -> Fake {
            Fake {
                states,
                calls: AtomicUsize::new(0),
                stops: AtomicUsize::new(0),
            }
        }
    }

    impl Executions for Fake {
        async fn snapshot(&self, _id: &str) -> Result<Snapshot, ConstructorError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let state = self.states[n.min(self.states.len() - 1)].clone();
            Ok(Snapshot {
                reason: matches!(state, State::Failed).then(|| "TABLE_NOT_FOUND: t".into()),
                state,
                data_scanned_bytes: Some(42),
                output_location: Some("s3://b/athena/q.csv".into()),
            })
        }

        async fn stop(&self, _id: &str) -> Result<(), ConstructorError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn wait_gives_the_status_of_a_query_that_succeeded() {
        let fake = Fake::new(vec![State::Queued, State::Running, State::Succeeded]);
        let snap = wait(&fake, "q", Duration::from_secs(60)).await.unwrap();
        assert_eq!(snap.state, State::Succeeded);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 3);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
        let done = Done::new("q".into(), &snap);
        assert_eq!(done.result_bucket, "b");
        assert_eq!(done.result_key, "athena/q.csv");
        assert_eq!(done.data_scanned_bytes, 42);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_query_fails_with_its_reason() {
        let fake = Fake::new(vec![State::Running, State::Failed]);
        let e = wait(&fake, "q", Duration::from_secs(60))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("q FAILED: TABLE_NOT_FOUND: t"), "{e}");
        let fake = Fake::new(vec![State::Cancelled]);
        let e = wait(&fake, "q", Duration::from_secs(60))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("q CANCELLED"), "{e}");
    }

    #[tokio::test(start_paused = true)]
    async fn wait_stops_a_query_that_runs_past_the_timeout() {
        let fake = Fake::new(vec![State::Running]);
        let start = tokio::time::Instant::now();
        let e = wait(&fake, "q", Duration::from_secs(5))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("did not end in 5 s (state RUNNING); it was stopped"),
            "{e}"
        );
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        // The last sleep is cut at the deadline: the wait takes 5 s.
        assert_eq!(start.elapsed(), Duration::from_secs(5));
    }

    /// CLOACINA-T-1407: a client keeps connections that live on the runtime
    /// that opened them, so each runtime gets its own client.
    #[test]
    fn each_runtime_gets_its_own_client() {
        fn on_a_new_runtime() -> (Client, Client) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            // Makes clients only: no call goes to this endpoint.
            let make = || client("us-east-1", "https://192.0.2.10:1407");
            rt.block_on(async { (make().await, make().await) })
        }
        // The clones of one client share their config.
        let (a1, a2) = on_a_new_runtime();
        assert!(
            std::ptr::eq(a1.config(), a2.config()),
            "one client for one runtime"
        );
        let (b1, _) = on_a_new_runtime();
        assert!(
            !std::ptr::eq(a1.config(), b1.config()),
            "a new runtime gets a new client"
        );
    }
}
