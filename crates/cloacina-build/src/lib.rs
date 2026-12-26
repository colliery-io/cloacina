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

//! Build-time helper for binaries that embed Python through `cloacina-python`.
//!
//! A binary crate that links `cloacina-python` needs the rpath of the Python
//! shared library at link time, because `cloacina-python` embeds Python
//! through PyO3. Without it, a binary on a macOS framework build of Python
//! stops at launch with:
//!
//! ```text
//! dyld: Library not loaded: @rpath/Python3.framework/Versions/3.x/Python3
//! ```
//!
//! A crate that depends only on `cloacina` links no Python and does not need
//! this crate. A package does not need it: the compiler adds the build
//! settings of a package.
//!
//! # Usage
//!
//! Add it to the build dependencies of your binary crate:
//!
//! ```sh
//! cargo add --build cloacina-build
//! ```
//!
//! Then create a `build.rs`:
//!
//! ```rust,no_run
//! cloacina_build::configure();
//! ```

/// Configures the Python rpath and PyO3 cfg flags for the current binary crate.
///
/// Call this from the `main()` function of your `build.rs`. It:
/// 1. Emits the PyO3 cfg flags (for example `Py_3_9`), when the calling crate
///    depends on `pyo3` directly.
/// 2. Sets the rpath linker argument, so the loader finds the Python shared
///    library at runtime.
///
/// # The interpreter
///
/// A crate that depends on `pyo3` directly gets the library folder from the
/// PyO3 configuration. For each other crate, the function asks `PYO3_PYTHON`
/// for the library folder. With no `PYO3_PYTHON`, it asks `python3` on `PATH`.
///
/// PyO3 uses a different order. It takes `PYO3_PYTHON`, then the interpreter
/// of an active virtualenv (`VIRTUAL_ENV`) or conda environment
/// (`CONDA_PREFIX`), then `python` and `python3` on `PATH`. When
/// the two find different interpreters, the rpath names the library folder of
/// a Python that the binary does not link. Set `PYO3_PYTHON` to give both the
/// same interpreter.
pub fn configure() {
    // pyo3-build-config 0.29 hands its interpreter config only to crates that
    // depend on pyo3 directly (CLOACINA-T-0962). Those get pyo3's cfgs and
    // its lib dir; every other caller asks the interpreter for the lib dir.
    let has_pyo3_config = std::env::var_os("DEP_PYTHON_PYO3_CONFIG").is_some()
        || std::env::var_os("DEP_PYO3_PYTHON_PYO3_CONFIG").is_some();
    let lib_dir = if has_pyo3_config {
        pyo3_build_config::use_pyo3_cfgs();
        pyo3_build_config::get().lib_dir().map(str::to_string)
    } else {
        interpreter_lib_dir()
    };

    if let Some(lib_dir) = lib_dir {
        // On macOS with framework builds, the dylib is loaded as
        // @rpath/Python3.framework/... so we need the framework search path.
        let rpath = if lib_dir.contains(".framework/") {
            let parts: Vec<&str> = lib_dir.splitn(2, ".framework/").collect();
            std::path::Path::new(parts[0])
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| lib_dir.clone())
        } else {
            lib_dir
        };

        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", rpath);
    }
}

/// `sysconfig`'s LIBDIR from `PYO3_PYTHON`, or from `python3` on `PATH` with
/// no `PYO3_PYTHON`. This is not always the interpreter of PyO3: see
/// [`configure`]. `None` when no interpreter answers.
fn interpreter_lib_dir() -> Option<String> {
    println!("cargo:rerun-if-env-changed=PYO3_PYTHON");
    let python = std::env::var_os("PYO3_PYTHON").unwrap_or_else(|| "python3".into());
    let out = std::process::Command::new(python)
        .args([
            "-c",
            "import sysconfig; print(sysconfig.get_config_var('LIBDIR') or '')",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let dir = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!dir.is_empty()).then_some(dir)
}
