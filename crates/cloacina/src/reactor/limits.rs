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

//! The size limits of a reactor (CLOACINA-T-1327), wherever it runs
//! (CLOACINA-T-1380).
//!
//! A reactor reacts to small pushed values. Large data goes in as a pointer.
//! This module is the one definition of the limits, their defaults and their
//! checks. Each [`ComputationGraphScheduler`] starts with
//! [`ReactorLimits::DEFAULT`]:
//!
//! - A graph runner on an agent has the limits of its start: the server
//!   sends its `--reactor-*` settings.
//! - A server with `--single-trust` gives its own scheduler the same
//!   settings.
//! - Embedded use changes them with
//!   [`ComputationGraphScheduler::with_limits`].
//!
//! The accumulators and the reactor of the scheduler apply the value limit
//! and the queue cap. [`CheckpointWatch`] checks the checkpoint sizes. A graph
//! runner asks it before it gives a checkpoint to the agent. A scheduler with
//! a database asks it before each write of the rows of the reactor
//! (`crate::reactor::state_store::LimitedStateStore`).
//!
//! [`ComputationGraphScheduler`]: crate::computation_graph::scheduler::ComputationGraphScheduler
//! [`ComputationGraphScheduler::with_limits`]: crate::computation_graph::scheduler::ComputationGraphScheduler::with_limits

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::reactor::state_store::StateSnapshot;

/// Default limit on one value: 8 KiB.
pub const DEFAULT_REACTOR_VALUE_MAX_BYTES: u64 = 8 * 1024;
/// Default warning size of a checkpoint: 64 KiB.
pub const DEFAULT_REACTOR_CHECKPOINT_WARN_BYTES: u64 = 64 * 1024;
/// Default largest checkpoint: 256 KiB.
pub const DEFAULT_REACTOR_CHECKPOINT_MAX_BYTES: u64 = 256 * 1024;
/// Default cap of the queue of a `sequential` reactor: 1 MiB.
pub const DEFAULT_REACTOR_QUEUE_MAX_BYTES: u64 = 1024 * 1024;

/// How to raise the value limit: the text that a log line and an error give.
pub(crate) const VALUE_SETTING: &str =
    "`--reactor-value-max-bytes` on a server, `ReactorLimits::value_max_bytes` in embedded use";
/// How to raise the checkpoint maximum.
pub(crate) const CHECKPOINT_MAX_SETTING: &str = "`--reactor-checkpoint-max-bytes` on a server,      `ReactorLimits::checkpoint_max_bytes` in embedded use";
/// How to raise the checkpoint warning size.
pub(crate) const CHECKPOINT_WARN_SETTING: &str = "`--reactor-checkpoint-warn-bytes` on a server,      `ReactorLimits::checkpoint_warn_bytes` in embedded use";

/// The size limits of one reactor. A value of 0 turns that limit off. A
/// field that is absent in JSON has its default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReactorLimits {
    /// The most bytes of one value into an accumulator, and of one value an
    /// accumulator gives its reactor.
    pub value_max_bytes: u64,
    /// The host logs and counts a checkpoint larger than this, and still
    /// stores it.
    pub checkpoint_warn_bytes: u64,
    /// The host does not store a checkpoint larger than this.
    pub checkpoint_max_bytes: u64,
    /// The most bytes of values in the queue of a `sequential` reactor.
    pub queue_max_bytes: u64,
}

impl Default for ReactorLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How the size of a checkpoint stands to the limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointSize {
    /// Within the warning size.
    Within,
    /// Over the warning size: sent.
    OverWarn,
    /// Over the maximum: not sent.
    OverMax,
}

impl ReactorLimits {
    /// The limits of a reactor when no setting gives them: on a server, on an
    /// agent and in embedded use.
    pub const DEFAULT: Self = Self {
        value_max_bytes: DEFAULT_REACTOR_VALUE_MAX_BYTES,
        checkpoint_warn_bytes: DEFAULT_REACTOR_CHECKPOINT_WARN_BYTES,
        checkpoint_max_bytes: DEFAULT_REACTOR_CHECKPOINT_MAX_BYTES,
        queue_max_bytes: DEFAULT_REACTOR_QUEUE_MAX_BYTES,
    };

    /// No limit.
    pub const OFF: Self = Self {
        value_max_bytes: 0,
        checkpoint_warn_bytes: 0,
        checkpoint_max_bytes: 0,
        queue_max_bytes: 0,
    };

