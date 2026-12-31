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

//! # Constructor contract (COLLIERY-I-0131)
//!
//! The constructor contract of cloacina. The host loader (`cloacina`'s
//! `constructors-wasm` path, CLOACINA-T-0823) and a WASM guest constructor share
//! it. It holds two things:
//!
//! 1. **The constructor manifest schema** ([`ConstructorManifest`] / [`PrimitiveKind`]).
//!    The macros write this package metadata (CLOACINA-T-0826). The loader reads
//!    it to find the cloacina primitive of a component (task | trigger |
//!    accumulator | reactor), its param schema and its dependencies. The
//!    manifest does not cross the WASM boundary on a call. It goes with the
//!    component in the fidius package, as a member of `provider.json`
//!    ([`ProviderManifest`]).
//!
//! 2. **The wire types of each primitive at the WASM boundary.** Each value
//!    that crosses the sandbox has a serde form. The task `execute` and the
//!    trigger `poll` are async (CLOACINA-T-1304, COLLIERY-I-0700 D8). The
//!    accumulator, stream accumulator and reactor methods are sync. For the task
//!    primitive, the boundary moves a JSON string: `JSON(TaskInvocation)` in,
//!    `JSON(TaskOutcome)` out. This agrees with the first spike (a String wire)
//!    and with the `TaskExecutionRequest`/`TaskExecutionResult` FFI of cloacina,
//!    which carries the context as a JSON string.
//!
//! ## The `TaskConstructor` trait shape
//!
//! The interface of the task primitive has one method, at interface version 2:
//!
//! ```rust,ignore
//! // The native provider shell declares it with crate = "fidius_core"; the host
//! // loader re-declares the same trait to get the matching descriptor.
//! #[plugin_interface(version = 2, buffer = PluginAllocated, crate = "fidius_core")]
//! pub trait TaskConstructor: Send + Sync {
//!     /// `JSON(TaskInvocation)` in -> `JSON(TaskOutcome)` out.
//!     async fn execute(&self, invocation_json: String) -> String;
//! }
//! ```
//!
//! `async` is not part of the fidius interface hash. A provider from before the
//! change (interface version 1, sync `execute`) has the same hash and still
//! loads. A WASM guest for `wasm32-wasip2` keeps a sync export. Its shell runs
//! the future of the member to the end without a runtime
//! ([`__private::drive_without_runtime`]).
//!
//! The `#[plugin_interface]` declaration lives in the crate that sets the fidius
//! `crate =` target: the guest crate or the host loader. It cannot live here.
//! This crate does not use fidius, so serde alone builds it for wasm. The
//! method index of `execute` is `0` ([`METHOD_EXECUTE`]).
//!
//! The other primitives (trigger `poll`, accumulator `ingest`, reactor
//! `evaluate`) also take one JSON string and give one JSON string. The trigger
//! `poll` is async; `ingest` and `evaluate` are sync. The trigger uses
//! [`TriggerInvocation`] in and [`PollOutcome`] out, and the host loader
//! bridges it to `cloacina_workflow::Trigger` (CLOACINA-T-0824). The host loader
//! also bridges the accumulator ([`AccumulatorInvocation`] /
//! [`AccumulatorOutcome`]) and the reactor ([`ReactorInvocation`] /
//! [`ReactorOutcome`]).

#![warn(missing_docs)]

use serde::{Deserialize, Serialize};

/// The log lines of a native provider go to the host's log (CLOACINA-T-1150).
/// Native targets only: the wasm guest build stays serde-only.
// fidius's `#[host_interface]` emits `cfg(feature = "host")` items for the
// host side; this crate needs only the plugin side.
#[cfg(not(target_arch = "wasm32"))]
#[allow(unexpected_cfgs)]
pub mod host_log;

/// Credentials from the environment, by a provider's naming rule
/// (CLOACINA-T-1334).
pub mod credentials;

/// The shared base of the HTTP providers (CLOACINA-T-1334). Feature `http`.
#[cfg(feature = "http")]
pub mod http;

/// Re-export of the input-slot descriptor of COLLIERY-I-0127. The `params` of
/// the constructor manifest use this type itself, not a copy. So a constructor
/// describes its runtime inputs with the same JSON-Schema slots as the rest of
/// cloacina.
pub use cloacina_api_types::InputSlot;

/// The retry hint of a failed task (CLOACINA-T-1354): [`TaskOutcome::retry_hint`].
pub use cloacina_api_types::RetryHint;

/// The error that a body written with `#[constructor]` returns
/// (`Result<(), ConstructorError>`, CLOACINA-T-0826). It is small, and serde and
/// wasm can carry it. It holds a message. The glue of the macro puts the message
/// into `TaskOutcome.error` of the failed outcome. Make it with
/// [`ConstructorError::msg`], or with `From<String>` / `From<&str>`.
///
/// An error can carry a [`RetryHint`] (CLOACINA-T-1354): the macro glue puts it
/// on the failed `TaskOutcome`, and the host's retry check reads it. Set it
/// with [`ConstructorError::never_retry`] or [`ConstructorError::retry_after`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConstructorError {
    /// The error message. The host shows it as the error of the task.
    pub message: String,
    /// How the host retries the task. `None`: the task's retry policy alone
    /// decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_hint: Option<RetryHint>,
}

