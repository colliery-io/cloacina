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

// The fidius `#[plugin_interface]` macro emits a `#[cfg(host)]`-style gate that
// the workspace's check-cfg lint flags as unknown — benign (see CLOACI-T-0821).
#![allow(unexpected_cfgs)]

//! WASM constructor loader + primitive adapters (CLOACI-I-0132 / T-0823, T-0824).
//!
//! Loads a WASM **constructor** package (a `.wasm` component + a sidecar
//! `constructor.json` manifest) and wraps the configured fidius handle as the
//! cloacina primitive the manifest's `primitive_kind` names — a
//! [`crate::task::Task`] (T-0823) or a [`crate::trigger::Trigger`] (T-0824) —
//! that the existing async executor / scheduler can run unchanged, then
//! registers it into a [`Runtime`] so it participates in workflows/schedules
//! exactly like a macro-authored one.
//!
//! Gated behind the default-OFF `constructors-wasm` feature: enabling it turns on
//! `fidius-host`'s `wasm` feature (→ wasmtime/cranelift) and pulls
//! `fidius-macro` + `cloacina-constructor-contract`. The default cloacina build
//! pulls none of this (verified via `cargo tree`).
//!
//! ## Flow (per primitive)
//!
//! 1. Read the package's `constructor.json` into an [`ConstructorManifest`].
//! 2. Require the `primitive_kind` the caller asked for and an
//!    `interface_version` matching that primitive's contract.
//! 3. `load_wasm_configured(component, &config)` — config binds ONCE at load.
//! 4. Wrap the handle as the matching adapter: serialize the async input →
//!    `JSON(...Invocation)` → fidius `call_method_async` (CLOACINA-T-1306) →
//!    parse `JSON(...Outcome)` → rebuild the async result, surfacing a failed
//!    outcome as the primitive's normal error. A task member's WASM instance is
//!    new for each run; a trigger member keeps one instance.
//!    - TASK: `Context` → [`TaskInvocation`] / [`TaskOutcome`] → `Context`.
//!    - TRIGGER: `()` → [`TriggerInvocation`] / [`PollOutcome`] →
//!      [`TriggerResult`].
//!
//! ## Runtime registration
//!
//! [`load_constructor`] reads the manifest and dispatches on `primitive_kind`,
//! registering the configured primitive into a [`Runtime`] (Task →
//! [`Runtime::register_task`], Trigger → [`Runtime::register_trigger`]). The
//! registered constructor hands out `Arc` clones that share the one configured
//! fidius handle, so every `get_task`/`get_trigger` call dispatches into the
//! same sandboxed instance.
//!
//! ## Accumulator + reactor (CLOACI-T-0828)
//!
//! These two primitives are NOT plain `Runtime` constructors, so they are wired
//! differently from task/trigger:
//!
//!   * ACCUMULATOR — [`WasmAccumulatorConstructor`] implements
//!     [`Accumulator`](crate::computation_graph::accumulator::Accumulator)
//!     directly; [`load_accumulator_constructor`] returns it for
//!     `accumulator_runtime` to drive. `Accumulator::process` is SYNC, so the
//!     bridge calls the blocking wasmtime `ingest` directly (no `spawn_blocking`).
//!   * REACTOR — the reactor's firing decision is now pluggable via the
//!     [`ReactorFireDecider`] seam added to
//!     [`Reactor`](crate::computation_graph::reactor::Reactor)
//!     (`with_evaluator`). [`WasmReactorConstructor`] implements it, bridging the
//!     async decision to a `spawn_blocking` `evaluate`. The bridge + seam are
//!     proven against `Reactor` directly; threading a reactor constructor through
//!     the CG SCHEDULER's package-load path is a documented remaining lift.
//!
//! The `#[constructor]` authoring macro covers all four kinds (task/trigger T-0826,
//! accumulator/reactor T-0828).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use serde::Serialize;

use cloacina_constructor_contract::{
    ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION, AccumulatorInvocation, AccumulatorOutcome,
    ConstructorManifest, METHOD_DURABLE, METHOD_EVALUATE, METHOD_EXECUTE, METHOD_INGEST,
    METHOD_POLL, METHOD_SOURCE, PollOutcome, PrimitiveKind, ProviderManifest, ProviderRuntime,
    REACTOR_CONSTRUCTOR_INTERFACE_VERSION, ReactorInvocation, ReactorOutcome,
    STREAM_ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION, TASK_CONSTRUCTOR_INTERFACE_VERSION,
    TRIGGER_CONSTRUCTOR_INTERFACE_VERSION, TaskInvocation, TaskOutcome, TriggerInvocation,
};
use fidius_host::PluginHost;

use super::grants::{GrantSpec, ResolvedGrants, lint_unmet_intents, translate};

use crate::computation_graph::accumulator::{Accumulator, AccumulatorError, EventSource};
use crate::computation_graph::reactor::ReactorFireDecider;
use crate::computation_graph::types::InputCache;
use crate::context::Context;
use crate::error::TaskError;
use crate::registry::error::LoaderError;
use crate::runtime::Runtime;
use crate::task::{Task, TaskNamespace};
use crate::trigger::{Trigger, TriggerResult};
// The leaf-crate `Trigger` trait (re-exported as `crate::trigger::Trigger`)
// returns `cloacina_workflow::TriggerError`, NOT the engine-local
// `crate::trigger::TriggerError`, so the `impl Trigger` must use that type.
use cloacina_workflow::TriggerError;

/// Host-side re-declaration of the TASK-constructor interface. This is the SAME
/// trait shape the guest implements; declaring it with `crate = "fidius_core"`
/// makes the fidius macro emit the matching `TaskConstructor_WASM_DESCRIPTOR` (in
/// the companion `__fidius_TaskConstructor` module) that the loader links the
/// component against. The `fidius-interface-hash` export then gates integrity at
/// load (CLOACI-T-0821).
///
/// Interface version 2 (CLOACINA-T-1304): a provider declares `execute` as
/// `async fn`. The host declares it sync here: `async` is not part of the
/// interface hash, so the descriptors match. The host calls it by index with
/// `call_method_async` (CLOACINA-T-1306), which takes the async entry point
/// when the member has one and fidius's blocking fallback when not.
#[fidius_macro::plugin_interface(version = 2, buffer = PluginAllocated, crate = "fidius_core")]
pub trait TaskConstructor: Send + Sync {
    /// `JSON(TaskInvocation)` in -> `JSON(TaskOutcome)` out.
    fn execute(&self, invocation_json: String) -> String;
}

/// Host-side re-declaration of the TRIGGER-constructor interface (CLOACI-T-0824).
/// Same trait shape the guest implements; the fidius macro emits the matching
/// `TriggerConstructor_WASM_DESCRIPTOR` (in `__fidius_TriggerConstructor`) the loader
/// links the component against. Single SYNC method — the WASM analogue of the
/// async `cloacina_workflow::Trigger::poll`.
///
/// Interface version 2 (CLOACINA-T-1304): a provider declares `poll` as
/// `async fn`; the host calls it with `call_method_async`, as for
/// [`TaskConstructor`].
#[fidius_macro::plugin_interface(version = 2, buffer = PluginAllocated, crate = "fidius_core")]
pub trait TriggerConstructor: Send + Sync {
    /// `JSON(TriggerInvocation)` in -> `JSON(PollOutcome)` out.
    fn poll(&self, invocation_json: String) -> String;
}

/// Whether the loader takes a member of `kind` that declares interface
/// `version`. A task or trigger member built before `execute` and `poll`
/// became async (version 1) still loads (CLOACINA-T-1304); the other kinds
/// must match `expected`.
fn interface_version_loads(kind: PrimitiveKind, version: u32, expected: u32) -> bool {
    match kind {
        PrimitiveKind::Task => cloacina_constructor_contract::task_interface_version_loads(version),
        PrimitiveKind::Trigger => {
            cloacina_constructor_contract::trigger_interface_version_loads(version)
        }
        PrimitiveKind::Accumulator | PrimitiveKind::Reactor => version == expected,
    }
}

/// The sidecar manifest filename inside a WASM constructor package.
pub const CONSTRUCTOR_MANIFEST_FILE: &str = "constructor.json";

/// The provider-index filename inside a WASM provider package (CLOACI-A-0011): the
/// `ProviderManifest` listing every member constructor the suite exposes.
pub const PROVIDER_MANIFEST_FILE: &str = "provider.json";

/// The host-side **name-in-configure** wire wrapper (CLOACI-A-0011). A provider is a
/// suite of N members behind ONE per-kind fidius interface; the member is chosen by
/// NAME carried in the `configure` payload. The host serializes `(name, the member's
/// config bytes)` and the guest shell's `configure` decodes it, looks up the member,
/// and hands `config` to that member's `__constructor_make`.
///
/// The field order/types are byte-identical to the macro-emitted guest
/// `__Provider<Kind>Configure { name: String, config: Vec<u8> }`. `config` is the
/// member's own config tuple pre-serialized with fidius's wire codec
/// ([`fidius_core::wire::serialize`]) — the SAME bytes the guest decodes as the
/// member's `__<Struct>Config` today, so a suite-of-one is wire-compatible with the
/// pre-suite single-constructor encoding plus the leading name.
#[derive(serde::Serialize)]
struct ProviderConfigure {
    name: String,
    config: Vec<u8>,
}

/// Read and parse a provider package's `provider.json` into a [`ProviderManifest`].
pub fn read_provider_manifest(package_dir: &Path) -> Result<ProviderManifest, LoaderError> {
    let path = package_dir.join(PROVIDER_MANIFEST_FILE);
    let raw = std::fs::read_to_string(&path).map_err(|e| LoaderError::FileSystem {
        path: path.display().to_string(),
        error: e.to_string(),
    })?;
    ProviderManifest::from_json(&raw).map_err(|e| LoaderError::ManifestParse {
        reason: format!("{PROVIDER_MANIFEST_FILE}: {e}"),
    })
}

/// Read a provider's `provider.json` and select the named member, failing closed
/// (naming the available members) if the suite has no such constructor.
fn read_member_manifest(
    package_dir: &Path,
    constructor_name: &str,
) -> Result<ConstructorManifest, LoaderError> {
    let provider = read_provider_manifest(package_dir)?;
    provider
        .constructor(constructor_name)
        .cloned()
        .ok_or_else(|| LoaderError::Validation {
            reason: format!(
                "provider '{}' has no constructor '{}'; members: [{}]",
                provider.name,
                constructor_name,
                provider
                    .constructors
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })
}

/// Build the [`ProviderConfigure`] name-in-configure wrapper: pre-serialize the
/// member's config tuple with fidius's wire codec, then tag it with the member name
/// the guest shell dispatches on.
fn wrap_member_config<C: Serialize>(
    constructor_name: &str,
    config: &C,
) -> Result<ProviderConfigure, LoaderError> {
    let inner = fidius_core::wire::serialize(config).map_err(|e| LoaderError::Validation {
        reason: format!("serialize config for constructor '{constructor_name}': {e}"),
    })?;
    Ok(ProviderConfigure {
        name: constructor_name.to_string(),
        config: inner,
    })
}

// ===========================================================================
// NATIVE provider load path (CLOACI-T-0902 / I-0139)
// ===========================================================================
//
// A provider whose `provider.json` declares `runtime = "native"` ships a host
// cdylib (the T-0903 native shell) instead of a `wasm32-wasip2` component. It is
// loaded IN-PROCESS via `fidius_host::loader::load_library` +
// `PluginHandle::configure_from_loaded` (fidius 0.5.6), the dynamic-load analogue
// of the WASM path's `load_wasm_configured_with_grants`. Native providers run with
// full host trust — the same trust surface a packaged Rust workflow cdylib already
// has — so capability `grants` are ADVISORY only (I-0139 (e)); no `WasiCtx` /
// `EgressPolicy` is applied. `fidius`'s wasm-only `find_wasm_package` never matches
// a native package, so the package dir is resolved here by scanning the search path
// for a matching `provider.json`.

/// Scan `search_path` (one level, mirroring `find_wasm_package`) for a NATIVE
/// provider package named `package_name`. Returns `Ok(None)` when none is present
/// — the package is absent OR is a WASM provider — so the caller falls through to
/// the WASM load path; `Ok(Some((dir, manifest)))` for a native provider.
fn resolve_native_provider(
    search_path: &Path,
    package_name: &str,
) -> Result<Option<(std::path::PathBuf, ProviderManifest)>, LoaderError> {
    if !search_path.is_dir() {
        return Ok(None);
    }
    let entries = std::fs::read_dir(search_path).map_err(|e| LoaderError::FileSystem {
        path: search_path.display().to_string(),
        error: e.to_string(),
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        // Only a directory that holds a parseable provider.json is a candidate.
        if let Ok(provider) = read_provider_manifest(&path)
            && provider.name == package_name
            && provider.runtime == ProviderRuntime::Native
        {
            return Ok(Some((path, provider)));
        }
    }
    Ok(None)
}

/// Load a configured member from a NATIVE provider cdylib. Returns `Ok(None)` when
/// `package_name` is not a native provider in `search_path` (caller then takes the
/// WASM path). On the native path it `dlopen`s the provider cdylib, selects the
/// per-kind holder plugin (`__Provider{Task,Trigger,Accumulator,Reactor}`), and
/// binds the member's config once via `configure_from_loaded`. NO grants/egress
/// are applied (native = trusted, I-0139 (e)).
fn load_native_member<C: Serialize>(
    search_path: &Path,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    expected_kind: PrimitiveKind,
    expected_iface_version: u32,
    holder_plugin: &str,
) -> Result<Option<(fidius_host::PluginHandle, ConstructorManifest)>, LoaderError> {
    let Some((dir, provider)) = resolve_native_provider(search_path, package_name)? else {
        return Ok(None);
    };

    let member = provider
        .constructor(constructor_name)
        .cloned()
        .ok_or_else(|| LoaderError::Validation {
            reason: format!(
                "native provider '{}' has no constructor '{}'; members: [{}]",
                provider.name,
                constructor_name,
                provider
                    .constructors
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })?;

    if member.primitive_kind != expected_kind {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' is {:?}, not {:?}",
                member.name, member.primitive_kind, expected_kind
            ),
        });
    }
    if !interface_version_loads(
        expected_kind,
        member.interface_version,
        expected_iface_version,
    ) {
        return Err(LoaderError::Validation {
            reason: format!(
                "native constructor '{}' declares interface v{}, loader supports v{}",
                member.name, member.interface_version, expected_iface_version
            ),
        });
    }

    // Same name-in-configure wrapper the WASM path uses (positional bincode config
    // tagged with the member name the suite shell name-dispatches on).
    let configure = wrap_member_config(constructor_name, config)?;
    let lib_path = dir.join(&provider.component);
    let loaded = crate::registry::loader::load_native_library(&lib_path).map_err(|e| {
        LoaderError::LibraryLoad {
            path: lib_path.display().to_string(),
            // Name the host triple: a wrong-arch cdylib (a bundle built on a
            // different arch, CLOACI-T-0908) dies here and should read as an
            // arch mismatch, not corruption.
            error: format!(
                "load_library (native provider, host triple '{}'): {e} — if this is a \
                 wrong-arch cdylib, the per-target compiler has not filled this arch yet",
                crate::fleet::protocol::host_target_triple()
            ),
        }
    })?;
    // CLOACINA-T-1150: the provider's `tracing` and `log` lines go to this
    // process's log. Bound before `configure`, so its lines are kept too. A
    // provider built before declares no `CloacinaLog` import and loads as before.
    crate::registry::loader::package_loader::bind_engine_log(&loaded, &lib_path);
    let plugin = loaded
        .plugins
        .into_iter()
        .find(|p| p.info.name == holder_plugin)
        .ok_or_else(|| LoaderError::Validation {
            reason: format!(
                "native provider '{}' cdylib '{}' has no '{}' plugin (kind {:?})",
                provider.name, provider.component, holder_plugin, expected_kind
            ),
        })?;
    let handle =
        fidius_host::PluginHandle::configure_from_loaded(plugin, &configure).map_err(|e| {
            LoaderError::LibraryLoad {
                path: lib_path.display().to_string(),
                error: format!("configure_from_loaded (native provider): {e}"),
            }
        })?;
    // CLOACI-T-0907: surface the trust tier at load — a native provider runs
    // unsandboxed in-process (grants advisory), unlike sandboxed wasm providers.
    tracing::info!(
        provider = %provider.name,
        constructor = %constructor_name,
        "loaded NATIVE constructor provider (trusted, unsandboxed in-process; grants advisory)"
    );
    Ok(Some((handle, member)))
}

