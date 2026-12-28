/*
 *  Copyright 2025-2026 Colliery Software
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

//! The reports of the agent to the server: the result of a packet, and the
//! news that the agent cannot decode a packet.
//!
//! A report names the dispatch of its packet (`dispatch_id`). The server
//! takes it only for that dispatch, while the executor that dispatched the
//! task holds the claim (CLOACINA-A-0017 rules 1 to 4). Any replica can take
//! over the wait for it (CLOACINA-A-0023). So the agent tries a report again
//! until the server takes it, refuses it for good, or ends its wait
//! ([`report_outcome`], CLOACINA-T-1015, CLOACINA-T-1251). The caller acks the
//! push after that.

use std::time::{Duration, Instant};

use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentResultRequest, AgentUndecodableRequest,
};
use serde::Serialize;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, warn};

use crate::session::push::finish_and_ack;
use crate::session::{ApiKey, Session};

/// Why one POST of a report failed (CLOACINA-T-1015).
#[derive(Debug)]
enum PostError {
    /// The server will never accept this report: do not send it again.
    Permanent(String),
    /// The agent could not reach the server, or the server could not take
    /// the report now.
    Transient(String),
}

/// Whether a response status means "the server can never accept this
/// report". A 4xx is the server's answer to the report itself: a protocol
/// mismatch (400), a key of another tenant (403), a bad key (401). 408 and
/// 429 are the two 4xx that ask the client to come back.
fn is_permanent_status(status: reqwest::StatusCode) -> bool {
    status.is_client_error()
        && status != reqwest::StatusCode::REQUEST_TIMEOUT
        && status != reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// What the agent sends to the server about one packet: the result of its
/// work, or the news that it could not decode the packet.
pub(crate) trait PacketReport: Serialize {
    /// The route that takes it.
    const PATH: &'static str;
    /// What it is about, for the log.
    fn subject(&self) -> String;
}

impl PacketReport for AgentResultRequest {
    const PATH: &'static str = "/v1/agent/result";
    fn subject(&self) -> String {
        format!(
            "task {} ({})",
            self.task_execution_id,
            summarize_outcome(&self.outcome)
        )
    }
}

impl PacketReport for AgentUndecodableRequest {
    const PATH: &'static str = "/v1/agent/undecodable";
    fn subject(&self) -> String {
        format!("undecodable push {}", self.push_id)
    }
}

/// POSTs one report, one time, with a time limit on the whole request.
async fn post_result<R: PacketReport>(
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    req: &R,
    attempt_timeout: Duration,
) -> std::result::Result<(), PostError> {
    let resp = http
        .post(format!("{}{}", server, R::PATH))
        .bearer_auth(api_key.current())
        .timeout(attempt_timeout)
        .json(req)
        .send()
        .await
        .map_err(|e| PostError::Transient(e.to_string()))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    let message = format!("HTTP {}: {}", status.as_u16(), short(&body));
    if is_permanent_status(status) {
        Err(PostError::Permanent(message))
    } else {
        Err(PostError::Transient(message))
    }
}

/// Tell the server that this agent cannot decode a push, then ack it
/// (CLOACINA-T-1058).
///
/// The agent could not read the packet, so it has no task id for a report.
/// It names the push id, and the server finds the task in its own outbox row
/// and fails the dispatch. Before, a full agent acked such a push with no
/// report. An agent with a free slot did not ack and did not report. In both
/// cases the task waited until its time limit.
///
/// The agent tries the message again as it does a report. The agent does not
/// know the packet's time limit, so the tries continue for at least
/// [`ReportPolicy::min_window`]. Then the agent acks the push, whatever the
/// result, for the reasons that [`report_outcome`] gives. A server from
/// before the route answers 404. Then the agent acks the push and the task
/// waits until its time limit, as before.
pub(crate) fn spawn_undecodable(
    session: &Session,
    error: String,
    ack_tx: &mpsc::UnboundedSender<Message>,
    push_id: i64,
) {
    error!(
        push_id,
        error = %error,
        "cannot decode a pushed packet (a server of another version?); telling the server"
    );
    let Session {
        http,
        server,
        api_key,
        agent_id,
        ..
    } = session.clone();
    let ack_tx = ack_tx.clone();
    tokio::spawn(async move {
        let req = AgentUndecodableRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id,
            push_id,
            error,
            agent_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        };
        report_outcome(&http, &server, &api_key, &req, Instant::now()).await;
        finish_and_ack(&ack_tx, push_id);
    });
}

/// How the agent retries the POST of a report (CLOACINA-T-1015).
#[derive(Debug, Clone, Copy)]
struct ReportPolicy {
    /// Time limit of one POST.
    attempt_timeout: Duration,
    /// Wait before the second try; doubled after each failure.
    backoff_min: Duration,
    /// The longest wait between two tries.
    backoff_max: Duration,
    /// The agent keeps trying at least this long after the first failure,
    /// also when the server's wait should be over by then. A late report
    /// costs nothing (the server drops it), and the server may wait longer
    /// than the packet says.
    min_window: Duration,
}

impl Default for ReportPolicy {
    fn default() -> Self {
        Self {
            attempt_timeout: Duration::from_secs(15),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(15),
            min_window: Duration::from_secs(30),
        }
    }
}

/// What became of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReportDelivery {
    /// The server took it.
    Delivered,
    /// The server refused it for good (a 4xx). Not sent again.
    Rejected,
    /// Every try failed until the server's wait for the report was over.
    GaveUp,
}

/// When the server stops waiting for the report of a packet. That is the
/// packet's own time limit after the agent got it, plus the server's grace.
/// Add the late window, in which the server waits on for a packet that the
/// agent still holds (CLOACINA-T-1251). The server counts from the dispatch,
/// a moment before the agent got the packet. So this time is at or a little
/// past the server's end. The server drops a later report, and that costs
/// nothing. [`ReportPolicy::min_window`] is the floor under it.
pub(crate) fn server_wait_end(received_at: Instant, timeout_seconds: u32) -> Instant {
    received_at
        + Duration::from_secs(u64::from(timeout_seconds))
        + Duration::from_secs(cloacina_fleet_protocol::RESULT_WAIT_GRACE_SECONDS)
        + Duration::from_secs(cloacina_fleet_protocol::LATE_REPORT_WINDOW_SECONDS)
}

/// POST a report until the server takes it (CLOACINA-T-1015).
///
/// Before, the agent logged a failed POST and acked the packet. A server
/// restart, a database outage or a network error lost the result of work
/// that had ended. Then the task ran again after the server's result wait.
///
/// Now the agent tries again after a failure that can pass (network error,
/// time limit, 5xx, 408, 429). The wait between two tries doubles, up to
/// [`ReportPolicy::backoff_max`]. There is no fixed count of tries. In
/// CLOACINA-T-1251, 12 tries (about 2 min 20 s) lost each result of a
/// database outage of 11 minutes. The tries stop when the next one would
/// start after `server_gives_up_at`, and after the minimum window. After that
/// time the server has ended its wait, and a report changes nothing.
///
/// The agent does not try again a 4xx that refuses the report itself. The
/// task's slot holds the result during the tries, so an agent holds at most
/// its `max_concurrency` results.
///
/// The caller acks the packet after this returns, whatever the result. When
/// the tries end, the ack is still correct. The server's result wait has
/// ended, and its retry policy decides the next execution of the task. The
/// server would push an unacked row to this agent again. The agent would run
/// it again for a dispatch that the server gave up on, in addition to the
/// server's own retry.
///
/// While the tries continue, the push id stays in work. So the heartbeat
/// keeps its lease, and the agent ignores a re-push. The lease also tells
/// the server that the agent still holds a result, and the server waits on
/// for it.
pub(crate) async fn report_outcome<R: PacketReport>(
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    req: &R,
    server_gives_up_at: Instant,
) -> ReportDelivery {
    report_with_policy(
        http,
        server,
        api_key,
        req,
        server_gives_up_at,
        &ReportPolicy::default(),
    )
    .await
}

// Cognitive complexity 32 (limit 25), 4 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn report_with_policy<R: PacketReport>(
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    req: &R,
    server_gives_up_at: Instant,
    policy: &ReportPolicy,
) -> ReportDelivery {
    let subject = req.subject();
    let mut delay = policy.backoff_min;
    let mut stop_at: Option<Instant> = None;
    let mut attempt = 1u32;
    loop {
        let error = match post_result(http, server, api_key, req, policy.attempt_timeout).await {
            Ok(()) => {
                debug!(report = %subject, attempt, "result reported");
                return ReportDelivery::Delivered;
            }
            Err(PostError::Permanent(e)) => {
                error!(
                    report = %subject,
                    error = %e,
                    "the server rejected the result; not sent again"
                );
                return ReportDelivery::Rejected;
            }
            Err(PostError::Transient(e)) => e,
        };
        let now = Instant::now();
        let stop_at = *stop_at.get_or_insert(server_gives_up_at.max(now + policy.min_window));
        if now + delay > stop_at {
            error!(
                report = %subject,
                attempts = attempt,
                error = %error,
                "result not delivered; the server's wait for it is over"
            );
            return ReportDelivery::GaveUp;
        }
        warn!(
            report = %subject,
            attempt,
            retry_in_ms = delay.as_millis() as u64,
            error = %error,
            "result POST failed; trying again"
        );
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(policy.backoff_max);
        attempt += 1;
    }
}

/// The start of a response body, short enough for one log line.
fn short(s: &str) -> String {
    s.chars().take(300).collect()
}

/// The outcome in a few words, for the log.
pub(crate) fn summarize_outcome(o: &cloacina_fleet_protocol::AgentOutcome) -> String {
    match o {
        cloacina_fleet_protocol::AgentOutcome::Success { .. } => "success".into(),
        cloacina_fleet_protocol::AgentOutcome::Failure { classification, .. } => {
            format!("failure({:?})", classification)
        }
        cloacina_fleet_protocol::AgentOutcome::Refused { reason, .. } => {
            format!("refused({:?})", reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{a_report, result_server, session};
    use std::sync::atomic::Ordering;

    /// The real policy with the waits cut to milliseconds.
    fn fast_policy() -> ReportPolicy {
        ReportPolicy {
            attempt_timeout: Duration::from_secs(5),
            backoff_min: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
            min_window: Duration::from_secs(5),
        }
    }

    #[tokio::test]
    async fn result_post_is_retried_until_the_server_takes_it() {
        let (server, hits) = result_server(vec![503, 500, 200]).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            &ApiKey::new("key"),
            &a_report(),
            Instant::now() + Duration::from_secs(60),
            &fast_policy(),
        )
        .await;
        assert_eq!(got, ReportDelivery::Delivered);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn result_post_is_retried_when_the_server_is_not_reachable_yet() {
        // Port 1 of this host: nothing listens there, so each try is a
        // connection error (CLOACINA-T-1633). A port that the test binds
        // and frees can stay open in a child process that a different test
        // starts.
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            "http://127.0.0.1:1",
            &ApiKey::new("key"),
            &a_report(),
            Instant::now(),
            &ReportPolicy {
                min_window: Duration::from_millis(100),
                ..fast_policy()
            },
        )
        .await;
        assert_eq!(
            got,
            ReportDelivery::GaveUp,
            "tried for the window, then it gives up"
        );
    }

    #[tokio::test]
    async fn result_post_rejected_for_good_is_sent_one_time() {
        for status in [400u16, 401, 403] {
            let (server, hits) = result_server(vec![status]).await;
            let http = reqwest::Client::new();
            let got = report_with_policy(
                &http,
                &server,
                &ApiKey::new("key"),
                &a_report(),
                Instant::now() + Duration::from_secs(60),
                &fast_policy(),
            )
            .await;
            assert_eq!(got, ReportDelivery::Rejected, "status {status}");
            assert_eq!(hits.load(Ordering::SeqCst), 1, "status {status}");
        }
    }

    #[tokio::test]
    async fn result_post_stops_at_the_end_of_the_servers_wait() {
        let (server, hits) = result_server(vec![503]).await;
        let http = reqwest::Client::new();
        let started = Instant::now();
        let got = report_with_policy(
            &http,
            &server,
            &ApiKey::new("key"),
            &a_report(),
            Instant::now() + Duration::from_millis(300),
            &ReportPolicy {
                min_window: Duration::from_millis(10),
                ..fast_policy()
            },
        )
        .await;
        assert_eq!(got, ReportDelivery::GaveUp);
        assert!(hits.load(Ordering::SeqCst) > 5, "tried all along the wait");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn result_post_stops_when_the_server_has_given_up() {
        // The server's wait is over and the minimum window is shorter than
        // the next backoff: one try, no more.
        let (server, hits) = result_server(vec![503]).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            &ApiKey::new("key"),
            &a_report(),
            Instant::now(),
            &ReportPolicy {
                backoff_min: Duration::from_millis(50),
                min_window: Duration::from_millis(10),
                ..fast_policy()
            },
        )
        .await;
        assert_eq!(got, ReportDelivery::GaveUp);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn result_post_keeps_trying_for_the_minimum_window_after_the_wait_ended() {
        let (server, hits) = result_server(vec![503, 503, 200]).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            &ApiKey::new("key"),
            &a_report(),
            Instant::now(),
            &fast_policy(),
        )
        .await;
        assert_eq!(got, ReportDelivery::Delivered);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    /// CLOACINA-T-1251: a server can refuse results for longer than any fixed
    /// count of tries (a database outage of minutes). It gets the result when
    /// it takes results again, while its wait for the packet continues.
    #[tokio::test]
    async fn result_is_kept_until_the_servers_wait_is_over_not_for_a_count_of_tries() {
        let mut answers = vec![503u16; 30];
        answers.push(200);
        let (server, hits) = result_server(answers).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            &ApiKey::new("key"),
            &a_report(),
            Instant::now() + Duration::from_secs(60),
            &ReportPolicy {
                attempt_timeout: Duration::from_secs(5),
                backoff_min: Duration::from_millis(2),
                backoff_max: Duration::from_millis(5),
                min_window: Duration::from_secs(5),
            },
        )
        .await;
        assert_eq!(got, ReportDelivery::Delivered);
        assert_eq!(hits.load(Ordering::SeqCst), 31);
    }

    /// A server from before the route answers 404: the agent sends the
    /// message one time and acks the push.
    #[tokio::test]
    async fn an_agent_acks_an_undecodable_packet_when_the_server_has_no_route() {
        let (server, hits) = result_server(vec![404]).await;
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        spawn_undecodable(
            &session(&server),
            "deserialize WorkPacket JSON".into(),
            &ack_tx,
            1_058_020,
        );
        let ack = tokio::time::timeout(Duration::from_secs(5), ack_rx.recv())
            .await
            .expect("the ack comes")
            .expect("ack channel open");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        match ack {
            Message::Text(t) => assert!(t.contains("1058020"), "ack names the push id: {t}"),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn only_a_4xx_that_rejects_the_report_is_permanent() {
        use reqwest::StatusCode;
        for code in [400u16, 401, 403, 404, 409, 422] {
            assert!(
                is_permanent_status(StatusCode::from_u16(code).unwrap()),
                "{code}"
            );
        }
        for code in [408u16, 429, 500, 502, 503, 504] {
            assert!(
                !is_permanent_status(StatusCode::from_u16(code).unwrap()),
                "{code}"
            );
        }
    }

    #[test]
    fn default_report_policy_is_bounded_by_the_servers_wait() {
        let p = ReportPolicy::default();
        // The waits between the tries: 1, 2, 4, 8, then 15 s each.
        assert_eq!(p.backoff_min, Duration::from_secs(1));
        assert_eq!(p.backoff_max, Duration::from_secs(15));
        // CLOACINA-T-1251: the tries go on for the server's whole wait: the
        // limit, the grace and the late window (900 + 30 + 900 s here).
        let now = Instant::now();
        assert_eq!(
            server_wait_end(now, 900),
            now + Duration::from_secs(900 + 30 + 900)
        );
    }
}
