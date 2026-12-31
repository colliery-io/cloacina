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

//! A Docker daemon for tests (CLOACINA-T-1761): a TCP listener of the test that
//! keeps its containers in memory. It has the calls that the actuator makes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::docker::BollardOps;

/// One container: the body of its create, and whether it runs.
#[derive(Clone)]
pub(super) struct FakeContainer {
    pub(super) body: Value,
    pub(super) running: bool,
}

type Containers = Arc<Mutex<BTreeMap<String, FakeContainer>>>;

/// The daemon. It stops with the runtime of the test.
pub(super) struct FakeDaemon {
    port: u16,
    pub(super) containers: Containers,
}

impl FakeDaemon {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let containers = Containers::default();
        let state = containers.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, state.clone()));
            }
        });
        Self { port, containers }
    }

    /// The client of the server of `deployment`.
    pub(super) fn ops(&self, deployment: &str) -> Arc<BollardOps> {
        let docker = super::docker_host::DockerEndpoint::Tcp(format!("127.0.0.1:{}", self.port))
            .connect()
            .unwrap();
        Arc::new(BollardOps::new(docker, deployment.to_string()))
    }

    /// The ids of the containers that have the label `key` with `value`.
    pub(super) fn with_label(&self, key: &str, value: &str) -> Vec<String> {
        self.containers
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, c)| c.body["Labels"][key] == value)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The container `id` ends by itself.
    pub(super) fn end(&self, id: &str) {
        self.containers.lock().unwrap().get_mut(id).unwrap().running = false;
    }
}

/// Answers one request, then closes the connection.
async fn serve(mut stream: TcpStream, containers: Containers) {
    let mut request = Vec::new();
    let head = loop {
        if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        let mut buffer = [0u8; 4096];
        match stream.read(&mut buffer).await {
            Ok(n) if n > 0 => request.extend_from_slice(&buffer[..n]),
            _ => return,
        }
    };
    let text = String::from_utf8(request[..head].to_vec()).unwrap();
    let length = text
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.trim().parse().unwrap());
    while request.len() < head + length {
        let mut buffer = [0u8; 4096];
        match stream.read(&mut buffer).await {
            Ok(n) if n > 0 => request.extend_from_slice(&buffer[..n]),
            _ => return,
        }
    }
    let mut words = text.split_whitespace();
    let (method, target) = (words.next().unwrap(), words.next().unwrap());
    let (status, body) = answer(method, target, &request[head..], &containers);
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let answer = format!(
        "HTTP/1.1 {status} x\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(answer.as_bytes()).await;
}

fn answer(method: &str, target: &str, body: &[u8], containers: &Containers) -> (u16, Value) {
    let url = url::Url::parse(&format!("http://daemon{target}")).unwrap();
    let path: Vec<&str> = url
        .path_segments()
        .unwrap()
        .skip_while(|s| *s != "containers")
        .skip(1)
        .collect();
    let mut containers = containers.lock().unwrap();
    match (method, path.as_slice()) {
        ("GET", ["json"]) => {
            let query = |key: &str| {
                url.query_pairs()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())
            };
            let all = query("all").as_deref() == Some("true");
            let filters: Value = serde_json::from_str(&query("filters").unwrap()).unwrap();
            let labels = filters["label"].as_array().unwrap();
            let list = containers
                .iter()
                .filter(|(_, c)| all || c.running)
                .filter(|(_, c)| {
                    labels.iter().all(|l| {
                        let (key, value) = l.as_str().unwrap().split_once('=').unwrap();
                        c.body["Labels"][key] == value
                    })
                })
                .map(|(id, c)| {
                    json!({
                        "Id": id,
                        "Labels": c.body["Labels"],
                        "State": if c.running { "running" } else { "exited" },
                    })
                })
                .collect();
            (200, Value::Array(list))
        }
        ("POST", ["create"]) => {
            let id = format!("c{}", containers.len() + 1);
            let body = serde_json::from_slice(body).unwrap();
            let running = false;
            containers.insert(id.clone(), FakeContainer { body, running });
            (201, json!({ "Id": id, "Warnings": [] }))
        }
        ("GET", [id, "json"]) => match containers.get(*id) {
            Some(c) => (
                200,
                json!({
                    "Id": id,
                    "State": { "ExitCode": 0, "OOMKilled": false },
                    "Config": { "Env": c.body["Env"] },
                    "HostConfig": { "NetworkMode": c.body["HostConfig"]["NetworkMode"] },
                }),
            ),
            None => (404, json!({ "message": "no such container" })),
        },
        ("POST", [id, "start"]) => {
            containers.get_mut(*id).unwrap().running = true;
            (204, Value::Null)
        }
        ("POST", [id, "stop"]) => {
            containers.get_mut(*id).unwrap().running = false;
            (204, Value::Null)
        }
        // The entry stays with no labels, so that an id is not used again.
        ("DELETE", [id]) => {
            let gone = FakeContainer {
                body: Value::Null,
                running: false,
            };
            containers.insert(id.to_string(), gone);
            (204, Value::Null)
        }
        other => panic!("a call that the fake daemon does not have: {other:?}"),
    }
}