/// A loaded, configured task member wrapped as a cloacina [`Task`].
///
/// Each run calls the member with fidius's `call_method_async`
/// (CLOACINA-T-1306): no host thread waits while the member awaits, and
/// dropping the run's future (the executor's time limit, a lost claim)
/// cancels the call. A member built before `execute` became async runs on
/// fidius's blocking fallback.
///
/// A native member keeps one configured handle for all runs. A WASM member
/// gets a new configured instance for each run (COLLIERY-I-0700, D10): the
/// component is compiled once at load, and each run builds its instance from
/// it and binds the config again.
pub struct WasmTaskConstructor {
    id: String,
    member: TaskMember,
    dependencies: Vec<TaskNamespace>,
}

/// Where a task member's runs go.
enum TaskMember {
    /// A native member: one configured handle, shared by every run.
    Native(Arc<fidius_host::PluginHandle>),
    /// A WASM member: a new configured instance for each run.
    Wasm(Arc<WasmTaskInstances>),
}

/// What a WASM task member needs to build a new configured instance for a
/// run: the component, compiled once at load, and the load's config, grants
/// and interface (CLOACINA-T-1306).
struct WasmTaskInstances {
    /// The component, compiled by this process's wasmtime engine at load.
    compiled: Vec<u8>,
    interface: String,
    methods: Vec<fidius_host::executor::wasm::WasmMethod>,
    capabilities: Vec<String>,
    egress: Option<Arc<dyn fidius_host::EgressPolicy>>,
    info: fidius_host::PluginInfo,
    /// The `configure` payload, as fidius's wire codec writes it.
    config: Vec<u8>,
}

impl WasmTaskInstances {
    /// Compile the component of the package in `dir` once, and keep what a
    /// run needs to build an instance. `info` is the info of the handle the
    /// load built and checked (interface hash, configure).
    fn prepare(
        dir: &Path,
        descriptor: &fidius_core::wasm_descriptor::WasmInterfaceDescriptor,
        info: fidius_host::PluginInfo,
        configure: &ProviderConfigure,
        grants: &ResolvedGrants,
    ) -> Result<Self, LoaderError> {
        let load_err = |error: String| LoaderError::LibraryLoad {
            path: dir.display().to_string(),
            error,
        };
        let manifest = fidius_core::package::load_manifest_untyped(dir)
            .map_err(|e| load_err(format!("read package.toml: {e}")))?;
        let component = manifest
            .wasm
            .as_ref()
            .ok_or_else(|| load_err("package.toml has no [wasm] section".to_string()))?
            .component
            .clone();
        let bytes = std::fs::read(dir.join(&component))
            .map_err(|e| load_err(format!("read the component '{component}': {e}")))?;
        let compiled = fidius_host::executor::wasm::precompile_component(&bytes)
            .map_err(|e| load_err(format!("compile the component '{component}': {e}")))?;
        let config = fidius_core::wire::serialize(configure)
            .map_err(|e| load_err(format!("serialize the member config: {e}")))?;
        Ok(Self {
            compiled,
            interface: descriptor.interface_export.to_string(),
            methods: descriptor
                .methods
                .iter()
                .map(|m| fidius_host::executor::wasm::WasmMethod {
                    name: m.name.to_string(),
                    wire_raw: m.wire_raw,
                    streaming: m.streaming,
                })
                .collect(),
            capabilities: grants.capabilities.clone(),
            egress: grants.egress.clone(),
            info,
            config,
        })
    }

    /// Build a new configured instance. Blocking: wasmtime builds the
    /// instance and the guest's `configure` runs.
    fn instantiate(&self) -> Result<fidius_host::PluginHandle, String> {
        // SAFETY: `compiled` came from `precompile_component` in this process,
        // with the engine `from_cwasm_with_egress` uses; wasmtime also checks
        // the header and refuses a mismatch.
        let mut executor = unsafe {
            fidius_host::executor::wasm::WasmComponentExecutor::from_cwasm_with_egress(
                &self.compiled,
                self.interface.clone(),
                self.methods.clone(),
                self.capabilities.clone(),
                self.egress.clone(),
                self.info.clone(),
            )
        }
        .map_err(|e| format!("build the instance: {e}"))?;
        executor
            .configure(&self.config)
            .map_err(|e| format!("configure the instance: {e}"))?;
        Ok(fidius_host::PluginHandle::from_wasm(executor))
    }
}

impl WasmTaskConstructor {
    /// The constructor's declared name (its task id).
    pub fn name(&self) -> &str {
        &self.id
    }

    /// The handle for one run: the native member's handle, or a new WASM
    /// instance.
    async fn run_handle(&self) -> Result<Arc<fidius_host::PluginHandle>, TaskError> {
        match &self.member {
            TaskMember::Native(handle) => Ok(handle.clone()),
            TaskMember::Wasm(instances) => {
                let instances = instances.clone();
                tokio::task::spawn_blocking(move || instances.instantiate())
                    .await
                    .map_err(|e| exec_err(&self.id, format!("constructor instance join: {e}")))?
                    .map(Arc::new)
                    .map_err(|e| exec_err(&self.id, format!("constructor instance: {e}")))
            }
        }
    }
}

impl std::fmt::Debug for WasmTaskConstructor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmTaskConstructor")
            .field("id", &self.id)
            .field("dependencies", &self.dependencies)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Task for WasmTaskConstructor {
    /// Serialize the context, call the member's `execute` with
    /// `call_method_async`, and rebuild the context from the outcome. A
    /// failed [`TaskOutcome`] becomes a [`TaskError`].
    async fn execute(
        &self,
        context: Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, TaskError> {
        let id = self.id.clone();

        // Context -> JSON(TaskInvocation).
        let context_json = context
            .to_json()
            .map_err(|e| exec_err(&id, format!("serialize context: {e}")))?;
        let handle = self.run_handle().await?;
        // CLOACINA-T-1310: a native member runs on the provider's runtime;
        // its log lines carry this context and land in the caller's span
        // (CLOACINA-T-1150).
        let log_context = matches!(self.member, TaskMember::Native(_))
            .then(crate::task_logs::LogContext::current);
        let inv_json = serde_json::to_string(&TaskInvocation {
            context_json,
            log_context: log_context.as_ref().map(crate::task_logs::LogContext::id),
        })
        .map_err(|e| exec_err(&id, format!("serialize invocation: {e}")))?;

        let call = handle.call_method_async::<_, String>(METHOD_EXECUTE, &(inv_json,));
        let returned = tracing::Instrument::in_current_span(call).await;
        if let Some(log_context) = log_context {
            log_context.returned();
        }
        let out_json: String =
            returned.map_err(|e| exec_err(&id, format!("constructor FFI call: {e}")))?;

        // JSON(TaskOutcome) -> Context (or surface the failure).
        let outcome: TaskOutcome = serde_json::from_str(&out_json)
            .map_err(|e| exec_err(&id, format!("parse outcome: {e}")))?;

        if outcome.success {
            let updated = outcome
                .context_json
                .ok_or_else(|| exec_err(&id, "successful outcome missing context_json"))?;
            Context::from_json(updated).map_err(|e| exec_err(&id, format!("rebuild context: {e}")))
        } else {
            Err(outcome_error(&id, outcome))
        }
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn dependencies(&self) -> &[TaskNamespace] {
        &self.dependencies
    }
}

/// The task error of a failed outcome. A retry hint on the outcome goes on
/// the error, for the host's retry check (CLOACINA-T-1354).
fn outcome_error(task_id: &str, outcome: TaskOutcome) -> TaskError {
    TaskError::execution_failed(
        task_id,
        outcome
            .error
            .unwrap_or_else(|| "constructor reported failure with no message".to_string()),
        outcome.retry_hint,
    )
}

fn exec_err(task_id: &str, message: impl Into<String>) -> TaskError {
    TaskError::ExecutionFailed {
        message: message.into(),
        task_id: task_id.to_string(),
        timestamp: Utc::now(),
    }
}

/// Read and parse a package's sidecar `constructor.json` manifest.
pub fn read_constructor_manifest(package_dir: &Path) -> Result<ConstructorManifest, LoaderError> {
    let path = package_dir.join(CONSTRUCTOR_MANIFEST_FILE);
    let raw = std::fs::read_to_string(&path).map_err(|e| LoaderError::FileSystem {
        path: path.display().to_string(),
        error: e.to_string(),
    })?;
    ConstructorManifest::from_json(&raw).map_err(|e| LoaderError::ManifestParse {
        reason: format!("{CONSTRUCTOR_MANIFEST_FILE}: {e}"),
    })
}

/// Load a WASM **task** constructor and return it as a runnable [`Task`].
///
/// `search_path` is a directory containing constructor package subdirectories;
/// `package_name` is the `[package].name` in the package's `package.toml` (what
/// fidius matches on). `config` binds the constructor's per-instance configuration
/// once at load (the `configure` hook) — two loads with different configs yield
/// two independently-configured constructors.
///
/// Fails closed (a clear [`LoaderError`]) if the package is missing, the
/// manifest is unreadable, the primitive is not a `Task`, or the interface
/// version doesn't match the contract. (fidius's `fidius-interface-hash` export
/// additionally gates ABI integrity inside `load_wasm_configured`.)
pub fn load_task_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    grants: &ResolvedGrants,
) -> Result<Arc<dyn Task>, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACI-T-0902): a `runtime = "native"` provider
    // loads in-process via `configure_from_loaded`; grants are advisory (no
    // sandbox). Falls through to the WASM path when the package isn't native.
    if let Some((handle, member)) = load_native_member(
        search_path,
        package_name,
        constructor_name,
        config,
        PrimitiveKind::Task,
        TASK_CONSTRUCTOR_INTERFACE_VERSION,
        "__ProviderTask",
    )? {
        return Ok(Arc::new(WasmTaskConstructor {
            id: member.name,
            member: TaskMember::Native(Arc::new(handle)),
            dependencies: Vec::new(),
        }));
    }

    let host = PluginHost::builder()
        .search_path(search_path)
        .build()
        .map_err(|e| LoaderError::LibraryLoad {
            path: search_path.display().to_string(),
            error: format!("build plugin host: {e}"),
        })?;

    // Resolve the package directory so we can read its provider manifest + select
    // the requested member constructor.
    let dir = host
        .find_wasm_package(package_name)
        .map_err(|e| LoaderError::Validation {
            reason: format!("locate wasm constructor package '{package_name}': {e}"),
        })?;

    let manifest = read_member_manifest(&dir, constructor_name)?;

    if manifest.primitive_kind != PrimitiveKind::Task {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' is {:?}, not Task; trigger/accumulator/reactor loading is CLOACI-T-0824",
                manifest.name, manifest.primitive_kind
            ),
        });
    }

    if !interface_version_loads(
        PrimitiveKind::Task,
        manifest.interface_version,
        TASK_CONSTRUCTOR_INTERFACE_VERSION,
    ) {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' declares task-constructor interface v{}, loader supports v{}",
                manifest.name, manifest.interface_version, TASK_CONSTRUCTOR_INTERFACE_VERSION
            ),
        });
    }

    // Config binds ONCE here; the integrity hash is checked inside fidius. The
    // member name travels in the configure payload (name-in-configure) so the suite
    // shell instantiates the right member. The tenant's translated grants override
    // the manifest caps + supply the egress policy (default-closed when deny-all).
    let configure = wrap_member_config(constructor_name, config)?;
    let handle = host
        .load_wasm_configured_with_grants(
            package_name,
            &__fidius_TaskConstructor::TaskConstructor_WASM_DESCRIPTOR,
            &configure,
            grants.capabilities.clone(),
            grants.egress.clone(),
        )
        .map_err(|e| LoaderError::LibraryLoad {
            path: dir.display().to_string(),
            error: format!("load_wasm_configured_with_grants: {e}"),
        })?;

    // CLOACINA-T-1306 (D10): each run gets a new instance. The load above
    // checked the component (interface hash, configure); compile it once
    // here, and build each run's instance from it.
    let instances = WasmTaskInstances::prepare(
        &dir,
        &__fidius_TaskConstructor::TaskConstructor_WASM_DESCRIPTOR,
        handle.info().clone(),
        &configure,
        grants,
    )?;
    drop(handle);

    Ok(Arc::new(WasmTaskConstructor {
        id: manifest.name,
        member: TaskMember::Wasm(Arc::new(instances)),
        dependencies: Vec::new(),
    }))
}

// ===========================================================================
// Packed provider resolution (CLOACI-T-0827)
// ===========================================================================

/// Unpack a packed **provider package** archive (a `.cloacina`/`.fid` produced by
/// [`crate::packaging::constructor_provider::package_constructor_provider`]) into
/// `dest` and, when `verify_keys` is non-empty, verify its Ed25519 `package.sig`
/// against those trusted keys. Returns the unpacked package directory (which
/// contains `package.toml`, the `constructor.json` sidecar, and the `.wasm`
/// component).
///
/// Fails closed at every stage:
///   * a structurally-hostile archive (path traversal, absolute path, symlink,
///     hardlink, size/ratio bomb, or no `package.toml`) is rejected by
///     [`fidius_core::package::unpack_package`];
///   * with `verify_keys` supplied, a missing or non-verifying signature — which
///     is exactly what tampering with the component or manifest after signing
///     produces (the digest no longer matches) — is a hard error via
///     [`fidius_host::package::verify_package`].
///
/// An empty `verify_keys` skips signature checking (the unsigned/dev flow); the
/// structural archive checks still apply.
pub fn unpack_provider_archive(
    archive: impl AsRef<Path>,
    dest: impl AsRef<Path>,
    verify_keys: &[ed25519_dalek::VerifyingKey],
) -> Result<std::path::PathBuf, LoaderError> {
    let archive = archive.as_ref();
    let dest = dest.as_ref();

    let pkg_dir =
        cloacina_workflow_plugin::unpack_limit::unpack_package(archive, dest).map_err(|e| {
            LoaderError::Validation {
                reason: format!("unpack provider package '{}': {e}", archive.display()),
            }
        })?;

    if !verify_keys.is_empty() {
        fidius_host::package::verify_package(&pkg_dir, verify_keys).map_err(|e| {
            LoaderError::Validation {
                reason: format!("verify provider signature for '{}': {e}", pkg_dir.display()),
            }
        })?;
    }

    Ok(pkg_dir)
}

/// Load a WASM **task** constructor from a packed provider archive and return it
/// as a runnable [`Task`].
///
/// The packaged analogue of [`load_task_constructor`]: it unpacks (and, with
/// `verify_keys`, verifies the signature of) the provider archive into `dest`,
/// then resolves `package_name` out of the unpacked tree exactly as the loose-dir
/// loader does (the unpacked package dir lives under `dest`, and fidius matches
/// the package by its `[package].name`, not its directory name). `config` binds
/// the constructor's per-instance configuration once at load.
///
/// Fails closed if the archive is hostile/unsigned-when-required, the package is
/// missing, the manifest is unreadable or not a `Task`, or the interface version
/// doesn't match the contract.
pub fn load_task_constructor_from_package<C: Serialize>(
    archive: impl AsRef<Path>,
    dest: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    verify_keys: &[ed25519_dalek::VerifyingKey],
    grants: &ResolvedGrants,
) -> Result<Arc<dyn Task>, LoaderError> {
    let dest = dest.as_ref();
    // Unpack (+ verify) first; this is the seam that rejects a tampered or
    // unsigned-but-required archive before any wasm is loaded.
    let _pkg_dir = unpack_provider_archive(archive, dest, verify_keys)?;
    // `dest` is the fidius search path; the package resolves by name out of the
    // freshly-unpacked `<name>-<version>/` directory it contains.
    load_task_constructor(dest, package_name, constructor_name, config, grants)
}

// ===========================================================================
// TRIGGER primitive (CLOACI-T-0824)
// ===========================================================================

