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

//! CLOACINA-T-1210: an event that the passthrough, stream or batch
//! accumulator macros cannot read is dropped with a warn log that names the
//! accumulator, and the metric `cloacina_accumulator_events_dropped_total`
//! counts it.

use cloacina::computation_graph::{Accumulator, BatchAccumulator};
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reading {
    pub value: f64,
}

#[cloacina_macros::passthrough_accumulator]
fn t1210_passthrough(event: Reading) -> Reading {
    event
}

#[cloacina_macros::stream_accumulator(type = "kafka", topic = "readings")]
fn t1210_stream(event: Reading) -> Reading {
    event
}

#[cloacina_macros::stream_accumulator(type = "kafka", topic = "readings", state = f64)]
fn t1210_stateful(event: Reading, state: &mut f64) -> f64 {
    *state += event.value;
    *state
}

#[cloacina_macros::batch_accumulator(flush_interval = "1s")]
fn t1210_batch(events: Vec<Reading>) -> Option<usize> {
    Some(events.len())
}

#[derive(Clone)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `f` and give its log lines and the value of the dropped-event
/// counter of `accumulator`.
fn logs_and_drops<R>(accumulator: &str, f: impl FnOnce() -> R) -> (R, String, u64) {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(LogBuffer(buffer.clone()))
        .with_ansi(false)
        .finish();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let out = metrics::with_local_recorder(&recorder, || {
        tracing::subscriber::with_default(subscriber, f)
    });
    let drops = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(key, _, _, _)| {
            key.key().name() == "cloacina_accumulator_events_dropped_total"
                && key
                    .key()
                    .labels()
                    .any(|l| l.key() == "accumulator" && l.value() == accumulator)
        })
        .map(|(_, _, _, value)| match value {
            DebugValue::Counter(n) => n,
            other => panic!("not a counter: {other:?}"),
        })
        .sum();
    let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    (out, logs, drops)
}

fn assert_dropped(name: &str, logs: &str, drops: u64) {
    assert!(logs.contains("WARN"), "a warn log: {logs}");
    assert!(logs.contains(name), "the log names the accumulator: {logs}");
    assert_eq!(drops, 1, "one dropped event counted for {name}");
}

#[test]
fn a_passthrough_accumulator_logs_and_counts_an_event_that_is_not_json() {
    let mut acc = T1210PassthroughAccumulator;
    let (out, logs, drops) =
        logs_and_drops("t1210_passthrough", || acc.process(b"not json".to_vec()));
    assert!(out.is_none());
    assert_dropped("t1210_passthrough", &logs, drops);
}

#[test]
fn a_stream_accumulator_logs_and_counts_an_event_that_is_not_json() {
    let mut acc = T1210StreamAccumulator::new();
    let (out, logs, drops) = logs_and_drops("t1210_stream", || acc.process(b"{".to_vec()));
    assert!(out.is_none());
    assert_dropped("t1210_stream", &logs, drops);

    let mut acc = T1210StatefulAccumulator::new(0.0);
    let (out, logs, drops) = logs_and_drops("t1210_stateful", || acc.process(b"[1, 2]".to_vec()));
    assert!(out.is_none());
    assert_dropped("t1210_stateful", &logs, drops);
}

#[test]
fn a_batch_accumulator_logs_and_counts_each_event_that_is_not_json() {
    let mut acc = T1210BatchAccumulator;
    let good = serde_json::to_vec(&Reading { value: 1.0 }).unwrap();
    let (out, logs, drops) = logs_and_drops("t1210_batch", || {
        acc.process_batch(vec![good.clone(), b"not json".to_vec(), good.clone()])
    });
    assert_eq!(out, Some(2), "the two good events are read");
    assert_dropped("t1210_batch", &logs, drops);
}
