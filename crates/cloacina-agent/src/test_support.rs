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

//! Helpers of the unit tests of more than one module.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use cloacina::security::AgentKeyPool;
use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentResultRequest, ArtifactRef, WorkPacket,
};
use tokio::sync::Mutex as AsyncMutex;

use crate::session::Session;

pub(crate) fn tempdir() -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("cloacina-agent-test-{}", rand_suffix()));
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn rand_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .to_string()
}

pub(crate) fn empty_key_pool() -> Arc<AsyncMutex<AgentKeyPool>> {
    Arc::new(AsyncMutex::new(AgentKeyPool::new()))
}

/// A session of the agent `agent-a` with the key `key`, the triple
/// `any-triple`, one slot and nothing in flight.
pub(crate) fn session(server: &str) -> Session {
    Session {
        http: reqwest::Client::new(),
        server: server.to_string(),
        api_key: crate::session::ApiKey::new("key"),
        agent_id: "agent-a".into(),
        target_triple: "any-triple".into(),
        max_concurrency: 1,
        in_flight: Arc::new(AtomicU32::new(0)),
        cache_dir: Arc::new(tempdir()),
        key_pool: empty_key_pool(),
    }
}

pub(crate) fn pkt(triple: &str) -> WorkPacket {
    WorkPacket {
        protocol_version: AGENT_PROTOCOL_VERSION,
        task_execution_id: "t1".into(),
        workflow_execution_id: "w1".into(),
        task_name: "ns::task".into(),
        attempt: 1,
        context: serde_json::json!({}),
        artifact: ArtifactRef {
            digest: "deadbeef".into(),
            fetch_url: "/v1/agent/artifact/deadbeef".into(),
            build_target_triple: triple.into(),
        },
        timeout_seconds: 60,
        tenant_id: None,
        language: Some("rust".into()),
        wrapped_secrets: Vec::new(),
        secret_key_id: None,
        workflow_secret_refs: Vec::new(),
        dispatch_id: None,
        pool: None,
        cpu_millis: None,
        memory_bytes: None,
        inline: false,
        output_max_bytes: None,
    }
}

pub(crate) fn a_report() -> AgentResultRequest {
    AgentResultRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: "agent-a".into(),
        task_execution_id: "00000000-0000-0000-0000-000000000001".into(),
        attempt: 1,
        dispatch_id: Some("d1".into()),
        duration_ms: 1,
        outcome: cloacina_fleet_protocol::AgentOutcome::Success {
            context: serde_json::json!({}),
            removed_keys: Vec::new(),
        },
        output: None,
    }
}

/// A local HTTP server that answers each request with the next status of
/// `statuses` (the last one repeats) and counts the requests.
pub(crate) async fn result_server(statuses: Vec<u16>) -> (String, Arc<AtomicU32>) {
    let hits = Arc::new(AtomicU32::new(0));
    let counter = hits.clone();
    let url = answering_server(move |_| {
        let n = counter.fetch_add(1, Ordering::SeqCst) as usize;
        let status = statuses[n.min(statuses.len() - 1)];
        (status, r#"{"protocol_version":1}"#.to_string())
    })
    .await;
    (url, hits)
}

/// A local HTTP server that answers each request with the status and the JSON
/// body that `answer` gives for its text. Returns its URL.
pub(crate) async fn answering_server(
    answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let answer = answer.clone();
            tokio::spawn(async move {
                // Read the head and the body the head announces.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(read) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if read == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let want = text
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= head_end + 4 + want {
                            break;
                        }
                    }
                }
                let (status, body) = answer(&String::from_utf8_lossy(&buf));
                let resp = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}