/// Host-side scheduling metadata bound to a trigger constructor at load.
///
/// The WASM guest's `poll` decides *whether* to fire; the *cadence* and the
/// scheduler-routing metadata (poll interval, cron expression, target workflow,
/// concurrency) are host concerns the guest never sees. The constructor manifest
/// has no poll-interval field (it describes the component, not a deployment), so
/// these are bound here — the trigger analogue of "config binds once at load".
#[derive(Debug, Clone)]
pub struct TriggerBinding {
    /// How often the reconciler polls this trigger (ignored for cron triggers).
    pub poll_interval: Duration,
    /// Whether concurrent fires with the same context hash are allowed.
    pub allow_concurrent: bool,
    /// The workflow this trigger fires (the `#[trigger(on = "...")]` binding).
    pub workflow_name: String,
    /// Optional cron expression; `Some` routes to the cron scheduler instead of
    /// the poll-interval trigger registry.
    pub cron_expression: Option<String>,
    /// The time limit of one poll (CLOACINA-T-1306). At the limit the call is
    /// dropped and the poll fails. Default
    /// [`DEFAULT_MEMBER_POLL_TIMEOUT`](crate::trigger::DEFAULT_MEMBER_POLL_TIMEOUT), 60 s.
    pub poll_timeout: Duration,
}

impl Default for TriggerBinding {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(60),
            allow_concurrent: false,
            workflow_name: String::new(),
            cron_expression: None,
            poll_timeout: crate::trigger::DEFAULT_MEMBER_POLL_TIMEOUT,
        }
    }
}

/// A loaded, configured trigger member wrapped as a cloacina [`Trigger`].
///
/// Holds one configured fidius handle for the life of the trigger: a WASM
/// member keeps one instance (COLLIERY-I-0700, D10). Each poll calls the
/// member with `call_method_async` under the binding's poll limit
/// (CLOACINA-T-1306); at the limit the call is dropped, which cancels it, and
/// the poll fails. After a cancel fidius builds a WASM instance again from its
/// config: in-memory state is lost. The host-side [`TriggerBinding`] supplies
/// the scheduling metadata the `Trigger` trait exposes (`poll_interval`,
/// `workflow_name`, …).
pub struct WasmTriggerConstructor {
    name: String,
    handle: Arc<fidius_host::PluginHandle>,
    binding: TriggerBinding,
    /// A native member: its log lines carry the poll's log context
    /// (CLOACINA-T-1310).
    native: bool,
}

impl std::fmt::Debug for WasmTriggerConstructor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmTriggerConstructor")
            .field("name", &self.name)
            .field("binding", &self.binding)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Trigger for WasmTriggerConstructor {
    fn name(&self) -> &str {
        &self.name
    }

    fn poll_interval(&self) -> Duration {
        self.binding.poll_interval
    }

    fn allow_concurrent(&self) -> bool {
        self.binding.allow_concurrent
    }

    fn cron_expression(&self) -> Option<String> {
        self.binding.cron_expression.clone()
    }

    fn workflow_name(&self) -> &str {
        &self.binding.workflow_name
    }

    /// The poll limit, so the scheduler waits as long as the member may poll
    /// (CLOACINA-T-1306).
    fn poll_wait(&self) -> Option<Duration> {
        Some(self.binding.poll_timeout)
    }

    /// A poll with no cursor; the cursor the member returns is dropped.
    async fn poll(&self) -> Result<TriggerResult, TriggerError> {
        Ok(self.poll_with_cursor(None).await?.0)
    }

    /// Put the last cursor in the [`TriggerInvocation`], call the member's
    /// `poll` with `call_method_async` under the poll limit, and map the
    /// [`PollOutcome`] to a [`TriggerResult`] and the next cursor
    /// (CLOACINA-T-1308). A populated outcome `error`, or the limit, becomes a
    /// [`TriggerError::PollError`].
    async fn poll_with_cursor(
        &self,
        cursor: Option<serde_json::Value>,
    ) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
        let name = self.name.clone();

        // CLOACINA-T-1310: a native member runs on the provider's runtime;
        // its log lines carry this context and land in this poll's span.
        let log_context = self.native.then(crate::task_logs::LogContext::current);
        let invocation = TriggerInvocation {
            cursor,
            log_context: log_context.as_ref().map(crate::task_logs::LogContext::id),
            ..TriggerInvocation::default()
        };
        let inv_json = serde_json::to_string(&invocation).map_err(|e| TriggerError::PollError {
            message: format!("trigger '{name}': serialize invocation: {e}"),
        })?;

        // CLOACINA-T-1150: the provider's log lines land in the caller's span.
        let call = tracing::Instrument::in_current_span(
            self.handle
                .call_method_async::<_, String>(METHOD_POLL, &(inv_json,)),
        );
        let limit = self.binding.poll_timeout;
        let polled = tokio::time::timeout(limit, call).await;
        if polled.is_ok()
            && let Some(log_context) = log_context
        {
            log_context.returned();
        }
        let out_json: String = polled
            .map_err(|_| TriggerError::PollError {
                message: format!(
                    "trigger '{name}': the poll stopped at its time limit of {limit:?}"
                ),
            })?
            .map_err(|e| TriggerError::PollError {
                message: format!("trigger '{name}': poll FFI call: {e}"),
            })?;

        let outcome: PollOutcome =
            serde_json::from_str(&out_json).map_err(|e| TriggerError::PollError {
                message: format!("trigger '{name}': parse poll outcome: {e}"),
            })?;

        if let Some(err) = outcome.error {
            return Err(TriggerError::PollError {
                message: format!("trigger '{name}': {err}"),
            });
        }

        let next_cursor = outcome.cursor;
        if !outcome.fire {
            return Ok((TriggerResult::Skip, next_cursor));
        }

        let result = match outcome.context_json {
            None => TriggerResult::Fire(None),
            Some(ctx_json) => {
                let ctx = Context::from_json(ctx_json).map_err(|e| TriggerError::PollError {
                    message: format!("trigger '{name}': rebuild fire context: {e}"),
                })?;
                TriggerResult::Fire(Some(ctx))
            }
        };
        Ok((result, next_cursor))
    }
}

/// Load a WASM **trigger** constructor and return it as a runnable [`Trigger`].
///
/// `config` binds the constructor's per-instance WASM configuration once at load
/// (the guest's `configure` hook); `binding` supplies the host-side scheduling
/// metadata the `Trigger` trait exposes (poll interval / cron / target
/// workflow). Fails closed if the package is missing, the manifest is
/// unreadable, the primitive is not a `Trigger`, or the interface version
/// doesn't match the trigger contract.
pub fn load_trigger_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    binding: TriggerBinding,
    grants: &ResolvedGrants,
) -> Result<Arc<dyn Trigger>, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACI-T-0902): grants advisory; falls through
    // to the WASM path when the package isn't a `runtime = "native"` provider.
    if let Some((handle, member)) = load_native_member(
        search_path,
        package_name,
        constructor_name,
        config,
        PrimitiveKind::Trigger,
        TRIGGER_CONSTRUCTOR_INTERFACE_VERSION,
        "__ProviderTrigger",
    )? {
        return Ok(Arc::new(WasmTriggerConstructor {
            name: member.name,
            handle: Arc::new(handle),
            binding,
            native: true,
        }));
    }

    let host = PluginHost::builder()
        .search_path(search_path)
        .build()
        .map_err(|e| LoaderError::LibraryLoad {
            path: search_path.display().to_string(),
            error: format!("build plugin host: {e}"),
        })?;

    let dir = host
        .find_wasm_package(package_name)
        .map_err(|e| LoaderError::Validation {
            reason: format!("locate wasm constructor package '{package_name}': {e}"),
        })?;

    let manifest = read_member_manifest(&dir, constructor_name)?;

    if manifest.primitive_kind != PrimitiveKind::Trigger {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' is {:?}, not Trigger",
                manifest.name, manifest.primitive_kind
            ),
        });
    }

    if !interface_version_loads(
        PrimitiveKind::Trigger,
        manifest.interface_version,
        TRIGGER_CONSTRUCTOR_INTERFACE_VERSION,
    ) {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' declares trigger-constructor interface v{}, loader supports v{}",
                manifest.name, manifest.interface_version, TRIGGER_CONSTRUCTOR_INTERFACE_VERSION
            ),
        });
    }

    let configure = wrap_member_config(constructor_name, config)?;
    let handle = host
        .load_wasm_configured_with_grants(
            package_name,
            &__fidius_TriggerConstructor::TriggerConstructor_WASM_DESCRIPTOR,
            &configure,
            grants.capabilities.clone(),
            grants.egress.clone(),
        )
        .map_err(|e| LoaderError::LibraryLoad {
            path: dir.display().to_string(),
            error: format!("load_wasm_configured_with_grants: {e}"),
        })?;

    Ok(Arc::new(WasmTriggerConstructor {
        name: manifest.name,
        handle: Arc::new(handle),
        binding,
        native: false,
    }))
}

// ===========================================================================
// Runtime registration — dispatch on primitive_kind (CLOACI-T-0824)
// ===========================================================================

/// Per-primitive binding the caller supplies to [`load_constructor`]. The variant
/// must match the loaded constructor's `primitive_kind` or the load fails closed.
pub enum ConstructorBinding {
    /// Register the loaded constructor as a [`Task`] under this namespace.
    Task {
        /// The namespace the task constructor is registered under (the same
        /// 4-tuple a macro-authored task would occupy).
        namespace: TaskNamespace,
    },
    /// Register the loaded constructor as a [`Trigger`] with this scheduling
    /// metadata. The trigger is keyed in the registry by the manifest `name`.
    Trigger(TriggerBinding),
}

/// Load a WASM constructor and register the configured primitive into `runtime`,
/// dispatching on the manifest's `primitive_kind`.
///
/// This is the seam that makes a loaded constructor a first-class participant in
/// workflows/schedules: after this returns, `runtime.get_task(ns)` /
/// `runtime.get_trigger(name)` hand out the configured constructor exactly as they
/// would a macro-authored one. The registered constructor clones a shared `Arc`
/// over the single configured fidius handle, so every instantiation dispatches
/// into the same sandboxed store.
///
/// Fails closed if the [`ConstructorBinding`] variant doesn't match the constructor's
/// declared `primitive_kind`, or on any underlying load error.
pub fn load_constructor<C: Serialize>(
    runtime: &Runtime,
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    binding: ConstructorBinding,
    grants: &ResolvedGrants,
) -> Result<(), LoaderError> {
    let search_path = search_path.as_ref();

    // Peek the manifest so a mismatched binding fails before we pay for a load.
    let host = PluginHost::builder()
        .search_path(search_path)
        .build()
        .map_err(|e| LoaderError::LibraryLoad {
            path: search_path.display().to_string(),
            error: format!("build plugin host: {e}"),
        })?;
    let dir = host
        .find_wasm_package(package_name)
        .map_err(|e| LoaderError::Validation {
            reason: format!("locate wasm constructor package '{package_name}': {e}"),
        })?;
    let manifest = read_member_manifest(&dir, constructor_name)?;

    match (&binding, manifest.primitive_kind) {
        (ConstructorBinding::Task { namespace }, PrimitiveKind::Task) => {
            let task =
                load_task_constructor(search_path, package_name, constructor_name, config, grants)?;
            let namespace = namespace.clone();
            runtime.register_task(namespace, move || task.clone());
            Ok(())
        }
        (ConstructorBinding::Trigger(tb), PrimitiveKind::Trigger) => {
            let name = manifest.name.clone();
            let trigger = load_trigger_constructor(
                search_path,
                package_name,
                constructor_name,
                config,
                tb.clone(),
                grants,
            )?;
            runtime.register_trigger(name, move || trigger.clone());
            Ok(())
        }
        (_, kind) => Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' is {:?}, which does not match the supplied binding \
                 (accumulator/reactor registration is a CLOACI-T-0824 continuation)",
                manifest.name, kind
            ),
        }),
    }
}

// ===========================================================================
// ACCUMULATOR primitive (CLOACI-T-0828)
// ===========================================================================
//
// Unlike Task/Trigger, an accumulator is NOT a `Runtime` constructor: it is a
// stateful event sink (`Accumulator::process(Vec<u8>) -> Option<Output>`) driven
// by `accumulator_runtime`'s processor loop. The bridge below wires a configured
// WASM handle into that loop by implementing `Accumulator` directly.
//
// WRINKLE vs task/trigger: `Accumulator::process` is itself SYNCHRONOUS (the
// runtime calls it inline on its processor task and owns deserialization), so
// the bridge calls the blocking wasmtime `ingest` DIRECTLY — there is no async
// method to hang a `spawn_blocking` off. This is consistent with the native
// contract, whose `process` is sync CPU-bound work called sequentially.

/// Host-side re-declaration of the ACCUMULATOR-constructor interface (CLOACI-T-0828).
/// Same trait shape the guest implements; the fidius macro emits the matching
/// `AccumulatorConstructor_WASM_DESCRIPTOR` the loader links against. Single SYNC
/// method — the WASM analogue of `Accumulator::process`.
#[fidius_macro::plugin_interface(version = 1, buffer = PluginAllocated, crate = "fidius_core")]
pub trait AccumulatorConstructor: Send + Sync {
    /// `JSON(AccumulatorInvocation)` in -> `JSON(AccumulatorOutcome)` out. SYNC.
    fn ingest(&self, invocation_json: String) -> String;
}

/// A loaded, configured WASM accumulator constructor wrapped as a cloacina
/// [`Accumulator`].
///
/// Holds the configured fidius handle behind an [`Arc`]; each event's `process`
/// dispatches the sync `ingest` into the already-configured sandbox. Its
/// `Output` is the boundary's JSON **bytes** (`Vec<u8>`): the
/// `BoundarySender` then bincode-serializes that to `bincode(json_bytes)` —
/// exactly the canonical boundary frame the reactor's FFI bridge /
/// [`capture_fire_inputs`](crate::computation_graph::reactor) decode. Emitting a
/// `serde_json::Value` would NOT round-trip (bincode is not self-describing), so
/// the JSON-bytes shape is both correct and downstream-compatible.
pub struct WasmAccumulatorConstructor {
    name: String,
    handle: Arc<fidius_host::PluginHandle>,
}

impl WasmAccumulatorConstructor {
    /// The accumulator constructor's declared name.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl std::fmt::Debug for WasmAccumulatorConstructor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmAccumulatorConstructor")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl Accumulator for WasmAccumulatorConstructor {
    type Output = Vec<u8>;

    /// The sync bridge: turn the raw event bytes into `JSON(AccumulatorInvocation)`,
    /// call the blocking wasmtime `ingest`, and hand the guest's boundary JSON back
    /// as bytes. Errors (non-UTF-8 event, FFI failure, invalid boundary JSON, a
    /// populated outcome `error`) are logged and surfaced as `None` — exactly the
    /// native `process` contract, which returns `None` when an event yields no
    /// boundary.
    fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
        let event_json = match String::from_utf8(event) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(name = %self.name, "accumulator constructor: event is not UTF-8 JSON: {e}");
                return None;
            }
        };

        let inv_json = match serde_json::to_string(&AccumulatorInvocation { event_json }) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(name = %self.name, "accumulator constructor: serialize invocation: {e}");
                return None;
            }
        };

        // `process` is synchronous, so the blocking wasmtime call is made
        // directly (no spawn_blocking — there is no async context here).
        let out_json: String = match self
            .handle
            .call_method::<_, String>(METHOD_INGEST, &(inv_json,))
        {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(name = %self.name, "accumulator constructor: ingest FFI call: {e}");
                return None;
            }
        };

        let outcome: AccumulatorOutcome = match serde_json::from_str(&out_json) {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(name = %self.name, "accumulator constructor: parse ingest outcome: {e}");
                return None;
            }
        };

        if let Some(err) = outcome.error {
            tracing::error!(name = %self.name, "accumulator constructor ingest error: {err}");
            return None;
        }

        match outcome.boundary_json {
            None => None,
            Some(boundary) => {
                // Validate the guest emitted well-formed JSON, then forward its
                // bytes — `BoundarySender` bincode-wraps them into the canonical
                // `bincode(json_bytes)` boundary frame.
                if let Err(e) = serde_json::from_str::<serde_json::Value>(&boundary) {
                    tracing::error!(name = %self.name, "accumulator constructor: boundary is not valid JSON: {e}");
                    return None;
                }
                Some(boundary.into_bytes())
            }
        }
    }
}