    /// Whether a value of `bytes` is over the value limit.
    pub fn value_is_over(&self, bytes: usize) -> bool {
        over(bytes, self.value_max_bytes)
    }

    /// Where a checkpoint of `bytes` stands. `bytes` is the size of the
    /// state without the queue of a `sequential` reactor.
    pub fn checkpoint_size(&self, bytes: usize) -> CheckpointSize {
        if over(bytes, self.checkpoint_max_bytes) {
            CheckpointSize::OverMax
        } else if over(bytes, self.checkpoint_warn_bytes) {
            CheckpointSize::OverWarn
        } else {
            CheckpointSize::Within
        }
    }
}

/// Whether `bytes` is over `limit`; a limit of 0 is off.
pub(crate) fn over(bytes: usize, limit: u64) -> bool {
    limit != 0 && bytes as u64 > limit
}

/// How many of the largest accumulators a warning and a report name.
pub(crate) const LARGEST_ACCUMULATORS_SHOWN: usize = 3;

/// The least time between two log lines of one reactor whose checkpoints
/// stay over a limit.
const LOG_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// One accumulator and the bytes of its rows in a checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccumulatorBytes {
    /// The name of the accumulator.
    pub name: String,
    /// The bytes of the rows of the accumulator.
    pub bytes: u64,
}

/// A checkpoint over the maximum, which the host did not store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointOverMax {
    /// The size of the checkpoint, without the queue.
    pub bytes: u64,
    /// The checkpoint maximum, in bytes.
    pub max_bytes: u64,
    /// The largest accumulators of the checkpoint, the largest first.
    pub largest_accumulators: Vec<AccumulatorBytes>,
}

/// Checks each checkpoint of a reactor against the limits, before the host
/// stores it. A graph runner asks before it sends a checkpoint. A scheduler
/// with a database asks before it writes a row of the state of the reactor.
///
/// A checkpoint over the warning size increments
/// `cloacina_reactor_checkpoint_size_warnings_total{reactor}`, gets a log
/// line, and goes on. A checkpoint over the maximum increments
/// `cloacina_reactor_checkpoints_over_max_total{reactor}`. It gets a log line
/// with the size and the largest accumulators, and does not go on. While the
/// checkpoints of a reactor stay over a limit, the watch logs when that
/// starts and then once a minute. It counts each checkpoint.
pub struct CheckpointWatch {
    limits: ReactorLimits,
    reactor: String,
    last: CheckpointSize,
    logged_at: Option<Instant>,
    over_max: Option<CheckpointOverMax>,
}

impl CheckpointWatch {
    /// Makes a watch for `reactor` with these limits.
    pub fn new(limits: ReactorLimits, reactor: &str) -> Self {
        Self {
            limits,
            reactor: reactor.to_string(),
            last: CheckpointSize::Within,
            logged_at: None,
            over_max: None,
        }
    }

    /// Whether the runner sends this checkpoint. `stored_bytes` is the size
    /// of `snapshot` in storage.
    pub fn allows(&mut self, snapshot: &StateSnapshot, stored_bytes: usize) -> bool {
        let bytes = stored_bytes.saturating_sub(snapshot.queue_bytes());
        self.check(bytes, || {
            snapshot.largest_accumulators(LARGEST_ACCUMULATORS_SHOWN)
        })
    }

