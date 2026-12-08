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

//! COLLIERY-I-0138 / CLOACINA-T-0906 — `cloacina-provider-kafka`: the flagship first-party
//! NATIVE stream-accumulator provider.
//!
//! One member, `kafka_source` (`kind = accumulator, mode = stream`): a
//! loop-owning Kafka consumer configured by `#[config] broker/topic/group`,
//! bound once at load. Each Kafka message payload is yielded verbatim as one
//! boundary-JSON item into the computation-graph boundary channel — the
//! provider-shipped replacement for core's host-side `KafkaEventSource`
//! (`rdkafka` lives HERE, not in core).
//!
//! ## Blocking is safe here
//!
//! `source()` returns a synchronous iterator whose `next()` blocks on
//! `BaseConsumer::poll(POLL_TIMEOUT)`. The cloacina loader drives a native
//! stream via fidius `call_streaming`, whose cdylib bridge pumps the iterator
//! on a **dedicated OS thread** (bounded channel back to async land) — so the
//! blocking poll never touches the tokio executor.
//!
//! ## Keepalive / teardown
//!
//! On each poll timeout the iterator yields an **empty string** — the
//! stream-accumulator keepalive the host skips (see
//! `StreamAccumulatorObject::source`). The pump thread only observes a dropped
//! consumer when it sends, so the tick bounds idle-stream teardown to one
//! `POLL_TIMEOUT` instead of parking the thread (and the consumer) forever.
//!
//! ## Offsets
//!
//! The config field `commit` selects one of two modes (CLOACINA-T-1381).
//!
//! - `after_stored` (the default). The consumer commits nothing by itself
//!   (CLOACINA-T-1323). The host tells the source how many of its items it
//!   has stored; the source then commits, for each partition, the offset
//!   after the last of those items. So a message the host did not store is
//!   read again after a restart: at least once.
//! - `auto`. The auto-commit of librdkafka (`enable.auto.commit=true`): the
//!   consumer commits on its interval the offsets of the messages it gave,
//!   stored by the host or not. A message that was given and not stored when
//!   the host stops can be lost. The host refuses this mode where it stores
//!   at a checkpoint (a graph runner on an agent).
//!
//! Grants are ADVISORY (native = trusted, COLLIERY-I-0138 (e)) — the provider opens its
//! own network connection; there is no sandbox to grant egress through.

// The macro's wasm-guest glue paths are cfg'd out on the host build; rdkafka
// makes this crate native-only anyway (librdkafka has no wasm32-wasip2 target).
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg the workspace lint flags as
// unknown — benign (mirrors the loader's own allow; CLOACINA-T-0821).
#![allow(unexpected_cfgs)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cloacina_macros::{constructor, constructor_provider};

use rdkafka::config::ClientConfig;
use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer};
use rdkafka::message::Message;
use rdkafka::{Offset, TopicPartitionList};

/// The messages given to the host and not yet stored by it, oldest first:
/// the partition and the offset of each.
#[derive(Default)]
struct Given {
    positions: VecDeque<(i32, i64)>,
    /// How many items the host has stored.
    stored: u64,
}

impl Given {
    /// The host stored the first `count` items: take those not counted yet,
    /// and give the offset to commit for each partition (the offset after the
    /// last stored message).
    fn take_stored(&mut self, count: u64) -> HashMap<i32, i64> {
        let new = usize::try_from(count.saturating_sub(self.stored))
            .unwrap_or(usize::MAX)
            .min(self.positions.len());
        let mut next: HashMap<i32, i64> = HashMap::new();
        for (partition, offset) in self.positions.drain(..new) {
            let after = offset + 1;
            next.entry(partition)
                .and_modify(|o| *o = (*o).max(after))
                .or_insert(after);
        }
        self.stored += new as u64;
        next
    }
}

/// When the consumer's offsets are committed: the config field `commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OffsetCommit {
    /// Only what the host stored, from `durable(count)`.
    AfterStored,
    /// The auto-commit of librdkafka.
    Auto,
}

impl OffsetCommit {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "after_stored" => Ok(Self::AfterStored),
            "auto" => Ok(Self::Auto),
            other => Err(format!(
                "kafka_source: commit = \"{other}\" is not a commit mode: \
                 use \"after_stored\" (the default) or \"auto\""
            )),
        }
    }

    /// The value of `enable.auto.commit`.
    fn auto_commit(self) -> &'static str {
        match self {
            Self::AfterStored => "false",
            Self::Auto => "true",
        }
    }
}

/// How long one `poll` blocks before yielding the `""` keepalive tick. Bounds
/// idle-stream teardown latency (see module docs).
const POLL_TIMEOUT: Duration = Duration::from_secs(2);

/// Streams messages from a Kafka topic into the computation-graph boundary
/// channel. Each message payload is one boundary-JSON item, verbatim — the
/// producer side owns the event schema, exactly like core's old host-side
/// Kafka event source.
#[constructor(
    kind = accumulator,
    mode = stream,
    acked = true,
    name = "kafka_source",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Streams Kafka messages (one payload = one boundary event) from a configured broker/topic/group.",
    author = "CLOACI-T-0906"
)]
pub struct KafkaSource {
    /// Kafka bootstrap servers (e.g. `localhost:9092`). Bound once at load.
    #[config]
    broker: String,
    /// Topic to subscribe to.
    #[config]
    topic: String,
    /// Consumer group id (offset tracking / resume).
    #[config]
    group: String,
    /// When offsets are committed (CLOACINA-T-1381): `after_stored` commits
    /// only what the host stored; `auto` is the auto-commit of librdkafka.
    #[config(default = "after_stored")]
    commit: String,
}