impl ConstructorError {
    /// Build an error from a message.
    pub fn msg(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_hint: None,
        }
    }

    /// This error with `hint` (CLOACINA-T-1354).
    pub fn with_retry_hint(mut self, hint: Option<RetryHint>) -> Self {
        self.retry_hint = hint;
        self
    }

    /// This error, and the host does not retry the task.
    pub fn never_retry(self) -> Self {
        self.with_retry_hint(Some(RetryHint::Never))
    }

    /// This error, and a retry waits at least `secs` seconds.
    pub fn retry_after(self, secs: u64) -> Self {
        self.with_retry_hint(Some(RetryHint::After { secs }))
    }
}

impl std::fmt::Display for ConstructorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConstructorError {}

impl From<String> for ConstructorError {
    fn from(message: String) -> Self {
        Self::msg(message)
    }
}

impl From<&str> for ConstructorError {
    fn from(message: &str) -> Self {
        Self::msg(message)
    }
}

/// The vtable method index of `TaskConstructor::execute` (the one async method).
pub const METHOD_EXECUTE: usize = 0;

/// The vtable method index of `TriggerConstructor::poll` (the one async method).
pub const METHOD_POLL: usize = 0;

/// The vtable method index of `AccumulatorConstructor::ingest` (the one sync
/// method, CLOACINA-T-0824).
pub const METHOD_INGEST: usize = 0;

/// The vtable method index of `ReactorConstructor::evaluate` (the one sync
/// method, CLOACINA-T-0824).
pub const METHOD_EVALUATE: usize = 0;

/// The vtable method index of `StreamAccumulatorConstructor::source`
/// (CLOACINA-T-0904). It is the server-streaming method of a stream accumulator,
/// which owns its loop. It is the first method of its interface, so its index is `0`.
pub const METHOD_SOURCE: usize = 0;

/// The vtable method index of `StreamAccumulatorConstructor::durable`
/// (CLOACINA-T-1323): the host tells the source how many of its items it
/// stored.
pub const METHOD_DURABLE: usize = 1;

/// The fidius interface version of the task constructor contract. It must agree
/// with the `version` of the guest and host `#[plugin_interface(version = ..)]`.
/// The loader compares it with [`ConstructorManifest::interface_version`].
///
/// Version 2 (CLOACINA-T-1304): `execute` is async. Version 1 (sync) still
/// loads: see [`task_interface_version_loads`].
pub const TASK_CONSTRUCTOR_INTERFACE_VERSION: u32 = 2;

/// The fidius interface version of the trigger constructor contract. The loader
/// compares it with [`ConstructorManifest::interface_version`] for a trigger.
///
/// Version 2 (CLOACINA-T-1304): `poll` is async, and the wire carries a
/// cursor. Version 1 (sync, no cursor) still loads: see
/// [`trigger_interface_version_loads`].
pub const TRIGGER_CONSTRUCTOR_INTERFACE_VERSION: u32 = 2;

/// The oldest task and trigger interface version the host loads: a provider
/// built before `execute` and `poll` became async.
pub const OLDEST_LOADED_CONSTRUCTOR_INTERFACE_VERSION: u32 = 1;

/// Whether the host loads a task member of this interface version.
pub fn task_interface_version_loads(version: u32) -> bool {
    (OLDEST_LOADED_CONSTRUCTOR_INTERFACE_VERSION..=TASK_CONSTRUCTOR_INTERFACE_VERSION)
        .contains(&version)
}

/// Whether the host loads a trigger member of this interface version.
pub fn trigger_interface_version_loads(version: u32) -> bool {
    (OLDEST_LOADED_CONSTRUCTOR_INTERFACE_VERSION..=TRIGGER_CONSTRUCTOR_INTERFACE_VERSION)
        .contains(&version)
}

/// The fidius interface version of the accumulator constructor contract (see
/// [`AccumulatorInvocation`]).
pub const ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION: u32 = 1;

/// The fidius interface version of the reactor constructor contract (see
/// [`ReactorInvocation`]).
pub const REACTOR_CONSTRUCTOR_INTERFACE_VERSION: u32 = 1;

/// The fidius interface version of the stream accumulator contract (CLOACINA-T-0904).
/// It is a separate interface: the server-streaming `source`, and `durable`.
/// The accumulator of one event at a time (`AccumulatorConstructor`, `ingest`)
/// keeps its own version. The `ConstructorManifest.interface` of the member is
/// `"stream-accumulator-constructor"`. Version 2 (CLOACINA-T-1323) added `durable`.
pub const STREAM_ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION: u32 = 2;

/// The `interface` string in the `ConstructorManifest` of a stream accumulator
/// member. With it, the loader takes the `call_streaming` path, not the `ingest`
/// path of one event at a time (CLOACINA-T-0904).
pub const STREAM_ACCUMULATOR_INTERFACE: &str = "stream-accumulator-constructor";

/// The cloacina runtime primitive that a WASM constructor implements. The loader
/// (CLOACINA-T-0823 for `Task`, CLOACINA-T-0824 for the others) reads it. It picks the
/// fidius interface descriptor of the primitive from it. It also registers the
/// component with the runtime part of that primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrimitiveKind {
    /// `execute(context) -> context`: the unit of work.
    Task,
    /// `poll() -> TriggerResult`: a trigger (CLOACINA-T-0824).
    Trigger,
    /// `ingest(event) -> buffer`: collects boundary events (CLOACINA-T-0824).
    Accumulator,
    /// `evaluate(criteria) -> fire?`: fires a computation graph (CLOACINA-T-0824).
    Reactor,
}