    /// Whether the host stores a checkpoint of `bytes` (CLOACINA-T-1380). The
    /// runner and a scheduler with a database use this one check. `bytes` is
    /// the size of the state of the reactor without the queue of a
    /// `sequential` reactor. `largest` gives the largest accumulators, the
    /// largest first. The watch calls it only for a size over a limit.
    // Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(crate) fn check(
        &mut self,
        bytes: usize,
        largest: impl FnOnce() -> Vec<(String, usize)>,
    ) -> bool {
        let size = self.limits.checkpoint_size(bytes);
        let log = size != self.last
            || self
                .logged_at
                .is_none_or(|at| at.elapsed() >= LOG_AGAIN_AFTER);
        self.over_max = None;
        match size {
            CheckpointSize::Within => {
                if self.last != CheckpointSize::Within {
                    info!(reactor = %self.reactor, bytes, "the checkpoint is within its limits again");
                }
            }
            CheckpointSize::OverWarn => {
                metrics::counter!(
                    "cloacina_reactor_checkpoint_size_warnings_total",
                    "reactor" => self.reactor.clone(),
                )
                .increment(1);
                if log {
                    warn!(
                        reactor = %self.reactor,
                        bytes,
                        warn_bytes = self.limits.checkpoint_warn_bytes,
                        max_bytes = self.limits.checkpoint_max_bytes,
                        largest_accumulators = ?largest(),
                        setting = CHECKPOINT_WARN_SETTING,
                        "the checkpoint is over the warning size"
                    );
                    self.logged_at = Some(Instant::now());
                }
            }
            CheckpointSize::OverMax => {
                metrics::counter!(
                    "cloacina_reactor_checkpoints_over_max_total",
                    "reactor" => self.reactor.clone(),
                )
                .increment(1);
                let largest = largest();
                if log {
                    warn!(
                        reactor = %self.reactor,
                        bytes,
                        max_bytes = self.limits.checkpoint_max_bytes,
                        largest_accumulators = ?largest,
                        setting = CHECKPOINT_MAX_SETTING,
                        "the checkpoint is over the maximum and is not stored: the reactor \
                         runs on, and nothing after its last stored checkpoint is kept"
                    );
                    self.logged_at = Some(Instant::now());
                }
                self.over_max = Some(CheckpointOverMax {
                    bytes: bytes as u64,
                    max_bytes: self.limits.checkpoint_max_bytes,
                    largest_accumulators: largest
                        .into_iter()
                        .map(|(name, bytes)| AccumulatorBytes {
                            name,
                            bytes: bytes as u64,
                        })
                        .collect(),
                });
            }
        }
        self.last = size;
        size != CheckpointSize::OverMax
    }

    /// The last checkpoint, when it was over the maximum.
    pub fn over_max(&self) -> Option<&CheckpointOverMax> {
        self.over_max.as_ref()
    }

    /// The error of a write that [`Self::check`] refused: the size, the
    /// maximum and the setting to raise.
    pub(crate) fn refusal(&self) -> Option<String> {
        self.over_max.as_ref().map(|over| {
            format!(
                "the state of reactor '{}' is {} bytes: the checkpoint maximum is {} bytes, \
                 and it is not stored. Pass large data as a pointer, or raise {}",
                self.reactor, over.bytes, over.max_bytes, CHECKPOINT_MAX_SETTING
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_decided_sizes() {
        let limits = ReactorLimits::default();
        assert_eq!(limits.value_max_bytes, 8 * 1024);
        assert_eq!(limits.checkpoint_warn_bytes, 64 * 1024);
        assert_eq!(limits.checkpoint_max_bytes, 256 * 1024);
        assert_eq!(limits.queue_max_bytes, 1024 * 1024);
    }

    #[test]
    fn a_value_at_the_limit_passes_and_one_byte_more_does_not() {
        let limits = ReactorLimits::default();
        assert!(!limits.value_is_over(8 * 1024));
        assert!(limits.value_is_over(8 * 1024 + 1));
        assert!(!ReactorLimits::OFF.value_is_over(usize::MAX));
    }

    #[test]
    fn a_checkpoint_is_within_over_the_warning_or_over_the_maximum() {
        let limits = ReactorLimits::default();
        assert_eq!(limits.checkpoint_size(64 * 1024), CheckpointSize::Within);
        assert_eq!(
            limits.checkpoint_size(64 * 1024 + 1),
            CheckpointSize::OverWarn
        );
        assert_eq!(limits.checkpoint_size(256 * 1024), CheckpointSize::OverWarn);
        assert_eq!(
            limits.checkpoint_size(256 * 1024 + 1),
            CheckpointSize::OverMax
        );
        // 0 turns each limit off by itself.
        let no_warn = ReactorLimits {
            checkpoint_warn_bytes: 0,
            ..limits
        };
        assert_eq!(no_warn.checkpoint_size(200 * 1024), CheckpointSize::Within);
        assert_eq!(no_warn.checkpoint_size(300 * 1024), CheckpointSize::OverMax);
        let no_max = ReactorLimits {
            checkpoint_max_bytes: 0,
            ..limits
        };
        assert_eq!(no_max.checkpoint_size(usize::MAX), CheckpointSize::OverWarn);
        assert_eq!(
            ReactorLimits::OFF.checkpoint_size(usize::MAX),
            CheckpointSize::Within
        );
    }

    fn counter(snapshot: metrics_util::debugging::Snapshot, name: &str) -> u64 {
        snapshot
            .into_vec()
            .into_iter()
            .filter(|(key, _, _, _)| key.key().name() == name)
            .map(|(_, _, _, value)| match value {
                metrics_util::debugging::DebugValue::Counter(n) => n,
                _ => 0,
            })
            .sum()
    }

    /// A snapshot with one accumulator of `accumulator` bytes and a queue of
    /// `queue` bytes, and its size as stored.
    fn snapshot_of(accumulator: usize, queue: usize) -> (StateSnapshot, usize) {
        let mut snapshot = StateSnapshot::default();
        snapshot.reactors.insert(
            "rx".to_string(),
            (Vec::new(), Vec::new(), Some(vec![0; queue])),
        );
        snapshot
            .accumulators
            .entry("rx".to_string())
            .or_default()
            .insert(
                "big".to_string(),
                crate::reactor::state_store::AccumulatorState {
                    checkpoint: Some(vec![0; accumulator]),
                    boundary: None,
                    state_buffer: None,
                },
            );
        let stored = snapshot.to_bytes().unwrap().len();
        (snapshot, stored)
    }

    #[test]
    fn a_checkpoint_over_the_warning_size_is_counted_and_sent() {
        let recorder = metrics_util::debugging::DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let mut watch = CheckpointWatch::new(ReactorLimits::default(), "rx");
        metrics::with_local_recorder(&recorder, || {
            let (small, stored) = snapshot_of(1024, 0);
            assert!(watch.allows(&small, stored));
            let (large, stored) = snapshot_of(100 * 1024, 0);
            assert!(watch.allows(&large, stored));
            assert!(watch.allows(&large, stored));
        });
        assert!(watch.over_max().is_none());
        let snapshot = snapshotter.snapshot();
        assert_eq!(
            counter(snapshot, "cloacina_reactor_checkpoint_size_warnings_total"),
            2
        );
        assert_eq!(
            counter(
                snapshotter.snapshot(),
                "cloacina_reactor_checkpoints_over_max_total"
            ),
            0
        );
    }

    #[test]
    fn a_checkpoint_over_the_maximum_is_counted_and_not_sent() {
        let recorder = metrics_util::debugging::DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let mut watch = CheckpointWatch::new(ReactorLimits::default(), "rx");
        let (large, stored) = snapshot_of(300 * 1024, 0);
        metrics::with_local_recorder(&recorder, || {
            assert!(!watch.allows(&large, stored));
        });
        let over = watch.over_max().expect("over the maximum").clone();
        assert!(
            over.bytes > 300 * 1024 && over.bytes < 301 * 1024,
            "{over:?}"
        );
        assert_eq!(over.max_bytes, 256 * 1024);
        assert_eq!(
            over.largest_accumulators,
            [AccumulatorBytes {
                name: "big".to_string(),
                bytes: 300 * 1024
            }]
        );
        assert_eq!(
            counter(
                snapshotter.snapshot(),
                "cloacina_reactor_checkpoints_over_max_total"
            ),
            1
        );
        // A smaller checkpoint after it is sent, and the reactor is no
        // longer over the maximum.
        let (small, stored) = snapshot_of(1024, 0);
        assert!(watch.allows(&small, stored));
        assert!(watch.over_max().is_none());
    }

    #[test]
    fn the_queue_does_not_count_against_the_checkpoint_limits() {
        let mut watch = CheckpointWatch::new(ReactorLimits::default(), "rx");
        // 1 KiB of state and 900 KiB of queue: far over the maximum as
        // stored, within the limits without the queue.
        let (snapshot, stored) = snapshot_of(1024, 900 * 1024);
        assert!(stored > 900 * 1024);
        assert!(watch.allows(&snapshot, stored));
        assert!(watch.over_max().is_none());
        assert_eq!(watch.last, CheckpointSize::Within);
    }

    #[test]
    fn with_the_limits_off_every_checkpoint_is_sent() {
        let mut watch = CheckpointWatch::new(ReactorLimits::OFF, "rx");
        let (large, stored) = snapshot_of(2 * 1024 * 1024, 0);
        assert!(watch.allows(&large, stored));
    }

    #[test]
    fn an_absent_field_has_its_default() {
        let limits: ReactorLimits = serde_json::from_str(r#"{"value_max_bytes":0}"#).unwrap();
        assert_eq!(
            limits,
            ReactorLimits {
                value_max_bytes: 0,
                ..ReactorLimits::default()
            }
        );
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod in_process_tests;
