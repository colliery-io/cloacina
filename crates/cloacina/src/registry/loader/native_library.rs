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

//! Open a native package library with fidius (CLOACINA-T-1303).
//!
//! Every native library opens here: a packaged workflow, a graph, a trigger
//! or a native provider. fidius refuses a library of another ABI version.
//! For example, a library of fidius 0.6 (ABI 600) does not open in a host on
//! fidius 0.7 (ABI 700). The error keeps the fidius text, which the
//! reconciler reads ([`crate::registry::plugin_interface::is_stale_artifact_error`]).
//! The error also adds the step: build the package again.
//!
//! For a workflow library of an older fidius, the error also names the
//! plugin interface of its build (CLOACINA-T-1370).
//! The function `old_plugin_interface` reads it from the first fields of
//! the fidius descriptor. The library is already open in this process when fidius
//! refuses its ABI. Thus the read runs no tenant code that the refused load
//! did not run. On a server, only the describe child of the compiler opens a
//! library (CLOACINA-A-0019).
//!
//! macOS gives a process 512 thread-local keys, and each library takes one
//! until the process ends (CLOACINA-T-1758). At the open with no free key, the
//! system ends the process. So [`load_native_library`] refuses a library
//! while some keys are still free.

use std::ffi::{CStr, c_char};
use std::fmt;
use std::path::Path;

use fidius_host::LoadError;
use fidius_host::loader::LoadedLibrary;

/// The step that the error of a library of another fidius ABI gives.
pub(crate) const REBUILD_STEP: &str = "the library was built with another fidius version; build the package again \
     with this Cloacina release";

/// The fidius interface name of a workflow library's descriptor.
const WORKFLOW_INTERFACE_NAME: &str = "CloacinaPlugin";

/// The fidius ABI versions whose registry and descriptor start with the
/// fields of [`RegistryHead`] and [`DescriptorHead`]: fidius 0.5 (500),
/// 0.6 (600) and 0.7 (700). This module does not read a library of another
/// ABI.
const KNOWN_DESCRIPTOR_HEADS: [u32; 3] = [500, 600, 700];

/// The first fields of a fidius `PluginRegistry`, the same in fidius 0.5,
/// 0.6 and 0.7.
#[repr(C)]
struct RegistryHead {
    magic: [u8; 8],
    registry_version: u32,
    plugin_count: u32,
    descriptors: *const *const DescriptorHead,
}

/// The first fields of a fidius `PluginDescriptor`, the same in fidius 0.5,
/// 0.6 and 0.7.
#[repr(C)]
struct DescriptorHead {
    descriptor_size: u32,
    abi_version: u32,
    interface_name: *const c_char,
    interface_hash: u64,
    interface_version: u32,
}

/// A load error of a native library. Its text is the fidius text.
/// For a library of another ABI version, the text also says to build the
/// package again. It names the plugin interface of the library build when
/// the loader can read it.
pub struct NativeLoadError {
    /// The fidius error.
    pub error: LoadError,
    /// The plugin interface version of a workflow library that fidius
    /// refused for its ABI. The loader reads it from the descriptor. `None`
    /// for any other error, or when the loader cannot read it.
    pub built_for: Option<u32>,
}

impl NativeLoadError {
    /// An error with no interface version read.
    #[cfg(test)]
    fn new(error: LoadError) -> Self {
        Self {
            error,
            built_for: None,
        }
    }
}

impl fmt::Display for NativeLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.error, self.built_for) {
            (LoadError::IncompatibleAbiVersion { .. }, Some(v)) => write!(
                f,
                "{}: the library was built for plugin interface {v} with another fidius \
                 version; build the package again with this Cloacina release",
                self.error
            ),
            (LoadError::IncompatibleAbiVersion { .. }, None) => {
                write!(f, "{}: {REBUILD_STEP}", self.error)
            }
            (other, _) => write!(f, "{other}"),
        }
    }
}

