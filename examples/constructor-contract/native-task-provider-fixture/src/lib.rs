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

//! COLLIERY-I-0138 / CLOACINA-T-0902 — NATIVE task-provider fixture.
//!
//! Identical author surface to `task-constructor-macro-fixture` (the clean
//! `#[constructor]` struct + one `execute` body + `constructor_provider!`
//! suite shell) — but this crate builds to a HOST cdylib, so
//! `constructor_provider!` emits its native shell (`#[cfg(not(wasm32))]`,
//! `crate = fidius_core`, plugin `__ProviderTask`) and the cloacina loader
//! `dlopen`s it via `load_library` + `configure_from_loaded` instead of
//! `load_wasm_configured`.

// On the host build the guest-glue paths are cfg'd out; the native shell +
// struct + manifest fn are what's reachable. Silence never-used noise.
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg the workspace lint flags as
// unknown — benign (mirrors the loader's own allow; CLOACINA-T-0821).
#![allow(unexpected_cfgs)]

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

/// Prefixes the context's `name` into `result` — the native analogue of the
/// wasm `task-constructor-macro-fixture::Prefix`.
#[constructor(
    kind = task,
    name = "prefix",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Prefixes the context `name` into `result` (native-authored).",
    author = "CLOACI-T-0902"
)]
pub struct Prefix {
    /// Bound once per instance at load via the generated `configure` hook.
    #[config]
    prefix: String,
    /// Declared input, pulled from the task context (required).
    #[param(required)]
    name: String,
}

impl Prefix {
    /// The only thing the author writes: read the bound `#[config]` + `#[param]`
    /// and `set` an output key back into the context.
    fn execute(&self) -> Result<(), ConstructorError> {
        // CLOACINA-T-1150: this line reaches the host's log.
        tracing::info!(name = %self.name, "native provider line");
        self.set("result", format!("{}{}", self.prefix, self.name));
        Ok(())
    }
}

/// The `Prefix` task with its body written as `async fn` (CLOACINA-T-1304).
/// The native shell calls it through fidius's async method.
#[constructor(
    kind = task,
    name = "async_prefix",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Prefixes the context `name` into `result`, with an async body.",
    author = "CLOACINA-T-1304"
)]
pub struct AsyncPrefix {
    #[config]
    prefix: String,
    #[param(required)]
    name: String,
}

impl AsyncPrefix {
    async fn execute(&self) -> Result<(), ConstructorError> {
        // A real await point: the task runs on the plugin's async runtime.
        tokio::task::yield_now().await;
        self.set("result", format!("{}{}", self.prefix, self.name));
        Ok(())
    }
}

/// A trigger with its body written as `async fn` (CLOACINA-T-1304). It fires
/// each poll with `n`, one more than its cursor, and returns `n` as the new
/// cursor.
#[constructor(
    kind = trigger,
    name = "tally",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires with one more than its cursor, and keeps it as the cursor.",
    author = "CLOACINA-T-1304"
)]
pub struct Tally {
    #[config]
    label: String,
}

impl Tally {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        tokio::task::yield_now().await;
        let n = self.cursor().and_then(|c| c.as_i64()).unwrap_or(0) + 1;
        self.set("label", self.label.clone());
        self.set("n", n);
        self.set_cursor(n);
        Ok(true)
    }
}

/// A task that waits `ms` milliseconds on a timer, then writes `marker` (when
/// not empty) and sets `slept_ms` (CLOACINA-T-1306). A test drops it at a time
/// limit and checks that the marker is never written: the call was cancelled.
#[constructor(
    kind = task,
    name = "nap",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Waits `ms` milliseconds, then writes `marker` and sets `slept_ms`.",
    author = "CLOACINA-T-1306"
)]
pub struct Nap {
    #[param(required)]
    ms: u64,
    #[param(required)]
    marker: String,
}

impl Nap {
    async fn execute(&self) -> Result<(), ConstructorError> {
        tokio::time::sleep(std::time::Duration::from_millis(self.ms)).await;
        if !self.marker.is_empty() {
            std::fs::write(&self.marker, b"done")
                .map_err(|e| ConstructorError::msg(format!("write the marker: {e}")))?;
        }
        self.set("slept_ms", self.ms);
        Ok(())
    }
}

/// A trigger whose poll waits `ms` milliseconds on a timer, then fires
/// (CLOACINA-T-1306).
#[constructor(
    kind = trigger,
    name = "slow_poll",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Waits `ms` milliseconds, then fires.",
    author = "CLOACINA-T-1306"
)]
pub struct SlowPoll {
    #[config]
    ms: u64,
}

impl SlowPoll {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        tokio::time::sleep(std::time::Duration::from_millis(self.ms)).await;
        Ok(true)
    }
}