impl KafkaSource {
    /// The ONLY thing the author writes for a stream accumulator: build the
    /// consumer from the bound config and return the poll-loop iterator, and
    /// the function the host tells how many items it stored. The iterator
    /// owns the consumer (an `-> impl Iterator` return can't borrow `&self`),
    /// so dropping the stream drops the consumer — clean teardown. The
    /// function holds the consumer weakly: after the stream is gone it does
    /// nothing.
    ///
    /// Consumer-creation or subscribe failure panics: fidius catches the panic
    /// at the stream-init FFI boundary and surfaces it as a clear load-time
    /// error (`CallError::Panic`), which is the fail-fast behavior a
    /// misconfigured provider should have.
    fn source_acked(
        &self,
    ) -> (
        impl Iterator<Item = String> + use<>,
        impl Fn(u64) + Send + Sync + use<>,
    ) {
        let mode = OffsetCommit::parse(&self.commit).unwrap_or_else(|e| panic!("{e}"));
        let consumer: BaseConsumer = ClientConfig::new()
            .set("bootstrap.servers", &self.broker)
            .set("group.id", &self.group)
            .set("enable.auto.commit", mode.auto_commit())
            .set("auto.offset.reset", "earliest")
            .create()
            .unwrap_or_else(|e| panic!("kafka_source: create consumer for '{}': {e}", self.broker));
        consumer
            .subscribe(&[self.topic.as_str()])
            .unwrap_or_else(|e| panic!("kafka_source: subscribe '{}': {e}", self.topic));
        let consumer = Arc::new(consumer);
        let given = Arc::new(Mutex::new(Given::default()));

        let committer = Arc::downgrade(&consumer);
        let stored = given.clone();
        let commit_topic = self.topic.clone();
        let durable = move |count: u64| {
            // `auto`: the consumer commits by itself.
            if mode == OffsetCommit::Auto {
                return;
            }
            let Some(consumer) = committer.upgrade() else {
                return;
            };
            let next = stored
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take_stored(count);
            if next.is_empty() {
                return;
            }
            let mut offsets = TopicPartitionList::new();
            for (partition, offset) in next {
                if let Err(e) =
                    offsets.add_partition_offset(&commit_topic, partition, Offset::Offset(offset))
                {
                    eprintln!("kafka_source[{commit_topic}]: offset of partition {partition}: {e}");
                }
            }
            if let Err(e) = consumer.commit(&offsets, CommitMode::Async) {
                eprintln!("kafka_source[{commit_topic}]: commit error (continuing): {e}");
            }
        };

        let topic = self.topic.clone();
        let items = std::iter::from_fn(move || {
            match consumer.poll(POLL_TIMEOUT) {
                // Message: its payload IS the boundary JSON (empty/absent
                // payloads degrade to the keepalive, i.e. are skipped).
                Some(Ok(msg)) => {
                    let item = msg
                        .payload()
                        .map(|p| String::from_utf8_lossy(p).into_owned())
                        .unwrap_or_default();
                    // `auto` commits no position from here: none is kept.
                    if !item.is_empty() && mode == OffsetCommit::AfterStored {
                        given
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .positions
                            .push_back((msg.partition(), msg.offset()));
                    }
                    Some(item)
                }
                // Transient consumer error: log to stderr (no tracing inside the
                // plugin) and keep the stream alive with a keepalive tick.
                Some(Err(e)) => {
                    eprintln!("kafka_source[{topic}]: poll error (continuing): {e}");
                    Some(String::new())
                }
                // Poll timeout: the keepalive tick (host skips it; bounds
                // idle teardown — see module docs).
                None => Some(String::new()),
            }
        });
        (items, durable)
    }
}

#[cfg(test)]
mod tests {
    use super::{Given, OffsetCommit};

    #[test]
    fn the_two_commit_modes_and_no_other() {
        let after_stored = OffsetCommit::parse("after_stored").unwrap();
        assert_eq!(after_stored.auto_commit(), "false");
        let auto = OffsetCommit::parse("auto").unwrap();
        assert_eq!(auto.auto_commit(), "true");
        let error = OffsetCommit::parse("always").unwrap_err();
        assert!(
            error.contains("\"always\"") && error.contains("after_stored"),
            "{error}"
        );
    }

    #[test]
    fn the_offset_after_the_last_stored_message_of_each_partition_is_committed() {
        let mut given = Given::default();
        given
            .positions
            .extend([(0, 10), (1, 4), (0, 11), (0, 12), (1, 5)]);
        // Three items stored: 10 and 11 of partition 0, 4 of partition 1.
        let next = given.take_stored(3);
        assert_eq!(next.get(&0), Some(&12));
        assert_eq!(next.get(&1), Some(&5));
        // The same count again commits nothing.
        assert!(given.take_stored(3).is_empty());
        // A count past what was given takes what there is.
        let next = given.take_stored(99);
        assert_eq!(next.get(&0), Some(&13));
        assert_eq!(next.get(&1), Some(&6));
        assert_eq!(given.stored, 5);
    }
}

// The provider suite shell (CLOACINA-A-0011): ONE stream-accumulator member behind
// one native cdylib — the `__ProviderStreamAccumulator` holder whose
// server-streaming `source` the loader drives via `call_streaming` (CLOACINA-T-0904).
constructor_provider!(
    name = "cloacina-provider-kafka",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    stream_accumulator = [KafkaSource],
);