impl fmt::Debug for NativeLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for NativeLoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Open the native library at `path` and validate it with fidius.
///
/// # Errors
///
/// Returns a [`NativeLoadError`] when fidius does not load the library. For an
/// ABI version mismatch, the error also holds the interface version that the
/// loader reads. On macOS, returns a [`NativeLoadError`] when the process has
/// fewer than 32 free thread-local keys.
pub fn load_native_library(path: impl AsRef<Path>) -> Result<LoadedLibrary, NativeLoadError> {
    let path = path.as_ref();
    #[cfg(target_os = "macos")]
    check_free_keys(KEPT_FREE_KEYS).map_err(|error| NativeLoadError {
        error: LoadError::Io(error),
        built_for: None,
    })?;
    fidius_host::loader::load_library(path).map_err(|error| {
        let built_for = match error {
            LoadError::IncompatibleAbiVersion { got, .. } => old_plugin_interface(path, got),
            _ => None,
        };
        NativeLoadError { error, built_for }
    })
}

/// The thread-local keys that stay free for the code of the process itself.
#[cfg(target_os = "macos")]
const KEPT_FREE_KEYS: usize = 32;

/// An error when the process cannot make `count` more thread-local keys.
#[cfg(target_os = "macos")]
fn check_free_keys(count: usize) -> std::io::Result<()> {
    let mut keys = Vec::with_capacity(count);
    while keys.len() < count {
        let mut key: libc::pthread_key_t = 0;
        // SAFETY: `key` is a valid place for the new key.
        if unsafe { libc::pthread_key_create(&mut key, None) } != 0 {
            break;
        }
        keys.push(key);
    }
    for key in &keys {
        // SAFETY: the loop above made the key, and no other code has it.
        unsafe { libc::pthread_key_delete(*key) };
    }
    if keys.len() == count {
        return Ok(());
    }
    Err(std::io::Error::other(
        "this process cannot open more package libraries: macOS limits the libraries of a \
         process. Start the process again. It then opens only the versions in use",
    ))
}