/// A second kind in the SAME native suite: an accumulator that emits a boundary
/// only when an event's numeric `value` crosses the config-bound `threshold`.
/// Proves the generic native `load_native_member` path across a second holder
/// (`__ProviderAccumulator`) — and is the shape CLOACINA-T-0904 builds its stream
/// accumulator on.
#[constructor(
    kind = accumulator,
    name = "threshold",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Emits a boundary when an event value crosses a configured threshold (native-authored).",
    author = "CLOACI-T-0902"
)]
pub struct Threshold {
    /// Bound once per instance at load via the generated `configure` hook.
    #[config]
    threshold: f64,
}

impl Threshold {
    /// Parse the event, emit `{crossed: value}` when `value >= threshold`
    /// (config-bound), else buffer (`Ok(None)`).
    fn ingest(&self, event_json: &str) -> Result<Option<String>, ConstructorError> {
        let event: serde_json::Value = serde_json::from_str(event_json)
            .map_err(|e| ConstructorError::msg(format!("decode event: {e}")))?;
        let value = event
            .get("value")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| ConstructorError::msg("event missing numeric `value`"))?;
        if value >= self.threshold {
            Ok(Some(serde_json::json!({ "crossed": value }).to_string()))
        } else {
            Ok(None)
        }
    }
}

/// A STREAM (loop-owning) accumulator (`mode = stream`, CLOACINA-T-0904): instead of
/// a per-event `ingest`, it yields the WHOLE stream of boundary events. Here it
/// emits `count` synthetic boundaries `{"tick": <base + i>}` — the native analogue
/// of a Kafka source (CLOACINA-T-0906 supplies the real rdkafka one). The returned iterator
/// owns its state (edition-2021 `-> impl Iterator` can't borrow `&self`).
#[constructor(
    kind = accumulator,
    mode = stream,
    name = "counter",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Emits `count` synthetic boundary events starting at `base` (native stream source).",
    author = "CLOACI-T-0904"
)]
pub struct Counter {
    /// First tick value; bound once at load.
    #[config]
    base: u64,
    /// How many boundary events to emit before the stream ends.
    #[config]
    count: u64,
}

impl Counter {
    /// The ONLY thing the author writes for a stream accumulator: return an
    /// iterator of boundary-JSON strings. Owns `base`/`count` (moved into the map).
    fn source(&self) -> impl Iterator<Item = String> + use<> {
        let base = self.base;
        (0..self.count).map(move |i| serde_json::json!({ "tick": base + i }).to_string())
    }
}

/// A stream accumulator that is told what the host stored (`acked = true`,
/// CLOACINA-T-1323): it emits `count` boundaries, then stays open with
/// keepalives, and writes each count the host tells it to `ack_file`, one per
/// line. A source that reads from a broker commits its position there. It
/// also writes how many boundaries it has given so far to `<ack_file>.given`,
/// so a test sees when the host stops taking them. Each count replaces the
/// file with a rename, so a reader never finds it empty (CLOACINA-T-1399).
#[constructor(
    kind = accumulator,
    mode = stream,
    acked = true,
    name = "acked_counter",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Emits `count` boundaries, then keepalives; writes what the host stored to `ack_file`.",
    author = "CLOACINA-T-1323"
)]
pub struct AckedCounter {
    /// How many boundary events to emit.
    #[config]
    count: u64,
    /// The file that gets each count the host tells the source.
    #[config]
    ack_file: String,
}

impl AckedCounter {
    fn source_acked(
        &self,
    ) -> (
        impl Iterator<Item = String> + use<>,
        impl Fn(u64) + Send + Sync + use<>,
    ) {
        let count = self.count;
        let mut given = 0u64;
        let given_file = format!("{}.given", self.ack_file);
        let next_given_file = format!("{given_file}.next");
        let items = std::iter::from_fn(move || {
            if given < count {
                given += 1;
                if std::fs::write(&next_given_file, given.to_string()).is_ok() {
                    let _ = std::fs::rename(&next_given_file, &given_file);
                }
                Some(serde_json::json!({ "tick": given }).to_string())
            } else {
                std::thread::sleep(std::time::Duration::from_millis(50));
                Some(String::new())
            }
        });
        let ack_file = self.ack_file.clone();
        let durable = move |stored: u64| {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&ack_file)
            {
                let _ = writeln!(file, "{stored}");
            }
        };
        (items, durable)
    }
}

// The provider suite shell (CLOACINA-A-0011): THREE kinds behind one native cdylib.
// For a HOST cdylib build, `constructor_provider!` emits the native variants
// (`crate = fidius_core`, feature-gated) → `__ProviderTask` + `__ProviderAccumulator`
// + `__ProviderStreamAccumulator` (server-streaming `source`) plugins the loader
// selects by kind/interface.
constructor_provider!(
    name = "native-task-provider-fixture",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    task = [Prefix, AsyncPrefix, Nap],
    trigger = [Tally, SlowPoll],
    accumulator = [Threshold],
    stream_accumulator = [Counter, AckedCounter],
);