/// Load a WASM **accumulator** constructor and return it as a runnable
/// [`Accumulator`].
///
/// The returned value is driven by
/// [`accumulator_runtime`](crate::computation_graph::accumulator::accumulator_runtime):
/// hand it (plus an `AccumulatorContext` carrying the `BoundarySender` to the
/// reactor) to that runtime and each socket/source event flows through the
/// configured WASM `ingest`. `config` binds the constructor's per-instance WASM
/// configuration once at load (the guest's `configure` hook).
///
/// Fails closed if the package is missing, the manifest is unreadable, the
/// primitive is not an `Accumulator`, or the interface version doesn't match the
/// accumulator contract.
pub fn load_accumulator_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    grants: &ResolvedGrants,
) -> Result<WasmAccumulatorConstructor, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACI-T-0902; also T-0904's stream-accumulator
    // prereq): grants advisory; falls through to WASM when not a native provider.
    if let Some((handle, member)) = load_native_member(
        search_path,
        package_name,
        constructor_name,
        config,
        PrimitiveKind::Accumulator,
        ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION,
        "__ProviderAccumulator",
    )? {
        return Ok(WasmAccumulatorConstructor {
            name: member.name,
            handle: Arc::new(handle),
        });
    }

    let host = PluginHost::builder()
        .search_path(search_path)
        .build()
        .map_err(|e| LoaderError::LibraryLoad {
            path: search_path.display().to_string(),
            error: format!("build plugin host: {e}"),
        })?;

    let dir = host
        .find_wasm_package(package_name)
        .map_err(|e| LoaderError::Validation {
            reason: format!("locate wasm constructor package '{package_name}': {e}"),
        })?;

    let manifest = read_member_manifest(&dir, constructor_name)?;

    if manifest.primitive_kind != PrimitiveKind::Accumulator {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' is {:?}, not Accumulator",
                manifest.name, manifest.primitive_kind
            ),
        });
    }

    if manifest.interface_version != ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' declares accumulator-constructor interface v{}, loader supports v{}",
                manifest.name,
                manifest.interface_version,
                ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION
            ),
        });
    }

    let configure = wrap_member_config(constructor_name, config)?;
    let handle = host
        .load_wasm_configured_with_grants(
            package_name,
            &__fidius_AccumulatorConstructor::AccumulatorConstructor_WASM_DESCRIPTOR,
            &configure,
            grants.capabilities.clone(),
            grants.egress.clone(),
        )
        .map_err(|e| LoaderError::LibraryLoad {
            path: dir.display().to_string(),
            error: format!("load_wasm_configured_with_grants: {e}"),
        })?;

    Ok(WasmAccumulatorConstructor {
        name: manifest.name,
        handle: Arc::new(handle),
    })
}

// ===========================================================================
// STREAM accumulator — native provider-supplied, server-streaming (CLOACI-T-0904)
// ===========================================================================
//
// A stream accumulator is LOOP-OWNING: the member's `source` yields the whole
// stream of boundary events, rather than the per-event `ingest` transform above.
// On a native provider this is fidius server-streaming: the shell exposes a
// `source(seed) -> fidius_core::Stream<String>` method (holder
// `__ProviderStreamAccumulator`), which the host drives via
// `PluginHandle::call_streaming` → a `ChunkStream` of boundary-JSON items. Draining
// that stream onto the accumulator merge channel is exactly the `EventSource` seam
// (`accumulator_runtime_with_source`) the host-side `KafkaEventSource` uses — so a
// provider-supplied source drops straight in where the hardcoded Kafka source was
// (the Kafka provider itself is T-0906). Native-only for now (wasm streaming
// parity is T-0906/0907), so this whole path lives under `constructors-wasm`
// (which now also enables `fidius-host/streaming`).

/// An [`EventSource`] that drains a native provider's server-streaming `source`
/// (a [`fidius_host::ChunkStream`] from
/// [`fidius_host::PluginHandle::call_streaming`]) and
/// pushes each boundary-JSON item onto the accumulator merge channel.
///
/// The held `Arc` of [`fidius_host::PluginHandle`] keeps the dlopen'd
/// provider (and thus its stream producer) alive for the stream's lifetime.
/// Dropping this source drops the `ChunkStream`, which tears the producer down —
/// the fidius host-pull backpressure/teardown contract (REQ-003), matching how an
/// `EventSource` shutdown tears a Kafka consumer down.
pub struct ProviderStreamSource {
    name: String,
    // Keep-alive only: the ChunkStream owns its bridge but the producer lives in
    // the dlopen'd instance behind this handle. Held so the library isn't unloaded
    // while the stream is draining.
    _handle: Arc<fidius_host::PluginHandle>,
    stream: fidius_host::ChunkStream,
    ack: Arc<ProviderStreamAck>,
}

/// Tells a provider's stream how many of its items the host has stored
/// (CLOACINA-T-1323): the member's `durable`, called off the path of the
/// events with the newest count.
pub struct ProviderStreamAck {
    latest: std::sync::atomic::AtomicU64,
    wake: tokio::sync::Notify,
}

impl crate::computation_graph::accumulator::SourceAck for ProviderStreamAck {
    fn durable(&self, count: u64) {
        self.latest
            .fetch_max(count, std::sync::atomic::Ordering::SeqCst);
        self.wake.notify_one();
    }
}

impl ProviderStreamAck {
    /// Start the task that carries the counts to the member behind `handle`.
    /// It ends when nothing else holds the ack and the newest count is sent,
    /// or when the member says it takes no count.
    fn start(name: String, handle: Arc<fidius_host::PluginHandle>) -> Arc<Self> {
        use std::sync::atomic::Ordering;
        let ack = Arc::new(Self {
            latest: std::sync::atomic::AtomicU64::new(0),
            wake: tokio::sync::Notify::new(),
        });
        let held = ack.clone();
        tokio::spawn(async move {
            let mut sent = 0u64;
            loop {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(1), held.wake.notified())
                        .await;
                let count = held.latest.load(Ordering::SeqCst);
                if count > sent {
                    let call_handle = handle.clone();
                    let told = tokio::task::spawn_blocking(move || {
                        call_handle.call_method::<_, bool>(METHOD_DURABLE, &(count,))
                    })
                    .await;
                    match told {
                        Ok(Ok(true)) => sent = count,
                        // The member takes no count.
                        Ok(Ok(false)) => break,
                        Ok(Err(e)) => {
                            tracing::warn!(accumulator = %name, "provider stream: durable({count}) failed: {e}")
                        }
                        Err(e) => {
                            tracing::warn!(accumulator = %name, "provider stream: durable({count}) did not run: {e}")
                        }
                    }
                }
                if Arc::strong_count(&held) == 1 && held.latest.load(Ordering::SeqCst) == sent {
                    break;
                }
            }
        });
        ack
    }
}

#[async_trait]
impl EventSource for ProviderStreamSource {
    fn ack(&self) -> Option<Arc<dyn crate::computation_graph::accumulator::SourceAck>> {
        Some(self.ack.clone())
    }

    async fn run(
        mut self,
        events: tokio::sync::mpsc::Sender<Vec<u8>>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), AccumulatorError> {
        use futures::StreamExt as _;
        loop {
            tokio::select! {
                item = self.stream.next() => {
                    match item {
                        Some(Ok(value)) => {
                            // Each stream item is one boundary-JSON string; push its
                            // bytes onto the merge channel (a passthrough accumulator
                            // forwards them verbatim to the reactor boundary).
                            let boundary: String = fidius_core::from_value(value).map_err(|e| {
                                AccumulatorError::Init(format!("decode provider stream item: {e}"))
                            })?;
                            // KEEPALIVE convention (CLOACI-T-0906): an empty item is a
                            // liveness tick from a BLOCKING source (e.g. a Kafka poll
                            // timeout) — fidius's pump thread only notices a dropped
                            // consumer when it sends, so an idle source must tick to
                            // keep teardown bounded. Never a boundary; skip it.
                            if boundary.is_empty() {
                                continue;
                            }
                            if events.send(boundary.into_bytes()).await.is_err() {
                                break; // consumer gone
                            }
                        }
                        Some(Err(e)) => {
                            tracing::warn!(accumulator = %self.name, "provider stream error: {e}");
                        }
                        None => break, // source exhausted
                    }
                }
                _ = shutdown.changed() => {
                    tracing::debug!(accumulator = %self.name, "provider stream source shutting down");
                    break; // drop self.stream → producer teardown
                }
            }
        }
        Ok(())
    }
}

/// Load a NATIVE **stream accumulator** member and start its server-streaming
/// `source`, returning an [`EventSource`] that drives boundary items onto an
/// accumulator's merge channel (feed it to `accumulator_runtime_with_source` with
/// a passthrough [`Accumulator`]).
///
/// Native-only (a `runtime = "native"` provider whose member carries
/// `interface = "stream-accumulator-constructor"`); wasm streaming parity is
/// T-0906/0907. Fails closed if the member isn't a native stream accumulator.
/// `config` binds the member's `#[config]` once at load, exactly like the other
/// constructor loaders.
pub async fn load_stream_accumulator_source<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
) -> Result<ProviderStreamSource, LoaderError> {
    let search_path = search_path.as_ref();

    let (handle, member) = load_native_member(
        search_path,
        package_name,
        constructor_name,
        config,
        PrimitiveKind::Accumulator,
        STREAM_ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION,
        "__ProviderStreamAccumulator",
    )?
    .ok_or_else(|| LoaderError::Validation {
        reason: format!(
            "provider '{package_name}' member '{constructor_name}' is not a native stream \
             accumulator (needs runtime = \"native\" + a stream-accumulator member; wasm \
             streaming parity is CLOACI-T-0906/0907)"
        ),
    })?;

    let handle = Arc::new(handle);
    // Start the server-streaming `source` (METHOD_SOURCE). The `seed` arg is unused
    // by the shell — a single-arg fidius method takes a `(T,)` tuple. Items decode
    // as boundary-JSON `String`s.
    let stream = handle
        .call_streaming::<(u64,), String>(METHOD_SOURCE, &(0u64,))
        .await
        .map_err(|e| LoaderError::LibraryLoad {
            path: package_name.to_string(),
            error: format!("call_streaming(source) on native stream accumulator: {e}"),
        })?;

    let ack = ProviderStreamAck::start(member.name.clone(), handle.clone());
    Ok(ProviderStreamSource {
        name: member.name,
        _handle: handle,
        stream,
        ack,
    })
}

/// Load a NATIVE stream-accumulator member declared by a PACKAGED workflow's
/// `[[metadata.accumulators]]` config map (CLOACI-T-0907) and start its source.
///
/// The packaged-workflow declaration surface is a name-keyed STRING map
/// (`[metadata.accumulators.config] broker = ".." topic = ".."`), but the member's
/// `#[config]` crosses as bincode of its typed struct. This bridges the two the
/// same way `constructor!(config = { … })` nodes do: read the member's declared
/// `config_fields` from the provider manifest, bind the map BY NAME
/// ([`bind_config_by_name`] — fails closed on unknown/missing keys), and encode in
/// declaration order. String values coerce per the declared field type (`"5"` for
/// an `i64` field parses; kafka's fields are all `String`).
///
/// The provider resolves from the ambient [`provider_search_path`] — the same
/// `providers/` tree the reconciler unpacks a package's bundled providers into.
/// A host that knows which package it is loading should call
/// [`load_stream_accumulator_source_from_config_in`] instead: this resolution runs
/// from a spawned accumulator task, so an ambient read can land long after the
/// load that staged the providers finished (CLOACI-T-0925).
pub async fn load_stream_accumulator_source_from_config(
    provider_name: &str,
    constructor_name: &str,
    config: &std::collections::HashMap<String, String>,
) -> Result<ProviderStreamSource, LoaderError> {
    load_stream_accumulator_source_from_config_in(
        &provider_search_path(),
        provider_name,
        constructor_name,
        config,
    )
    .await
}

/// [`load_stream_accumulator_source_from_config`] against an EXPLICIT provider
/// directory (CLOACI-T-0925) — the root captured when the accumulator's
/// declaration was built, not whatever the process global holds when the spawned
/// stream task happens to run.
pub async fn load_stream_accumulator_source_from_config_in(
    search_path: &Path,
    provider_name: &str,
    constructor_name: &str,
    config: &std::collections::HashMap<String, String>,
) -> Result<ProviderStreamSource, LoaderError> {
    let search_path = search_path.to_path_buf();

    // Member manifest first — bind_config_by_name needs its config_fields.
    let (_dir, provider) =
        resolve_native_provider(&search_path, provider_name)?.ok_or_else(|| {
            LoaderError::Validation {
                reason: format!(
                    "stream accumulator declares provider '{provider_name}' but no NATIVE provider \
                 by that name exists under '{}' (bundle it with the package, or check the \
                 provider/runtime — wasm stream providers are CLOACI-T-0906/0907 follow-up)",
                    search_path.display()
                ),
            }
        })?;
    let member = provider
        .constructor(constructor_name)
        .ok_or_else(|| LoaderError::Validation {
            reason: format!(
                "provider '{provider_name}' has no constructor '{constructor_name}'; members: [{}]",
                provider
                    .constructors
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })?
        .clone();

    // Map → JSON values (strings that parse as the declared numeric/bool type
    // coerce — package.toml accumulator config is stringly-typed).
    let author: Vec<(String, serde_json::Value)> = config
        .iter()
        .map(|(k, v)| {
            let field_ty = member
                .config_fields
                .iter()
                .find(|f| f.name == *k)
                .map(|f| f.ty.as_str());
            let value = match field_ty {
                Some("String") | Some("str") | None => serde_json::Value::String(v.clone()),
                Some("bool") => v
                    .parse::<bool>()
                    .map(serde_json::Value::Bool)
                    .unwrap_or_else(|_| serde_json::Value::String(v.clone())),
                // Numeric field: parse the string; a non-parsing value falls
                // through as a string so bind_config_by_name names the field in
                // its type error.
                Some(_) => serde_json::from_str::<serde_json::Value>(v)
                    .ok()
                    .filter(serde_json::Value::is_number)
                    .unwrap_or_else(|| serde_json::Value::String(v.clone())),
            };
            (k.clone(), value)
        })
        .collect();

    let ordered = bind_config_by_name(
        // Context strings for the fail-closed error messages.
        &format!("accumulator '{constructor_name}'"),
        provider_name,
        constructor_name,
        &member,
        author,
    )?;

    load_stream_accumulator_source(&search_path, provider_name, constructor_name, &ordered).await
}

// ===========================================================================
// REACTOR primitive (CLOACI-T-0828)
// ===========================================================================
//
// A reactor is NOT a callable in the runtime: the `Reactor` is a concrete struct
// whose firing decision is hardcoded (`WhenAny`/`WhenAll` over `DirtyFlags`) in
// its executor loop. To let a WASM `evaluate` make that decision, T-0828 added a
// pluggable [`ReactorFireDecider`] seam to `Reactor` (`with_evaluator`): when a
// decider is present the executor consults IT instead of the dirty-flag criteria.
// `WasmReactorConstructor` implements that seam, bridging the firing decision to
// the sync WASM `evaluate`.
//
// The decider method IS async (it is our own trait, not the runtime's sync
// `process`), so — like task/trigger — the blocking wasmtime `evaluate` runs on
// `spawn_blocking`.
//
// CLOACI-T-0830 (done): the reactor constructor is now threaded through the CG
// SCHEDULER's package-load path. `ReactorDeclaration` carries an optional
// `ReactorConstructorRef` (from/constructor/config); `scheduler.rs::load_reactor`
// resolves it via [`load_reactor_constructor_node`] (below) and installs the
// loaded `WasmReactorConstructor` on the live `Reactor` via `with_evaluator`. The
// `#[reactor(from = .., constructor = .., config = { .. })]` authoring form
// populates the ref (carried on `ReactorRegistration`), and the resolved decider
// is reused across reactor restarts. Threading the ref through the FFI
// `ReactorPackageMetadata` (Rust cdylib packaging) remains a documented follow-on.

/// Host-side re-declaration of the REACTOR-constructor interface (CLOACI-T-0828).
/// Same trait shape the guest implements; the fidius macro emits the matching
/// `ReactorConstructor_WASM_DESCRIPTOR` the loader links against. Single SYNC
/// method — the WASM analogue of the reactor's firing-criteria evaluation.
#[fidius_macro::plugin_interface(version = 1, buffer = PluginAllocated, crate = "fidius_core")]
pub trait ReactorConstructor: Send + Sync {
    /// `JSON(ReactorInvocation)` in -> `JSON(ReactorOutcome)` out. SYNC.
    fn evaluate(&self, invocation_json: String) -> String;
}

/// A loaded, configured WASM reactor constructor.
///
/// Holds the configured fidius handle behind an [`Arc`]. Exposes the firing
/// decision two ways:
///   * [`WasmReactorConstructor::evaluate`] — call the bridge directly with a
///     pre-serialized boundaries JSON (used by tests / a future scheduler), and
///   * the [`ReactorFireDecider`] impl — what a live [`Reactor`] consults via
///     `with_evaluator` so the WASM guest IS the firing criteria.
pub struct WasmReactorConstructor {
    name: String,
    handle: Arc<fidius_host::PluginHandle>,
}

impl WasmReactorConstructor {
    /// The reactor constructor's declared name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Bridge the firing decision: serialize-free `boundaries_json` in,
    /// [`ReactorOutcome`] out. Hops into the blocking wasmtime `evaluate` on a
    /// `spawn_blocking` thread (mirrors the task/trigger bridge).
    pub async fn evaluate(&self, boundaries_json: String) -> Result<ReactorOutcome, LoaderError> {
        let name = self.name.clone();
        let inv_json =
            serde_json::to_string(&ReactorInvocation { boundaries_json }).map_err(|e| {
                LoaderError::Validation {
                    reason: format!("reactor constructor '{name}': serialize invocation: {e}"),
                }
            })?;

        let handle = self.handle.clone();
        let call_name = name.clone();
        // CLOACINA-T-1150: the provider's log lines land in the caller's span.
        let span = tracing::Span::current();
        let out_json: String = tokio::task::spawn_blocking(move || {
            span.in_scope(|| handle.call_method::<_, String>(METHOD_EVALUATE, &(inv_json,)))
        })
        .await
        .map_err(|e| LoaderError::Validation {
            reason: format!("reactor constructor '{call_name}': evaluate join: {e}"),
        })?
        .map_err(|e| LoaderError::Validation {
            reason: format!("reactor constructor '{call_name}': evaluate FFI call: {e}"),
        })?;

        serde_json::from_str::<ReactorOutcome>(&out_json).map_err(|e| LoaderError::Validation {
            reason: format!("reactor constructor '{name}': parse evaluate outcome: {e}"),
        })
    }
}

impl std::fmt::Debug for WasmReactorConstructor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmReactorConstructor")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl ReactorFireDecider for WasmReactorConstructor {
    /// Serialize the reactor's current boundary cache to the `boundaries_json`
    /// envelope and ask the WASM guest whether to fire. A bridge error or a
    /// populated outcome `error` is logged and treated as "do not fire".
    async fn should_fire(&self, snapshot: &InputCache) -> bool {
        // Decode each cached boundary to a JSON value (the frames are
        // `bincode(json_bytes)`; fall back to raw JSON, then null) — the same
        // shape the reactor's fire log captures.
        let boundaries: std::collections::HashMap<String, serde_json::Value> =
            crate::computation_graph::reactor::capture_fire_inputs(snapshot);
        let boundaries_json = match serde_json::to_string(&boundaries) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(name = %self.name, "reactor constructor: serialize boundaries: {e}");
                return false;
            }
        };

        match self.evaluate(boundaries_json).await {
            Ok(outcome) => {
                if let Some(err) = outcome.error {
                    tracing::error!(name = %self.name, "reactor constructor evaluate error: {err}");
                    return false;
                }
                outcome.fire
            }
            Err(e) => {
                tracing::error!(name = %self.name, "reactor constructor evaluate failed: {e}");
                false
            }
        }
    }
}

