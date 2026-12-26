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

//! Consumer of the substrate delivery WebSocket
//! (`GET /v1/ws/delivery/{recipient}`).
//!
//! The protocol reference is the WebSocket Protocol page of the docs site.
//! The JSON Schemas are under `/schemas/ws/`. Delivery is at-least-once. This
//! stream drops a push whose row id it has yielded before. It acks a push
//! only when the consumer asks for the next item. If the consumer stops
//! before then, the row stays unacked and the server delivers it again.

use std::collections::HashSet;
use std::time::Duration;

use async_stream::try_stream;
use futures_util::{Stream, StreamExt};

pub use cloacina_api_types::delivery::DELIVERY_PROTOCOL_VERSION;
use cloacina_api_types::delivery::{ClientMessage, ServerMessage};

use crate::Client;
use crate::error::ClientError;

/// The WebSocket frames that the delivery protocol uses. [`socket::Socket`]
/// decodes them for each target. All other frames (pings, binary) are `Other`.
enum WsEvent {
    Text(String),
    /// The peer closed the socket. Holds the close code when the transport
    /// gives it.
    Close(Option<u16>),
    Other,
}

/// Socket transport for each target (CLOACINA-T-0932). The protocol loop below
/// is the same on each target. Only connect, next, send and sleep differ:
/// tokio-tungstenite on a native target, the browser WebSocket (gloo-net) on
/// wasm32.
#[cfg(not(target_arch = "wasm32"))]
mod socket {
    use super::WsEvent;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    pub struct Socket(
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    );

    impl Socket {
        pub async fn connect(url: &str) -> Result<Self, String> {
            let (socket, _resp) = tokio_tungstenite::connect_async(url)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Self(socket))
        }

        pub async fn next(&mut self) -> Option<Result<WsEvent, String>> {
            let msg = self.0.next().await?;
            Some(match msg {
                Ok(Message::Text(text)) => Ok(WsEvent::Text(text.to_string())),
                Ok(Message::Close(frame)) => Ok(WsEvent::Close(frame.map(|f| f.code.into()))),
                Ok(_) => Ok(WsEvent::Other),
                Err(e) => Err(e.to_string()),
            })
        }

        pub async fn send_text(&mut self, text: String) -> Result<(), String> {
            self.0
                .send(Message::Text(text.into()))
                .await
                .map_err(|e| e.to_string())
        }
    }

    pub async fn sleep(d: std::time::Duration) {
        tokio::time::sleep(d).await;
    }
}

#[cfg(target_arch = "wasm32")]
mod socket {
    use super::WsEvent;
    use futures_util::{SinkExt, StreamExt};
    use gloo_net::websocket::{Message, WebSocketError, futures::WebSocket};

    pub struct Socket(WebSocket);

    impl Socket {
        pub async fn connect(url: &str) -> Result<Self, String> {
            // gloo's open is synchronous (the browser connects in the
            // background); failures surface on the first read.
            WebSocket::open(url).map(Self).map_err(|e| e.to_string())
        }

        pub async fn next(&mut self) -> Option<Result<WsEvent, String>> {
            let msg = self.0.next().await?;
            Some(match msg {
                Ok(Message::Text(text)) => Ok(WsEvent::Text(text.to_string())),
                Ok(Message::Bytes(_)) => Ok(WsEvent::Other),
                // The browser API folds close into the error path; keep the
                // code so 4426 (protocol-version) stays terminal.
                Err(WebSocketError::ConnectionClose(ev)) => Ok(WsEvent::Close(Some(ev.code))),
                Err(e) => Err(e.to_string()),
            })
        }

        pub async fn send_text(&mut self, text: String) -> Result<(), String> {
            self.0
                .send(Message::Text(text.into()))
                .await
                .map_err(|e| e.to_string())
        }
    }

    pub async fn sleep(d: std::time::Duration) {
        gloo_timers::future::TimeoutFuture::new(d.as_millis() as u32).await;
    }
}

/// One decoded delivery push.
#[derive(Debug, Clone)]
pub struct DeliveryPush {
    /// The outbox row id. The stream drops a second push with the same id.
    /// It acks the id when the consumer asks for the next item.
    pub id: i64,
    /// The payload kind that the producer sets (e.g. `execution_event`).
    pub kind: String,
    /// The recipient that the pushed row names, for example `agent:<id>`.
    pub recipient: String,
    /// The tenant of the pushed row, or `None` for a row of no tenant.
    pub tenant_id: Option<String>,
    /// The decoded payload bytes. The wire carries them as base64.
    pub payload: Vec<u8>,
}

/// Options for [`Client::subscribe_delivery`].
#[derive(Debug, Clone)]
pub struct SubscribeOptions {
    /// Reconnect when the socket closes or fails (default true). A close
    /// with code 4426 ends the stream with an error in all cases.
    pub reconnect: bool,
    /// The first reconnect backoff (default 100ms). It doubles at each
    /// reconnect, up to the maximum, and goes back to this value after a
    /// frame arrives.
    pub reconnect_initial: Duration,
    /// The maximum reconnect backoff (default 30s).
    pub reconnect_max: Duration,
}

impl Default for SubscribeOptions {
    fn default() -> Self {
        Self {
            reconnect: true,
            reconnect_initial: Duration::from_millis(100),
            reconnect_max: Duration::from_secs(30),
        }
    }
}

