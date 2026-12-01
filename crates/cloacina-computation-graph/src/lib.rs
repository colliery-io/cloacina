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

//! Core types for Cloacina computation graph plugins.
//!
//! This crate contains the types that packaged computation graph cdylibs need
//! at compile time. It is the computation-graph equivalent of `cloacina-workflow`
//! — a thin crate that avoids pulling in the full engine.
//!
//! The `#[computation_graph]` macro expands into code that references types from
//! this crate. Embedded-mode users get these types re-exported from `cloacina`.

// Re-export `serde_json` (CLOACI-T-0805) so the macro-generated code can route
// JSON handling through `cloacina_computation_graph::serde_json` — every CG
// consumer (lean/packaged and umbrella alike) already depends on this crate, so
// none of them need to add `serde_json` themselves.
pub use serde_json;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// SourceName
// ---------------------------------------------------------------------------

/// Identifies an accumulator source by name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceName(pub String);

impl SourceName {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<&str> for SourceName {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl From<String> for SourceName {
    fn from(s: String) -> Self {
        Self(s)
    }
}

// ---------------------------------------------------------------------------
// Serialization helpers (bincode wire format)
// ---------------------------------------------------------------------------

/// Serialize a value to bincode bytes.
///
/// Bincode is used for all internal wire formats (boundary channels,
/// checkpoint persistence, accumulator-to-reactor messaging).
pub fn serialize<T: Serialize>(value: &T) -> Result<Vec<u8>, GraphError> {
    bincode::serialize(value).map_err(|e| GraphError::Serialization(e.to_string()))
}

/// Deserialize bincode bytes to a value.
pub fn deserialize<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, GraphError> {
    bincode::deserialize(bytes).map_err(|e| GraphError::Deserialization(e.to_string()))
}

// ---------------------------------------------------------------------------
// InputCache
// ---------------------------------------------------------------------------

/// The input cache holds the last-seen serialized boundary per source.
///
/// The reactor's receiver task updates this cache continuously. The executor
/// takes a snapshot before calling the compiled graph function.
///
/// Serialization format: bincode (compact binary). The FFI packaging bridge
/// converts bincode→JSON at the boundary for plugin compatibility.
#[derive(Debug, Clone)]
pub struct InputCache {
    entries: HashMap<SourceName, Vec<u8>>,
}

impl InputCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    /// Update the cached value for a source.
    pub fn update(&mut self, source: SourceName, bytes: Vec<u8>) {
        self.entries.insert(source, bytes);
    }

    /// Get and deserialize a cached value by source name.
    pub fn get<T: DeserializeOwned>(&self, name: &str) -> Option<Result<T, GraphError>> {
        let bytes = self.entries.get(&SourceName::new(name))?;
        Some(deserialize::<T>(bytes))
    }

    /// Check if a source has an entry in the cache.
    pub fn has(&self, name: &str) -> bool {
        self.entries.contains_key(&SourceName::new(name))
    }

    /// Get the raw bytes for a source.
    pub fn get_raw(&self, name: &str) -> Option<&[u8]> {
        self.entries
            .get(&SourceName::new(name))
            .map(|v| v.as_slice())
    }

    /// Create a snapshot (clone) of the cache.
    pub fn snapshot(&self) -> InputCache {
        self.clone()
    }

    /// Number of sources in the cache.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Replace all entries.
    pub fn replace_all(&mut self, other: InputCache) {
        self.entries = other.entries;
    }

    /// List all source names in the cache.
    pub fn sources(&self) -> Vec<&SourceName> {
        self.entries.keys().collect()
    }

    /// Get a reference to the raw entries map.
    pub fn entries_raw(&self) -> &HashMap<SourceName, Vec<u8>> {
        &self.entries
    }

    /// Return entries as a JSON-friendly map.
    pub fn entries_as_json(&self) -> HashMap<String, String> {
        self.entries
            .iter()
            .map(|(name, bytes)| {
                let value = if cfg!(debug_assertions) {
                    serde_json::from_slice::<serde_json::Value>(bytes)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|_| hex_encode(bytes))
                } else {
                    hex_encode(bytes)
                };
                (name.as_str().to_string(), value)
            })
            .collect()
    }
}

