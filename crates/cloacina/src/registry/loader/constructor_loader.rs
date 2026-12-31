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
// the workspace's check-cfg lint flags as unknown — benign (see CLOACINA-T-0821).
#![allow(unexpected_cfgs)]

//! The loader of WASM constructors and their primitive adapters
//! (COLLIERY-I-0131, CLOACINA-T-0823, CLOACINA-T-0824).
//!
//! The loader reads a constructor provider package: a component and a
//! `provider.json` manifest that lists the members of the suite
//! (CLOACINA-A-0011). It selects one member by name and binds its config. Then it
//! wraps the configured fidius handle as the cloacina primitive that the
//! `primitive_kind` of the member names. That primitive is a
//! [`crate::task::Task`] (CLOACINA-T-0823) or a [`crate::trigger::Trigger`] (CLOACINA-T-0824).
//! The async executor and the scheduler run it with no change. The loader can
//! register it in a [`Runtime`], where it works in workflows and schedules
//! like a primitive from a macro.
//!
//! The `constructors-wasm` feature enables this module, and it is off by
//! default. The feature turns on the `wasm` feature of `fidius-host`
//! (wasmtime and cranelift). It also adds `fidius-macro` and
//! `cloacina-constructor-contract`. The default cloacina build has none of
//! these.
//!
//! ## Flow (for each primitive)
//!
//! 1. Read the `provider.json` of the package and select the
//!    [`ConstructorManifest`] of the named member.
//! 2. Require the `primitive_kind` that the caller asked for, and an
//!    `interface_version` that matches the contract of that primitive.
//! 3. Call `load_wasm_configured_with_grants`. The config binds ONCE at load.
//! 4. Wrap the handle in the matching adapter. The adapter serializes the
//!    async input to `JSON(...Invocation)` and calls the member with fidius
//!    `call_method_async` (CLOACINA-T-1306). Then it parses
//!    `JSON(...Outcome)` and rebuilds the async result. A failed outcome
//!    becomes the normal error of the primitive. A WASM task member gets a new
//!    instance for each run, and a trigger member keeps one instance.
//!    - TASK: `Context` → [`TaskInvocation`] / [`TaskOutcome`] → `Context`.
//!    - TRIGGER: `()` → [`TriggerInvocation`] / [`PollOutcome`] →
//!      [`TriggerResult`].
//!
//! A provider with `runtime = "native"` loads as a library in the process, with
//! no sandbox. Its capability grants only advise (COLLIERY-I-0138).
//!
//! ## Runtime registration
//!
//! [`load_constructor`] reads the manifest and selects the path from
//! `primitive_kind`. It registers the configured primitive in a [`Runtime`]:
//! a task with [`Runtime::register_task`], a trigger with
//! [`Runtime::register_trigger`]. Each `get_task` or `get_trigger` call gives
//! an `Arc` clone of the one loaded constructor. A trigger keeps one fidius
//! instance for all polls. A WASM task builds a new instance for each run.
//!
//! ## Accumulator and reactor (CLOACINA-T-0828)
//!
//! These two primitives are NOT plain `Runtime` constructors. Thus the loader
//! connects them in a different way from a task or a trigger:
//!
//!   * ACCUMULATOR: [`WasmAccumulatorConstructor`] implements
//!     [`Accumulator`](crate::accumulator::Accumulator)
//!     directly. [`load_accumulator_constructor`] returns it, and
//!     `accumulator_runtime` drives it. `Accumulator::process` is SYNC, so the
//!     bridge calls the blocking wasmtime `ingest` directly (no `spawn_blocking`).
//!   * REACTOR: the [`ReactorFireDecider`] seam of
//!     [`ReactorRuntime`](crate::reactor::runtime::ReactorRuntime)
//!     (`with_evaluator`) makes the fire decision of the reactor pluggable.
//!     [`WasmReactorConstructor`] implements it. It runs the blocking
//!     `evaluate` on a `spawn_blocking` thread. The computation graph
//!     scheduler loads a reactor constructor of a package with
//!     `load_reactor_constructor_node_pinned_in`.
//!
//! The `#[constructor]` authoring macro covers all four kinds (task and
//! trigger in CLOACINA-T-0826, accumulator and reactor in CLOACINA-T-0828).
//!
//! [`Runtime`]: <crate::runtime::Runtime>
//! [`ConstructorManifest`]: <cloacina_constructor_contract::ConstructorManifest>
//! [`TaskInvocation`]: <cloacina_constructor_contract::TaskInvocation>
//! [`TaskOutcome`]: <cloacina_constructor_contract::TaskOutcome>
//! [`TriggerInvocation`]: <cloacina_constructor_contract::TriggerInvocation>
//! [`PollOutcome`]: <cloacina_constructor_contract::PollOutcome>
//! [`TriggerResult`]: <crate::trigger::TriggerResult>
//! [`load_constructor`]: <crate::registry::loader::constructor_loader::load_constructor>
//! [`Runtime::register_task`]: <crate::runtime::Runtime::register_task>
//! [`Runtime::register_trigger`]: <crate::runtime::Runtime::register_trigger>
//! [`WasmAccumulatorConstructor`]: <crate::registry::loader::constructor_loader::WasmAccumulatorConstructor>
//! [`load_accumulator_constructor`]: <crate::registry::loader::constructor_loader::load_accumulator_constructor>
//! [`ReactorFireDecider`]: <crate::reactor::runtime::ReactorFireDecider>
//! [`WasmReactorConstructor`]: <crate::registry::loader::constructor_loader::WasmReactorConstructor>

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use serde::Serialize;

#[cfg(feature = "test-support")]
use cloacina_constructor_contract::{
    ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION, AccumulatorInvocation, AccumulatorOutcome,
    METHOD_INGEST,
};
use cloacina_constructor_contract::{
    ConstructorManifest, METHOD_DURABLE, METHOD_EVALUATE, METHOD_EXECUTE, METHOD_POLL,
    METHOD_SOURCE, PollOutcome, PrimitiveKind, ProviderManifest, ProviderRuntime,
    REACTOR_CONSTRUCTOR_INTERFACE_VERSION, ReactorInvocation, ReactorOutcome,
    STREAM_ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION, TASK_CONSTRUCTOR_INTERFACE_VERSION,
    TRIGGER_CONSTRUCTOR_INTERFACE_VERSION, TaskInvocation, TaskOutcome, TriggerInvocation,
};
use fidius_host::PluginHost;

use super::grants::{GrantSpec, ResolvedGrants, lint_unmet_intents, translate};

#[cfg(feature = "test-support")]
use crate::accumulator::Accumulator;
use crate::accumulator::{AccumulatorError, EventSource};
use crate::computation_graph::types::InputCache;
use crate::context::Context;
use crate::error::TaskError;
use crate::reactor::runtime::ReactorFireDecider;
use crate::registry::error::LoaderError;
#[cfg(feature = "test-support")]
use crate::runtime::Runtime;
use crate::task::{Task, TaskNamespace};
use crate::trigger::{Trigger, TriggerResult};
// The leaf-crate `Trigger` trait (re-exported as `crate::trigger::Trigger`)
// returns `cloacina_workflow::TriggerError`, NOT the engine-local
// `crate::trigger::TriggerError`, so the `impl Trigger` must use that type.
use cloacina_workflow::TriggerError;

// The fidius macro emits items with no docs next to the trait (a module,
// a constant, a function and a client struct). A doc comment cannot reach
// them, so the module allows `missing_docs`; the trait keeps the lint
// (CLOACINA-T-1635).
#[allow(missing_docs)]
mod task_constructor_interface {
    /// The host copy of the TASK constructor interface. It has the SAME trait
    /// shape as the guest. The `crate = "fidius_core"` argument makes the fidius
    /// macro emit the matching `TaskConstructor_WASM_DESCRIPTOR`, in the
    /// `__fidius_TaskConstructor` module. The loader links the component against
    /// this descriptor. At load, the `fidius-interface-hash` export then checks
    /// the integrity (CLOACINA-T-0821).
    ///
    /// Interface version 2 (CLOACINA-T-1304): a provider declares `execute` as
    /// `async fn`. The host declares it sync here. `async` is not part of the
    /// interface hash, so the descriptors match. The host calls it by index with
    /// `call_method_async` (CLOACINA-T-1306). That call uses the async entry point
    /// of the member when it has one, and the blocking fallback of fidius when
    /// not.
    #[warn(missing_docs)]
    #[fidius_macro::plugin_interface(version = 2, buffer = PluginAllocated, crate = "fidius_core")]
    pub trait TaskConstructor: Send + Sync {
        /// Takes `JSON(TaskInvocation)` and returns `JSON(TaskOutcome)`.
        fn execute(&self, invocation_json: String) -> String;
    }
}
pub use task_constructor_interface::*;

