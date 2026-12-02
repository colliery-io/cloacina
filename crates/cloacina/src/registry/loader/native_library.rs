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
//! Every native library (a packaged workflow, a graph, a trigger or a native
//! provider) opens here. fidius refuses a library of another ABI version: a
//! library built with fidius 0.5 (ABI 500) does not open in a host on fidius
//! 0.6 (ABI 600). The error keeps the fidius text, which the reconciler reads
//! ([`crate::registry::plugin_interface::is_stale_artifact_error`]), and adds the
//! step: build the package again.

use std::fmt;
use std::path::Path;

use fidius_host::LoadError;
use fidius_host::loader::LoadedLibrary;

/// The step that the error of a library of another fidius ABI gives.
pub const REBUILD_STEP: &str = "the library was built with another fidius version; build the package again \
     with this Cloacina release";

/// A load error of a native library. Its text is the fidius text; for a
/// library of another ABI version it also says to build the package again.
pub struct NativeLoadError(pub LoadError);

impl fmt::Display for NativeLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            LoadError::IncompatibleAbiVersion { .. } => write!(f, "{}: {REBUILD_STEP}", self.0),
            other => write!(f, "{other}"),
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
        Some(&self.0)
    }
}

/// Open the native library at `path` and validate it with fidius.
pub fn load_native_library(path: impl AsRef<Path>) -> Result<LoadedLibrary, NativeLoadError> {
    fidius_host::loader::load_library(path.as_ref()).map_err(NativeLoadError)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::plugin_interface::is_stale_artifact_error;

    #[test]
    fn a_library_of_another_abi_says_to_build_it_again() {
        let err = NativeLoadError(LoadError::IncompatibleAbiVersion {
            got: 500,
            expected: fidius_core::descriptor::ABI_VERSION,
        });
        let msg = err.to_string();
        assert!(msg.contains("got 500"), "{msg}");
        assert!(msg.contains("build the package again"), "{msg}");
        // The reconciler still sees a stale artifact.
        assert!(is_stale_artifact_error(&msg), "{msg}");
        assert_eq!(format!("{err:?}"), msg);
    }

    #[test]
    fn other_errors_keep_the_fidius_text() {
        let inner = LoadError::InterfaceHashMismatch {
            got: 1,
            expected: 2,
        };
        let text = inner.to_string();
        assert_eq!(NativeLoadError(inner).to_string(), text);
    }

    #[test]
    fn this_build_loads_fidius_abi_600() {
        assert_eq!(fidius_core::descriptor::ABI_VERSION, 600);
    }

    #[test]
    fn a_file_that_is_not_a_library_does_not_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-a-library.so");
        std::fs::write(&path, b"not a library").unwrap();
        assert!(load_native_library(&path).is_err());
    }
}
