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
//! This crate holds the types that a packaged computation graph cdylib needs
//! at compile time. It does for computation graphs what `cloacina-workflow`
//! does for workflows: it is a thin crate without the full engine.
//!
//! The `#[computation_graph]` macro expands into code that uses types from this
//! crate. In embedded mode, `cloacina` re-exports these types.

#![warn(missing_docs)]

// Re-export `serde_json` (CLOACINA-T-0805) so the macro-generated code can route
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
    /// A source name from a string.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The name as a string.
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
/// All internal wire formats use bincode: the boundary channels, the stored
/// checkpoints, and the messages from an accumulator to a reactor.
///
/// # Errors
///
/// Returns [`GraphError::Serialization`] when bincode cannot encode the value.
pub fn serialize<T: Serialize>(value: &T) -> Result<Vec<u8>, GraphError> {
    bincode::serialize(value).map_err(|e| GraphError::Serialization(e.to_string()))
}

/// Deserialize bincode bytes to a value.
///
/// # Errors
///
/// Returns [`GraphError::Deserialization`] when the bytes are not a bincode
/// encoding of a `T`.
pub fn deserialize<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, GraphError> {
    bincode::deserialize(bytes).map_err(|e| GraphError::Deserialization(e.to_string()))
}

// ---------------------------------------------------------------------------
// InputCache
// ---------------------------------------------------------------------------

/// The input cache holds the last serialized boundary of each source.
///
/// The receiver task of the reactor updates this cache all the time. The
/// executor takes a snapshot before it calls the compiled graph function.
///
/// The format is bincode (compact binary). The FFI packaging bridge changes
/// bincode to JSON at the boundary, so that plugins can read it.
#[derive(Debug, Clone)]
pub struct InputCache {
    entries: HashMap<SourceName, Vec<u8>>,
}

impl InputCache {
    /// An empty cache.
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
        /// The outputs of the terminal nodes, as Rust values.
        outputs: Vec<Box<dyn Any + Send>>,
        /// The terminal outputs as JSON, for observability (CLOACINA-T-0775). The
        /// executor fills it when it can. The FFI bridge always can; the Python
        /// reactor path leaves it empty. The output history of each fire uses it.
        outputs_json: Vec<serde_json::Value>,
        /// The name of the terminal node of each output, in the order of
        /// `outputs` (CLOACINA-T-1263). In a routing graph, only the terminals
        /// of one branch run, so an output's position does not name its
        /// terminal. `#[computation_graph]` fills it. It is empty when the
        /// traversal does not give names.
        terminal_names: Vec<String>,
    },
    /// Graph execution failed.
    Error(GraphError),
}

impl GraphResult {
    /// Completed with these outputs, and no JSON and no terminal names.
    pub fn completed(outputs: Vec<Box<dyn Any + Send>>) -> Self {
        Self::Completed {
            outputs,
            outputs_json: Vec::new(),
            terminal_names: Vec::new(),
        }
    }

    /// Completed with the terminal outputs also captured as JSON (CLOACINA-T-0775).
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

    /// Failed with this error.
    pub fn error(err: GraphError) -> Self {
        Self::Error(err)
    }

    /// `true` when the graph ran to completion.
    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed { .. })
    }

    /// `true` when the graph failed.
    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }
}

/// Errors that can occur during graph execution.
#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    /// A value did not serialize to bincode.
    #[error("serialization failed: {0}")]
    Serialization(String),

    /// Bytes did not deserialize from bincode.
    #[error("deserialization failed: {0}")]
    Deserialization(String),

    /// A source that the graph reads has no entry in the input cache. The value
    /// is the source name.
    #[error("missing input: source '{0}' not found in cache")]
    MissingInput(String),

    /// A node returned an error or panicked.
    #[error("node execution failed: {0}")]
    NodeExecution(String),

    /// The graph failed outside a node, for example in the bridge to a package.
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
// The process-global computation-graph registry was removed in CLOACINA-T-0509.
// Constructors are owned by `cloacina::Runtime`, which is seeded from the
// `inventory` entries emitted by the `#[computation_graph]` macro.