// The fidius macro emits items with no docs next to the trait (a module,
// a constant, a function and a client struct). A doc comment cannot reach
// them, so the module allows `missing_docs`; the trait keeps the lint
// (CLOACINA-T-1635).
#[allow(missing_docs)]
mod trigger_constructor_interface {
    /// The host copy of the TRIGGER constructor interface (CLOACINA-T-0824). It has
    /// the same trait shape as the guest. The fidius macro emits the matching
    /// `TriggerConstructor_WASM_DESCRIPTOR`, in `__fidius_TriggerConstructor`. The
    /// loader links the component against it. It has one SYNC method, the WASM
    /// counterpart of the async `cloacina_workflow::Trigger::poll`.
    ///
    /// Interface version 2 (CLOACINA-T-1304): a provider declares `poll` as
    /// `async fn`. The host calls it with `call_method_async`, as for
    /// [`TaskConstructor`](super::TaskConstructor).
    #[warn(missing_docs)]
    #[fidius_macro::plugin_interface(version = 2, buffer = PluginAllocated, crate = "fidius_core")]
    pub trait TriggerConstructor: Send + Sync {
        /// Takes `JSON(TriggerInvocation)` and returns `JSON(PollOutcome)`.
        fn poll(&self, invocation_json: String) -> String;
    }
}
pub use trigger_constructor_interface::*;

/// Whether the loader takes a member of `kind` that declares interface
/// `version`. A task or trigger member of version 1 still loads
/// (CLOACINA-T-1304). Version 1 is from before `execute` and `poll` became
/// async. The other kinds must match `expected`.
fn interface_version_loads(kind: PrimitiveKind, version: u32, expected: u32) -> bool {
    match kind {
        PrimitiveKind::Task => cloacina_constructor_contract::task_interface_version_loads(version),
        PrimitiveKind::Trigger => {
            cloacina_constructor_contract::trigger_interface_version_loads(version)
        }
        PrimitiveKind::Accumulator | PrimitiveKind::Reactor => version == expected,
    }
}

/// The file name of the provider index in a provider package (CLOACINA-A-0011).
/// It holds the `ProviderManifest`, which lists each member constructor of the
/// suite.
pub(crate) const PROVIDER_MANIFEST_FILE: &str = "provider.json";

/// The host wrapper of the **name-in-configure** wire form (CLOACINA-A-0011). A
/// provider is a suite of N members behind ONE fidius interface for each kind.
/// The NAME in the `configure` payload selects the member. The host
/// serializes `(name, the config bytes of the member)`. The `configure` of the
/// guest shell decodes it, finds the member, and gives `config` to the
/// `__constructor_make` of that member.
///
/// The field order and types are the same, byte for byte, as the guest
/// `__Provider<Kind>Configure { name: String, config: Vec<u8> }` that the macro
/// emits. `config` is the config tuple of the member, serialized first with the
/// wire codec of fidius ([`fidius_core::wire::serialize`]). The guest decodes
/// the SAME bytes as the `__<Struct>Config` of the member. Thus a suite of one
/// has the wire form of a single constructor from before suites, with the name
/// in front.
#[derive(serde::Serialize)]
struct ProviderConfigure {
    name: String,
    config: Vec<u8>,
}

/// The fidius host of one load, which searches `search_path`. When the
/// process installed extra CA roots (CLOACINA-T-1398, [`super::extra_ca`]),
/// the host carries them, so the `wasi:http` calls of a WASM plugin trust
/// them. The host applies them to each `load_wasm_*`, also with the egress of
/// each load. With no extra CA file, the host has only the public
/// roots.
fn plugin_host(search_path: &Path) -> Result<PluginHost, LoaderError> {
    plugin_host_with(search_path, super::extra_ca::tls_roots())
}

/// [`plugin_host`] with the roots given.
fn plugin_host_with(
    search_path: &Path,
    tls_roots: Option<fidius_host::TlsRoots>,
) -> Result<PluginHost, LoaderError> {
    let mut builder = PluginHost::builder().search_path(search_path);
    if let Some(roots) = tls_roots {
        builder = builder.tls_roots(roots);
    }
    builder.build().map_err(|e| LoaderError::LibraryLoad {
        path: search_path.display().to_string(),
        error: format!("build plugin host: {e}"),
    })
}

/// Read and parse the `provider.json` of a provider package into a
/// [`ProviderManifest`].
pub(crate) fn read_provider_manifest(package_dir: &Path) -> Result<ProviderManifest, LoaderError> {
    let path = package_dir.join(PROVIDER_MANIFEST_FILE);
    let raw = std::fs::read_to_string(&path).map_err(|e| LoaderError::FileSystem {
        path: path.display().to_string(),
        error: e.to_string(),
    })?;
    ProviderManifest::from_json(&raw).map_err(|e| LoaderError::ManifestParse {
        reason: format!("{PROVIDER_MANIFEST_FILE}: {e}"),
    })
}

/// Read the `provider.json` of a provider and select the named member. When the
/// suite has no such constructor, the function fails closed and names the
/// members that it has.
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

/// Build the [`ProviderConfigure`] name-in-configure wrapper. The function
/// serializes the config tuple of the member with the wire codec of fidius.
/// Then it adds the member name, which the guest shell uses to select the
/// member.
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
// NATIVE provider load path (CLOACINA-T-0902 / COLLIERY-I-0138)
// ===========================================================================
//
// A provider whose `provider.json` declares `runtime = "native"` ships a host
// cdylib (the CLOACINA-T-0903 native shell) instead of a `wasm32-wasip2` component. It is
// loaded IN-PROCESS via `fidius_host::loader::load_library` +
// `PluginHandle::configure_from_loaded` (fidius 0.5.6), the dynamic-load analogue
// of the WASM path's `load_wasm_configured_with_grants`. Native providers run with
// full host trust — the same trust surface a packaged Rust workflow cdylib already
// has — so capability `grants` are ADVISORY only (COLLIERY-I-0138 (e)); no `WasiCtx` /
// `EgressPolicy` is applied. `fidius`'s wasm-only `find_wasm_package` never matches
// a native package, so the package dir is resolved here by scanning the search path
// for a matching `provider.json`.

/// Scan `search_path` for a NATIVE provider package named `package_name`. The
/// scan reads one level, as `find_wasm_package` does. Returns `Ok(None)` when
/// the package is absent OR is a WASM provider. The caller then takes the
/// WASM load path. Returns `Ok(Some((dir, manifest)))` for a native provider.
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

/// Open the library of a native provider in the package folder `dir`.
fn open_native_provider(
    dir: &Path,
    provider: &ProviderManifest,
) -> Result<fidius_host::loader::LoadedLibrary, LoaderError> {
    use fidius_host::LoadError;

    let path = dir.join(&provider.component);
    crate::registry::loader::load_native_library(&path).map_err(|e| LoaderError::LibraryLoad {
        path: path.display().to_string(),
        error: match &e.error {
            LoadError::IncompatibleAbiVersion { got, .. } => {
                crate::registry::plugin_interface::stale_native_provider(
                    &provider.name,
                    &provider.version,
                    *got,
                    &e.error.to_string(),
                )
            }
            // Name the host triple: a wrong-arch cdylib (a bundle built on a
            // different arch, CLOACINA-T-0908) dies here and should read as an
            // arch mismatch, not corruption.
            _ => format!(
                "load_library (native provider, host triple '{}'): {e} — if this is a \
                 wrong-arch cdylib, the per-target compiler has not filled this arch yet",
                cloacina_fleet_protocol::host_target_triple()
            ),
        },
    })
}

/// Open the library of each native provider in `search_path`
/// (CLOACINA-T-1734). The describe step of the compiler calls it, so that a
/// build whose providers cannot load on an agent of this release fails.
///
/// # Errors
///
/// Returns the [`LoaderError`] of the first library that does not open, or of
/// a folder that does not read.
pub fn check_native_providers(search_path: &Path) -> Result<(), LoaderError> {
    let entries = std::fs::read_dir(search_path).map_err(|e| LoaderError::FileSystem {
        path: search_path.display().to_string(),
        error: e.to_string(),
    })?;
    for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let provider = read_provider_manifest(&dir)?;
        if provider.runtime == ProviderRuntime::Native {
            open_native_provider(&dir, &provider)?;
        }
    }
    Ok(())
}

