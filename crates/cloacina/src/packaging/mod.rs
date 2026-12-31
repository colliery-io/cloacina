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

//! Packaging of workflows: make a package from a workflow project.
//!
//! This module holds the library functions that pack a workflow project into a
//! fidius source archive, the package. The CLI, the tests and other programs
//! call these functions to make a package.

/// The one place that makes a child process for a package build, with the
/// environment, time limit and resource limits of its policy (CLOACINA-T-1054).
pub mod build_child;
/// Assembly and packing of a constructor **provider package** (CLOACINA-T-0827).
/// Off by default: the `constructor-packaging` feature turns it on. It uses
/// the serde-only contract crate and no WASM runtime.
#[cfg(feature = "constructor-packaging")]
pub mod constructor_provider;
pub mod platform;
/// The build side of packaged constructors: it finds the providers of a
/// package and packs them into it (CLOACINA-T-0836). Off by default: the
/// `constructor-packaging` feature turns it on.
#[cfg(feature = "constructor-packaging")]
pub mod provider_bundle;
/// The lock of a cargo target folder that more than one build uses
/// (CLOACINA-T-1759).
pub mod target_folder;
pub mod types;
pub mod validation;

#[cfg(test)]
mod tests;
pub use platform::{SUPPORTED_TARGETS, detect_current_platform};
pub use types::CompileOptions;

use anyhow::{Result, bail};
use std::path::PathBuf;

/// Make a package from a workflow project with fidius source packaging.
///
/// The function does these steps in order:
/// 1. It checks the project: `Cargo.toml`, `src/`, the `cdylib` crate type,
///    the cloacina dependencies and a `#[workflow]` macro in the source.
/// 2. It checks that a `package.toml` exists in the project directory.
/// 3. It calls `fidius_core::package::pack_package` to make the bzip2 tar archive.
///
/// # Errors
/// Returns an error when a check of the project fails, or the project has no `package.toml`.
/// Returns an error when fidius cannot pack the package.
pub fn package_workflow(project_path: PathBuf, output_path: PathBuf) -> Result<()> {
    // Step 1: Validate the project structure
    validation::validate_rust_crate_structure(&project_path)?;
    let cargo_toml = validation::validate_cargo_toml(&project_path)?;
    validation::validate_cloacina_compatibility(&cargo_toml)?;
    validation::validate_packaged_workflow_presence(&project_path)?;

    // Step 2: Verify package.toml exists
    let package_toml_path = project_path.join("package.toml");
    if !package_toml_path.exists() {
        bail!(
            "package.toml not found in project directory: {:?}. \
            Create a package.toml with [package] name, version, interface, interface_version, \
            and extension = \"cloacina\" fields.",
            project_path
        );
    }

    // Step 3: Pack the source package using fidius
    fidius_core::package::pack_package(&project_path, Some(&output_path))
        .map_err(|e| anyhow::anyhow!("Failed to pack package: {}", e))?;

    Ok(())
}

/// Parse a duration string like "30s", "5m", "2h", "100ms" into a [`std::time::Duration`].
///
/// (CLOACINA-T-0918 moved this parser here from the removed test-only
/// `manifest_schema` module. Packages carry `package.toml`, not the
/// `manifest.json` format of that module. This parser was the one part of it
/// that production code used.)
///
/// # Errors
/// Returns an error text when `s` is empty, has no known unit, or its number does not parse.
pub fn parse_duration_str(s: &str) -> Result<std::time::Duration, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty string".to_string());
    }

    let (num_str, suffix) = if let Some(stripped) = s.strip_suffix("ms") {
        (stripped, "ms")
    } else {
        let split = s.len() - 1;
        if split == 0 || !s.as_bytes()[split].is_ascii_alphabetic() {
            return Err(format!(
                "expected number followed by unit (s, m, h, ms), got '{s}'"
            ));
        }
        (&s[..split], &s[split..])
    };

    let value: u64 = num_str
        .parse()
        .map_err(|_| format!("'{num_str}' is not a valid number"))?;

    match suffix {
        "ms" => Ok(std::time::Duration::from_millis(value)),
        "s" => Ok(std::time::Duration::from_secs(value)),
        "m" => Ok(std::time::Duration::from_secs(value * 60)),
        "h" => Ok(std::time::Duration::from_secs(value * 3600)),
        other => Err(format!("unknown unit '{other}', expected s, m, h, or ms")),
    }
}