/// Load a WASM **reactor** constructor and return its configured firing-decision
/// bridge.
///
/// Hand the returned [`WasmReactorConstructor`] to
/// [`Reactor::with_evaluator`](crate::computation_graph::reactor::Reactor::with_evaluator)
/// (as an `Arc<dyn ReactorFireDecider>`) so the running reactor consults the WASM
/// guest's `evaluate` for its firing decision. `config` binds the constructor's
/// per-instance WASM configuration once at load.
///
/// Fails closed if the package is missing, the manifest is unreadable, the
/// primitive is not a `Reactor`, or the interface version doesn't match the
/// reactor contract.
pub fn load_reactor_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    grants: &ResolvedGrants,
) -> Result<WasmReactorConstructor, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACI-T-0902): grants advisory; falls through
    // to the WASM path when the package isn't a `runtime = "native"` provider.
    if let Some((handle, member)) = load_native_member(
        search_path,
        package_name,
        constructor_name,
        config,
        PrimitiveKind::Reactor,
        REACTOR_CONSTRUCTOR_INTERFACE_VERSION,
        "__ProviderReactor",
    )? {
        return Ok(WasmReactorConstructor {
            name: member.name,
            handle: Arc::new(handle),
        });
    }

    let host = PluginHost::builder()
        .search_path(search_path)
        .build()
        .map_err(|e| LoaderError::LibraryLoad {
            path: search_path.display().to_string(),
            error: format!("build plugin host: {e}"),
        })?;

    let dir = host
        .find_wasm_package(package_name)
        .map_err(|e| LoaderError::Validation {
            reason: format!("locate wasm constructor package '{package_name}': {e}"),
        })?;

    let manifest = read_member_manifest(&dir, constructor_name)?;

    if manifest.primitive_kind != PrimitiveKind::Reactor {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' is {:?}, not Reactor",
                manifest.name, manifest.primitive_kind
            ),
        });
    }

    if manifest.interface_version != REACTOR_CONSTRUCTOR_INTERFACE_VERSION {
        return Err(LoaderError::Validation {
            reason: format!(
                "constructor '{}' declares reactor-constructor interface v{}, loader supports v{}",
                manifest.name, manifest.interface_version, REACTOR_CONSTRUCTOR_INTERFACE_VERSION
            ),
        });
    }

    let configure = wrap_member_config(constructor_name, config)?;
    let handle = host
        .load_wasm_configured_with_grants(
            package_name,
            &__fidius_ReactorConstructor::ReactorConstructor_WASM_DESCRIPTOR,
            &configure,
            grants.capabilities.clone(),
            grants.egress.clone(),
        )
        .map_err(|e| LoaderError::LibraryLoad {
            path: dir.display().to_string(),
            error: format!("load_wasm_configured_with_grants: {e}"),
        })?;

    Ok(WasmReactorConstructor {
        name: manifest.name,
        handle: Arc::new(handle),
    })
}

// ===========================================================================
// Consumer surface — `constructor!` workflow DAG node (CLOACI-T-0829)
// ===========================================================================
//
// The runtime half of the `constructor!(id = .., from = "..", constructor = "..",
// config = { .. }, dependencies = [..])` form a workflow author writes inside a
// `#[workflow]` module. The `#[workflow]` macro (cloacina-macros::workflow_attr)
// lowers each `constructor!` declaration into a call to [`load_constructor_node`],
// emitted in BOTH places a `#[task]` is: the workflow's DAG builder (so the node
// participates in topological planning + dependency edges) and a `TaskEntry`
// inventory submission (so `Runtime::get_task` resolves it for execution).
//
// ## `from` resolution seam
//
// `from = "name[@version]"` names a provider package by its fidius `[package].name`
// (the same name the loose-dir/`load_task_constructor` path matches on). It is
// resolved against a single PROVIDER SEARCH-PATH directory — a directory holding
// unpacked provider packages — chosen (highest precedence first) by:
//
//   1. the process-wide override set via [`set_provider_search_path`];
//   2. the `CLOACINA_PROVIDER_PATH` environment variable;
//   3. the `providers` directory (relative to the process CWD) as the default.
//
// This mirrors the embedded-first philosophy: no server, no registry service — a
// constructor provider is resolved from a directory on disk, exactly as
// [`load_task_constructor`] already does. An optional `@version` suffix is ENFORCED
// against the resolved provider's `provider.json` version (exact or segment-prefix
// match, T-0833), and `constructor = "name"` selects WHICH constructor inside the
// provider — validated against the loaded manifest's `name` so an author mismatch
// fails closed.

/// Process-wide override for the provider search path the `constructor!` consumer
/// form resolves `from = "..."` against. `None` falls back to
/// [`PROVIDER_PATH_ENV`] then [`DEFAULT_PROVIDER_DIR`]. Set it once at startup
/// (e.g. from a deployment's config) via [`set_provider_search_path`].
///
/// This is the EMBEDDED / single-tenant convenience knob. It is the LOWEST-
/// precedence source: a per-load [`ProviderScope`] (what the reconciler installs
/// around one package's load) always wins over it — see [`provider_search_path`].
static PROVIDER_SEARCH_PATH: std::sync::RwLock<Option<std::path::PathBuf>> =
    std::sync::RwLock::new(None);

/// Environment variable naming the directory `constructor!(from = ...)` resolves
/// provider packages in (overridden by [`set_provider_search_path`]).
pub const PROVIDER_PATH_ENV: &str = "CLOACINA_PROVIDER_PATH";

/// Default provider search-path directory (relative to CWD) when neither the
/// process override nor [`PROVIDER_PATH_ENV`] is set.
pub const DEFAULT_PROVIDER_DIR: &str = "providers";

/// Set the process-wide provider search path used to resolve `constructor!`
/// `from = "..."` references. Takes precedence over [`PROVIDER_PATH_ENV`].
///
/// Embedded / single-tenant use only. A multi-tenant host (the server's
/// reconciler) must NOT set this — it scopes each package load instead
/// ([`ScopedProviderSearch`] / the `*_in` loader entry points), because one
/// process-wide directory makes every tenant's staged providers visible to
/// every other tenant's resolution (CLOACI-T-0925).
pub fn set_provider_search_path(path: impl Into<std::path::PathBuf>) {
    *PROVIDER_SEARCH_PATH.write().unwrap() = Some(path.into());
}

/// Clear the process-wide provider search-path override (falls back to env/default).
pub fn clear_provider_search_path() {
    *PROVIDER_SEARCH_PATH.write().unwrap() = None;
}

// ===========================================================================
// Per-load provider scope (CLOACI-T-0925)
// ===========================================================================
//
// TENANT IS THE ISOLATION BOUNDARY. A shared server process runs one reconciler
// PER TENANT, each on its own tokio task (`DefaultRunner` →
// `RegistryReconcilerService::start`), so package loads are serialized only
// WITHIN a tenant, never across tenants. A single process-wide search directory
// therefore means tenant A's staged providers are visible to — and racily
// overwritten by — tenant B's resolution.
//
// The fix has two halves:
//
//   1. Every HOST-SIDE resolution site takes the directory as an explicit
//      argument (`load_constructor_node_in`, `load_reactor_constructor_node_*_in`,
//      `load_stream_accumulator_source_from_config_in`). The reconciler passes the
//      root it just staged for THAT package; nothing is read from shared state,
//      so nothing can race — including the deferred sites that resolve from a
//      spawned task long after the load returned.
//
//   2. Call sites that cannot take an argument — the Python `cloaca.constructor(…)`
//      bridge, which runs inside a package's module import — read the AMBIENT
//      scope installed for the duration of that import ([`ScopedProviderSearch`]).
//      The scope is thread-local and RAII, mirroring cloacina-python's
//      `registration_scope` (CLOACI-T-0921); the Python loader carries it onto the
//      import thread it spawns exactly as it already carries `ScopedRuntime` and
//      `ScopedRegistration`.
//
// The embedded/single-tenant experience is untouched: with no scope installed,
// [`provider_search_path`] resolves exactly as it always has (process override →
// env → `providers`).

/// The provider tree ONE package load resolves `from = ".."` against
/// (CLOACI-T-0925).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderScope {
    /// The package's OWN bundled providers, unpacked into this directory by the
    /// reconciler. Highest precedence — it is this package's hermetic world.
    Staged(std::path::PathBuf),
    /// The package bundles NO providers. Its `from = ".."` refs must not fall
    /// back to whatever another tenant's load staged, so the process-wide
    /// override is SKIPPED and resolution falls through to
    /// [`PROVIDER_PATH_ENV`] / [`DEFAULT_PROVIDER_DIR`] — the same directory the
    /// pre-T-0925 `clear_provider_search_path()` call left behind, but scoped to
    /// this load instead of stomping the process.
    Unbundled,
}

impl ProviderScope {
    /// `Some(root)` → [`ProviderScope::Staged`]; `None` → [`ProviderScope::Unbundled`].
    pub fn from_staged_root(root: Option<std::path::PathBuf>) -> Self {
        match root {
            Some(root) => ProviderScope::Staged(root),
            None => ProviderScope::Unbundled,
        }
    }

    /// The directory this scope resolves in.
    pub fn search_path(&self) -> std::path::PathBuf {
        match self {
            ProviderScope::Staged(root) => root.clone(),
            ProviderScope::Unbundled => provider_search_path_from_env(),
        }
    }
}

thread_local! {
    /// The provider scope installed on THIS thread, if any. `None` = unscoped
    /// (embedded, tests, direct library use) → the pre-T-0925 global behavior.
    static CURRENT_PROVIDER_SCOPE: std::cell::RefCell<Option<ProviderScope>> =
        const { std::cell::RefCell::new(None) };
}

/// The provider scope installed on this thread (`None` when unscoped).
///
/// Capture this before spawning a thread that will resolve constructors on the
/// caller's behalf (the Python loader does exactly that) and re-install it there
/// with [`ScopedProviderSearch::enter_opt`] — a thread-local does not follow a
/// `std::thread::spawn` / `spawn_blocking` hop on its own.
pub fn current_provider_scope() -> Option<ProviderScope> {
    CURRENT_PROVIDER_SCOPE.with(|slot| slot.borrow().clone())
}

/// RAII guard installing a [`ProviderScope`] on the current thread for the
/// duration of one package load (CLOACI-T-0925).
///
/// Nests: the previous scope is saved and restored on drop, so a load that
/// transitively triggers another scoped load cannot strand the outer scope.
///
/// **Threads, not futures.** Hold it across synchronous work only (a Python
/// module import, a `spawn_blocking` closure). A guard held across an `.await`
/// would follow the THREAD, not the task, once the executor moves the future —
/// async resolution sites take the directory as an explicit argument instead.
#[must_use = "the scope is uninstalled when the guard drops"]
pub struct ScopedProviderSearch {
    previous: Option<ProviderScope>,
}

impl ScopedProviderSearch {
    /// Install `scope` on this thread until the guard drops.
    pub fn enter(scope: ProviderScope) -> Self {
        Self::enter_opt(Some(scope))
    }

    /// Install `scope` (or uninstall any scope, for `None`) on this thread until
    /// the guard drops. `None` is what an unscoped caller propagates.
    pub fn enter_opt(scope: Option<ProviderScope>) -> Self {
        let previous = CURRENT_PROVIDER_SCOPE.with(|slot| slot.replace(scope));
        Self { previous }
    }

    /// Install the scope for a package whose bundled providers were staged into
    /// `root` (`None` = the package bundles none).
    pub fn for_staged_root(root: Option<std::path::PathBuf>) -> Self {
        Self::enter(ProviderScope::from_staged_root(root))
    }
}