/// One `#[config]` field of a constructor, in declaration order. The generated
/// config struct of the guest decodes the fields in this order with bincode
/// (CLOACINA-T-0829).
///
/// fidius binds the config with bincode, which reads by position, not by name.
/// So the consumer (`constructor!(config = { name = value })`) cannot write the
/// values in the order the author wrote them. It first puts them in the
/// declaration order of the guest. This type carries that order and the Rust
/// type name of each field. The consumer then encodes each value as the type
/// that the guest expects. So `config = { … }` binds each value by its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigField {
    /// The name of the `#[config]` field: the key that a `constructor!` author writes.
    pub name: String,
    /// The Rust type name of the field (the last path segment), e.g. `String`,
    /// `i64`, `bool`, `f64`. The consumer uses it to encode the value with
    /// bincode, as the type that the config struct of the guest decodes.
    pub ty: String,
    /// The default of the field, as JSON text (`""`, `0`, `true`), from
    /// `#[config(default = ...)]` (CLOACINA-T-1355). A consumer that leaves the
    /// field out of `config = { … }` gets it. `None`: the consumer must give the field.
    /// A manifest from before this field decodes as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// The cloacina constructor manifest. The macros write it, at the same place
/// where they write the `PackageTasksMetadata` of a packaged workflow
/// (CLOACINA-T-0826). It goes into the fidius package as a member of the
/// [`ProviderManifest`] (`provider.json`), and the loader reads it there.
///
/// `interface` / `interface_version` link the manifest to the fidius descriptor
/// that the host loads. The host links the `interface_export` of the descriptor.
/// The `interface_version` must agree. The `fidius-interface-hash` export
/// guards integrity (CLOACINA-T-0821). The manifest only tells the loader *which*
/// descriptor and primitive to use. It is metadata, not the payload of a call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConstructorManifest {
    /// Constructor name (author-given, unique within a package).
    pub name: String,
    /// Constructor version (semver string).
    pub version: String,
    /// Which runtime primitive this constructor plugs into.
    pub primitive_kind: PrimitiveKind,
    /// fidius interface name (kebab) the component exports, e.g. `task-constructor`.
    pub interface: String,
    /// fidius interface version — must match the descriptor's interface version.
    pub interface_version: u32,
    /// Declared param schema (COLLIERY-I-0127 [`InputSlot`]s) for the constructor's
    /// injectable runtime surface (task context keys / trigger config / etc.).
    #[serde(default)]
    pub params: Vec<InputSlot>,
    /// The `#[config]` fields of the constructor, in declaration order
    /// (CLOACINA-T-0829). The `constructor!` consumer binds `config = { name = value }`
    /// by name against this list. It puts the values in declaration order. Then
    /// it encodes the config tuple with bincode, and fidius binds it at load.
    /// Empty for a constructor with no `#[config]` fields.
    #[serde(default)]
    pub config_fields: Vec<ConfigField>,
    /// Other constructors/packages this constructor depends on (names).
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Optional human description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional author.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

impl ConstructorManifest {
    /// Serialize to JSON. The package uses JSON, not TOML, because
    /// `InputSlot::schema` is an arbitrary JSON-Schema fragment.
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` when a value of the manifest does not
    /// serialize.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Parse the JSON of a manifest back into a manifest.
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` when `s` is not the JSON of a constructor
    /// manifest.
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// The runtime through which the host loads the component of a provider
/// (CLOACINA-T-0902 / COLLIERY-I-0138). All members of a suite share one runtime. The
/// author writes a provider the same way for each runtime: the `#[constructor]`
/// surface does not depend on the target. Only the generated glue and the load
/// path differ.
///
/// **Trust is not the same (COLLIERY-I-0138 sub-question (e)):** a WASM provider runs in
/// a wasmtime sandbox, and the host capability layer enforces its `grants`. A
/// native provider runs in the host process with full host trust. A tenant
/// gives the same trust to a packaged Rust workflow cdylib. So its `grants`
/// are only advisory and audit metadata. A native provider opens its sockets
/// and files itself, with or without a grant. This value makes the difference
/// clear when the author writes the provider and when a person installs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProviderRuntime {
    /// A WASM component in a sandbox (`wasm32-wasip2`). The host loads it with
    /// `load_wasm_configured` and enforces its `grants`. This is the default for
    /// a `provider.json` from before native providers.
    #[default]
    Wasm,
    /// A trusted native cdylib (host target). The host loads it with
    /// `load_library` and `PluginHandle::configure_in_process`. Its `grants` are
    /// only advisory.
    Native,
}

impl ProviderRuntime {
    /// Whether the host enforces the `grants` of this runtime (WASM sandbox), or
    /// they are only advisory (native, trusted, in the host process). The loader
    /// uses it to skip the grant translation for native. The author tools and
    /// the CLI use it to show the trust level.
    pub fn grants_enforced(self) -> bool {
        matches!(self, ProviderRuntime::Wasm)
    }
}

