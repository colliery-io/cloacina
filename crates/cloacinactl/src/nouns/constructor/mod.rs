/*
 *  Copyright 2026 Colliery Software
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

//! `cloacinactl constructor <verb>`: an author ships `#[constructor]` crates
//! as fidius **provider packages** (CLOACINA-T-0827).
//!
//! `constructor package <crate-dir>` does these steps:
//! 1. Build the provider crate (a *suite* of members, CLOACINA-A-0011) to a
//!    `wasm32-wasip2` component. The `wasm-target` key of the crate can select
//!    `wasm32-wasip3` (CLOACINA-T-1305).
//! 2. Write its `provider.json` from the macro output `__provider_manifest()`.
//! 3. Make a fidius provider package with `runtime = "wasm"`.
//! 4. Sign it with Ed25519, when the author asks.
//! 5. Pack it into a `<name>-<version>.cloacina` archive to ship.
//!
//! It is the match of `cloacinactl package pack` for constructors.
//!
//! `--native` (CLOACINA-T-0903) packages a NATIVE host cdylib provider. The
//! command builds the crate to a host `cdylib`, with no wasm target and with
//! `--features native`. The fidius `package.toml` gets `runtime = "rust"`, the
//! cdylib runtime of fidius, which has no `"native"`. It has no `[wasm]`
//! section.
//!
//! The `provider.json` of cloacina has `runtime = "native"`, so the loader
//! opens it with `dlopen` in its own process. The loader trusts the provider,
//! and its grants are advisory. The signing and pack steps are the same.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, ProviderRuntime, package_constructor_provider,
};

use crate::GlobalOpts;
use crate::shared::error::CliError;

#[derive(Args)]
pub(crate) struct ConstructorCmd {
    #[command(subcommand)]
    verb: ConstructorVerb,
}

#[derive(Subcommand)]
enum ConstructorVerb {
    /// Build + assemble + (optionally sign) + pack a `#[constructor]` crate into a
    /// distributable `.cloacina` provider package.
    Package {
        /// The constructor crate directory (contains Cargo.toml + the
        /// `#[constructor]` lib + a manifest-emitter bin).
        crate_dir: PathBuf,
        /// Output archive path (default: `<name>-<version>.cloacina` in the CWD).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Sign the package with this Ed25519 secret-key file (32 raw bytes).
        #[arg(long = "sign-key")]
        sign_key: Option<PathBuf>,
        /// Host binary in the crate that prints the provider manifest JSON
        /// (the `__provider_manifest()` emitter).
        #[arg(long, default_value = "emit_manifest")]
        manifest_bin: String,
        /// Build the component in debug profile (default is release).
        #[arg(long)]
        debug: bool,
        /// Package a NATIVE host cdylib provider (loaded in-process, trusted)
        /// instead of a sandboxed WASM component (`wasm32-wasip2`, or
        /// `wasm32-wasip3` when the crate's `[package.metadata.cloacina]` has
        /// `wasm-target = "wasm32-wasip3"`). The crate must
        /// declare a `native` cargo feature + `fidius-core`/`fidius-macro` host
        /// deps.
        #[arg(long)]
        native: bool,
    },
}

impl ConstructorCmd {
    pub(crate) async fn run(self, _globals: &GlobalOpts) -> Result<(), CliError> {
        match self.verb {
            ConstructorVerb::Package {
                crate_dir,
                out,
                sign_key,
                manifest_bin,
                debug,
                native,
            } => {
                let opts = ProviderPackageOptions {
                    crate_dir,
                    output: out,
                    sign_key,
                    manifest_bin,
                    release: !debug,
                    runtime: if native {
                        ProviderRuntime::Native
                    } else {
                        ProviderRuntime::Wasm
                    },
                };
                let result = package_constructor_provider(&opts)
                    .map_err(|e| CliError::UserError(e.to_string()))?;

                let signed = if result.signed { "signed" } else { "unsigned" };
                // CLOACINA-T-0907: surface the TRUST TIER — a native provider runs
                // in-process with full host trust (grants advisory); wasm runs
                // sandboxed with grants enforced. Operators should see which
                // tier they just packaged.
                let tier = match result.wasm_target {
                    None => "native — TRUSTED, runs unsandboxed in-process".to_string(),
                    Some(target) => format!(
                        "wasm ({}) — sandboxed, capability grants enforced",
                        target.triple()
                    ),
                };
                eprintln!(
                    "Packaged provider '{}' ({signed}, {tier}) carrying {} constructor(s): {}",
                    result.provider_name,
                    result.constructors.len(),
                    result.constructors.join(", "),
                );
                println!("{}", result.archive.display());
                Ok(())
            }
        }
    }
}