impl Drop for ScopedProviderSearch {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT_PROVIDER_SCOPE.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// [`PROVIDER_PATH_ENV`] else [`DEFAULT_PROVIDER_DIR`] — the deployment-level
/// directory, with no process override and no per-load scope applied.
fn provider_search_path_from_env() -> std::path::PathBuf {
    if let Ok(p) = std::env::var(PROVIDER_PATH_ENV)
        && !p.is_empty()
    {
        return std::path::PathBuf::from(p);
    }
    std::path::PathBuf::from(DEFAULT_PROVIDER_DIR)
}

/// The directory `constructor!(from = ...)` resolves provider packages in.
///
/// Precedence (highest first, CLOACI-T-0925):
///
///   1. the per-load [`ProviderScope`] installed on this thread
///      ([`ScopedProviderSearch`]) — the tenant/package-scoped world;
///   2. the process-wide [`set_provider_search_path`] override — the
///      embedded/single-tenant convenience knob;
///   3. [`PROVIDER_PATH_ENV`];
///   4. [`DEFAULT_PROVIDER_DIR`].
///
/// With no scope installed this is byte-for-byte the pre-T-0925 behavior.
pub fn provider_search_path() -> std::path::PathBuf {
    if let Some(scope) = current_provider_scope() {
        return scope.search_path();
    }
    if let Some(p) = PROVIDER_SEARCH_PATH.read().unwrap().clone() {
        return p;
    }
    provider_search_path_from_env()
}

/// Strip an optional `@version` suffix from a `from = "name[@version]"` reference,
/// yielding the fidius `[package].name` the loader matches on.
fn provider_package_name(from: &str) -> &str {
    match from.split_once('@') {
        Some((name, _ver)) => name,
        None => from,
    }
}

/// The optional `@version` pin from a `from = "name[@version]"` reference.
fn provider_version_pin(from: &str) -> Option<&str> {
    from.split_once('@').map(|(_name, ver)| ver)
}

/// True when the provider's actual `version` satisfies the author's pin: exact
/// equality or a SEGMENT prefix ("0.1" matches 0.1.x but NOT 0.10.x — hence the
/// trailing dot). Mirrors the build-side filter in
/// `packaging::provider_bundle::resolve_provider_crate` so a ref that bundled
/// also loads (CLOACI-T-0833).
fn version_satisfies_pin(actual: &str, pin: &str) -> bool {
    actual == pin || actual.starts_with(&format!("{pin}."))
}

/// Enforce a `from = "name@version"` pin against the RESOLVED provider's
/// `provider.json` version (CLOACI-T-0833). No pin → no check. Fails closed
/// with a clear error naming both versions on mismatch.
fn enforce_version_pin(context: &str, from: &str, dir: &Path) -> Result<(), LoaderError> {
    let Some(pin) = provider_version_pin(from) else {
        return Ok(());
    };
    let provider = read_provider_manifest(dir)?;
    if version_satisfies_pin(&provider.version, pin) {
        return Ok(());
    }
    Err(LoaderError::Validation {
        reason: format!(
            "{context}: provider '{}' resolved at version {} but the reference \
             pins @{pin} — restage the pinned provider version or update the pin",
            provider.name, provider.version
        ),
    })
}

// ===========================================================================
// Runtime (trust-tier) pin — CLOACI-T-0920
// ===========================================================================
//
// `runtime` is an EMISSION TARGET, not part of a provider's identity: the same
// provider name@version range can ship as a sandboxed wasm component in one
// release and an in-process native cdylib in the next. That flip silently changes
// the consumer's trust posture, because `grants` are ENFORCED on wasm (fidius
// `WasiCtx` + `EgressPolicy`) and merely ADVISORY on native (`load_native_member`
// takes no grants at all, by design — I-0139 (e)). Before T-0920 the only signal
// was a `tracing::info!` at load.
//
// Two rules make that impossible to hit silently, both applied here at the
// consumer resolution site (`load_constructor_node` / `load_reactor_constructor_node`)
// BEFORE any load work:
//
//   1. PIN — `constructor!(.., runtime = "wasm"|"native")` / `#[reactor(.., runtime =
//      "..")]`. If pinned, the resolved provider's runtime MUST match or the load
//      fails, naming both.
//   2. DEFAULT HARDENING — grants present + resolved provider is NATIVE + no explicit
//      `runtime = "native"` acknowledgement ⇒ the load fails. Grants absent is
//      unchanged (the existing load-time log + CLI banner stay).

/// The `runtime = "..."` spelling of a [`ProviderRuntime`] — the consumer-surface
/// literal, so error messages tell the author exactly what to type.
fn runtime_literal(runtime: ProviderRuntime) -> &'static str {
    match runtime {
        ProviderRuntime::Wasm => "wasm",
        ProviderRuntime::Native => "native",
    }
}

/// Parse a consumer-surface `runtime = "wasm"|"native"` literal (CLOACI-T-0920).
///
/// The macros validate this at compile time; this is the fail-closed re-check for
/// the string-carried paths (`ReactorConstructorRef::runtime`, which crosses a
/// stringly-typed struct rather than gaining a contract-crate dependency).
pub fn parse_runtime_pin(context: &str, literal: &str) -> Result<ProviderRuntime, LoaderError> {
    match literal {
        "wasm" => Ok(ProviderRuntime::Wasm),
        "native" => Ok(ProviderRuntime::Native),
        other => Err(LoaderError::Validation {
            reason: format!(
                "{context}: unknown runtime pin '{other}'; valid values are \"wasm\" and \"native\""
            ),
        }),
    }
}

/// Enforce the T-0920 trust-tier rules for one constructor consumption site.
///
/// `context` is the caller-facing prefix (e.g. `constructor node 'greet'`), `from`
/// the provider reference as written, `pin` the author's optional
/// `runtime = "wasm"|"native"`, and `grants` what the author asked to be enforced.
///
/// Returns `Some(dir)` when the provider resolved as NATIVE (its package directory,
/// so the caller can skip the wasm-only `find_wasm_package`), `None` for wasm. Fails
/// closed on either rule; on the accepted native-with-acknowledged-grants path it
/// emits a `warn!` so the decorative grants are still visible in the log.
fn enforce_runtime_pin(
    context: &str,
    from: &str,
    search_path: &Path,
    package_name: &str,
    pin: Option<ProviderRuntime>,
    grants: &GrantSpec,
) -> Result<Option<std::path::PathBuf>, LoaderError> {
    // A `runtime = "native"` provider is found by scanning for its `provider.json`;
    // anything else is treated as wasm and left to the caller's normal
    // `find_wasm_package` resolution (which owns the canonical "provider not found"
    // diagnostic). Assuming `Wasm` for an absent package is deliberate: this decides
    // TRUST TIER, not existence.
    let native_dir = resolve_native_provider(search_path, package_name)?.map(|(dir, _)| dir);
    let resolved = match native_dir {
        Some(_) => ProviderRuntime::Native,
        None => ProviderRuntime::Wasm,
    };

    // Rule 1 — an explicit pin must match the resolved provider exactly.
    if let Some(pinned) = pin
        && pinned != resolved
    {
        return Err(LoaderError::Validation {
            reason: format!(
                "{context} (from = '{from}'): pinned runtime = \"{}\" but provider \
                     '{package_name}' resolved as runtime = \"{}\". A provider changing runtime \
                     between versions is a BREAKING change (grants are enforced on wasm, advisory \
                     on native) — restage the pinned runtime, or update the pin deliberately",
                runtime_literal(pinned),
                runtime_literal(resolved),
            ),
        });
    }

    // Rule 2 — grants present + native resolved + no explicit acknowledgement.
    if resolved == ProviderRuntime::Native && !grants.is_empty() {
        if pin != Some(ProviderRuntime::Native) {
            return Err(LoaderError::Validation {
                reason: format!(
                    "{context} (from = '{from}'): grants are not enforced on native providers; \
                     either pin runtime = \"wasm\", acknowledge with runtime = \"native\", or \
                     remove grants"
                ),
            });
        }
        tracing::warn!(
            context = %context,
            from = %from,
            provider = %package_name,
            "grants declared against a NATIVE provider are ADVISORY ONLY (acknowledged via \
             runtime = \"native\"): the constructor runs unsandboxed in-process with full host \
             trust"
        );
    }

    Ok(native_dir)
}

/// A workflow DAG node backed by a packaged WASM task constructor — the runtime
/// representation of a `constructor!(...)` declaration (CLOACI-T-0829).
///
/// Wraps the `Arc<dyn Task>` [`load_task_constructor`] returns, overriding its
/// `id` (the DAG node id the workflow author chose, which other tasks depend on —
/// distinct from the constructor's own `constructor.json` name) and its
/// `dependencies` (the workflow-namespaced deps the `constructor!` declared).
/// Everything else delegates to the loaded constructor.
pub struct ConstructorNode {
    id: String,
    inner: Arc<dyn Task>,
    dependencies: Vec<TaskNamespace>,
}

impl std::fmt::Debug for ConstructorNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConstructorNode")
            .field("id", &self.id)
            .field("dependencies", &self.dependencies)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Task for ConstructorNode {
    async fn execute(
        &self,
        context: Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, TaskError> {
        self.inner.execute(context).await
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn dependencies(&self) -> &[TaskNamespace] {
        &self.dependencies
    }

    fn retry_policy(&self) -> crate::retry::RetryPolicy {
        self.inner.retry_policy()
    }

    fn trigger_rules(&self) -> serde_json::Value {
        self.inner.trigger_rules()
    }

    fn code_fingerprint(&self) -> Option<String> {
        self.inner.code_fingerprint()
    }

    fn requires_handle(&self) -> bool {
        self.inner.requires_handle()
    }

    fn timeout(&self) -> Option<std::time::Duration> {
        self.inner.timeout()
    }

    fn placement(&self) -> cloacina_workflow::TaskPlacement {
        self.inner.placement()
    }
}

/// A single `#[config]` value resolved from a `constructor!(config = { … })`
/// literal, typed per the constructor manifest's declared field type (CLOACI-T-0829).
///
/// fidius binds config via bincode, which is positional + width-sensitive (an `i64`
/// field is 8 bytes, an `i32` field 4). Serializing a `serde_json::Value` directly
/// would emit the wrong bytes (an enum tag, the wrong width), so each kwarg value is
/// coerced into the concrete variant matching the guest's declared field type and
/// serialized with the matching serde method — byte-identical to what the guest's
/// generated config struct decodes.
enum TypedConfigValue {
    Str(String),
    Bool(bool),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    F32(f32),
    F64(f64),
}

impl Serialize for TypedConfigValue {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            TypedConfigValue::Str(v) => s.serialize_str(v),
            TypedConfigValue::Bool(v) => s.serialize_bool(*v),
            TypedConfigValue::I8(v) => s.serialize_i8(*v),
            TypedConfigValue::I16(v) => s.serialize_i16(*v),
            TypedConfigValue::I32(v) => s.serialize_i32(*v),
            TypedConfigValue::I64(v) => s.serialize_i64(*v),
            TypedConfigValue::U8(v) => s.serialize_u8(*v),
            TypedConfigValue::U16(v) => s.serialize_u16(*v),
            TypedConfigValue::U32(v) => s.serialize_u32(*v),
            TypedConfigValue::U64(v) => s.serialize_u64(*v),
            TypedConfigValue::F32(v) => s.serialize_f32(*v),
            TypedConfigValue::F64(v) => s.serialize_f64(*v),
        }
    }
}

/// The reordered `#[config]` values in the guest's DECLARATION order, serialized as
/// a bincode TUPLE (no length prefix, no field names) — byte-identical to the
/// guest's generated config struct. This is what crosses the sandbox to the
/// `configure` hook once at load.
struct OrderedConfig(Vec<TypedConfigValue>);

impl Serialize for OrderedConfig {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeTuple;
        let mut tup = s.serialize_tuple(self.0.len())?;
        for v in &self.0 {
            tup.serialize_element(v)?;
        }
        tup.end()
    }
}

/// Coerce one kwarg JSON value into the [`TypedConfigValue`] matching the declared
/// Rust type `ty` (the manifest's `ConfigField::ty`). Returns a clear, key-named
/// error if the literal's JSON kind doesn't fit the declared type.
fn coerce_config_value(
    key: &str,
    ty: &str,
    value: &serde_json::Value,
) -> Result<TypedConfigValue, String> {
    let wrong =
        |want: &str| format!("config field '{key}' expects {want} (declared `{ty}`), got {value}");
    match ty {
        "String" | "str" => value
            .as_str()
            .map(|s| TypedConfigValue::Str(s.to_string()))
            .ok_or_else(|| wrong("a string")),
        "bool" => value
            .as_bool()
            .map(TypedConfigValue::Bool)
            .ok_or_else(|| wrong("a boolean")),
        "i8" => int_in_range::<i8>(value)
            .map(TypedConfigValue::I8)
            .ok_or_else(|| wrong("an i8")),
        "i16" => int_in_range::<i16>(value)
            .map(TypedConfigValue::I16)
            .ok_or_else(|| wrong("an i16")),
        "i32" => int_in_range::<i32>(value)
            .map(TypedConfigValue::I32)
            .ok_or_else(|| wrong("an i32")),
        // `isize` is serialized as i64 by serde/bincode, so it shares this arm.
        "i64" | "isize" => value
            .as_i64()
            .map(TypedConfigValue::I64)
            .ok_or_else(|| wrong("an i64")),
        "u8" => uint_in_range::<u8>(value)
            .map(TypedConfigValue::U8)
            .ok_or_else(|| wrong("a u8")),
        "u16" => uint_in_range::<u16>(value)
            .map(TypedConfigValue::U16)
            .ok_or_else(|| wrong("a u16")),
        "u32" => uint_in_range::<u32>(value)
            .map(TypedConfigValue::U32)
            .ok_or_else(|| wrong("a u32")),
        // `usize` is serialized as u64 by serde/bincode, so it shares this arm.
        "u64" | "usize" => value
            .as_u64()
            .map(TypedConfigValue::U64)
            .ok_or_else(|| wrong("a u64")),
        "f32" => value
            .as_f64()
            .map(|f| TypedConfigValue::F32(f as f32))
            .ok_or_else(|| wrong("a number")),
        "f64" => value
            .as_f64()
            .map(TypedConfigValue::F64)
            .ok_or_else(|| wrong("a number")),
        other => Err(format!(
            "config field '{key}' has unsupported declared type `{other}`; \
             constructor config supports string/bool/integer/float literals"
        )),
    }
}

/// Narrow a JSON integer into a signed target width, rejecting out-of-range.
fn int_in_range<T: TryFrom<i64>>(value: &serde_json::Value) -> Option<T> {
    value.as_i64().and_then(|v| T::try_from(v).ok())
}

/// Narrow a JSON integer into an unsigned target width, rejecting out-of-range.
fn uint_in_range<T: TryFrom<u64>>(value: &serde_json::Value) -> Option<T> {
    value.as_u64().and_then(|v| T::try_from(v).ok())
}

/// Bind the author's `config = { name = value }` kwargs BY NAME against the
/// constructor's declared `#[config]` schema (CLOACI-T-0829), reordering them into
/// the guest's declaration order and coercing each to its declared type.
///
/// Enforces true kwarg semantics, failing closed with a key-named error on:
///   * an UNKNOWN config key (not a declared `#[config]` field),
///   * a DUPLICATE config key,
///   * a MISSING declared field, or
///   * a value whose JSON kind doesn't fit the declared type.
fn bind_config_by_name(
    node_id: &str,
    from: &str,
    constructor_name: &str,
    manifest: &ConstructorManifest,
    mut author: Vec<(String, serde_json::Value)>,
) -> Result<OrderedConfig, LoaderError> {
    let ctx = |reason: String| LoaderError::Validation {
        reason: format!(
            "constructor node '{node_id}' (from = '{from}', constructor = '{constructor_name}'): {reason}"
        ),
    };
    let declared: Vec<&str> = manifest
        .config_fields
        .iter()
        .map(|f| f.name.as_str())
        .collect();

    // Reject unknown keys up front (names the offending key, lists the valid set).
    for (k, _) in &author {
        if !declared.contains(&k.as_str()) {
            return Err(ctx(format!(
                "config key '{k}' is not a #[config] field of constructor '{}'. \
                 Declared config fields: [{}]",
                manifest.name,
                declared.join(", ")
            )));
        }
    }

    // Pull each declared field's value in DECLARATION order. A field the
    // author left out takes its default (CLOACINA-T-1355); with no default,
    // absence is an error.
    let mut ordered = Vec::with_capacity(manifest.config_fields.len());
    for field in &manifest.config_fields {
        let pos = author.iter().position(|(k, _)| k == &field.name);
        let value = match (pos, &field.default) {
            (Some(i), _) => author.remove(i).1,
            (None, Some(default)) => serde_json::from_str(default).map_err(|e| {
                ctx(format!(
                    "the default of config field '{}' of constructor '{}' is not JSON: {e}",
                    field.name, manifest.name
                ))
            })?,
            (None, None) => {
                return Err(ctx(format!(
                    "missing required config field '{}' for constructor '{}'",
                    field.name, manifest.name
                )));
            }
        };
        let typed = coerce_config_value(&field.name, &field.ty, &value).map_err(ctx)?;
        ordered.push(typed);
    }

    // Anything left over (unknown keys were already rejected) is a duplicate key.
    if let Some((dup, _)) = author.into_iter().next() {
        return Err(ctx(format!("duplicate config key '{dup}'")));
    }

    Ok(OrderedConfig(ordered))
}