/// The package manifest of a **provider**: a *suite* of constructors
/// (CLOACINA-A-0011). One provider crate compiles to one component, which can
/// expose **N constructors**. This manifest (the `provider.json` of the package)
/// is the `List[Constructor]` index of them. A consumer selects a member with
/// `constructor = "<name>"`, and the loader carries that name in the
/// `configure` payload. So all members share the one fidius interface of their kind, with no
/// interface for each member and no fidius change. A provider with one
/// constructor is a suite of one.
///
/// `Constructor` is [`ConstructorManifest`], the descriptor of one member. The
/// member list replaces the older `constructor.json` sidecar of each constructor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderManifest {
    /// The provider name: the Cargo package name (the `from = "<name>"` that a
    /// consumer gives; CLOACINA-A-0010).
    pub name: String,
    /// Provider version (semver string), independent of cloacina's version.
    pub version: String,
    /// The file name of the one component in the package that implements each
    /// member constructor (one component for each provider; CLOACINA-A-0011). It
    /// is a `.wasm` component for `runtime = wasm`. It is a native cdylib
    /// (`.so`/`.dylib`) for `runtime = native` (CLOACINA-T-0905 selects the file
    /// for each architecture).
    pub component: String,
    /// The runtime through which this provider loads (CLOACINA-T-0902). All
    /// members of the suite share one runtime. The default is
    /// [`ProviderRuntime::Wasm`], so a `provider.json` from before native
    /// providers decodes with no change.
    #[serde(default)]
    pub runtime: ProviderRuntime,
    /// The member constructors this provider exposes, in declaration order.
    pub constructors: Vec<ConstructorManifest>,
}

impl ProviderManifest {
    /// Look up a member constructor by its `name` (the consumer's
    /// `constructor = "<name>"` selector). `None` if this provider has no such
    /// member.
    pub fn constructor(&self, name: &str) -> Option<&ConstructorManifest> {
        self.constructors.iter().find(|c| c.name == name)
    }

    /// Serialize to the JSON form that travels in the package (`provider.json`).
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` when a value of the manifest does not
    /// serialize.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Parse the package's `provider.json` back into a provider manifest.
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` when `s` is not the JSON of a provider
    /// manifest.
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

// ---------------------------------------------------------------------------
// Object-safe per-kind member traits — the suite dispatch seam (CLOACINA-A-0011).
// ---------------------------------------------------------------------------
//
// A provider is a SUITE: one WASM component exposes N member constructors behind
// ONE per-kind fidius interface, with the member chosen by name carried in the
// `configure` payload. The crate-level `constructor_provider!` shell holds the
// selected member as a `Box<dyn <Kind>Object>` and dispatches each call to it.
//
// These traits are the boxable, OBJECT-SAFE form of each primitive's single
// method (async for task and trigger, sync for the others) (`JSON(...Invocation)` in → `JSON(...Outcome)` out). They are plain
// Rust — deliberately fidius-agnostic — so the `#[constructor]`-generated
// `__<Struct>Configured` type implements one of them on every target (the impl is
// pure serde) while the fidius `#[plugin_impl]` glue lives only in the shell. The
// method names match the per-kind fidius interface (`execute`/`poll`/`ingest`/
// `evaluate`) but carry no `#[plugin_interface]` attribute — that is the shell's
// job. A single-constructor provider is just a suite of one.

/// The future of an async member call: it gives the outcome JSON.
///
/// On a native target the future is `Send`. So the runtime of the plugin can
/// run it on any thread, and a cancel stops it at its next await. A WASM guest
/// has one thread, so there the future does not have to be `Send`.
#[cfg(not(target_arch = "wasm32"))]
pub type MemberFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send + 'a>>;

/// The future of an async member call: it gives the outcome JSON.
#[cfg(target_arch = "wasm32")]
pub type MemberFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = String> + 'a>>;

/// The object-safe form of the task member: `JSON(TaskInvocation)` in →
/// `JSON(TaskOutcome)` out. The configured type that the macro generates
/// implements it. The provider shell holds it as `Box<dyn TaskObject>`.
///
/// Async (CLOACINA-T-1304): the member body may be `fn` or `async fn`.
pub trait TaskObject: Send + Sync {
    /// Runs the configured task member. `JSON(TaskInvocation)` in, `JSON(TaskOutcome)` out.
    fn execute(&self, invocation_json: String) -> MemberFuture<'_>;
}

/// The object-safe form of the trigger member: `JSON(TriggerInvocation)` in →
/// `JSON(PollOutcome)` out.
///
/// Async (CLOACINA-T-1304): the member body may be `fn` or `async fn`.
pub trait TriggerObject: Send + Sync {
    /// Runs the configured trigger member. `JSON(TriggerInvocation)` in, `JSON(PollOutcome)` out.
    fn poll(&self, invocation_json: String) -> MemberFuture<'_>;
}

/// A task member that a test can build (CLOACINA-T-1608).
///
/// `#[constructor(kind = task)]` implements it for the struct of the author:
/// do not implement it. `TaskMemberRunner` of the crate `cloacina-testing`
/// uses it, so that a test names no type that the macro makes.
#[cfg(not(target_arch = "wasm32"))]
pub trait TaskMember {
    /// The manifest entry of the member.
    fn manifest() -> ConstructorManifest;

    /// The member with `config`: a JSON object that has each `#[config]`
    /// field. It fills in no default.
    ///
    /// # Errors
    ///
    /// Returns an error when a field is missing, or when a value does not have the type of its field.
    fn from_config(config: serde_json::Value) -> Result<Box<dyn TaskObject>, serde_json::Error>;
}

/// A trigger member that a test can build: [`TaskMember`] for
/// `#[constructor(kind = trigger)]`.
#[cfg(not(target_arch = "wasm32"))]
pub trait TriggerMember {
    /// The manifest entry of the member.
    fn manifest() -> ConstructorManifest;

