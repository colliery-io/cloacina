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

//! Types of the `packaging` module: the compile options, and the parts of
//! `Cargo.toml` that this module reads.

use serde::Deserialize;

/// Options to compile a workflow.
#[derive(Debug, Clone)]
pub struct CompileOptions {
    /// Target triple for a cross-compile.
    pub target: Option<String>,
    /// Build profile (debug or release).
    pub profile: String,
    /// More cargo flags.
    pub cargo_flags: Vec<String>,
    /// Number of parallel cargo jobs.
    pub jobs: Option<u32>,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            target: None,
            profile: "debug".to_string(),
            cargo_flags: Vec::new(),
            jobs: None,
        }
    }
}

/// The parsed structure of `Cargo.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct CargoToml {
    pub package: Option<CargoPackage>,
    pub lib: Option<CargoLib>,
    pub dependencies: Option<toml::Value>,
}

/// The `[package]` section of `Cargo.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct CargoPackage {
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub authors: Option<Vec<String>>,
    pub keywords: Option<Vec<String>>,
    #[serde(rename = "rust-version")]
    pub rust_version: Option<String>,
}

/// The `[lib]` section of `Cargo.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct CargoLib {
    #[serde(rename = "crate-type")]
    pub crate_type: Option<Vec<String>>,
}

/// The version of this crate.
pub const CLOACINA_VERSION: &str = env!("CARGO_PKG_VERSION");