/// Load a configured member from a NATIVE provider cdylib. Returns `Ok(None)`
/// when `package_name` is not a native provider in `search_path`. The caller
/// then takes the WASM path. On the native path, the function opens the
/// provider cdylib and selects the holder plugin of the kind (for example
/// `__ProviderTask` or `__ProviderStreamAccumulator`). It binds the config of
/// the member once with `configure_from_loaded`. It applies NO grants and no
/// egress policy, because the host trusts a native provider (COLLIERY-I-0138 (e)).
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
    let loaded = open_native_provider(&dir, &provider)?;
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
    // CLOACINA-T-0907: surface the trust tier at load — a native provider runs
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
/// Each run calls the member with the `call_method_async` of fidius
/// (CLOACINA-T-1306). No host thread waits while the member awaits. When the
/// future of the run drops, the call stops. The time limit of the executor
/// and a lost claim drop it. A member from before `execute` became async runs
/// on the blocking fallback of fidius.
///
/// A native member keeps one configured handle for all runs. A WASM member
/// gets a new configured instance for each run (COLLIERY-I-0700, D10). fidius
/// compiles a component one time in a process. Each run builds its instance
/// from the compiled component and binds the config again.
pub(crate) struct WasmTaskConstructor {
    id: String,
    member: TaskMember,
    dependencies: Vec<TaskNamespace>,
}

/// Where the runs of a task member go.
enum TaskMember {
    /// A native member: one configured handle, shared by every run.
    Native(Arc<fidius_host::PluginHandle>),
    /// A WASM member: a new configured instance for each run.
    Wasm(Arc<WasmTaskInstances>),
}

/// What a WASM task member needs to build a new configured instance for a
/// run (CLOACINA-T-1306). That is the component, and the config, grants and
/// interface of the load. fidius finds the compiled component by the digest
/// of the bytes (CLOACINA-T-1734). It keeps the 32 components that the process
/// used last, and compiles another one again at its next run.
struct WasmTaskInstances {
    /// The bytes of the component.
    component: Vec<u8>,
    interface: String,
    methods: Vec<fidius_host::executor::wasm::WasmMethod>,
    capabilities: Vec<String>,
    egress: Option<Arc<dyn fidius_host::EgressPolicy>>,
    info: fidius_host::PluginInfo,
    /// The `configure` payload, as the wire codec of fidius writes it.
    config: Vec<u8>,
    /// The extra CA roots of the process at load (CLOACINA-T-1398). Each
    /// instance gets them before `configure`.
    tls_roots: Option<fidius_host::TlsRoots>,
}

impl WasmTaskInstances {
    /// Read the component of the package in `dir`, and keep what a run needs
    /// to build an instance. `info` is the info of the handle that
    /// the load built and checked (interface hash, configure).
    fn prepare(
        dir: &Path,
        descriptor: &fidius_core::wasm_descriptor::WasmInterfaceDescriptor,
        info: fidius_host::PluginInfo,
        configure: &ProviderConfigure,
        grants: &ResolvedGrants,
        tls_roots: Option<fidius_host::TlsRoots>,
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
        let config = fidius_core::wire::serialize(configure)
            .map_err(|e| load_err(format!("serialize the member config: {e}")))?;
        Ok(Self {
            component: bytes,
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
            tls_roots,
        })
    }

    /// Build a new configured instance. The call blocks: wasmtime builds the
    /// instance, and the `configure` of the guest runs.
    fn instantiate(&self) -> Result<fidius_host::PluginHandle, String> {
        let mut executor =
            fidius_host::executor::wasm::WasmComponentExecutor::from_component_bytes_with_egress(
                &self.component,
                self.interface.clone(),
                self.methods.clone(),
                self.capabilities.clone(),
                self.egress.clone(),
                self.info.clone(),
            )
            .map_err(|e| format!("build the instance: {e}"))?;
        // Before `configure` and the first call: the configured store takes
        // its TLS config when it is made (CLOACINA-T-1398).
        if let Some(roots) = &self.tls_roots {
            executor.set_tls_roots(roots.clone());
        }
        executor
            .configure(&self.config)
            .map_err(|e| format!("configure the instance: {e}"))?;
        Ok(fidius_host::PluginHandle::from_wasm(executor))
    }
}

impl WasmTaskConstructor {
    /// The handle for one run: the handle of the native member, or a new WASM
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
    /// Serialize the context, call the `execute` of the member with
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
/// the error, for the retry check of the host (CLOACINA-T-1354).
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

/// Load a WASM **task** constructor and return it as a runnable [`Task`].
///
/// `search_path` is a directory that holds one directory for each provider
/// package. `package_name` is the `[package].name` in the `package.toml` of
/// the package, which fidius matches on. `config` binds the configuration of
/// the constructor instance once at load (the `configure` hook). Two loads
/// with different configs give two constructors with their own configuration.
///
/// The function fails closed with a clear [`LoaderError`] in these cases: the
/// package is missing, or the manifest does not read. Also when the primitive
/// is not a `Task`, or the interface version does not match the contract. The
/// `fidius-interface-hash` export of fidius also checks the ABI integrity in
/// `load_wasm_configured_with_grants`.
///
/// # Errors
///
/// Returns a [`LoaderError`] in each failure case above.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn load_task_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    grants: &ResolvedGrants,
) -> Result<Arc<dyn Task>, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACINA-T-0902): a `runtime = "native"` provider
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

    // The load and each run's instance trust the same extra CA roots
    // (CLOACINA-T-1398).
    let tls_roots = super::extra_ca::tls_roots();
    let host = plugin_host_with(search_path, tls_roots.clone())?;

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
    // checked the component (interface hash, configure) and compiled it.
    let instances = WasmTaskInstances::prepare(
        &dir,
        &__fidius_TaskConstructor::TaskConstructor_WASM_DESCRIPTOR,
        handle.info().clone(),
        &configure,
        grants,
        tls_roots,
    )?;
    drop(handle);

    Ok(Arc::new(WasmTaskConstructor {
        id: manifest.name,
        member: TaskMember::Wasm(Arc::new(instances)),
        dependencies: Vec::new(),
    }))
}

// ===========================================================================
// Packed provider resolution (CLOACINA-T-0827)
// ===========================================================================

/// Unpack a packed **provider package** archive into `dest`. The archive is a
/// `.cloacina` file from
/// [`crate::packaging::constructor_provider::package_constructor_provider`].
/// When `verify_keys` is not empty, the function verifies the Ed25519
/// `package.sig` against those trusted keys. Returns the unpacked package
/// directory. It holds `package.toml`, `provider.json` and the component.
///
/// The function fails closed at each stage:
///   * The unpack refuses a hostile archive with
///     [`cloacina_workflow_plugin::unpack_limit::unpack_package`]. That
///     function applies the unpack limit of the process and the checks of
///     [`fidius_core::package::unpack_package_with_options`]. They refuse path
///     traversal, an absolute path, a symlink, a hardlink, a size or ratio
///     bomb, and an archive with no `package.toml`.
///   * With `verify_keys`, a missing signature or one that does not verify is
///     an error from [`fidius_host::package::verify_package`]. A change to the
///     component or the manifest after the signature gives this error, because
///     the digest no longer matches.
///
/// An empty `verify_keys` skips the signature check (the unsigned flow for
/// development). The archive checks still apply.
///
/// # Errors
///
/// Returns a [`LoaderError`] when the unpack refuses the archive. It also
/// returns one when the signature is missing or does not verify.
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
/// The archive counterpart of [`load_task_constructor`]. It unpacks the
/// provider archive into `dest`, and with `verify_keys` it verifies the
/// signature. Then it finds `package_name` in the unpacked tree, as the loader
/// of a plain directory does. The unpacked package directory is in `dest`.
/// fidius matches the package by its `[package].name`, not by its directory
/// name. `config` binds the configuration of the constructor instance once at
/// load.
///
/// The function fails closed when the archive is hostile, or has no signature
/// when one is necessary. It also fails when the package is missing, or the
/// manifest does not read or is not a `Task`. It fails when the interface
/// version does not match the contract.
///
/// # Errors
///
/// Returns a [`LoaderError`] in each failure case above.
#[cfg(feature = "test-support")]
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
// TRIGGER primitive (CLOACINA-T-0824)
// ===========================================================================