    /// The member with `config`, as [`TaskMember::from_config`] makes it.
    ///
    /// # Errors
    ///
    /// Returns an error when a field is missing, or when a value does not have the type of its field.
    fn from_config(config: serde_json::Value) -> Result<Box<dyn TriggerObject>, serde_json::Error>;
}

/// The object-safe form of the accumulator member: `JSON(AccumulatorInvocation)` in →
/// `JSON(AccumulatorOutcome)` out.
pub trait AccumulatorObject: Send + Sync {
    /// Runs the configured accumulator member. `JSON(AccumulatorInvocation)` in,
    /// `JSON(AccumulatorOutcome)` out.
    fn ingest(&self, invocation_json: String) -> String;
}

/// The object-safe form of a stream accumulator member, which owns its loop
/// (CLOACINA-T-0904). It has no `ingest` for each event. The configured member
/// gives the whole stream of boundary events at once. Each `String` item is the
/// JSON of one boundary: the shape of `AccumulatorOutcome.boundary_json`.
///
/// The server-streaming `source` method of the suite shell calls it. It wraps
/// the iterator in a `fidius::Stream<String>`. The host reads the stream with
/// `call_streaming` → `ChunkStream`. The iterator is `Send + 'static`: it
/// crosses to the stream bridge of the host and lives longer than the borrow of
/// `&self`. A real source (e.g. a Kafka consumer) owns what it needs. It makes
/// it from the bound config.
pub trait StreamAccumulatorObject: Send + Sync {
    /// Starts the configured stream source. It gives the boundary JSON items
    /// one at a time, when the host asks for them.
    ///
    /// The keepalive rule (CLOACINA-T-0906): an **empty string** item is a
    /// liveness tick, not a boundary. The host skips it. A source can block in
    /// `next()` on an external poll (e.g. Kafka). Such a source gives `""` at
    /// each poll timeout. Then the pump thread of the host gets an item at
    /// regular intervals. So the teardown of an idle stream ends within one poll
    /// interval, and the thread does not wait for ever.
    fn source(&self) -> Box<dyn Iterator<Item = String> + Send>;

    /// Starts the source, with the function through which the host tells what
    /// it stored (CLOACINA-T-1323). The default gives no function: then the host
    /// tells such a source nothing.
    fn source_acked(&self) -> AckedSource {
        AckedSource {
            items: self.source(),
            durable: None,
        }
    }
}

/// A started stream source, and the function the host calls with what it
/// stored (CLOACINA-T-1323).
pub struct AckedSource {
    /// The boundary-JSON items, as [`StreamAccumulatorObject::source`] gives
    /// them.
    pub items: Box<dyn Iterator<Item = String> + Send>,
    /// `durable(count)`: the host stored the first `count` items of `items`.
    /// The source does not have to give them again after a restart. The count
    /// does not include keepalive items (the empty string). The count never goes
    /// down. A source that reads from a broker commits its position here, and
    /// nowhere else.
    pub durable: Option<Box<dyn Fn(u64) + Send + Sync>>,
}

/// The object-safe form of the reactor member: `JSON(ReactorInvocation)` in →
/// `JSON(ReactorOutcome)` out.
pub trait ReactorObject: Send + Sync {
    /// Runs the configured reactor member. `JSON(ReactorInvocation)` in,
    /// `JSON(ReactorOutcome)` out.
    fn evaluate(&self, invocation_json: String) -> String;
}

// ---------------------------------------------------------------------------
// TASK primitive — the WASM-boundary wire types.
// ---------------------------------------------------------------------------

/// The input of the `execute` of a task constructor: the runtime context as a
/// JSON string. It is like `TaskExecutionRequest.context_json` of `cloacina`.
/// The async bridge of the host writes `Context<serde_json::Value>` to it before
/// the WASM call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskInvocation {
    /// The data map of a `Context<serde_json::Value>`, as JSON.
    pub context_json: String,
    /// The log context of the host for the call (CLOACINA-T-1310). The log
    /// lines of a native member go to the host with it. Then the host writes
    /// them in the span of the caller. A missing field (an old host) decodes as
    /// `None`. An old provider ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_context: Option<u64>,
}

/// The output of the `execute` of a task constructor. It is like the
/// `TaskExecutionResult` of cloacina. On success, the host bridge makes the
/// `Context` again from `context_json`. Else it gives `error` as a `TaskError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskOutcome {
    /// `true` when the task succeeded.
    pub success: bool,
    /// The data map of the output context, as JSON. Present on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_json: Option<String>,
    /// The error message of a failed task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How the host retries a failed task (CLOACINA-T-1354): `Never`, or
    /// `After { secs }`. `None`: the task's retry policy alone decides. The
    /// JSON of an old provider has no field, and decodes as `None`. An old host
    /// ignores the field, so the interface version stays the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_hint: Option<RetryHint>,
}

impl TaskOutcome {
    /// A successful outcome with the updated context JSON.
    pub fn ok(context_json: String) -> Self {
        Self {
            success: true,
            context_json: Some(context_json),
            error: None,
            retry_hint: None,
        }
    }

