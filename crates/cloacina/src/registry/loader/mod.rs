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

//! The package loader of the workflow registry.
//!
//! This module opens the native libraries of workflow packages
//! (`.so`, `.dylib` or `.dll` files) and reads their metadata. It checks
//! the symbols of a library and registers its tasks in the global task
//! registry.

/// The loader of WASM constructors and their executor adapters (COLLIERY-I-0131, CLOACINA-T-0823).
/// The `constructors-wasm` feature enables it. The feature is off by default.
#[cfg(feature = "constructors-wasm")]
pub mod constructor_loader;
/// The extra CA certificates of the host for the `wasi:http` calls of WASM
/// plugins (CLOACINA-T-1398). The `constructors-wasm` feature enables it.
#[cfg(feature = "constructors-wasm")]
pub mod extra_ca;
pub mod ffi_trigger;
pub mod ffi_triggerless_graph;
/// The capability grants of a constructor, as fidius policies (CLOACINA-T-0834).
/// The `constructors-wasm` feature enables it. The feature is off by default.
#[cfg(feature = "constructors-wasm")]
pub mod grants;
pub mod library_cache;
pub mod native_library;
pub mod package_loader;
pub mod task_registrar;

pub use library_cache::PluginHandleCache;
pub(crate) use native_library::NativeLoadError;
pub use native_library::load_native_library;
pub use package_loader::PackageLoader;
pub use task_registrar::TaskRegistrar;

#[cfg(feature = "constructors-wasm")]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use constructor_loader::load_constructor_node_in;
#[cfg(all(feature = "constructors-wasm", feature = "test-support"))]
pub use constructor_loader::{
    ConstructorBinding, load_constructor, load_task_constructor,
    load_task_constructor_from_package, load_trigger_constructor,
};
#[cfg(feature = "constructors-wasm")]
pub use constructor_loader::{
    ProviderScope, ScopedProviderSearch, TriggerBinding, check_native_providers,
    clear_provider_search_path, current_provider_scope, load_constructor_node,
    load_constructor_node_pinned, load_trigger_constructor_node_pinned_in, provider_search_path,
    set_provider_search_path, unpack_provider_archive,
};
#[cfg(feature = "constructors-wasm")]
pub(crate) use constructor_loader::{load_packaged_member_trigger_in, parse_runtime_pin};

/// CLOACINA-T-0920: the trust tier that a consumer can pin with
/// `constructor!(.., runtime = "wasm"|"native")` or `#[reactor(.., runtime = "..")]`.
/// This module re-exports the type and does not define a new enum.
/// Thus the pin and the `runtime` of the provider manifest have the same type,
/// and they cannot drift apart.
#[cfg(feature = "constructors-wasm")]
pub use cloacina_constructor_contract::ProviderRuntime;