/// Metadata about a registered computation graph.
///
/// The packaging FFI and the reconciler read `accumulator_names` and
/// `reaction_mode`. A graph that declares its own accumulators fills them from
/// that declaration. A split-form graph copies them from the declaration of its
/// reactor. A graph without a trigger has empty `accumulator_names` and
/// `trigger_reactor = None`.
pub struct ComputationGraphRegistration {
    /// The compiled graph function.
    pub graph_fn: CompiledGraphFn,
    /// The name of the reactor of this graph, if any. `None` for a graph
    /// without a trigger: a workflow task or a Python task calls such a graph
    /// directly (T-02/T-03).
    pub trigger_reactor: Option<String>,
    /// The accumulator names. For a split-form graph, these are the
    /// accumulators of the reactor. For a graph without a trigger, it is empty.
    pub accumulator_names: Vec<String>,
    /// The reaction mode: `"when_any"`, `"when_all"`, or `"none"` for a graph
    /// without a trigger.
    pub reaction_mode: String,
}

/// A function that makes the registration of a computation graph.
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
    /// The mode as text: `when_any` or `when_all`.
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
/// The unit struct that `#[reactor]` generates implements it. Code can read
/// the constants in `const` context. The `#[computation_graph]` macro uses them
/// to check at compile time that the entry accumulators of the graph are
/// accumulators of the reactor.
pub trait Reactor {
    /// Reactor name as declared in `#[reactor(name = "...")]`.
    const NAME: &'static str;
    /// The declared accumulator names, in the order of the `accumulators = [...]`
    /// clause. The macro rejects a duplicate name at expansion.
    const ACCUMULATORS: &'static [&'static str];
    /// Firing criteria.
    const REACTION_MODE: ReactionMode;
}

/// A reference to a packaged WASM reactor **constructor** carried by a reactor
/// declaration (CLOACINA-T-0830).
///
/// With this reference, the `evaluate` of the named WASM constructor makes the
/// firing decision of the reactor. `with_evaluator` installs it on the live
/// `ReactorRuntime`. It replaces the built-in `WhenAny`/`WhenAll` dirty-flag criteria.
/// The fields are the same as the `constructor!(...)` consumer surface of tasks
/// and triggers (CLOACINA-T-0829). So an author writes and resolves a reactor
/// constructor the same way:
///   * `from`: the provider package, `"name[@version]"`. The loader finds it on
///     the CLOACINA-T-0829 provider search path (`CLOACINA_PROVIDER_PATH` / `./providers` /
///     the process override).
///   * `constructor`: the constructor in that provider. The loader checks it
///     against the member `name`s in the `provider.json` of the provider.
///   * `config`: the author's `config = { name = value }` values, as
///     `(name, value)` pairs in the written order. The loader binds them by name.
///
/// The computation graph scheduler (`load_reactor`) resolves the reference when
/// the `constructors-wasm` feature is on. This type always compiles: it holds
/// only `String`/`serde_json::Value`, no wasmtime types.
#[derive(Debug, Clone)]
pub struct ReactorConstructorRef {
    /// Provider package reference, `"name[@version]"`.
    pub from: String,
    /// The name of the constructor: a member `name` in the `provider.json` of the provider.
    pub constructor: String,
    /// Author config as `(name, value)` pairs in written order; bound by name.
    pub config: Vec<(String, serde_json::Value)>,
    /// The tenant capability grants, as raw `(kind, patterns)` pairs (kinds:
    /// `http`, `tcp`, `fs`, `env`). They come from the `grants = { .. }` literal
    /// of the reactor's consumer surface (CLOACINA-T-0834). This type does not read
    /// them (like `config`). At load, the loader changes them to a fidius
    /// `EgressPolicy` and a capability allow-list. Empty: closed by default, and
    /// the constructor reaches nothing.
    pub grants: Vec<(String, Vec<String>)>,
    /// CLOACINA-T-0920: the author's optional trust-tier pin. It is the
    /// `runtime = "wasm"|"native"` literal of the consumer surface, or `None`
    /// with no pin. It is a `String`, so this crate does not depend on the
    /// constructor contract crate. The macro checks it at expansion, and the
    /// loader parses it again at load and fails on a bad value. With a pin, the
    /// load fails unless the runtime of the resolved provider agrees. `"native"`
    /// also accepts that `grants` are only advisory on that tier.
    pub runtime: Option<String>,
}