/// Load-time capability lint (REQ-1.3.1 / [[CLOACI-S-0014]]): read the package's
/// declared `[wasm].capabilities` (the author's stated intent) and emit a warning
/// for each capability the tenant's `grants` don't cover. Advisory only —
/// best-effort (a manifest we can't read is silently skipped); enforcement still
/// fails closed at runtime. This turns "this constructor wants `http` you didn't
/// grant" from a mystery runtime denial into a load-time heads-up.
fn lint_constructor_grants(node_id: &str, from: &str, dir: &Path, grants: &GrantSpec) {
    let Ok(pkg) = fidius_core::package::load_manifest_untyped(dir) else {
        return;
    };
    let Some(wasm) = pkg.wasm.as_ref() else {
        return;
    };
    for warning in lint_unmet_intents(&wasm.capabilities, grants) {
        tracing::warn!(node = %node_id, from = %from, "{warning}");
    }
}

/// Resolve + load a packaged constructor as a workflow DAG node (the runtime half
/// of the `constructor!(...)` consumer form).
///
/// Resolves `from` against the [`provider_search_path`], reads the resolved
/// constructor's manifest to learn its `#[config]` schema, binds the author's
/// `config = { name = value }` kwargs BY NAME ([`bind_config_by_name`]), loads the
/// named `constructor` via the packaged task-constructor loader (binding the
/// reordered config once), validates that the provider actually carries the
/// requested constructor, and wraps it as a [`ConstructorNode`] carrying the
/// author-chosen `node_id` + the workflow-namespaced `dependencies`.
///
/// `config` is the author's `config = { … }` entries as `(name, value)` pairs in
/// WRITTEN order. fidius binds config via bincode (positional, NOT self-describing),
/// so before loading we **reorder** the values into the constructor's `#[config]`
/// DECLARATION order — read from the manifest's `config_fields` — and coerce each to
/// its declared type. This gives `config = { name = value }` true kwarg semantics:
/// the field NAMES bind the values, not their written order.
///
/// Fails closed (a clear [`LoaderError`]) if the provider is missing, the manifest
/// is unreadable / not a `Task`, the interface version mismatches, a config kwarg is
/// unknown / duplicated / missing / mistyped, or the resolved constructor name does
/// not match `constructor_name`.
pub fn load_constructor_node(
    node_id: &str,
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    dependencies: Vec<TaskNamespace>,
    grants: GrantSpec,
) -> Result<Arc<dyn Task>, LoaderError> {
    load_constructor_node_pinned(
        node_id,
        from,
        constructor_name,
        config,
        dependencies,
        grants,
        None,
    )
}

/// [`load_constructor_node`] with the author's optional trust-tier pin
/// (`constructor!(.., runtime = "wasm"|"native")` — CLOACI-T-0920).
///
/// This is what the `#[workflow]` macro emits. The pin rides the Rust signature
/// rather than the packaged FFI declaration struct
/// ([`cloacina_workflow_plugin::ConstructorPackageMetadata`], which crosses a
/// **bincode** wire via `get_constructor_metadata` — appending a field there would
/// mis-decode every already-built cdylib). Packaged workflows therefore resolve
/// through the unpinned [`load_constructor_node`] and are still protected, because
/// the grants-present-but-unenforced rule keys off `grants`, which already cross the
/// wire.
pub fn load_constructor_node_pinned(
    node_id: &str,
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    dependencies: Vec<TaskNamespace>,
    grants: GrantSpec,
    runtime_pin: Option<ProviderRuntime>,
) -> Result<Arc<dyn Task>, LoaderError> {
    load_constructor_node_pinned_in(
        &provider_search_path(),
        node_id,
        from,
        constructor_name,
        config,
        dependencies,
        grants,
        runtime_pin,
    )
}

/// [`load_constructor_node`] against an EXPLICIT provider directory
/// (CLOACI-T-0925) — no shared state is read, so a multi-tenant host resolves
/// each package against the tree it staged for that package and nothing else.
///
/// This is the primitive; the ambient-path forms above are thin wrappers that
/// supply [`provider_search_path`]. Host-side callers that know which package
/// they are loading (the reconciler, the CG scheduler, provider-backed stream
/// accumulators) MUST use this form: they resolve from spawned tasks that can
/// outlive any process-global the load set.
pub fn load_constructor_node_in(
    search_path: &Path,
    node_id: &str,
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    dependencies: Vec<TaskNamespace>,
    grants: GrantSpec,
) -> Result<Arc<dyn Task>, LoaderError> {
    load_constructor_node_pinned_in(
        search_path,
        node_id,
        from,
        constructor_name,
        config,
        dependencies,
        grants,
        None,
    )
}

/// [`load_constructor_node_pinned`] against an EXPLICIT provider directory
/// (CLOACI-T-0925). See [`load_constructor_node_in`].
#[allow(clippy::too_many_arguments)]
pub fn load_constructor_node_pinned_in(
    search_path: &Path,
    node_id: &str,
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    dependencies: Vec<TaskNamespace>,
    grants: GrantSpec,
    runtime_pin: Option<ProviderRuntime>,
) -> Result<Arc<dyn Task>, LoaderError> {
    let search_path = search_path.to_path_buf();
    let package_name = provider_package_name(from);

    // CLOACI-T-0920: settle the trust tier BEFORE any load work — both because a
    // grants/runtime mismatch must never get as far as loading code, and because
    // `find_wasm_package` below is wasm-only (fidius gates it on
    // `PackageRuntime::Wasm`), so a native provider would otherwise surface as an
    // opaque "package not found" rather than a runtime mismatch.
    let native_dir = enforce_runtime_pin(
        &format!("constructor node '{node_id}'"),
        from,
        &search_path,
        package_name,
        runtime_pin,
        &grants,
    )?;

    // Translate the tenant's grants into the fidius caps + egress policy. Fail
    // closed: a malformed grant aborts the load (it never silently widens access).
    let resolved = translate(&grants).map_err(|e| LoaderError::Validation {
        reason: format!("constructor node '{node_id}' (from = '{from}'): {e}"),
    })?;

    // Peek the manifest to learn the constructor's #[config] schema, so we can bind
    // `config = { name = value }` by NAME (reorder into declaration order) before
    // the positional bincode load. A NATIVE provider was already located by
    // `enforce_runtime_pin` (fidius's `find_wasm_package` is gated on
    // `PackageRuntime::Wasm` and would never match it).
    let dir = match native_dir {
        Some(dir) => dir,
        None => {
            let host = PluginHost::builder()
                .search_path(&search_path)
                .build()
                .map_err(|e| LoaderError::LibraryLoad {
                    path: search_path.display().to_string(),
                    error: format!("build plugin host: {e}"),
                })?;
            host.find_wasm_package(package_name)
                .map_err(|e| LoaderError::Validation {
                    reason: format!(
                        "resolve constructor node '{node_id}' (from = '{from}', constructor = \
                         '{constructor_name}'): locate provider package '{package_name}' in \
                         provider search path '{}': {e}",
                        search_path.display()
                    ),
                })?
        }
    };
    // Honor the author's `@version` pin against the resolved provider (T-0833).
    enforce_version_pin(&format!("constructor node '{node_id}'"), from, &dir)?;
    // Select the requested member from the provider suite (fails closed, naming the
    // available members, if `constructor` is not in this provider).
    let manifest = read_member_manifest(&dir, constructor_name)?;

    // Load-time capability lint (REQ-1.3.1, advisory): warn when the package
    // declares an intent to use a capability the tenant didn't grant — it will be
    // denied at runtime, so surface it now rather than as a mystery failure later.
    lint_constructor_grants(node_id, from, &dir, &grants);

    let ordered_config = bind_config_by_name(node_id, from, constructor_name, &manifest, config)?;

    let task = load_task_constructor(
        &search_path,
        package_name,
        constructor_name,
        &ordered_config,
        &resolved,
    )
    .map_err(|e| LoaderError::Validation {
        reason: format!(
            "resolve constructor node '{node_id}' (from = '{from}', constructor = \
                 '{constructor_name}') in provider search path '{}': {e}",
            search_path.display()
        ),
    })?;

    Ok(Arc::new(ConstructorNode {
        id: node_id.to_string(),
        inner: task,
        dependencies,
    }))
}

// ===========================================================================
// Reactor-constructor consumer surface — CG scheduler load path (CLOACI-T-0830)
// ===========================================================================
//
// A reactor is NOT a `Runtime` constructor (task/trigger) or a DAG node — it is
// the CG SCHEDULER's firing engine. So a packaged reactor constructor is consumed
// differently from the `constructor!(...)` node form: instead of producing an
// `Arc<dyn Task>` for the workflow DAG, it produces an `Arc<dyn ReactorFireDecider>`
// that the scheduler installs on the live `Reactor` via `with_evaluator`.
//
// This is the runtime half of the `#[reactor(from = .., constructor = .., config =
// { .. })]` authoring form: the CG scheduler (`load_reactor`) calls this to resolve
// the declaration's `ReactorConstructorRef`. It reuses the SAME T-0829 provider
// resolution (`provider_search_path`/`provider_package_name`) and name-keyed config
// binding (`bind_config_by_name`) as the task/trigger node form, so a reactor
// constructor is authored and resolved exactly like the others.

/// Resolve + load a packaged WASM **reactor** constructor as a firing decider for
/// the CG scheduler (the runtime half of the `#[reactor(from = .., constructor =
/// .., config = { .. })]` authoring form — CLOACI-T-0830).
///
/// Resolves `from` against the [`provider_search_path`], reads the resolved
/// constructor's manifest to learn its `#[config]` schema, binds the author's
/// `config = { name = value }` kwargs BY NAME ([`bind_config_by_name`], reordered
/// into the guest's declaration order), loads the named reactor constructor via
/// [`load_reactor_constructor`] (binding the reordered config once), validates the
/// resolved constructor's name matches `constructor_name`, and returns it as an
/// `Arc<dyn ReactorFireDecider>` ready for
/// [`Reactor::with_evaluator`](crate::computation_graph::reactor::Reactor::with_evaluator).
///
/// `config` is the author's `config = { … }` entries as `(name, value)` pairs in
/// WRITTEN order; the reorder/coerce is identical to [`load_constructor_node`] (the
/// task/trigger node form) so config binds by NAME, not written order.
///
/// Fails closed (a clear [`LoaderError`]) if the provider is missing, the manifest
/// is unreadable / not a `Reactor`, the interface version mismatches, a config kwarg
/// is unknown / duplicated / missing / mistyped, or the resolved constructor name
/// does not match `constructor_name`.
pub fn load_reactor_constructor_node(
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    grants: GrantSpec,
) -> Result<Arc<dyn ReactorFireDecider>, LoaderError> {
    load_reactor_constructor_node_pinned(from, constructor_name, config, grants, None)
}

/// [`load_reactor_constructor_node`] with the author's optional trust-tier pin
/// (`#[reactor(.., runtime = "wasm"|"native")]` — CLOACI-T-0920). Same semantics as
/// [`load_constructor_node_pinned`]; see that function for why the pin is carried
/// host-side rather than on the packaged FFI declaration.
pub fn load_reactor_constructor_node_pinned(
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    grants: GrantSpec,
    runtime_pin: Option<ProviderRuntime>,
) -> Result<Arc<dyn ReactorFireDecider>, LoaderError> {
    load_reactor_constructor_node_pinned_in(
        &provider_search_path(),
        from,
        constructor_name,
        config,
        grants,
        runtime_pin,
    )
}

/// [`load_reactor_constructor_node_pinned`] against an EXPLICIT provider
/// directory (CLOACI-T-0925). The CG scheduler resolves a reactor constructor on
/// a `spawn_blocking` thread, i.e. off the load's task — it must carry the
/// package's staged root rather than read process-global state that another
/// tenant's load may already have re-pointed.
pub fn load_reactor_constructor_node_pinned_in(
    search_path: &Path,
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    grants: GrantSpec,
    runtime_pin: Option<ProviderRuntime>,
) -> Result<Arc<dyn ReactorFireDecider>, LoaderError> {
    let search_path = search_path.to_path_buf();
    let package_name = provider_package_name(from);

    // CLOACI-T-0920: settle the trust tier before any load work (see
    // `load_constructor_node_pinned`).
    let native_dir = enforce_runtime_pin(
        &format!("reactor constructor '{constructor_name}'"),
        from,
        &search_path,
        package_name,
        runtime_pin,
        &grants,
    )?;

    // Translate the tenant's grants (fail closed on a malformed grant) before any
    // load work, so an invalid grant never silently widens access.
    let resolved = translate(&grants).map_err(|e| LoaderError::Validation {
        reason: format!("reactor constructor '{constructor_name}' (from = '{from}'): {e}"),
    })?;

    // Peek the manifest to learn the constructor's #[config] schema, so we can bind
    // `config = { name = value }` by NAME before the positional bincode load. A
    // NATIVE provider was already located by `enforce_runtime_pin` (see
    // `load_constructor_node_pinned`).
    let dir = match native_dir {
        Some(dir) => dir,
        None => {
            let host = PluginHost::builder()
                .search_path(&search_path)
                .build()
                .map_err(|e| LoaderError::LibraryLoad {
                    path: search_path.display().to_string(),
                    error: format!("build plugin host: {e}"),
                })?;
            host.find_wasm_package(package_name)
                .map_err(|e| LoaderError::Validation {
                    reason: format!(
                        "resolve reactor constructor (from = '{from}', constructor = \
                         '{constructor_name}'): locate provider package '{package_name}' in \
                         provider search path '{}': {e}",
                        search_path.display()
                    ),
                })?
        }
    };
    // Honor the author's `@version` pin against the resolved provider (T-0833).
    enforce_version_pin(
        &format!("reactor constructor '{constructor_name}'"),
        from,
        &dir,
    )?;
    // Select the requested member from the provider suite (fails closed if absent).
    let manifest = read_member_manifest(&dir, constructor_name)?;

    // Load-time capability lint (REQ-1.3.1, advisory).
    lint_constructor_grants(constructor_name, from, &dir, &grants);

    // Reuse the T-0829 name-keyed config binding (node_id = the constructor name,
    // since a reactor has no separate DAG node id).
    let ordered_config =
        bind_config_by_name(constructor_name, from, constructor_name, &manifest, config)?;

    let reactor_constructor = load_reactor_constructor(
        &search_path,
        package_name,
        constructor_name,
        &ordered_config,
        &resolved,
    )
    .map_err(|e| LoaderError::Validation {
        reason: format!(
            "resolve reactor constructor (from = '{from}', constructor = \
                 '{constructor_name}') in provider search path '{}': {e}",
            search_path.display()
        ),
    })?;

    Ok(Arc::new(reactor_constructor) as Arc<dyn ReactorFireDecider>)
}

/// A provider's trigger member under the name its consumer declared
/// (CLOACINA-T-1292). The member's own name is its name in the provider's
/// manifest; the runtime, the poll dispatcher and the schedule rows key the
/// trigger by the consumer's `#[trigger(name = ..)]` (or struct) name, so two
/// consumers can use one member under two names.
struct DeclaredMemberTrigger {
    name: String,
    inner: Arc<dyn Trigger>,
}

impl std::fmt::Debug for DeclaredMemberTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeclaredMemberTrigger")
            .field("name", &self.name)
            .field("member", &self.inner.name())
            .finish()
    }
}

#[async_trait]
impl Trigger for DeclaredMemberTrigger {
    fn name(&self) -> &str {
        &self.name
    }

    fn poll_interval(&self) -> Duration {
        self.inner.poll_interval()
    }

    fn allow_concurrent(&self) -> bool {
        self.inner.allow_concurrent()
    }