fn ws_base(server: &str) -> Result<String, ClientError> {
    if let Some(rest) = server.strip_prefix("https://") {
        Ok(format!("wss://{rest}"))
    } else if let Some(rest) = server.strip_prefix("http://") {
        Ok(format!("ws://{rest}"))
    } else {
        Err(ClientError::Config(format!(
            "server must start with http:// or https:// (got {server})"
        )))
    }
}

/// The URL with no query, for error text. The query of the delivery WebSocket
/// URL is `?token=<ticket>`, a credential (CLOACINA-T-1040).
fn without_query(url: &str) -> &str {
    url.split_once('?').map_or(url, |(base, _)| base)
}

pub(crate) fn subscribe_delivery(
    client: Client,
    recipient: String,
    options: SubscribeOptions,
) -> impl Stream<Item = Result<DeliveryPush, ClientError>> {
    try_stream! {
        let base = ws_base(client.server())?;
        let mut seen: HashSet<i64> = HashSet::new();
        let mut backoff = options.reconnect_initial;

        loop {
            // Tickets are single-use — mint a fresh one per connection.
            let ticket = client.create_ws_ticket().await?.ticket;
            let url = format!(
                "{base}/v1/ws/delivery/{}?token={}",
                urlencoding::encode(&recipient),
                urlencoding::encode(&ticket),
            );

            let mut socket = socket::Socket::connect(&url)
                .await
                .map_err(|e| {
                    ClientError::Ws(format!("connect failed for {}: {e}", without_query(&url)))
                })?;

            // Declare our protocol version; an incompatible server closes
            // with 4426, which we surface as a terminal error below.
            let hello = serde_json::to_string(&ClientMessage::Hello {
                protocol_version: DELIVERY_PROTOCOL_VERSION,
                since_id: None,
            })
            .expect("hello serializes");
            socket
                .send_text(hello)
                .await
                .map_err(|e| ClientError::Ws(format!("hello send failed: {e}")))?;

            let mut close_code: Option<u16> = None;

            while let Some(msg) = socket.next().await {
                let msg = match msg {
                    Ok(m) => m,
                    Err(e) => {
                        if !options.reconnect {
                            Err(ClientError::Ws(format!("recv error: {e}")))?;
                        }
                        break;
                    }
                };
                match msg {
                    WsEvent::Text(text) => {
                        let frame: ServerMessage = match serde_json::from_str(&text) {
                            Ok(f) => f,
                            Err(_) => continue, // tolerate unknown frames
                        };
                        if let ServerMessage::Push { id, kind, recipient: r, tenant_id, .. } = &frame {
                            let payload = frame
                                .decode_push_payload()
                                .map_err(|e| ClientError::Ws(format!("bad push payload: {e}")))?;
                            let push = DeliveryPush {
                                id: *id,
                                kind: kind.clone(),
                                recipient: r.clone(),
                                tenant_id: tenant_id.clone(),
                                payload,
                            };
                            let fresh = seen.insert(push.id);
                            let ack_id = push.id;
                            if fresh {
                                yield push;
                            }
                            // Ack after yield: a consumer crash before
                            // processing leaves the row unacked.
                            let ack = serde_json::to_string(&ClientMessage::Ack {
                                protocol_version: DELIVERY_PROTOCOL_VERSION,
                                id: ack_id,
                            })
                            .expect("ack serializes");
                            if socket.send_text(ack).await.is_err() {
                                break;
                            }
                        }
                        backoff = options.reconnect_initial;
                    }
                    WsEvent::Close(code) => {
                        close_code = code;
                        break;
                    }
                    WsEvent::Other => {}
                }
            }

            // 4426 = unsupported protocol_version — reconnecting cannot help.
            if close_code == Some(4426) {
                Err(ClientError::ProtocolVersion {
                    client_version: DELIVERY_PROTOCOL_VERSION,
                })?;
            }
            if !options.reconnect {
                break;
            }
            socket::sleep(backoff).await;
            backoff = (backoff * 2).min(options.reconnect_max);
        }
    }
}

pub(crate) fn follow_execution_events(
    client: Client,
    execution_id: String,
    options: SubscribeOptions,
) -> impl Stream<Item = Result<serde_json::Value, ClientError>> {
    try_stream! {
        let recipient = format!("exec_events:{execution_id}");
        let stream = subscribe_delivery(client, recipient, options);
        let mut stream = std::pin::pin!(stream);
        while let Some(push) = stream.next().await {
            let push = push?;
            let event: serde_json::Value = serde_json::from_slice(&push.payload)
                .map_err(|e| ClientError::Ws(format!("push payload is not JSON: {e}")))?;
            yield event;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::without_query;

    #[test]
    fn without_query_removes_the_ticket() {
        let url = "wss://api.example.com/v1/ws/delivery/exec_events%3Aabc?token=tk-secret";
        let shown = without_query(url);
        assert_eq!(
            shown,
            "wss://api.example.com/v1/ws/delivery/exec_events%3Aabc"
        );
        assert!(!shown.contains("tk-secret"));
        assert_eq!(
            without_query("ws://localhost:8080/x"),
            "ws://localhost:8080/x"
        );
    }
}