/// The declared kind and config of one accumulator of a reactor
/// (CLOACINA-T-0839). [`ReactorRegistration`] carries it. A load path that reads
/// the registrations at runtime then starts the right accumulator runtime, not
/// a passthrough. Packaged Python is such a path: there,
/// `@cloaca.state_accumulator` is the only declaration. `config` is the same
/// String-keyed map as the manifest overrides use (e.g. `capacity` for a state
/// accumulator).
#[derive(Debug, Clone)]
pub struct AccumulatorSpec {
    /// The name of the accumulator.
    pub name: String,
    /// "passthrough" | "stream" | "polling" | "batch" | "state".
    pub accumulator_type: String,
    /// The declared config, by name. The keys depend on the kind, for example
    /// `capacity` for a state accumulator.
    pub config: std::collections::HashMap<String, String>,
}

/// Runtime-side description of a reactor.
///
/// The inventory entry that the `#[reactor]` macro generates fills it.
#[derive(Debug, Clone)]
pub struct ReactorRegistration {
    /// The name of the reactor.
    pub name: String,
    /// The names of the accumulators of the reactor, in declared order.
    pub accumulator_names: Vec<String>,
    /// The declared accumulator kinds and configs, for some or all of
    /// `accumulator_names` (CLOACINA-T-0839). It is empty where the kind travels
    /// another way: a packaged Rust reactor carries it in the FFI metadata. The
    /// Python `@cloaca.reactor` path fills it from the accumulator decorators of
    /// the module. Without an entry, a consumer uses the manifest overrides, then
    /// passthrough.
    pub accumulator_specs: Vec<AccumulatorSpec>,
    /// When the reactor fires.
    pub reaction_mode: ReactionMode,
    /// The accumulators that `reaction_mode` reads (CLOACINA-T-1189):
    /// `when_all(a)` on a reactor of `a` and `b` fires when `a` has a new
    /// value. Empty: every accumulator of `accumulator_names`.
    pub criteria_accumulators: Vec<String>,
    /// An optional reference to a packaged WASM reactor constructor
    /// (CLOACINA-T-0830). With `Some(..)`, the `evaluate` of the WASM guest is the
    /// firing criteria of the reactor. `None` is the native dirty-flag reactor.
    pub constructor: Option<ReactorConstructorRef>,
}

/// A function that makes the registration of a reactor.
pub type ReactorConstructor = Box<dyn Fn() -> ReactorRegistration + Send + Sync>;

/// Compile-time handle for a computation graph declaration.
///
/// The `__CGHandle_<modname>` unit struct that `#[computation_graph]`
/// generates implements it. Other macros use it to name a graph by type path,
/// e.g. `#[task(invokes = computation_graph(H))]`. They check rules at compile
/// time with it, such as "the graph has no trigger".
pub trait Graph {
    /// Graph name (the macro's `mod` name).
    const NAME: &'static str;
    /// True when the graph declaration has no `trigger = reactor(...)`. Then a
    /// workflow task can call the graph directly.
    const IS_TRIGGERLESS: bool;
}

// Re-export types module for backward compat path: `cloacina_computation_graph::types::serialize`
/// The old path of the types: `cloacina_computation_graph::types`. It
/// re-exports the types of the crate root.
pub mod types {
    pub use crate::{GraphError, GraphResult, InputCache, SourceName, deserialize, serialize};
}