/// The scheduling metadata of the host, which the loader binds to a trigger
/// constructor at load.
///
/// The `poll` of the WASM guest decides *whether* to fire. The *cadence* and
/// the routing metadata of the scheduler belong to the host, and the guest
/// never sees them. They are the poll interval, the cron expression, the
/// target workflow and the concurrency. The constructor manifest has no poll
/// interval field, because it describes the component and not a deployment.
/// Thus the loader binds these values here. For a trigger, this is the
/// counterpart of "config binds once at load".
#[derive(Debug, Clone)]
pub struct TriggerBinding {
    /// How often the scheduler polls this trigger. A cron trigger ignores it.
    pub poll_interval: Duration,
    /// Whether the scheduler allows concurrent fires with the same context hash.
    pub allow_concurrent: bool,
    /// The workflow this trigger fires (the `#[trigger(on = "...")]` binding).
    pub workflow_name: String,
    /// An optional cron expression. With `Some`, the trigger goes to the cron
    /// scheduler and not to the poll interval trigger registry.
    pub cron_expression: Option<String>,
    /// The time limit of one poll (CLOACINA-T-1306). At the limit, the host
    /// drops the call and the poll fails. Default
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
/// It holds one configured fidius handle for the life of the trigger: a WASM
/// member keeps one instance (COLLIERY-I-0700, D10). Each poll calls the
/// member with `call_method_async` under the poll limit of the binding
/// (CLOACINA-T-1306). At the limit, the host drops the call, which cancels it,
/// and the poll fails. After a cancel, fidius builds a WASM instance again from
/// its config, and the member loses its state in memory. The [`TriggerBinding`] of the
/// host gives the scheduling metadata that the `Trigger` trait exposes
/// (`poll_interval`, `workflow_name`, …).
pub(crate) struct WasmTriggerConstructor {
    name: String,
    handle: Arc<fidius_host::PluginHandle>,
    binding: TriggerBinding,
    /// A native member: its log lines carry the log context of the poll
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

    /// The poll limit. With it, the scheduler waits as long as the member can
    /// poll (CLOACINA-T-1306).
    fn poll_wait(&self) -> Option<Duration> {
        Some(self.binding.poll_timeout)
    }

    /// A poll with no cursor. This call drops the cursor that the member returns.
    async fn poll(&self) -> Result<TriggerResult, TriggerError> {
        Ok(self.poll_with_cursor(None).await?.0)
    }

    /// Put the last cursor in the [`TriggerInvocation`], and call the `poll` of
    /// the member with `call_method_async` under the poll limit. Then map the
    /// [`PollOutcome`] to a [`TriggerResult`] and the next cursor
    /// (CLOACINA-T-1308). An outcome with an `error`, or the limit, becomes a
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
/// `config` binds the WASM configuration of the constructor instance once at
/// load (the `configure` hook of the guest). `binding` gives the scheduling
/// metadata of the host that the `Trigger` trait exposes: poll interval, cron
/// and target workflow. The function fails closed when the package is missing
/// or the manifest does not read. It also fails when the primitive is not a
/// `Trigger`, or the interface version does not match the trigger contract.
///
/// # Errors
///
/// Returns a [`LoaderError`] in each failure case above.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn load_trigger_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    binding: TriggerBinding,
    grants: &ResolvedGrants,
) -> Result<Arc<dyn Trigger>, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACINA-T-0902): grants advisory; falls through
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

    let host = plugin_host(search_path)?;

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
// Runtime registration — dispatch on primitive_kind (CLOACINA-T-0824)
// ===========================================================================

/// The binding of a primitive that the caller gives to [`load_constructor`].
/// The variant must match the `primitive_kind` of the loaded constructor, or
/// the load fails closed.
#[cfg(feature = "test-support")]
pub enum ConstructorBinding {
    /// Register the loaded constructor as a [`Task`] in this namespace.
    Task {
        /// The namespace of the registered task constructor. It is the same
        /// 4-tuple that a task from a macro has.
        namespace: TaskNamespace,
    },
    /// Register the loaded constructor as a [`Trigger`] with this scheduling
    /// metadata. The registry keys the trigger by the `name` of the manifest.
    Trigger(TriggerBinding),
}

/// Load a WASM constructor and register the configured primitive in `runtime`.
/// The `primitive_kind` of the manifest selects the path.
///
/// After this call, a loaded constructor works in workflows and schedules like
/// a constructor from a macro. `runtime.get_task(ns)` and
/// `runtime.get_trigger(name)` give the configured constructor, as they do
/// for a primitive from a macro. Each call gives a clone of a shared `Arc` of
/// the one loaded constructor. A trigger keeps one configured fidius instance.
/// A WASM task builds a new instance for each run.
///
/// The function fails closed when the [`ConstructorBinding`] variant does not
/// match the declared `primitive_kind` of the constructor. It also fails on
/// any error of the load below it.
///
/// # Errors
///
/// Returns a [`LoaderError`] when the binding does not match the
/// `primitive_kind`, or when the load fails.
#[cfg(feature = "test-support")]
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
    let host = plugin_host(search_path)?;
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
// ACCUMULATOR primitive (CLOACINA-T-0828)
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

// The fidius macro emits items with no docs next to the trait (a module,
// a constant, a function and a client struct). A doc comment cannot reach
// them, so the module allows `missing_docs`; the trait keeps the lint
// (CLOACINA-T-1635).
#[allow(missing_docs)]
mod accumulator_constructor_interface {
    /// The host copy of the ACCUMULATOR constructor interface (CLOACINA-T-0828). It
    /// has the same trait shape as the guest. The fidius macro emits the matching
    /// `AccumulatorConstructor_WASM_DESCRIPTOR`, and the loader links against it.
    /// It has one SYNC method, the WASM counterpart of `Accumulator::process`.
    #[warn(missing_docs)]
    #[fidius_macro::plugin_interface(version = 1, buffer = PluginAllocated, crate = "fidius_core")]
    pub trait AccumulatorConstructor: Send + Sync {
        /// Takes `JSON(AccumulatorInvocation)` and returns `JSON(AccumulatorOutcome)`. SYNC.
        fn ingest(&self, invocation_json: String) -> String;
    }
}
pub use accumulator_constructor_interface::*;

/// A loaded, configured WASM accumulator constructor wrapped as a cloacina
/// [`Accumulator`].
///
/// It holds the configured fidius handle in an [`Arc`], and the `process` of
/// each event calls the sync `ingest` in the configured sandbox. Its `Output` is
/// the JSON **bytes** of the boundary (`Vec<u8>`). The `BoundarySender` then
/// serializes them with bincode to `bincode(json_bytes)`. That is the
/// canonical boundary frame that the FFI bridge of the reactor and
/// [`capture_fire_inputs`](crate::reactor::runtime) decode. A
/// `serde_json::Value` would NOT round-trip, because bincode does not describe
/// itself. Thus the JSON bytes are the correct shape for the readers after it.
#[cfg(feature = "test-support")]
pub struct WasmAccumulatorConstructor {
    name: String,
    handle: Arc<fidius_host::PluginHandle>,
}

#[cfg(feature = "test-support")]
impl WasmAccumulatorConstructor {
    /// The declared name of the accumulator constructor.
    pub fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(feature = "test-support")]
impl std::fmt::Debug for WasmAccumulatorConstructor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmAccumulatorConstructor")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "test-support")]
#[async_trait::async_trait]
impl Accumulator for WasmAccumulatorConstructor {
    type Output = Vec<u8>;

    /// The sync bridge. It turns the raw event bytes into
    /// `JSON(AccumulatorInvocation)` and calls the blocking wasmtime `ingest`.
    /// Then it gives back the boundary JSON of the guest as bytes. The bridge
    /// logs each error and returns `None`. The errors are an event that is not
    /// UTF-8, an FFI failure, boundary JSON that is not valid, and an outcome
    /// with an `error`. The native `process` contract does the same: it returns
    /// `None` when an event gives no boundary.
    // Cognitive complexity 47 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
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
/// [`accumulator_runtime`](crate::accumulator::accumulator_runtime)
/// drives the returned value. Give it to that runtime with an
/// `AccumulatorContext` that holds the `BoundarySender` to the reactor. Then
/// each socket or source event goes through the configured WASM `ingest`.
/// `config` binds the WASM configuration of the constructor instance once at
/// load (the `configure` hook of the guest).
///
/// The function fails closed when the package is missing or the manifest does
/// not read. It also fails when the primitive is not an `Accumulator`, or the
/// interface version does not match the accumulator contract.
///
/// # Errors
///
/// Returns a [`LoaderError`] in each failure case above.
#[cfg(feature = "test-support")]
pub fn load_accumulator_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    grants: &ResolvedGrants,
) -> Result<WasmAccumulatorConstructor, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACINA-T-0902; also CLOACINA-T-0904's stream-accumulator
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

    let host = plugin_host(search_path)?;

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
// STREAM accumulator — native provider-supplied, server-streaming (CLOACINA-T-0904)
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
// (the Kafka provider itself is CLOACINA-T-0906). Native-only for now (wasm streaming
// parity is CLOACINA-T-0906/0907), so this whole path lives under `constructors-wasm`
// (which now also enables `fidius-host/streaming`).

