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

//! The push ids of the agent, and the ack of a push.
//!
//! Delivery is at least once (CLOACINA-A-0006). The agent is an idempotent
//! recipient (CLOACINA-A-0016 rule 3). One push id starts one worker. The
//! agent ignores a push of an id in work, and acks a push of an id done
//! lately again. The agent acks a push only when its work ends (CLOACINA-A-0016
//! rule 1), so the open outbox row marks the work in flight.

use anyhow::Result;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// How many finished push ids the agent remembers, to ack a late re-push
/// again without running it.
const DONE_PUSH_MEMORY: usize = 4096;

/// What the agent knows about one push id (CLOACINA-T-1011).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PushState {
    /// Not seen before: now marked as in work.
    New,
    /// A worker has this push in work. Do not start it again.
    InWork,
    /// This push finished, and the agent acked it. Ack it again, and do not
    /// run it.
    Done,
}

/// The push ids this agent has in work and the ones it finished lately.
///
/// Delivery is at-least-once (CLOACINA-A-0006, CLOACINA-A-0016): the server
/// pushes an outbox row again after a reconnect or a sweep. The agent acks a
/// row only when the work ends, so a long task sees its own packet again.
/// This registry makes the agent an idempotent recipient: one push id starts
/// one worker.
#[derive(Default)]
pub(crate) struct PushRegistry {
    in_work: std::collections::HashSet<i64>,
    done: std::collections::HashSet<i64>,
    done_order: std::collections::VecDeque<i64>,
}

impl PushRegistry {
    /// Record the arrival of a push. `New` marks the id as in work.
    pub(crate) fn begin(&mut self, id: i64) -> PushState {
        if self.in_work.contains(&id) {
            return PushState::InWork;
        }
        if self.done.contains(&id) {
            return PushState::Done;
        }
        self.in_work.insert(id);
        PushState::New
    }

    /// The work of this push ended and its ack is on the way.
    pub(crate) fn finish(&mut self, id: i64) {
        self.in_work.remove(&id);
        if self.done.insert(id) {
            self.done_order.push_back(id);
            while self.done_order.len() > DONE_PUSH_MEMORY {
                if let Some(old) = self.done_order.pop_front() {
                    self.done.remove(&old);
                }
            }
        }
    }

    /// The agent could not handle the push (a bad frame): forget it, so the
    /// agent handles a later push of the same id again.
    pub(crate) fn abandon(&mut self, id: i64) {
        self.in_work.remove(&id);
    }

    pub(crate) fn in_work_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.in_work.iter().copied().collect();
        ids.sort_unstable();
        ids
    }
}

/// Process-wide, so it outlives a WebSocket reconnect: the server pushes the
/// open rows again on each new connection.
pub(crate) fn push_registry() -> std::sync::MutexGuard<'static, PushRegistry> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<PushRegistry>> =
        std::sync::OnceLock::new();
    REGISTRY
        .get_or_init(|| std::sync::Mutex::new(PushRegistry::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Removes a push id from the registry when the frame handler fails before a
/// worker takes the push over.
pub(crate) struct PushGuard {
    id: i64,
    armed: bool,
}

impl PushGuard {
    pub(crate) fn new(id: i64) -> Self {
        Self { id, armed: true }
    }
    /// A worker (or an ack path) owns the push id now.
    pub(crate) fn hand_over(&mut self) {
        self.armed = false;
    }
}

impl Drop for PushGuard {
    fn drop(&mut self) {
        if self.armed {
            push_registry().abandon(self.id);
        }
    }
}

/// Mark the push as finished and queue its ack.
pub(crate) fn finish_and_ack(ack_tx: &mpsc::UnboundedSender<Message>, push_id: i64) {
    push_registry().finish(push_id);
    if let Ok(ack) = make_ack(push_id) {
        let _ = ack_tx.send(Message::Text(ack.into()));
    }
}

pub(crate) fn make_ack(id: i64) -> Result<String> {
    let v = serde_json::json!({
        "type": "ack",
        "protocol_version": cloacina::delivery::DELIVERY_PROTOCOL_VERSION,
        "id": id,
    });
    Ok(serde_json::to_string(&v)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_registry_starts_one_worker_per_push_id() {
        // CLOACINA-T-1011: a re-push of a packet in work is not a new start.
        let mut r = PushRegistry::default();
        assert_eq!(r.begin(7), PushState::New);
        assert_eq!(r.begin(7), PushState::InWork);
        assert_eq!(r.in_work_ids(), vec![7]);
        r.finish(7);
        assert!(r.in_work_ids().is_empty());
        assert_eq!(r.begin(7), PushState::Done);
    }

    #[test]
    fn push_registry_abandon_lets_the_push_start_again() {
        let mut r = PushRegistry::default();
        assert_eq!(r.begin(3), PushState::New);
        r.abandon(3);
        assert_eq!(r.begin(3), PushState::New);
    }

    #[test]
    fn push_registry_forgets_the_oldest_finished_ids() {
        let mut r = PushRegistry::default();
        for id in 0..(DONE_PUSH_MEMORY as i64 + 1) {
            assert_eq!(r.begin(id), PushState::New);
            r.finish(id);
        }
        assert_eq!(r.done.len(), DONE_PUSH_MEMORY);
        assert_eq!(r.begin(1), PushState::Done);
        // Id 0 was the oldest and is forgotten.
        assert_eq!(r.begin(0), PushState::New);
    }
}