    /// A failed outcome with an error message. The host gives it as a `TaskError`.
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            success: false,
            context_json: None,
            error: Some(message.into()),
            retry_hint: None,
        }
    }

    /// A failed outcome from a member's error, with its retry hint.
    pub fn from_error(error: &ConstructorError) -> Self {
        Self {
            retry_hint: error.retry_hint,
            ..Self::err(error.message.clone())
        }
    }
}

// ---------------------------------------------------------------------------
// TRIGGER primitive — the WASM-boundary wire types (CLOACINA-T-0824).
// ---------------------------------------------------------------------------

/// The input of the `poll` of a trigger constructor. Each constructor method
/// takes one argument across the boundary, so the host gives this envelope.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TriggerInvocation {
    /// Reserved. Empty for all current poll calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_json: Option<String>,
    /// The cursor the trigger returned from its last poll (COLLIERY-I-0700
    /// D2), or `None` when it has none. JSON missing the field decodes as
    /// `None`, so the JSON of an old host still decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<serde_json::Value>,
    /// The host's log context of the call (CLOACINA-T-1310), as for
    /// [`TaskInvocation::log_context`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_context: Option<u64>,
}

/// The output of the `poll` of a trigger constructor. The host bridge changes it
/// to a `cloacina_workflow::TriggerResult`: `fire == true` →
/// `Fire(context_json?)`, `fire == false` → `Skip`. The host gives an `error`
/// as a `TriggerError::PollError`, and polls again at the next tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollOutcome {
    /// Whether the workflow should fire this tick.
    pub fire: bool,
    /// An optional `Context`, as JSON, to fire with. It has a meaning only when
    /// `fire` is true. `None` fires with no context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_json: Option<String>,
    /// An optional poll error. The host gives it as `TriggerError::PollError`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The cursor to give to the next poll (COLLIERY-I-0700 D2), or `None` for
    /// no cursor. A member written with `#[constructor]` returns the cursor it
    /// got unless it sets a new one. JSON missing the field (an old provider)
    /// decodes as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<serde_json::Value>,
}

impl PollOutcome {
    /// Fire the workflow, optionally carrying a context JSON.
    pub fn fire(context_json: Option<String>) -> Self {
        Self {
            fire: true,
            context_json,
            error: None,
            cursor: None,
        }
    }

    /// Skip this tick (keep polling).
    pub fn skip() -> Self {
        Self {
            fire: false,
            context_json: None,
            error: None,
            cursor: None,
        }
    }

    /// A failed poll. The host gives it as `TriggerError::PollError`.
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            fire: false,
            context_json: None,
            error: Some(message.into()),
            cursor: None,
        }
    }

    /// The same outcome with a cursor for the next poll. JSON `null` is no
    /// cursor.
    pub fn with_cursor(mut self, cursor: serde_json::Value) -> Self {
        self.cursor = if cursor.is_null() { None } else { Some(cursor) };
        self
    }
}

// ---------------------------------------------------------------------------
// Support for the code that `#[constructor]` and `constructor_provider!` make.
// Not part of the public contract.
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub mod __private {
    use std::future::Future;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Wake, Waker};

    /// The value that a member body returned, before it becomes a future. A body
    /// written as `async fn` returns a future; one written as `fn` returns
    /// its result. `Body(Some(x)).into_member_future()` gives a future in both
    /// cases: method lookup takes [`AsyncBody`] (by value) when `x` is a
    /// future, else [`SyncBody`] (by `&mut`).
    pub struct Body<T>(pub Option<T>);

    /// A body written as `async fn`: its future as it is.
    pub trait AsyncBody {
        type Fut: Future;
        fn into_member_future(self) -> Self::Fut;
    }

    impl<F: Future> AsyncBody for Body<F> {
        type Fut = F;
        fn into_member_future(self) -> F {
            self.0.expect("member body taken once")
        }
    }

    /// A body written as `fn`: its result, ready at once.
    pub trait SyncBody {
        type Fut: Future;
        fn into_member_future(self) -> Self::Fut;
    }

    impl<T> SyncBody for &mut Body<T> {
        type Fut = std::future::Ready<T>;
        fn into_member_future(self) -> std::future::Ready<T> {
            std::future::ready(self.0.take().expect("member body taken once"))
        }
    }

    /// The failed outcome of the error a member body returned
    /// (CLOACINA-T-1354). `(&ErrorOutcome(&e)).task_outcome()`: method lookup
    /// takes [`HintedErrorOutcome`] for a [`crate::ConstructorError`], so its
    /// retry hint goes on the outcome, else [`PlainErrorOutcome`] (the text of
    /// the error).
    pub struct ErrorOutcome<'a, E>(pub &'a E);

    /// A [`crate::ConstructorError`]: its message and its retry hint.
    pub trait HintedErrorOutcome {
        fn task_outcome(&self) -> crate::TaskOutcome;
    }

    impl HintedErrorOutcome for ErrorOutcome<'_, crate::ConstructorError> {
        fn task_outcome(&self) -> crate::TaskOutcome {
            crate::TaskOutcome::from_error(self.0)
        }
    }

    /// Any other error: its text, with no retry hint.
    pub trait PlainErrorOutcome {
        fn task_outcome(&self) -> crate::TaskOutcome;
    }

    impl<E: std::fmt::Display> PlainErrorOutcome for &ErrorOutcome<'_, E> {
        fn task_outcome(&self) -> crate::TaskOutcome {
            crate::TaskOutcome::err(format!("{}", self.0))
        }
    }

    struct Woken(AtomicBool);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Runs a future to its end on this thread, with no runtime. Gives `None`
    /// when the future waits and nothing has woken it: with no runtime and one
    /// thread, nothing ever will. The `wasm32-wasip2` provider shell uses this
    /// to call an async member from its sync export; a member that waits on
    /// I/O needs a `wasm32-wasip3` build.
    pub fn drive_without_runtime<F: Future>(fut: F) -> Option<F::Output> {
        let woken = Arc::new(Woken(AtomicBool::new(false)));
        let waker = Waker::from(woken.clone());
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(fut);
        loop {
            woken.0.store(false, Ordering::SeqCst);
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(out) => return Some(out),
                Poll::Pending if woken.0.load(Ordering::SeqCst) => continue,
                Poll::Pending => return None,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ACCUMULATOR primitive — wire types (CLOACINA-T-0824 continuation).
// ---------------------------------------------------------------------------

/// The input of the `ingest` of an accumulator constructor: one raw event. It is
/// like `Accumulator::process(event: Vec<u8>) -> Option<Output>` of `cloacina`.
/// But the event bytes must be UTF-8 JSON, and they go as a JSON string, as for
/// the other primitives. The host event loop calls `ingest` for each event. It
/// sends each boundary that comes out to the reactor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccumulatorInvocation {
    /// The raw event payload as a JSON string. The guest decodes it; the runtime
    /// does not read the format. This is the same as the native `Accumulator`
    /// contract.
    pub event_json: String,
}

/// The output of the `ingest` of an accumulator constructor: an optional
/// boundary for the reactor (like `Option<Self::Output>`). `boundary_json == None`
/// means "the member kept the event, and gave no boundary for it".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccumulatorOutcome {
    /// The boundary, as JSON, to send to the reactor, if the member made one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary_json: Option<String>,
    /// An optional ingest error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// REACTOR primitive — wire types (CLOACINA-T-0824 continuation).
// ---------------------------------------------------------------------------

/// The input of the `evaluate` of a reactor constructor: the boundaries that the
/// reactor holds now, one JSON value for each named accumulator slot. It is like
/// the check of the firing criteria of a reactor over its accumulators.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReactorInvocation {
    /// The boundaries as JSON, keyed by accumulator name.
    pub boundaries_json: String,
}