impl Default for InputCache {
    fn default() -> Self {
        Self::new()
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

// ---------------------------------------------------------------------------
// GraphResult / GraphError
// ---------------------------------------------------------------------------

/// Result of executing a compiled computation graph.
#[derive(Debug)]
pub enum GraphResult {
    /// Graph executed to completion. Contains terminal node outputs.
    Completed {
        outputs: Vec<Box<dyn Any + Send>>,
        /// Terminal outputs as JSON for observability (CLOACI-T-0775). Populated
        /// when the executor can produce it — the FFI bridge always can; the
        /// Python reactor path leaves it empty. Powers per-fire output history.
        outputs_json: Vec<serde_json::Value>,
        /// The name of the terminal node of each output, in the order of
        /// `outputs` (CLOACINA-T-1263). A routing graph runs the terminals of
        /// one branch only, so an output's position does not name its
        /// terminal. `#[computation_graph]` fills it; empty when the graph
        /// run does not give names.
        terminal_names: Vec<String>,
    },
    /// Graph execution failed.
    Error(GraphError),
}

impl GraphResult {
    pub fn completed(outputs: Vec<Box<dyn Any + Send>>) -> Self {
        Self::Completed {
            outputs,
            outputs_json: Vec::new(),
            terminal_names: Vec::new(),
        }
    }

    /// Completed with the terminal outputs also captured as JSON (CLOACI-T-0775).
    pub fn completed_with_json(
        outputs: Vec<Box<dyn Any + Send>>,
        outputs_json: Vec<serde_json::Value>,
    ) -> Self {
        Self::Completed {
            outputs,
            outputs_json,
            terminal_names: Vec::new(),
        }
    }

    /// Completed with the name of the terminal node of each output
    /// (CLOACINA-T-1263). `terminal_names` is in the order of `outputs`.
    pub fn completed_with_names(
        outputs: Vec<Box<dyn Any + Send>>,
        outputs_json: Vec<serde_json::Value>,
        terminal_names: Vec<String>,
    ) -> Self {
        Self::Completed {
            outputs,
            outputs_json,
            terminal_names,
        }
    }

    pub fn error(err: GraphError) -> Self {
        Self::Error(err)
    }

    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed { .. })
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }
}

/// Errors that can occur during graph execution.
#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    #[error("serialization failed: {0}")]
    Serialization(String),

    #[error("deserialization failed: {0}")]
    Deserialization(String),

    #[error("missing input: source '{0}' not found in cache")]
    MissingInput(String),

    #[error("node execution failed: {0}")]
    NodeExecution(String),

    #[error("graph execution failed: {0}")]
    Execution(String),
}

// ---------------------------------------------------------------------------
// CompiledGraphFn
// ---------------------------------------------------------------------------

/// Type alias for the compiled graph function.
pub type CompiledGraphFn =
    Arc<dyn Fn(InputCache) -> Pin<Box<dyn Future<Output = GraphResult> + Send>> + Send + Sync>;

// ---------------------------------------------------------------------------
// Computation graph constructor types
// ---------------------------------------------------------------------------
//
// The process-global computation-graph registry was removed in CLOACI-T-0509.
// Constructors are owned by `cloacina::Runtime`, which is seeded from the
// `inventory` entries emitted by the `#[computation_graph]` macro.