/// The plugin interface version of the workflow library at `path`, which
/// fidius refused for its ABI version `abi`. The function reads it from the
/// first fields of the `CloacinaPlugin` descriptor, which fidius 0.5, 0.6 and
/// 0.7 lay out the same way. `None` when the ABI is not one of `KNOWN_DESCRIPTOR_HEADS`,
/// the library has no `CloacinaPlugin` descriptor (a constructor provider),
/// or its registry does not read.
pub(crate) fn old_plugin_interface(path: &Path, abi: u32) -> Option<u32> {
    if !KNOWN_DESCRIPTOR_HEADS.contains(&abi) {
        return None;
    }
    // SAFETY: fidius opened this library a moment ago and called its
    // `fidius_get_registry`; this opens it again in the same process and
    // calls the same function, which returns a pointer to static data. Only
    // the head fields that these fidius versions share are read, each
    // descriptor only when its `descriptor_size` covers them and its
    // `abi_version` is a known one.
    unsafe {
        let library = libloading::Library::new(path).ok()?;
        let get_registry: libloading::Symbol<unsafe extern "C" fn() -> *const RegistryHead> =
            library.get(b"fidius_get_registry").ok()?;
        let registry = get_registry();
        if registry.is_null() {
            return None;
        }
        let registry = std::ptr::read(registry);
        if &registry.magic != b"FIDIUS\0\0"
            || registry.registry_version != 1
            || registry.descriptors.is_null()
        {
            return None;
        }
        for i in 0..registry.plugin_count as usize {
            let desc = *registry.descriptors.add(i);
            if desc.is_null() {
                continue;
            }
            let size = std::ptr::read(desc as *const u32);
            if (size as usize) < std::mem::size_of::<DescriptorHead>() {
                continue;
            }
            let head = std::ptr::read(desc);
            if head.abi_version != abi || head.interface_name.is_null() {
                continue;
            }
            let name = CStr::from_ptr(head.interface_name);
            if name.to_bytes() == WORKFLOW_INTERFACE_NAME.as_bytes() {
                return Some(head.interface_version);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::plugin_interface::{built_for_of_error, is_stale_artifact_error};

    #[test]
    fn a_library_of_another_abi_says_to_build_it_again() {
        let err = NativeLoadError::new(LoadError::IncompatibleAbiVersion {
            got: 500,
            expected: fidius_core::descriptor::ABI_VERSION,
        });
        let msg = err.to_string();
        assert!(msg.contains("got 500"), "{msg}");
        assert!(msg.contains("build the package again"), "{msg}");
        // The reconciler still sees a stale artifact.
        assert!(is_stale_artifact_error(&msg), "{msg}");
        assert_eq!(format!("{err:?}"), msg);
        assert_eq!(built_for_of_error(&msg), None);
    }

    #[test]
    fn a_library_of_another_abi_names_the_interface_it_was_built_for() {
        let err = NativeLoadError {
            error: LoadError::IncompatibleAbiVersion {
                got: 500,
                expected: fidius_core::descriptor::ABI_VERSION,
            },
            built_for: Some(7),
        };
        let msg = err.to_string();
        assert!(msg.contains("got 500"), "{msg}");
        assert!(msg.contains("build the package again"), "{msg}");
        assert!(is_stale_artifact_error(&msg), "{msg}");
        // The compiler reads the old interface back from the text.
        assert_eq!(built_for_of_error(&msg), Some(7));
    }

    #[test]
    fn the_descriptor_head_is_the_head_of_this_fidius_descriptor() {
        use fidius_core::descriptor::{PluginDescriptor, PluginRegistry};
        use std::mem::offset_of;
        assert_eq!(offset_of!(DescriptorHead, descriptor_size), 0);
        assert_eq!(
            offset_of!(DescriptorHead, abi_version),
            offset_of!(PluginDescriptor, abi_version)
        );
        assert_eq!(
            offset_of!(DescriptorHead, interface_name),
            offset_of!(PluginDescriptor, interface_name)
        );
        assert_eq!(
            offset_of!(DescriptorHead, interface_hash),
            offset_of!(PluginDescriptor, interface_hash)
        );
        assert_eq!(
            offset_of!(DescriptorHead, interface_version),
            offset_of!(PluginDescriptor, interface_version)
        );
        assert_eq!(
            offset_of!(RegistryHead, descriptors),
            offset_of!(PluginRegistry, descriptors)
        );
        assert_eq!(
            std::mem::size_of::<RegistryHead>(),
            std::mem::size_of::<PluginRegistry>()
        );
        assert!(KNOWN_DESCRIPTOR_HEADS.contains(&fidius_core::descriptor::ABI_VERSION));
        assert_eq!(fidius_core::descriptor::FIDIUS_MAGIC, *b"FIDIUS\0\0");
        assert_eq!(fidius_core::descriptor::REGISTRY_VERSION, 1);
    }

    #[test]
    fn an_unknown_abi_or_a_file_that_is_not_a_library_reads_no_interface() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-a-library.so");
        std::fs::write(&path, b"not a library").unwrap();
        assert_eq!(old_plugin_interface(&path, 400), None);
        assert_eq!(old_plugin_interface(&path, 500), None);
    }

    #[test]
    fn other_errors_keep_the_fidius_text() {
        let inner = LoadError::InterfaceHashMismatch {
            got: 1,
            expected: 2,
        };
        let text = inner.to_string();
        assert_eq!(NativeLoadError::new(inner).to_string(), text);
    }

    /// The server finds the packages to build again, and the agents that load
    /// a package, by the plugin interface version only (CLOACINA-T-1734). So
    /// the interface version moves with the fidius ABI.
    #[test]
    fn a_new_fidius_abi_has_a_new_plugin_interface_version() {
        assert_eq!(
            (
                fidius_core::descriptor::ABI_VERSION,
                crate::fleet::PLUGIN_INTERFACE_VERSION
            ),
            (700, 10),
            "increase the version of `CloacinaPlugin` when the fidius ABI changes"
        );
    }

    #[test]
    fn a_file_that_is_not_a_library_does_not_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-a-library.so");
        std::fs::write(&path, b"not a library").unwrap();
        assert!(load_native_library(&path).is_err());
    }

    /// CLOACINA-T-1758: the check takes no key, and it fails when the process
    /// has not enough free keys.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_with_no_free_key_opens_no_library() {
        for _ in 0..600 {
            check_free_keys(KEPT_FREE_KEYS).expect("the check gives the keys back");
        }
        let error = check_free_keys(600).unwrap_err().to_string();
        assert!(error.contains("Start the process again"), "{error}");
    }
}