/// The output of the `evaluate` of a reactor constructor: whether to fire the
/// computation graph, and the context to fire it with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReactorOutcome {
    /// Whether the input meets the firing criteria of the reactor.
    pub fire: bool,
    /// The context, as JSON, to fire the graph with (only when `fire`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_json: Option<String>,
    /// An optional evaluate error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_round_trips_through_json() {
        let m = ConstructorManifest {
            name: "greet".into(),
            version: "0.1.0".into(),
            primitive_kind: PrimitiveKind::Task,
            interface: "task-constructor".into(),
            interface_version: TASK_CONSTRUCTOR_INTERFACE_VERSION,
            params: vec![InputSlot::required(
                "name",
                serde_json::json!({"type": "string"}),
            )],
            config_fields: vec![
                ConfigField {
                    name: "prefix".into(),
                    ty: "String".into(),
                    default: None,
                },
                ConfigField {
                    name: "suffix".into(),
                    ty: "String".into(),
                    default: Some("\"\"".into()),
                },
            ],
            dependencies: vec![],
            description: Some("prefixes a name".into()),
            author: None,
        };
        let json = m.to_json().unwrap();
        // A field with no default writes no `default` key, so older readers
        // see the manifest they know.
        assert_eq!(json.matches("\"default\"").count(), 1, "{json}");
        let back = ConstructorManifest::from_json(&json).unwrap();
        assert_eq!(m, back);
        assert_eq!(back.primitive_kind, PrimitiveKind::Task);
        assert_eq!(back.params[0].name, "name");
        assert_eq!(back.config_fields[0].name, "prefix");
    }

    /// CLOACINA-T-1354: the retry hint is optional on the wire. The JSON of an
    /// old provider (no field) decodes as no hint. An old host does not know the
    /// field, but it still decodes the JSON of a new provider.
    #[test]
    fn the_retry_hint_is_optional_on_the_wire() {
        let old: TaskOutcome =
            serde_json::from_str(r#"{"success":false,"error":"HTTP 500"}"#).unwrap();
        assert_eq!(old, TaskOutcome::err("HTTP 500"));
        assert_eq!(old.retry_hint, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("retry_hint"));

        let new = TaskOutcome::from_error(&ConstructorError::msg("HTTP 429").never_retry());
        let json = serde_json::to_string(&new).unwrap();
        assert!(json.contains(r#""retry_hint":{"kind":"never"}"#), "{json}");
        assert_eq!(serde_json::from_str::<TaskOutcome>(&json).unwrap(), new);

        #[derive(Deserialize)]
        struct OldTaskOutcome {
            success: bool,
            error: Option<String>,
        }
        let seen_by_old_host: OldTaskOutcome = serde_json::from_str(&json).unwrap();
        assert!(!seen_by_old_host.success);
        assert_eq!(seen_by_old_host.error.as_deref(), Some("HTTP 429"));

        let after = TaskOutcome::from_error(&ConstructorError::msg("x").retry_after(30));
        assert_eq!(after.retry_hint, Some(RetryHint::After { secs: 30 }));
    }

    #[test]
    fn task_wire_round_trips() {
        let inv = TaskInvocation {
            context_json: r#"{"name":"world"}"#.into(),
            log_context: None,
        };
        let s = serde_json::to_string(&inv).unwrap();
        let back: TaskInvocation = serde_json::from_str(&s).unwrap();
        assert_eq!(inv, back);

        let out = TaskOutcome::ok(r#"{"name":"world","result":"hi world"}"#.into());
        let s = serde_json::to_string(&out).unwrap();
        let back: TaskOutcome = serde_json::from_str(&s).unwrap();
        assert_eq!(out, back);
        assert!(back.success);

        let err = TaskOutcome::err("boom");
        assert!(!err.success);
        assert_eq!(err.error.as_deref(), Some("boom"));
    }

    #[test]
    fn trigger_wire_round_trips() {
        let inv = TriggerInvocation::default();
        let s = serde_json::to_string(&inv).unwrap();
        let back: TriggerInvocation = serde_json::from_str(&s).unwrap();
        assert_eq!(inv, back);

        let fire = PollOutcome::fire(Some(r#"{"hit":true}"#.into()));
        let s = serde_json::to_string(&fire).unwrap();
        let back: PollOutcome = serde_json::from_str(&s).unwrap();
        assert_eq!(fire, back);
        assert!(back.fire);
        assert_eq!(back.context_json.as_deref(), Some(r#"{"hit":true}"#));

        let skip = PollOutcome::skip();
        assert!(!skip.fire);
        assert!(skip.context_json.is_none());

        let err = PollOutcome::err("poll boom");
        assert!(!err.fire);
        assert_eq!(err.error.as_deref(), Some("poll boom"));
    }

    #[test]
    fn trigger_cursor_rides_both_ways() {
        let inv = TriggerInvocation {
            context_json: None,
            cursor: Some(serde_json::json!({"last_id": 7})),
            log_context: None,
        };
        let s = serde_json::to_string(&inv).unwrap();
        assert_eq!(s, r#"{"cursor":{"last_id":7}}"#);
        assert_eq!(serde_json::from_str::<TriggerInvocation>(&s).unwrap(), inv);

        let out = PollOutcome::skip().with_cursor(serde_json::json!({"last_id": 8}));
        let s = serde_json::to_string(&out).unwrap();
        let back: PollOutcome = serde_json::from_str(&s).unwrap();
        assert_eq!(back.cursor, Some(serde_json::json!({"last_id": 8})));
        assert!(!back.fire);
    }

    #[test]
    fn old_trigger_json_without_a_cursor_still_decodes() {
        // The JSON of a host and a provider built before the cursor existed.
        let inv: TriggerInvocation = serde_json::from_str("{}").unwrap();
        assert_eq!(inv.cursor, None);
        let out: PollOutcome =
            serde_json::from_str(r#"{"fire":true,"context_json":"{}"}"#).unwrap();
        assert!(out.fire);
        assert_eq!(out.cursor, None);
        // No cursor writes no field, so an old reader sees the old JSON.
        assert_eq!(
            serde_json::to_string(&PollOutcome::skip()).unwrap(),
            r#"{"fire":false}"#
        );
    }

    #[test]
    fn task_and_trigger_interface_versions_went_up_and_the_old_one_still_loads() {
        assert_eq!(TASK_CONSTRUCTOR_INTERFACE_VERSION, 2);
        assert_eq!(TRIGGER_CONSTRUCTOR_INTERFACE_VERSION, 2);
        for v in [1, 2] {
            assert!(task_interface_version_loads(v));
            assert!(trigger_interface_version_loads(v));
        }
        assert!(!task_interface_version_loads(3));
        assert!(!trigger_interface_version_loads(0));
        // The other kinds did not change.
        assert_eq!(ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION, 1);
        assert_eq!(REACTOR_CONSTRUCTOR_INTERFACE_VERSION, 1);
        assert_eq!(STREAM_ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION, 2);
    }

    #[test]
    fn drive_without_runtime_runs_a_ready_future_and_refuses_one_that_waits() {
        assert_eq!(__private::drive_without_runtime(async { 5 }), Some(5));
        // A future that wakes itself and then finishes still completes.
        let mut first = true;
        let yields = std::future::poll_fn(move |cx| {
            if first {
                first = false;
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(9)
            }
        });
        assert_eq!(__private::drive_without_runtime(yields), Some(9));
        // A future that nothing will wake cannot complete without a runtime.
        assert_eq!(
            __private::drive_without_runtime(std::future::pending::<u8>()),
            None
        );
    }

    #[test]
    fn accumulator_and_reactor_wire_round_trip() {
        let acc = AccumulatorOutcome {
            boundary_json: Some(r#"{"sum":3}"#.into()),
            error: None,
        };
        let s = serde_json::to_string(&acc).unwrap();
        assert_eq!(serde_json::from_str::<AccumulatorOutcome>(&s).unwrap(), acc);

        let rea = ReactorOutcome {
            fire: true,
            context_json: Some(r#"{"go":1}"#.into()),
            error: None,
        };
        let s = serde_json::to_string(&rea).unwrap();
        assert_eq!(serde_json::from_str::<ReactorOutcome>(&s).unwrap(), rea);
    }
}