/// An [`EventSource`] that reads the server stream `source` of a native
/// provider until it ends. The stream is a [`fidius_host::ChunkStream`] from
/// [`fidius_host::PluginHandle::call_streaming`]. The source puts each boundary
/// JSON item on the merge channel of the accumulator.
///
/// The held `Arc` of [`fidius_host::PluginHandle`] keeps the opened provider
/// library alive for the life of the stream. Thus its stream producer stays
/// alive too. When this source drops, the `ChunkStream` drops and stops the
/// producer. That is the fidius contract for host pull, backpressure and stop
/// (REQ-003). An `EventSource` shutdown stops a Kafka consumer in the same way.
pub struct ProviderStreamSource {
    name: String,
    // Keep-alive only: the ChunkStream owns its bridge but the producer lives in
    // the dlopen'd instance behind this handle. Held so the library isn't unloaded
    // while the stream is draining.
    _handle: Arc<fidius_host::PluginHandle>,
    stream: fidius_host::ChunkStream,
    ack: Arc<ProviderStreamAck>,
}

/// Tells the stream of a provider how many of its items the host has stored
/// (CLOACINA-T-1323). It calls the `durable` of the member with the newest
/// count, off the path of the events.
pub(crate) struct ProviderStreamAck {
    latest: std::sync::atomic::AtomicU64,
    wake: tokio::sync::Notify,
}

impl crate::accumulator::SourceAck for ProviderStreamAck {
    fn durable(&self, count: u64) {
        self.latest
            .fetch_max(count, std::sync::atomic::Ordering::SeqCst);
        self.wake.notify_one();
    }
}