/// Metadata about a registered computation graph.
///
/// `accumulator_names` and `reaction_mode` are the canonical fields consumed
/// by the packaging FFI and the reconciler. Bundled-form graphs populate
/// these from the local declaration; split-form graphs mirror the
/// referenced reactor's declaration. Trigger-less graphs carry empty
/// `accumulator_names` and `trigger_reactor = None`.
pub struct ComputationGraphRegistration {
    /// The compiled graph function.
    pub graph_fn: CompiledGraphFn,
    /// Name of the reactor this graph is bound to, if any. `None` for
    /// trigger-less graphs (T-02/T-03 invoke these directly from workflow
    /// tasks or Python tasks).
    pub trigger_reactor: Option<String>,
    /// Accumulator names. For split-form graphs this mirrors the reactor's
    /// accumulators; for trigger-less graphs it is empty.
    pub accumulator_names: Vec<String>,
    /// Reaction mode: `"when_any"`, `"when_all"`, or `"none"` for
    /// trigger-less graphs.
    pub reaction_mode: String,
}

pub type ComputationGraphConstructor = Box<dyn Fn() -> ComputationGraphRegistration + Send + Sync>;

// ---------------------------------------------------------------------------
// Reactor
// ---------------------------------------------------------------------------
//
// A reactor is a named bundle of accumulators + firing criteria. It fires an
// `InputCache` whenever its criteria are met and publishes to any graph bound
// to it by name.
//
// The `#[reactor]` attribute macro emits a unit struct + `impl Reactor for X`.
// The struct is a compile-time handle: `#[computation_graph(trigger =
// reactor(X))]` references it by type path so the graph macro can const-check
// that its entry accumulators are a subset of `<X as Reactor>::ACCUMULATORS`.

/// How a reactor decides when to fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactionMode {
    /// Fire as soon as any one accumulator has new input.
    WhenAny,
    /// Fire only when every accumulator has new input since the last firing.
    WhenAll,
}

impl ReactionMode {
    pub const fn as_str(&self) -> &'static str {
        match self {
            ReactionMode::WhenAny => "when_any",
            ReactionMode::WhenAll => "when_all",
        }
    }
}

impl fmt::Display for ReactionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Compile-time handle for a reactor declaration.
///
/// Implemented by the unit struct emitted by `#[reactor]`. The constants are
/// readable at `const` context, which the `#[computation_graph]` macro uses to
/// const-check the graph's entry accumulators against the reactor's
/// accumulator set.
pub trait Reactor {
    /// Reactor name as declared in `#[reactor(name = "...")]`.
    const NAME: &'static str;
    /// Declared accumulator names. Order matches the `accumulators = [...]`
    /// clause; uniqueness is enforced at macro expansion.
    const ACCUMULATORS: &'static [&'static str];
    /// Firing criteria.
    const REACTION_MODE: ReactionMode;
}

/// A reference to a packaged WASM reactor **constructor** carried by a reactor
/// declaration (CLOACI-T-0830).
///
/// When present, the reactor's firing decision is delegated to the named WASM
/// constructor's `evaluate` (installed on the live `Reactor` via
/// `with_evaluator`), REPLACING the built-in `WhenAny`/`WhenAll` dirty-flag
/// criteria. The fields mirror the `constructor!(...)` consumer surface added for
/// task/trigger in CLOACI-T-0829, so a reactor constructor is authored/resolved
/// the same way:
///   * `from` — the provider package, `"name[@version]"`, resolved against the
///     T-0829 provider search path (`CLOACINA_PROVIDER_PATH` / `./providers` /
///     the process override);
///   * `constructor` — which constructor inside that provider (validated against
///     the provider's `constructor.json` `name`);
///   * `config` — the author's `config = { name = value }` kwargs as
///     `(name, value)` pairs in WRITTEN order, bound BY NAME at load.
///
/// Resolution happens in the CG scheduler (`load_reactor`) behind the
/// `constructors-wasm` feature; this type itself is always compiled (it carries
/// only `String`/`serde_json::Value`, no wasmtime types).
#[derive(Debug, Clone)]
pub struct ReactorConstructorRef {
    /// Provider package reference, `"name[@version]"`.
    pub from: String,
    /// The constructor's `constructor.json` name inside the provider.
    pub constructor: String,
    /// Author config as `(name, value)` pairs in written order; bound by name.
    pub config: Vec<(String, serde_json::Value)>,
    /// Tenant capability grants as raw `(kind, patterns)` pairs (kinds: `http`,
    /// `tcp`, `fs`, `env`) — the `grants = { .. }` literal from the reactor's
    /// consumer surface (CLOACI-T-0834). Carried opaquely (like `config`) and
    /// translated to a fidius `EgressPolicy` + capability allow-list at load.
    /// Empty ⇒ default-closed (the constructor reaches nothing).
    pub grants: Vec<(String, Vec<String>)>,
    /// CLOACI-T-0920: the author's optional trust-tier PIN — the
    /// `runtime = "wasm"|"native"` literal from the consumer surface, or `None` when
    /// unpinned. Carried as a `String` (validated at macro-expansion time, re-parsed
    /// fail-closed at load) so this crate stays free of any dependency on the
    /// constructor contract crate. When pinned, the load fails unless the RESOLVED
    /// provider's runtime matches; `"native"` additionally acknowledges that `grants`
    /// are advisory-only on that tier.
    pub runtime: Option<String>,
}