    fn cron_expression(&self) -> Option<String> {
        self.inner.cron_expression()
    }

    fn workflow_name(&self) -> &str {
        self.inner.workflow_name()
    }

    fn poll_wait(&self) -> Option<Duration> {
        self.inner.poll_wait()
    }

    async fn poll(&self) -> Result<TriggerResult, TriggerError> {
        self.inner.poll().await
    }

    async fn poll_with_cursor(
        &self,
        cursor: Option<serde_json::Value>,
    ) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
        self.inner.poll_with_cursor(cursor).await
    }
}

/// Load a provider's TRIGGER member for a consumer's declaration
/// (`#[trigger(from = .., constructor = .., config = {..}, grants = {..})]`,
/// CLOACINA-T-1292), against an explicit provider directory.
///
/// The trigger counterpart of [`load_constructor_node_pinned_in`] (task) and
/// [`load_reactor_constructor_node_pinned_in`] (reactor): the runtime pin, the
/// grant translation, the `@version` pin, the member lookup, the grant lint and
/// the name-keyed config binding are the same. `trigger_name` is the name the
/// consumer declared; `binding` carries the schedule and the target workflow.
///
/// Fails closed (a clear [`LoaderError`]) if the provider is missing, the member
/// is absent or not a `Trigger`, the interface version mismatches, or a config
/// kwarg is unknown / duplicated / missing / mistyped.
#[allow(clippy::too_many_arguments)]
pub fn load_trigger_constructor_node_pinned_in(
    search_path: &Path,
    trigger_name: &str,
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    grants: GrantSpec,
    runtime_pin: Option<ProviderRuntime>,
    binding: TriggerBinding,
) -> Result<Arc<dyn Trigger>, LoaderError> {
    let package_name = provider_package_name(from);
    let what = format!("trigger '{trigger_name}' (constructor '{constructor_name}')");

    let native_dir =
        enforce_runtime_pin(&what, from, search_path, package_name, runtime_pin, &grants)?;

    let resolved = translate(&grants).map_err(|e| LoaderError::Validation {
        reason: format!("{what} (from = '{from}'): {e}"),
    })?;

    let dir = match native_dir {
        Some(dir) => dir,
        None => {
            let host = PluginHost::builder()
                .search_path(search_path)
                .build()
                .map_err(|e| LoaderError::LibraryLoad {
                    path: search_path.display().to_string(),
                    error: format!("build plugin host: {e}"),
                })?;
            host.find_wasm_package(package_name)
                .map_err(|e| LoaderError::Validation {
                    reason: format!(
                        "resolve {what} (from = '{from}'): locate provider package \
                         '{package_name}' in provider search path '{}': {e}",
                        search_path.display()
                    ),
                })?
        }
    };
    enforce_version_pin(&what, from, &dir)?;
    let manifest = read_member_manifest(&dir, constructor_name)?;
    if manifest.primitive_kind != PrimitiveKind::Trigger {
        return Err(LoaderError::Validation {
            reason: format!(
                "{what} (from = '{from}'): the member is a {:?}, not a Trigger",
                manifest.primitive_kind
            ),
        });
    }
    lint_constructor_grants(constructor_name, from, &dir, &grants);
    let ordered_config =
        bind_config_by_name(trigger_name, from, constructor_name, &manifest, config)?;

    let inner = load_trigger_constructor(
        search_path,
        package_name,
        constructor_name,
        &ordered_config,
        binding,
        &resolved,
    )
    .map_err(|e| LoaderError::Validation {
        reason: format!(
            "resolve {what} (from = '{from}') in provider search path '{}': {e}",
            search_path.display()
        ),
    })?;

    Ok(Arc::new(DeclaredMemberTrigger {
        name: trigger_name.to_string(),
        inner,
    }) as Arc<dyn Trigger>)
}

/// Load the provider member of a packaged trigger from the package's staged
/// providers (CLOACINA-T-1292). The server's in-process load and the agent's
/// poll path both call this with the trigger's package metadata. Fails when the
/// trigger has no member, a config value is not JSON, or the load fails.
pub fn load_packaged_member_trigger_in(
    provider_root: &Path,
    trigger: &cloacina_workflow_plugin::TriggerPackageMetadata,
) -> Result<Arc<dyn Trigger>, LoaderError> {
    let member = trigger
        .member
        .as_ref()
        .ok_or_else(|| LoaderError::Validation {
            reason: format!("trigger '{}' names no provider member", trigger.name),
        })?;
    let config = member
        .config
        .iter()
        .map(|(k, v)| {
            serde_json::from_str(v)
                .map(|value| (k.clone(), value))
                .map_err(|e| LoaderError::Validation {
                    reason: format!("trigger '{}': config '{k}' is not JSON: {e}", trigger.name),
                })
        })
        .collect::<Result<Vec<_>, LoaderError>>()?;
    let workflow_name = if trigger.workflow_name.is_empty() {
        trigger.name.clone()
    } else {
        trigger.workflow_name.clone()
    };
    load_trigger_constructor_node_pinned_in(
        provider_root,
        &trigger.name,
        &member.from,
        &member.constructor,
        config,
        GrantSpec::from_pairs(member.grants.clone()),
        None,
        TriggerBinding {
            poll_interval: packaged_poll_interval(&trigger.poll_interval),
            allow_concurrent: trigger.allow_concurrent,
            workflow_name,
            cron_expression: None,
            poll_timeout: crate::trigger::member_poll_timeout(trigger),
        },
    )
}

/// The poll interval of a packaged trigger: `"<n>ms"`, `"<n>s"`, `"<n>m"` or
/// `"<n>h"`, as the package shell writes it. Anything else is 60 s, as for an
/// FFI trigger.
fn packaged_poll_interval(s: &str) -> Duration {
    let s = s.trim();
    let parse = |n: &str| n.trim().parse::<u64>().ok();
    let parsed = if let Some(n) = s.strip_suffix("ms") {
        parse(n).map(Duration::from_millis)
    } else if let Some(n) = s.strip_suffix('s') {
        parse(n).map(Duration::from_secs)
    } else if let Some(n) = s.strip_suffix('m') {
        parse(n).map(|m| Duration::from_secs(m * 60))
    } else if let Some(n) = s.strip_suffix('h') {
        parse(n).map(|h| Duration::from_secs(h * 3600))
    } else {
        None
    };
    parsed.unwrap_or_else(|| Duration::from_secs(60))
}

/// CLOACI-T-0925: the precedence contract between the per-load scope and the
/// embedded process-wide override. These pin the two properties the fix rests on:
/// a scope ALWAYS wins (so no tenant can be resolved against another's tree), and
/// with no scope the resolution is byte-for-byte the pre-T-0925 embedded behavior.
#[cfg(test)]
mod provider_scope_tests {
    use super::*;
    use std::path::PathBuf;

    // These mutate the PROCESS-WIDE override, so they serialize against each
    // other (and against any other test touching it). The scope itself is
    // thread-local and needs no serialization — that is the point.
    #[test]
    #[serial_test::serial(provider_search_path)]
    fn scope_wins_over_the_process_override() {
        let host = PathBuf::from("/tmp/t0925-host-configured");
        let tenant_a = PathBuf::from("/tmp/t0925-tenant-a");
        set_provider_search_path(&host);
        assert_eq!(provider_search_path(), host, "unscoped = the process knob");

        {
            let _scope = ScopedProviderSearch::enter(ProviderScope::Staged(tenant_a.clone()));
            assert_eq!(
                provider_search_path(),
                tenant_a,
                "a staged scope must win over the process-wide override"
            );
        }
        assert_eq!(
            provider_search_path(),
            host,
            "the override is visible again once the scope drops"
        );
        clear_provider_search_path();
    }

    #[test]
    #[serial_test::serial(provider_search_path)]
    fn unbundled_scope_skips_the_process_override() {
        let host = PathBuf::from("/tmp/t0925-host-configured-2");
        set_provider_search_path(&host);
        {
            let _scope = ScopedProviderSearch::enter(ProviderScope::Unbundled);
            assert_eq!(
                provider_search_path(),
                provider_search_path_from_env(),
                "a package that bundles nothing must not inherit the host/other-tenant \
                 override — it falls through to env/default"
            );
        }
        clear_provider_search_path();
    }

    #[test]
    fn scopes_nest_and_restore() {
        let outer = PathBuf::from("/tmp/t0925-outer");
        let inner = PathBuf::from("/tmp/t0925-inner");
        assert_eq!(current_provider_scope(), None);
        let _o = ScopedProviderSearch::enter(ProviderScope::Staged(outer.clone()));
        {
            let _i = ScopedProviderSearch::enter(ProviderScope::Staged(inner.clone()));
            assert_eq!(provider_search_path(), inner);
        }
        assert_eq!(
            provider_search_path(),
            outer,
            "an inner scope must not strand the outer one"
        );
    }

    #[test]
    fn capture_and_reinstall_carries_a_scope_across_threads() {
        // What the Python loader does: a thread-local does not follow a thread
        // hop, so the scope is captured and re-entered on the import thread.
        let staged = PathBuf::from("/tmp/t0925-staged-for-import");
        let _scope = ScopedProviderSearch::enter(ProviderScope::Staged(staged.clone()));
        let captured = current_provider_scope();

        let seen = std::thread::spawn(move || {
            let unscoped = current_provider_scope();
            let _s = ScopedProviderSearch::enter_opt(captured);
            (unscoped, provider_search_path())
        })
        .join()
        .unwrap();

        assert_eq!(seen.0, None, "a fresh thread starts unscoped");
        assert_eq!(seen.1, staged, "the captured scope resolves on that thread");
    }
}

/// CLOACINA-T-1354: the retry hint of a failed outcome reaches the task
/// error; an outcome with no hint gives the error of before.
#[cfg(test)]
mod outcome_error_tests {
    use super::*;
    use cloacina_constructor_contract::{ConstructorError, RetryHint};

    #[test]
    fn the_retry_hint_of_the_outcome_goes_on_the_task_error() {
        let never = outcome_error(
            "ns::t",
            TaskOutcome::from_error(&ConstructorError::msg("HTTP 429").never_retry()),
        );
        assert_eq!(never.retry_hint(), Some(RetryHint::Never));
        assert_eq!(never.to_string(), "Task execution failed: HTTP 429");

        let after = outcome_error(
            "ns::t",
            TaskOutcome::from_error(&ConstructorError::msg("HTTP 429").retry_after(4)),
        );
        assert_eq!(after.retry_hint(), Some(RetryHint::After { secs: 4 }));

        // The JSON of an old provider: no hint, the error of before.
        let old: TaskOutcome = serde_json::from_str(r#"{"success":false,"error":"boom"}"#).unwrap();
        let plain = outcome_error("ns::t", old);
        assert!(matches!(plain, TaskError::ExecutionFailed { .. }));
        assert_eq!(plain.retry_hint(), None);
    }
}

#[cfg(test)]
mod version_pin_tests {
    use super::*;

    #[test]
    fn pin_parsing_splits_name_and_version() {
        assert_eq!(provider_package_name("p@0.1.0"), "p");
        assert_eq!(provider_package_name("p"), "p");
        assert_eq!(provider_version_pin("p@0.1.0"), Some("0.1.0"));
        assert_eq!(provider_version_pin("p"), None);
    }

    #[test]
    fn pin_matching_requires_segment_boundary() {
        assert!(version_satisfies_pin("0.1.0", "0.1.0"));
        assert!(version_satisfies_pin("0.1.5", "0.1"));
        assert!(version_satisfies_pin("1.2.0", "1"));
        // "0.1" must NOT match the 0.10.x series (segment boundary).
        assert!(!version_satisfies_pin("0.10.0", "0.1"));
        assert!(!version_satisfies_pin("10.0.0", "1"));
        assert!(!version_satisfies_pin("0.2.0", "0.1.0"));
    }
}

/// CLOACINA-T-1150: the `CloacinaLog` a native provider imports (from the
/// constructor contract) is the one the host binds (from the workflow plugin).
#[cfg(test)]
mod provider_log_interface_tests {
    use cloacina_constructor_contract::host_log::__fidius_host_CloacinaLog as provider;
    use cloacina_workflow_plugin::host_log::__fidius_host_CloacinaLog as host;

    #[test]
    fn the_providers_log_interface_is_the_one_the_host_binds() {
        assert_eq!(
            provider::CloacinaLog_HOST_INTERFACE_HASH,
            host::CloacinaLog_HOST_INTERFACE_HASH
        );
        assert_eq!(
            provider::CloacinaLog_HOST_INTERFACE_VERSION,
            host::CloacinaLog_HOST_INTERFACE_VERSION
        );
        assert_eq!(
            provider::CloacinaLog_HOST_FN_COUNT,
            host::CloacinaLog_HOST_FN_COUNT
        );
    }
}

#[cfg(test)]
mod interface_version_tests {
    use super::*;

    #[test]
    fn a_task_or_trigger_member_of_interface_1_or_2_loads() {
        for kind in [PrimitiveKind::Task, PrimitiveKind::Trigger] {
            assert!(interface_version_loads(kind, 1, 2), "{kind:?} v1");
            assert!(interface_version_loads(kind, 2, 2), "{kind:?} v2");
            assert!(!interface_version_loads(kind, 3, 2), "{kind:?} v3");
        }
    }

    #[test]
    fn accumulator_and_reactor_members_must_match_their_version() {
        for kind in [PrimitiveKind::Accumulator, PrimitiveKind::Reactor] {
            assert!(interface_version_loads(kind, 1, 1));
            assert!(!interface_version_loads(kind, 2, 1));
        }
    }
}

#[cfg(test)]
mod config_default_tests {
    //! CLOACINA-T-1355: a config field with a default may be left out.
    use super::*;
    use cloacina_constructor_contract::ConfigField;

    fn manifest() -> ConstructorManifest {
        ConstructorManifest {
            name: "m".into(),
            version: "0.1.0".into(),
            primitive_kind: cloacina_constructor_contract::PrimitiveKind::Trigger,
            interface: "trigger-constructor".into(),
            interface_version: 1,
            params: vec![],
            config_fields: vec![
                ConfigField {
                    name: "table".into(),
                    ty: "String".into(),
                    default: None,
                },
                ConfigField {
                    name: "filter".into(),
                    ty: "String".into(),
                    default: Some("\"\"".into()),
                },
                ConfigField {
                    name: "max_rows".into(),
                    ty: "u64".into(),
                    default: Some("100".into()),
                },
            ],
            dependencies: vec![],
            description: None,
            author: None,
        }
    }

    fn encode(c: &OrderedConfig) -> Vec<u8> {
        bincode::serialize(c).unwrap()
    }

    #[test]
    fn a_left_out_field_takes_its_default() {
        let m = manifest();
        let given = bind_config_by_name(
            "n",
            "p",
            "m",
            &m,
            vec![
                ("table".into(), serde_json::json!("orders")),
                ("filter".into(), serde_json::json!("")),
                ("max_rows".into(), serde_json::json!(100)),
            ],
        )
        .unwrap();
        let defaulted = bind_config_by_name(
            "n",
            "p",
            "m",
            &m,
            vec![("table".into(), serde_json::json!("orders"))],
        )
        .unwrap();
        assert_eq!(encode(&given), encode(&defaulted));
    }

    #[test]
    fn a_given_value_wins_over_the_default() {
        let m = manifest();
        let a = bind_config_by_name(
            "n",
            "p",
            "m",
            &m,
            vec![
                ("table".into(), serde_json::json!("orders")),
                ("max_rows".into(), serde_json::json!(5)),
            ],
        )
        .unwrap();
        let b = bind_config_by_name(
            "n",
            "p",
            "m",
            &m,
            vec![
                ("table".into(), serde_json::json!("orders")),
                ("filter".into(), serde_json::json!("")),
                ("max_rows".into(), serde_json::json!(5)),
            ],
        )
        .unwrap();
        assert_eq!(encode(&a), encode(&b));
    }

    #[test]
    fn a_field_with_no_default_is_still_required() {
        let err = bind_config_by_name("n", "p", "m", &manifest(), vec![])
            .err()
            .unwrap()
            .to_string();
        assert!(
            err.contains("missing required config field 'table'"),
            "{err}"
        );
    }
}