impl ProviderStreamAck {
    /// Start the task that carries the counts to the member behind `handle`.
    /// It ends when nothing else holds the ack and it has sent the newest
    /// count. It also ends when the member says that it takes no count.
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
    fn ack(&self) -> Option<Arc<dyn crate::accumulator::SourceAck>> {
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
                            // KEEPALIVE convention (CLOACINA-T-0906): an empty item is a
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

/// Load a NATIVE **stream accumulator** member and start its server stream
/// `source`. Returns an [`EventSource`] that puts boundary items on the merge
/// channel of an accumulator. Give it to `accumulator_runtime_with_source` with
/// a passthrough [`Accumulator`].
///
/// Only a native provider works here: a `runtime = "native"` provider whose
/// member has `interface = "stream-accumulator-constructor"`. WASM streams are
/// the work of CLOACINA-T-0906 and CLOACINA-T-0907. The function fails closed when the member is
/// not a native stream accumulator. `config` binds the `#[config]` of the
/// member once at load, as in the other constructor loaders.
///
/// # Errors
///
/// Returns a [`LoaderError`] when the native member does not load. It also
/// returns one when the member is not a native stream accumulator. It returns
/// `LoaderError::LibraryLoad` when the start of the `source` stream fails.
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

/// Load a NATIVE stream accumulator member and start its source. The
/// `[[metadata.accumulators]]` config map of a PACKAGED workflow declares the
/// member (CLOACINA-T-0907).
///
/// A packaged workflow declares the config as a STRING map keyed by name
/// (`[metadata.accumulators.config] broker = ".." topic = ".."`). The
/// `#[config]` of the member crosses as bincode of its typed struct. This
/// function connects the two, as `constructor!(config = { … })` nodes do. It
/// reads the declared `config_fields` of the member from the provider
/// manifest. It binds the map BY NAME with `bind_config_by_name`, which
/// fails closed on unknown or missing keys. Then it encodes the values in the
/// declaration order.
///
/// String values convert to the declared field type: `"5"` parses for an
/// `i64` field. All the fields of the kafka provider are `String`.
///
/// The provider resolves from an EXPLICIT provider directory (CLOACINA-T-0925).
/// That directory is the root that the caller captured when it built the
/// declaration of the accumulator. It is not the value of the process global
/// at the time that the spawned stream task runs.
///
/// # Errors
///
/// Returns a [`LoaderError`] when no native provider has `provider_name`, or
/// the provider has no member `constructor_name`. It also returns one when
/// `bind_config_by_name` refuses the map, or when the source does not start.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) async fn load_stream_accumulator_source_from_config_in(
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
// REACTOR primitive (CLOACINA-T-0828)
// ===========================================================================
//
// A reactor is NOT a callable in the runtime: the `ReactorRuntime` is a concrete struct
// whose firing decision is hardcoded (`WhenAny`/`WhenAll` over `DirtyFlags`) in
// its executor loop. To let a WASM `evaluate` make that decision, CLOACINA-T-0828 added a
// pluggable [`ReactorFireDecider`] seam to `ReactorRuntime` (`with_evaluator`): when a
// decider is present the executor consults IT instead of the dirty-flag criteria.
// `WasmReactorConstructor` implements that seam, bridging the firing decision to
// the sync WASM `evaluate`.
//
// The decider method IS async (it is our own trait, not the runtime's sync
// `process`), so — like task/trigger — the blocking wasmtime `evaluate` runs on
// `spawn_blocking`.
//
// CLOACINA-T-0830 (done): the reactor constructor is now threaded through the CG
// SCHEDULER's package-load path. `ReactorDeclaration` carries an optional
// `ReactorConstructorRef` (from/constructor/config); `scheduler.rs::load_reactor`
// resolves it via [`load_reactor_constructor_node_pinned_in`] (below) and installs the
// loaded `WasmReactorConstructor` on the live `ReactorRuntime` via `with_evaluator`. The
// `#[reactor(from = .., constructor = .., config = { .. })]` authoring form
// populates the ref (carried on `ReactorRegistration`), and the resolved decider
// is reused across reactor restarts. Threading the ref through the FFI
// `ReactorPackageMetadata` (Rust cdylib packaging) remains a documented follow-on.

// The fidius macro emits items with no docs next to the trait (a module,
// a constant, a function and a client struct). A doc comment cannot reach
// them, so the module allows `missing_docs`; the trait keeps the lint
// (CLOACINA-T-1635).
#[allow(missing_docs)]
mod reactor_constructor_interface {
    /// The host copy of the REACTOR constructor interface (CLOACINA-T-0828). It has
    /// the same trait shape as the guest. The fidius macro emits the matching
    /// `ReactorConstructor_WASM_DESCRIPTOR`, and the loader links against it. It
    /// has one SYNC method, the WASM counterpart of the fire criteria of a reactor.
    #[warn(missing_docs)]
    #[fidius_macro::plugin_interface(version = 1, buffer = PluginAllocated, crate = "fidius_core")]
    pub trait ReactorConstructor: Send + Sync {
        /// Takes `JSON(ReactorInvocation)` and returns `JSON(ReactorOutcome)`. SYNC.
        fn evaluate(&self, invocation_json: String) -> String;
    }
}
pub use reactor_constructor_interface::*;

/// A loaded, configured WASM reactor constructor.
///
/// It holds the configured fidius handle in an [`Arc`]. It gives the fire
/// decision in two ways:
///   * [`WasmReactorConstructor::evaluate`]: a direct call of the bridge with
///     boundaries JSON that the caller serialized. Tests and the
///     [`ReactorFireDecider`] impl call it.
///   * The [`ReactorFireDecider`] impl: a live [`ReactorRuntime`] asks it through
///     `with_evaluator`. Thus the WASM guest IS the fire criteria.
///
/// [`ReactorRuntime`]: <crate::reactor::runtime::ReactorRuntime>
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct WasmReactorConstructor {
    name: String,
    handle: Arc<fidius_host::PluginHandle>,
}

impl WasmReactorConstructor {
    /// The bridge of the fire decision. It takes `boundaries_json`, which the
    /// caller already serialized, and returns a [`ReactorOutcome`]. It runs the
    /// blocking wasmtime `evaluate` on a `spawn_blocking` thread.
    ///
    /// # Errors
    ///
    /// Returns a `LoaderError::Validation` when the invocation does not serialize,
    /// or the blocking task does not join. It also returns one when the FFI call
    /// fails, or the outcome does not parse.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn evaluate(
        &self,
        boundaries_json: String,
    ) -> Result<ReactorOutcome, LoaderError> {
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
    /// Serialize the current boundary cache of the reactor to the
    /// `boundaries_json` envelope, and ask the WASM guest whether to fire. On a
    /// bridge error or an outcome with an `error`, the function logs it and
    /// returns "do not fire".
    async fn should_fire(&self, snapshot: &InputCache) -> bool {
        // Decode each cached boundary to a JSON value (the frames are
        // `bincode(json_bytes)`; fall back to raw JSON, then null) — the same
        // shape the reactor's fire log captures.
        let boundaries: std::collections::HashMap<String, serde_json::Value> =
            crate::reactor::runtime::capture_fire_inputs(snapshot);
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

/// Load a WASM **reactor** constructor and return the configured bridge of its
/// fire decision.
///
/// Give the returned [`WasmReactorConstructor`] to
/// [`ReactorRuntime::with_evaluator`](crate::reactor::runtime::ReactorRuntime::with_evaluator)
/// as an `Arc<dyn ReactorFireDecider>`. The running reactor then asks the
/// `evaluate` of the WASM guest for its fire decision. `config` binds the WASM
/// configuration of the constructor instance once at load.
///
/// The function fails closed when the package is missing or the manifest does
/// not read. It also fails when the primitive is not a `Reactor`, or the
/// interface version does not match the reactor contract.
///
/// # Errors
///
/// Returns a [`LoaderError`] in each failure case above.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn load_reactor_constructor<C: Serialize>(
    search_path: impl AsRef<Path>,
    package_name: &str,
    constructor_name: &str,
    config: &C,
    grants: &ResolvedGrants,
) -> Result<WasmReactorConstructor, LoaderError> {
    let search_path = search_path.as_ref();

    // NATIVE provider fast-path (CLOACINA-T-0902): grants advisory; falls through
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

    let host = plugin_host(search_path)?;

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
// Consumer surface — `constructor!` workflow DAG node (CLOACINA-T-0829)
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
// match, CLOACINA-T-0833), and `constructor = "name"` selects WHICH constructor inside the
// provider — validated against the loaded manifest's `name` so an author mismatch
// fails closed.

/// The process override of the provider search path, where the `constructor!`
/// consumer form resolves `from = "..."`. With `None`, the path comes from
/// `PROVIDER_PATH_ENV`, then from `DEFAULT_PROVIDER_DIR`. Set it once at
/// start with [`set_provider_search_path`], for example from the config of a
/// deployment.
///
/// This setting is for an EMBEDDED host with one tenant. A [`ProviderScope`]
/// for one load always wins over it. The reconciler installs such a scope
/// around the load of one package. See [`provider_search_path`].
static PROVIDER_SEARCH_PATH: std::sync::RwLock<Option<std::path::PathBuf>> =
    std::sync::RwLock::new(None);

/// The environment variable that names the directory where
/// `constructor!(from = ...)` resolves provider packages.
/// [`set_provider_search_path`] overrides it.
pub(crate) const PROVIDER_PATH_ENV: &str = "CLOACINA_PROVIDER_PATH";

/// The default provider search path, relative to the current directory. It
/// applies when the process has no override and no `PROVIDER_PATH_ENV`.
pub(crate) const DEFAULT_PROVIDER_DIR: &str = "providers";

/// Set the provider search path of the process, where `constructor!`
/// `from = "..."` references resolve. It wins over `PROVIDER_PATH_ENV`.
///
/// Use it only in an embedded host with one tenant. A host with many tenants
/// must NOT set it. The reconciler of the server sets a scope for each package
/// load instead, with [`ScopedProviderSearch`] or the `*_in` loader functions.
/// One directory for the whole process makes the staged providers of each
/// tenant visible to the resolution of each other tenant (CLOACINA-T-0925).
pub fn set_provider_search_path(path: impl Into<std::path::PathBuf>) {
    *PROVIDER_SEARCH_PATH.write().unwrap() = Some(path.into());
}

/// Clear the provider search path override of the process. The path then
/// comes from the environment variable or the default.
pub fn clear_provider_search_path() {
    *PROVIDER_SEARCH_PATH.write().unwrap() = None;
}

// ===========================================================================
// Per-load provider scope (CLOACINA-T-0925)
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
//      `registration_scope` (CLOACINA-T-0921); the Python loader carries it onto the
//      import thread it spawns exactly as it already carries `ScopedRuntime` and
//      `ScopedRegistration`.
//
// The embedded/single-tenant experience is untouched: with no scope installed,
// [`provider_search_path`] resolves exactly as it always has (process override →
// env → `providers`).

/// The provider tree where ONE package load resolves `from = ".."`
/// (CLOACINA-T-0925).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderScope {
    /// The OWN providers of the package, which the reconciler unpacks into this
    /// directory. It has the highest precedence: it is the closed world of
    /// this package.
    Staged(std::path::PathBuf),
    /// The package has NO providers. Its `from = ".."` references must not use
    /// what the load of another tenant staged. Thus the resolution SKIPS the
    /// process override and uses `PROVIDER_PATH_ENV` or
    /// `DEFAULT_PROVIDER_DIR`. Before CLOACINA-T-0925, the
    /// `clear_provider_search_path()` call gave the same directory. This
    /// variant applies it to this load only, and does not change the process.
    Unbundled,
}

impl ProviderScope {
    /// `Some(root)` gives [`ProviderScope::Staged`], and `None` gives
    /// [`ProviderScope::Unbundled`].
    pub(crate) fn from_staged_root(root: Option<std::path::PathBuf>) -> Self {
        match root {
            Some(root) => ProviderScope::Staged(root),
            None => ProviderScope::Unbundled,
        }
    }

    /// The directory where this scope resolves.
    pub(crate) fn search_path(&self) -> std::path::PathBuf {
        match self {
            ProviderScope::Staged(root) => root.clone(),
            ProviderScope::Unbundled => provider_search_path_from_env(),
        }
    }
}

thread_local! {
    /// The provider scope on THIS thread, if any. `None` means no scope: an
    /// embedded host, tests, or direct library use. Then the global behavior
    /// from before CLOACINA-T-0925 applies.
    static CURRENT_PROVIDER_SCOPE: std::cell::RefCell<Option<ProviderScope>> =
        const { std::cell::RefCell::new(None) };
}

/// The provider scope on this thread (`None` when there is no scope).
///
/// Capture it before you start a thread that resolves constructors for the
/// caller. The Python loader does this. Install it again on that thread with
/// [`ScopedProviderSearch::enter_opt`]. A thread-local value does not follow a
/// `std::thread::spawn` or `spawn_blocking` hop by itself.
pub fn current_provider_scope() -> Option<ProviderScope> {
    CURRENT_PROVIDER_SCOPE.with(|slot| slot.borrow().clone())
}

/// An RAII guard that installs a [`ProviderScope`] on the current thread for
/// the time of one package load (CLOACINA-T-0925).
///
/// Guards nest. The guard keeps the previous scope and puts it back on drop.
/// Thus a load that starts another scoped load does not lose the outer scope.
///
/// **Threads, not futures.** Hold it across synchronous work only, for example
/// a Python module import or a `spawn_blocking` closure. Across an `.await`,
/// the guard follows the THREAD and not the task when the executor moves the
/// future. Thus async resolution sites take the directory as an explicit
/// argument instead.
#[must_use = "the scope is uninstalled when the guard drops"]
pub struct ScopedProviderSearch {
    previous: Option<ProviderScope>,
}

impl ScopedProviderSearch {
    /// Install `scope` on this thread until the guard drops.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn enter(scope: ProviderScope) -> Self {
        Self::enter_opt(Some(scope))
    }

    /// Install `scope` on this thread until the guard drops. With `None`, remove
    /// any scope. A caller with no scope passes `None` on.
    pub fn enter_opt(scope: Option<ProviderScope>) -> Self {
        let previous = CURRENT_PROVIDER_SCOPE.with(|slot| slot.replace(scope));
        Self { previous }
    }

    /// Install the scope for a package whose providers the caller staged into
    /// `root`. `None` means that the package has no providers.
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

/// `PROVIDER_PATH_ENV`, else `DEFAULT_PROVIDER_DIR`: the directory of the
/// deployment, with no process override and no load scope.
fn provider_search_path_from_env() -> std::path::PathBuf {
    if let Ok(p) = std::env::var(PROVIDER_PATH_ENV)
        && !p.is_empty()
    {
        return std::path::PathBuf::from(p);
    }
    std::path::PathBuf::from(DEFAULT_PROVIDER_DIR)
}

/// The directory where `constructor!(from = ...)` resolves provider packages.
///
/// Precedence, highest first (CLOACINA-T-0925):
///
///   1. The [`ProviderScope`] of the load on this thread
///      ([`ScopedProviderSearch`]): the world of the tenant and the package.
///   2. The process override from [`set_provider_search_path`], for an
///      embedded host with one tenant.
///   3. `PROVIDER_PATH_ENV`.
///   4. `DEFAULT_PROVIDER_DIR`.
///
/// With no scope, the result is exactly the behavior from before CLOACINA-T-0925.
pub fn provider_search_path() -> std::path::PathBuf {
    if let Some(scope) = current_provider_scope() {
        return scope.search_path();
    }
    if let Some(p) = PROVIDER_SEARCH_PATH.read().unwrap().clone() {
        return p;
    }
    provider_search_path_from_env()
}

/// Remove an optional `@version` suffix from a `from = "name[@version]"`
/// reference. The result is the fidius `[package].name` that the loader
/// matches on.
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

/// True when the actual `version` of the provider agrees with the pin of the
/// author. That is an exact match or a SEGMENT prefix: "0.1" matches 0.1.x
/// but NOT 0.10.x, thus the check adds a dot. The build filter in
/// `packaging::provider_bundle::resolve_provider_crate` uses the same rule.
/// Thus a reference that the build packed also loads (CLOACINA-T-0833).
fn version_satisfies_pin(actual: &str, pin: &str) -> bool {
    actual == pin || actual.starts_with(&format!("{pin}."))
}

/// Check a `from = "name@version"` pin against the version in the
/// `provider.json` of the RESOLVED provider (CLOACINA-T-0833). With no pin,
/// there is no check. On a mismatch, the function fails closed with a clear
/// error that names both versions.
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
// Runtime (trust-tier) pin — CLOACINA-T-0920
// ===========================================================================
//
// `runtime` is an EMISSION TARGET, not part of a provider's identity: the same
// provider name@version range can ship as a sandboxed wasm component in one
// release and an in-process native cdylib in the next. That flip silently changes
// the consumer's trust posture, because `grants` are ENFORCED on wasm (fidius
// `WasiCtx` + `EgressPolicy`) and merely ADVISORY on native (`load_native_member`
// takes no grants at all, by design — COLLIERY-I-0138 (e)). Before CLOACINA-T-0920 the only signal
// was a `tracing::info!` at load.
//
// Two rules make that impossible to hit silently, both applied here at the
// consumer resolution site (`load_constructor_node` / `load_reactor_constructor_node_pinned_in`)
// BEFORE any load work:
//
//   1. PIN — `constructor!(.., runtime = "wasm"|"native")` / `#[reactor(.., runtime =
//      "..")]`. If pinned, the resolved provider's runtime MUST match or the load
//      fails, naming both.
//   2. DEFAULT HARDENING — grants present + resolved provider is NATIVE + no explicit
//      `runtime = "native"` acknowledgement ⇒ the load fails. Grants absent is
//      unchanged (the existing load-time log + CLI banner stay).

/// The `runtime = "..."` spelling of a [`ProviderRuntime`], as the consumer
/// writes it. Thus an error message tells the author exactly what to type.
fn runtime_literal(runtime: ProviderRuntime) -> &'static str {
    match runtime {
        ProviderRuntime::Wasm => "wasm",
        ProviderRuntime::Native => "native",
    }
}

/// Parse a `runtime = "wasm"|"native"` literal of the consumer (CLOACINA-T-0920).
///
/// The macros check it at compile time. This function checks it again, and
/// fails closed, for the paths that carry it as a string. One such path is
/// `ReactorConstructorRef::runtime`. It is a string in a struct, so that the
/// struct does not need a dependency on the contract crate.
pub(crate) fn parse_runtime_pin(
    context: &str,
    literal: &str,
) -> Result<ProviderRuntime, LoaderError> {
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

/// Apply the trust tier rules of CLOACINA-T-0920 to one site that uses a constructor.
///
/// `context` is the prefix for the caller, for example
/// `constructor node 'greet'`. `from` is the provider reference as written.
/// `pin` is the optional `runtime = "wasm"|"native"` of the author. `grants`
/// is what the author asked the host to enforce.
///
/// Returns `Some(dir)` when the provider resolves as NATIVE. `dir` is its
/// package directory, so the caller can skip the WASM-only
/// `find_wasm_package`. Returns `None` for WASM. The function fails closed on
/// either rule. A native provider with grants and a `runtime = "native"` pin
/// loads, and the function emits a `warn!`. Thus the log still shows the
/// grants that do nothing.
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

/// A task of a workflow that a packaged task constructor runs. It is the
/// runtime form of a `constructor!(...)` declaration (CLOACINA-T-0829).
///
/// It wraps the `Arc<dyn Task>` that [`load_task_constructor`] returns. It
/// overrides two values of that task. The first is `id`: the node id in the
/// DAG that the workflow author chose, and that other tasks depend on. This id
/// is not the member name of the constructor in `provider.json`. The second
/// is `dependencies`: the dependencies in the workflow namespace that the
/// `constructor!` declared. All other calls go to the loaded constructor.
pub(crate) struct ConstructorNode {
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

/// One `#[config]` value from a `constructor!(config = { … })` literal, with
/// the field type that the constructor manifest declares (CLOACINA-T-0829).
///
/// fidius binds config with bincode, which uses the position and the width of
/// each field. An `i64` field has 8 bytes, and an `i32` field has 4. A direct
/// serialization of a `serde_json::Value` gives the wrong bytes: an enum tag
/// and the wrong width. Thus the loader converts each kwarg value to the
/// variant of the declared field type of the guest. It then serializes the
/// value with the matching serde method. The bytes are the same as the bytes
/// that the generated config struct of the guest decodes.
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

/// The `#[config]` values in the DECLARATION order of the guest. They
/// serialize as a bincode TUPLE, with no length prefix and no field names. The
/// bytes are the same as those of the generated config struct of the guest.
/// This value crosses the sandbox to the `configure` hook once at load.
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

/// Convert one kwarg JSON value to the [`TypedConfigValue`] of the declared
/// Rust type `ty` (the `ConfigField::ty` of the manifest). When the JSON kind
/// of the literal does not fit the declared type, the function returns a clear
/// error that names the key.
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

/// Narrow a JSON integer to a signed target width. A value out of range gives `None`.
fn int_in_range<T: TryFrom<i64>>(value: &serde_json::Value) -> Option<T> {
    value.as_i64().and_then(|v| T::try_from(v).ok())
}

/// Narrow a JSON integer to an unsigned target width. A value out of range gives `None`.
fn uint_in_range<T: TryFrom<u64>>(value: &serde_json::Value) -> Option<T> {
    value.as_u64().and_then(|v| T::try_from(v).ok())
}

/// Bind the `config = { name = value }` kwargs of the author BY NAME to the
/// declared `#[config]` schema of the constructor (CLOACINA-T-0829). The
/// function puts them in the declaration order of the guest and converts each
/// to its declared type. A declared field that the author leaves out takes
/// its default (CLOACINA-T-1355).
///
/// The function applies true kwarg rules. It fails closed with an error that
/// names the key in these cases:
///   * an UNKNOWN config key (not a declared `#[config]` field),
///   * a DUPLICATE config key,
///   * a MISSING declared field that has no default,
///   * a default that is not JSON, or
///   * a value whose JSON kind does not fit the declared type.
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

/// The capability lint at load (REQ-1.3.1, [[CLOACINA-D-0014]]). It reads the
/// declared `[wasm].capabilities` of the package (the intent of the author).
/// It emits a warning for each capability that the `grants` of the tenant do
/// not cover. The lint only advises, and when it cannot read the manifest, it
/// does nothing. The enforcement still fails closed at
/// runtime. The lint shows at load, for example, that a constructor wants
/// `http` that the tenant did not grant.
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

/// Resolve and load a packaged constructor as a task of a workflow. This is
/// the runtime half of the `constructor!(...)` consumer form.
///
/// The function resolves `from` in the [`provider_search_path`]. It applies
/// the runtime pin rules, translates the grants and checks the `@version` pin.
/// It selects the member `constructor_name` from the manifest of the provider,
/// and reads its `#[config]` schema. It binds the `config = { name = value }`
/// kwargs of the author BY NAME (`bind_config_by_name`). Then it loads the
/// member with the task constructor loader, which binds the ordered config
/// once. It wraps the result as a `ConstructorNode` with the `node_id` of the
/// author and the `dependencies` in the workflow namespace.
///
/// `config` holds the `config = { … }` entries of the author as
/// `(name, value)` pairs in the WRITTEN order. The fidius config binding uses
/// bincode, which uses the position and does NOT describe itself. Thus the
/// function first puts the values in the `#[config]` DECLARATION order of the
/// constructor, from the `config_fields` of the manifest. It converts each
/// value to its declared type. Thus the field NAMES bind the values, and the
/// written order has no effect.
///
/// The function fails closed with a clear [`LoaderError`] in these cases. The
/// provider is missing, or has no member `constructor_name`. The manifest does
/// not read, or the member is not a `Task`. The interface version does not
/// match. A config kwarg is unknown, duplicated, missing or of the wrong type.
///
/// # Errors
///
/// Returns a [`LoaderError`] in each failure case above.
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

/// [`load_constructor_node`] with the optional trust tier pin of the author
/// (`constructor!(.., runtime = "wasm"|"native")`, CLOACINA-T-0920).
///
/// The `#[workflow]` macro emits a call of this function. The pin is in the
/// Rust signature and not in the packaged FFI declaration struct,
/// [`cloacina_workflow_plugin::ConstructorPackageMetadata`]. That struct
/// crosses a **bincode** wire through `get_constructor_metadata`. A new field
/// there breaks the decode of each cdylib that is already built. Thus packaged
/// workflows resolve through the unpinned forms ([`load_constructor_node`] and
/// [`load_constructor_node_in`]). They still have protection: the rule for
/// grants that the host does not enforce reads `grants`, and `grants` already
/// cross the wire.
///
/// # Errors
///
/// Returns a [`LoaderError`] in the failure cases of [`load_constructor_node`].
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
/// (CLOACINA-T-0925). It reads no shared state. Thus a host with many tenants
/// resolves each package only in the tree that it staged for that package.
///
/// This is the base form. The forms above are thin wrappers that give
/// [`provider_search_path`]. A host caller that knows its package MUST use an
/// explicit directory form. Such callers are the reconciler, the computation
/// graph scheduler and the stream accumulators of providers. They resolve from
/// spawned tasks that can live longer than any process global of the load.
///
/// # Errors
///
/// Returns a [`LoaderError`] in the failure cases of [`load_constructor_node`].
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn load_constructor_node_in(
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
/// (CLOACINA-T-0925). See [`load_constructor_node_in`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_constructor_node_pinned_in(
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

    // CLOACINA-T-0920: settle the trust tier BEFORE any load work — both because a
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
            let host = plugin_host(&search_path)?;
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
    // Honor the author's `@version` pin against the resolved provider (CLOACINA-T-0833).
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
// Reactor-constructor consumer surface — CG scheduler load path (CLOACINA-T-0830)
// ===========================================================================
//
// A reactor is NOT a `Runtime` constructor (task/trigger) or a DAG node — it is
// the CG SCHEDULER's firing engine. So a packaged reactor constructor is consumed
// differently from the `constructor!(...)` node form: instead of producing an
// `Arc<dyn Task>` for the workflow DAG, it produces an `Arc<dyn ReactorFireDecider>`
// that the scheduler installs on the live `ReactorRuntime` via `with_evaluator`.
//
// This is the runtime half of the `#[reactor(from = .., constructor = .., config =
// { .. })]` authoring form: the CG scheduler (`load_reactor`) calls this to resolve
// the declaration's `ReactorConstructorRef`. It reuses the SAME CLOACINA-T-0829 provider
// resolution (`provider_search_path`/`provider_package_name`) and name-keyed config
// binding (`bind_config_by_name`) as the task/trigger node form, so a reactor
// constructor is authored and resolved exactly like the others.

/// Resolve and load a packaged **reactor** constructor as a fire decider for
/// the computation graph scheduler (CLOACINA-T-0830). This is the runtime half
/// of the `#[reactor(from = .., constructor = .., config = { .. })]` form.
///
/// The function resolves `from` in `search_path`. It selects
/// the member `constructor_name` and reads its `#[config]` schema. It binds the
/// `config = { name = value }` kwargs of the author BY NAME
/// (`bind_config_by_name`), in the declaration order of the guest. Then it
/// loads the member with [`load_reactor_constructor`], which binds the ordered
/// config once. It returns an `Arc<dyn ReactorFireDecider>` for
/// [`ReactorRuntime::with_evaluator`](crate::reactor::runtime::ReactorRuntime::with_evaluator).
///
/// `config` holds the `config = { … }` entries of the author as
/// `(name, value)` pairs in the WRITTEN order. The order and the conversion
/// are the same as in [`load_constructor_node`]. Thus config binds by NAME,
/// not by the written order.
///
/// The function fails closed with a clear [`LoaderError`] in these cases. The
/// provider is missing, or has no member `constructor_name`. The manifest does
/// not read, or the member is not a `Reactor`. The interface version does not
/// match. A config kwarg is unknown, duplicated, missing or of the wrong type.
///
/// `runtime_pin` is the optional trust tier pin of the author
/// (`#[reactor(.., runtime = "wasm"|"native")]`, CLOACINA-T-0920). It works as
/// [`load_constructor_node_pinned`] does. That function says why the host
/// carries the pin and the packaged FFI declaration does not.
///
/// The function reads the EXPLICIT provider directory `search_path`
/// (CLOACINA-T-0925). The computation graph scheduler resolves a
/// reactor constructor on a `spawn_blocking` thread, off the task of the load.
/// Thus it must carry the staged root of the package. It must not read process
/// global state, which the load of another tenant can change.
pub(crate) fn load_reactor_constructor_node_pinned_in(
    search_path: &Path,
    from: &str,
    constructor_name: &str,
    config: Vec<(String, serde_json::Value)>,
    grants: GrantSpec,
    runtime_pin: Option<ProviderRuntime>,
) -> Result<Arc<dyn ReactorFireDecider>, LoaderError> {
    let search_path = search_path.to_path_buf();
    let package_name = provider_package_name(from);

    // CLOACINA-T-0920: settle the trust tier before any load work (see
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
            let host = plugin_host(&search_path)?;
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
    // Honor the author's `@version` pin against the resolved provider (CLOACINA-T-0833).
    enforce_version_pin(
        &format!("reactor constructor '{constructor_name}'"),
        from,
        &dir,
    )?;
    // Select the requested member from the provider suite (fails closed if absent).
    let manifest = read_member_manifest(&dir, constructor_name)?;

    // Load-time capability lint (REQ-1.3.1, advisory).
    lint_constructor_grants(constructor_name, from, &dir, &grants);

    // Reuse the CLOACINA-T-0829 name-keyed config binding (node_id = the constructor name,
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

/// The trigger member of a provider, with the name that its consumer declared
/// (CLOACINA-T-1292). The own name of the member is its name in the manifest
/// of the provider. The runtime, the poll dispatcher and the schedule rows key
/// the trigger by the `#[trigger(name = ..)]` name (or struct name) of the
/// consumer. Thus two consumers can use one member with two names.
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

/// Load the TRIGGER member of a provider for the declaration of a consumer
/// (`#[trigger(from = .., constructor = .., config = {..}, grants = {..})]`,
/// CLOACINA-T-1292), against an explicit provider directory.
///
/// It is the trigger counterpart of `load_constructor_node_pinned_in` (task)
/// and `load_reactor_constructor_node_pinned_in` (reactor). The runtime pin,
/// grant translation, `@version` pin, member lookup, grant lint and config
/// binding by name work in the same way.
/// `trigger_name` is the name that the consumer declared. `binding` carries
/// the schedule and the target workflow.
///
/// The function fails closed with a clear [`LoaderError`] in these cases. The
/// provider is missing, or the member is absent or not a `Trigger`. The
/// interface version does not match. A config kwarg is unknown, duplicated,
/// missing or of the wrong type.
///
/// # Errors
///
/// Returns a [`LoaderError`] in each failure case above.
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
            let host = plugin_host(search_path)?;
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

/// Load the provider member of a packaged trigger from the staged providers of
/// the package (CLOACINA-T-1292). The load in the server process and the poll
/// path of the agent both call it with the package metadata of the trigger.
/// It fails when the trigger has no member, a config value is not JSON, or the
/// load fails.
pub(crate) fn load_packaged_member_trigger_in(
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
/// `"<n>h"`, as the package shell writes it. Any other value gives 60 s, as for
/// an FFI trigger.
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

/// CLOACINA-T-0925: the precedence contract between the scope of a load and the
/// process override of an embedded host. These tests hold the two properties
/// of the fix. A scope ALWAYS wins, so no tenant resolves in the tree of
/// another tenant. With no scope, the resolution is exactly the embedded
/// behavior from before CLOACINA-T-0925.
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

/// CLOACINA-T-1354: the task error carries the retry hint of a failed
/// outcome. An outcome with no hint gives the same error as before.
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

/// CLOACINA-T-1150: the `CloacinaLog` that a native provider imports (from the
/// constructor contract) is the one that the host binds (from the workflow plugin).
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
    //! CLOACINA-T-1355: the author can leave out a config field with a default.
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
