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

//! Package loader module for workflow registry.
//!
//! This module provides functionality to load workflow packages (.so files),
//! extract metadata, validate package integrity, and register tasks with the
//! global task registry.

/// WASM task-constructor loader + executor adapter (CLOACI-I-0132 / T-0823).
/// Default-OFF behind the `constructors-wasm` feature.
#[cfg(feature = "constructors-wasm")]
pub mod constructor_loader;
/// The host-wide extra CA bundle for WASM plugins' `wasi:http`
/// (CLOACINA-T-1398). Behind the `constructors-wasm` feature.
#[cfg(feature = "constructors-wasm")]
pub mod extra_ca;
pub mod ffi_trigger;
pub mod ffi_triggerless_graph;
/// Constructor capability grants → fidius enforcement (CLOACI-T-0834).
/// Default-OFF behind the `constructors-wasm` feature.
#[cfg(feature = "constructors-wasm")]
pub mod grants;
pub mod native_library;
pub mod package_loader;
pub mod task_registrar;

pub use native_library::{NativeLoadError, load_native_library};
pub use package_loader::PackageLoader;
pub use task_registrar::TaskRegistrar;

#[cfg(feature = "constructors-wasm")]
pub use constructor_loader::{
    ConstructorBinding, ConstructorNode, DEFAULT_PROVIDER_DIR, PROVIDER_PATH_ENV, ProviderScope,
    ScopedProviderSearch, TriggerBinding, WasmTaskConstructor, WasmTriggerConstructor,
    clear_provider_search_path, current_provider_scope, load_constructor, load_constructor_node,
    load_constructor_node_in, load_constructor_node_pinned, load_constructor_node_pinned_in,
    load_packaged_member_trigger_in, load_reactor_constructor_node,
    load_reactor_constructor_node_pinned, load_reactor_constructor_node_pinned_in,
    load_task_constructor, load_task_constructor_from_package, load_trigger_constructor,
    load_trigger_constructor_node_pinned_in, parse_runtime_pin, provider_search_path,
    set_provider_search_path, unpack_provider_archive,
};

/// CLOACI-T-0920: the trust tier a consumer can PIN with
/// `constructor!(.., runtime = "wasm"|"native")` / `#[reactor(.., runtime = "..")]`.
/// Re-exported here (rather than aliased to a new enum) so the pin and the
/// provider manifest's own `runtime` are literally the same type — they can never
/// drift apart.
#[cfg(feature = "constructors-wasm")]
pub use cloacina_constructor_contract::ProviderRuntime;