/// The authored KIND + config of one accumulator a reactor consumes
/// (CLOACI-T-0839). Carried on [`ReactorRegistration`] so runtime-walking
/// load paths (notably packaged Python, where `@cloaca.state_accumulator`
/// is the only declaration) can spawn the right accumulator runtime instead
/// of defaulting to passthrough. `config` is the same String-keyed map the
/// manifest override channel uses (e.g. `capacity` for state accumulators).
#[derive(Debug, Clone)]
pub struct AccumulatorSpec {
    pub name: String,
    /// "passthrough" | "stream" | "polling" | "batch" | "state".
    pub accumulator_type: String,
    pub config: std::collections::HashMap<String, String>,
}

/// Runtime-side description of a reactor.
///
/// Populated by the `#[reactor]` macro's emitted inventory entry.
#[derive(Debug, Clone)]
pub struct ReactorRegistration {
    pub name: String,
    pub accumulator_names: Vec<String>,
    /// Authored accumulator kinds/configs for (a subset of) `accumulator_names`
    /// (CLOACI-T-0839). Empty on paths where the kind travels out-of-band
    /// (Rust packaged reactors carry it in the FFI metadata); populated by the
    /// Python `@cloaca.reactor` path from the module's accumulator decorators.
    /// Consumers fall back to manifest overrides, then passthrough.
    pub accumulator_specs: Vec<AccumulatorSpec>,
    pub reaction_mode: ReactionMode,
    /// The accumulators that `reaction_mode` reads (CLOACINA-T-1189):
    /// `when_all(a)` on a reactor of `a` and `b` fires when `a` has a new
    /// value. Empty: every accumulator of `accumulator_names`.
    pub criteria_accumulators: Vec<String>,
    /// Optional packaged WASM reactor-constructor reference (CLOACI-T-0830).
    /// `Some(..)` makes the WASM guest's `evaluate` the reactor's firing
    /// criteria; `None` is the native dirty-flag reactor. Defaults to `None`
    /// so every pre-existing construction site stays valid.
    pub constructor: Option<ReactorConstructorRef>,
}

pub type ReactorConstructor = Box<dyn Fn() -> ReactorRegistration + Send + Sync>;

/// Compile-time handle for a computation graph declaration.
///
/// Implemented by the `__CGHandle_<modname>` unit struct emitted by
/// `#[computation_graph]`. Lets other macros (notably `#[task(invokes =
/// computation_graph(H))]`) reference a graph by type path and const-check
/// invariants like trigger-less-ness at compile time.
pub trait Graph {
    /// Graph name (the macro's `mod` name).
    const NAME: &'static str;
    /// True if the graph was declared without `trigger = reactor(...)` and is
    /// therefore invocable directly by a workflow task.
    const IS_TRIGGERLESS: bool;
}

// Re-export types module for backward compat path: `cloacina_computation_graph::types::serialize`
pub mod types {
    pub use crate::{GraphError, GraphResult, InputCache, SourceName, deserialize, serialize};
}
