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

//! App-level live ops-metrics stream (CLOACI-T-0718; warm-up T-0774) —
//! parity port of `OpsMetricsProvider`: ONE `ops_metrics:global` delivery
//! subscription connected right after login, warm for the whole session, so
//! live pages never cold-start. The latest snapshot is a raw JSON value;
//! views pull the fields they show. Never reset on reconnect (stale-while-
//! revalidate, not a "down" flash); reset only when the connection changes.
//!
//! The server has stopped answering (CLOACINA-T-1542) when the socket closed
//! and no frame came for [`LOST_AFTER_MS`] after it: a reconnect that works
//! brings a frame well within that time. The health control of the top bar
//! shows that as a fault.

use futures_util::StreamExt;
use leptos::prelude::*;

use crate::auth::{client_for, use_auth};

/// How long the socket may stay closed, with no frame, before the server
/// counts as not answering. The loop reconnects 2 s after a close, and the
/// server sends a snapshot every 5 s.
pub const LOST_AFTER_MS: f64 = 10_000.0;

#[derive(Clone, Copy)]
struct OpsMetrics {
    latest: RwSignal<Option<serde_json::Value>>,
    lost: RwSignal<bool>,
}

/// Install the ops-metrics context + the per-connection subscription loop.
/// Call once under the auth guard (shell mount).
pub fn provide_ops_metrics() {
    let auth = use_auth();
    let latest = RwSignal::new(Option::<serde_json::Value>::None);
    let lost = RwSignal::new(false);
    // When the socket closed, with no frame since (ms since the epoch).
    let down_since = StoredValue::new(None::<f64>);
    provide_context(OpsMetrics { latest, lost });

    // Generation counter kills the previous loop when the active connection
    // changes (the React version keyed the effect on `client`).
    let generation = StoredValue::new(0u64);

    // Key the effect on the connection IDENTITY, not the whole connections
    // Vec (T-0941): metadata patches (the T-0803 whoami role resolve) used to
    // refire the effect and spawn a second subscriber. The server allows one
    // consumer per delivery recipient, so the old and new loops closed each
    // other's sockets in a ~2s ping-pong forever — the first metrics push
    // (5s cadence) never landed and every session's health tiles sat at
    // "connecting…".
    let conn_key = Memo::new(move |_| {
        auth.connection().map(|c| {
            (
                c.label.clone(),
                c.server_url.clone(),
                c.api_key.clone(),
                c.tenant.clone(),
            )
        })
    });

    Effect::new(move |_| {
        if conn_key.get().is_none() {
            latest.set(None);
            generation.update_value(|g| *g += 1);
            return;
        }
        // Untracked: the memo above is the only reactive dependency — reading
        // connection() tracked here would re-subscribe to the whole Vec.
        let Some(conn) = untrack(|| auth.connection()) else {
            return;
        };
        let my_gen = generation.with_value(|g| g + 1);
        generation.set_value(my_gen);
        latest.set(None); // new tenant → don't show the old tenant's snapshot
        down_since.set_value(None);
        lost.set(false);
        // Once a second: the socket has been closed too long.
        let watchdog = async move {
            loop {
                gloo_timers::future::TimeoutFuture::new(1_000).await;
                let gone = down_since
                    .get_value()
                    .is_some_and(|t| js_sys::Date::now() - t >= LOST_AFTER_MS);
                if gone && !lost.get_untracked() {
                    lost.set(true);
                }
            }
        };
        // Aborted on effect cleanup (CLOACINA-T-0952): a connection change
        // or logout closes the socket at once, not at the next frame.
        let stream_loop = async move {
            let Ok(client) = client_for(&conn) else {
                return;
            };
            // Reconnect at THIS level with the client-internal retry off
            // (T-0941): a superseded loop's only kill point is between
            // frames, and the internal reconnect kept a zombie socket
            // fighting its replacement indefinitely. One shot per stream —
            // a closed socket ends the stream and the generation checks
            // below retire the zombie for good.
            loop {
                let opts = cloacina_client::SubscribeOptions {
                    reconnect: false,
                    ..Default::default()
                };
                let stream = client.subscribe_delivery("ops_metrics:global", opts);
                let mut stream = std::pin::pin!(stream);
                while let Some(push) = stream.next().await {
                    if generation.with_value(|g| *g) != my_gen {
                        return; // superseded by a newer connection
                    }
                    let Ok(push) = push else { continue };
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&push.payload) {
                        down_since.set_value(None);
                        if lost.get_untracked() {
                            lost.set(false);
                        }
                        latest.set(Some(v));
                    }
                }
                if generation.with_value(|g| *g) != my_gen {
                    return;
                }
                // The socket closed. The first close of an outage starts it.
                if down_since.get_value().is_none() {
                    down_since.set_value(Some(js_sys::Date::now()));
                }
                gloo_timers::future::TimeoutFuture::new(2_000).await;
                if generation.with_value(|g| *g) != my_gen {
                    return;
                }
            }
        };
        crate::live::spawn_until_cleanup(async move {
            futures_util::future::join(stream_loop, watchdog).await;
        });
    });
}

fn ops() -> OpsMetrics {
    use_context::<OpsMetrics>().expect("OpsMetrics installed under the shell")
}

/// The latest ops snapshot (None only before the first frame after connect).
/// A closed socket keeps the last snapshot.
pub fn use_ops_metrics() -> RwSignal<Option<serde_json::Value>> {
    ops().latest
}

/// True while the server does not answer: the socket closed and no frame came
/// for [`LOST_AFTER_MS`].
pub fn use_ops_lost() -> Signal<bool> {
    ops().lost.into()
}
