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

//! Assembly and packing of a constructor **provider package** (CLOACINA-T-0827,
//! CLOACINA-A-0011).
//!
//! This module turns a built `#[constructor]` **provider crate** into a
//! **fidius provider package** that you can distribute and sign. The crate is a
//! *suite* of constructor members (CLOACINA-A-0011). The module uses the same
//! code that packs a workflow into a `.cloacina` archive
//! ([`super::package_workflow`] → [`fidius_core::package::pack_package`]).
//! Constructor providers use no format of their own.
//!
//! ## What a provider package is
//!
//! A provider package is an ordinary fidius source package: a directory with a
//! `package.toml` header that fidius reads. It holds:
//!
//!   * the one **component** of the provider. For a WASM provider it is a
//!     `.wasm` component for `wasm32-wasip2`, or for `wasm32-wasip3` when the
//!     crate asks for it (see `wasm_target_for_crate`); fidius has
//!     `runtime = "wasm"`. For a NATIVE provider it is a host **cdylib**
//!     (fidius `runtime = "rust"`, CLOACINA-T-0903). The component exposes EVERY
//!     member constructor behind one fidius interface per kind. At load, the
//!     name in the `configure` payload selects the member.
//!   * `provider.json`, the [`ProviderManifest`] (`List[Constructor]`). The
//!     loader reads it to select a member by `constructor = "<name>"`. This
//!     module writes it from the output of the macro-generated
//!     `__provider_manifest()`; the macro cannot do this step.
//!
//! The module packs the package (tar + bzip2) into a `<name>-<version>.cloacina`
//! archive. It can **sign** the package with Ed25519: a `package.sig` over the
//! package digest, in the signing scheme of fidius. So
//! `fidius_host::verify_package` and `fidius_core::package::package_digest`
//! verify it with no change.
//!
//! ## Providers carry N constructors (an Airflow "provider" is a package of operators)
//!
//! One provider crate compiles to ONE component that exposes N members. The
//! `provider.json` is the `List[Constructor]` index of the members. In a
//! homogeneous suite, every member has the same kind; this is the usual case.
//! Such a suite exports one fidius interface. So the `interface` and
//! `interface_version` of the `package.toml` header come from the members,
//! which share one. A mixed-kind suite (more than one interface in one
//! component) is future work.
//!
//! ## Gating
//!
//! The `constructor-packaging` feature turns this module on; it is off by
//! default. The feature adds only the serde-only `cloacina-constructor-contract`
//! crate. It does NOT turn on `fidius-host/wasm`. So a build of the *packaging*
//! tool does not add wasmtime; only the *loader* (`constructors-wasm`) adds it.
//! The loader turns a packed provider back into a primitive that can run
//! (`registry::loader::constructor_loader::load_task_constructor_from_package`).
//!
//! [`super::package_workflow`]: <crate::packaging::package_workflow>
//! [`ProviderManifest`]: <cloacina_constructor_contract::ProviderManifest>

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::build_child::{ChildPolicy, ChildStep, build_child_command, run_build_child};
use super::target_folder::{LOCK_RETRY, TargetFolderLock};

use ed25519_dalek::{Signer, SigningKey};

use cloacina_constructor_contract::{PrimitiveKind, ProviderManifest};
// Re-exported so consumers of the packaging API (e.g. cloacinactl) can name the
// runtime discriminator without taking a direct dep on the contract crate
// (CLOACINA-T-0903; see [[feedback_macro_generated_deps_invisible]]).
pub use cloacina_constructor_contract::ProviderRuntime;

/// The file name of the provider index in a provider package (the file that
/// the loader reads). It has the same value as
/// `constructor_loader::PROVIDER_MANIFEST_FILE`.
pub(crate) const PROVIDER_MANIFEST_FILE: &str = "provider.json";

/// The archive extension of cloacina packages. The fidius default is `fid`.
pub(crate) const PROVIDER_EXTENSION: &str = "cloacina";

/// Inputs to [`package_constructor_provider`].
#[derive(Debug, Clone)]
pub struct ProviderPackageOptions {
    /// The `#[constructor]` provider crate directory to package.
    pub crate_dir: PathBuf,
    /// Output archive path. `None` gives `<name>-<version>.cloacina` in the
    /// current directory.
    pub output: Option<PathBuf>,
    /// Ed25519 secret-key file (32 raw bytes) that signs the package. `None`
    /// gives an unsigned provider.
    pub sign_key: Option<PathBuf>,
    /// Host binary in the crate that writes the provider manifest JSON to
    /// stdout (it calls `__provider_manifest()`). The default is
    /// `emit_manifest`.
    pub manifest_bin: String,
    /// Build in the release profile (default `true`).
    pub release: bool,
    /// Runtime of the build and of the package (CLOACINA-T-0903). `Wasm` (the
    /// default) builds a WASM component for the target of
    /// `wasm_target_for_crate`. `Native` builds a host cdylib, which the
    /// loader loads in the process (the native path of CLOACINA-T-0902).
    pub runtime: ProviderRuntime,
}

impl ProviderPackageOptions {
    /// Options for `crate_dir` with the usual defaults: the `emit_manifest`
    /// binary, a release build, no signature, output in the current directory,
    /// the WASM runtime.
    pub fn new(crate_dir: impl Into<PathBuf>) -> Self {
        Self {
            crate_dir: crate_dir.into(),
            output: None,
            sign_key: None,
            manifest_bin: "emit_manifest".to_string(),
            release: true,
            runtime: ProviderRuntime::Wasm,
        }
    }

    /// As [`new`](Self::new), but for a NATIVE host cdylib (CLOACINA-T-0903).
    pub fn new_native(crate_dir: impl Into<PathBuf>) -> Self {
        Self {
            runtime: ProviderRuntime::Native,
            ..Self::new(crate_dir)
        }
    }
}

/// The WASM target of a provider build (CLOACINA-T-1305).
///
/// A provider crate picks it in its own `Cargo.toml`:
///
/// ```toml
/// [package.metadata.cloacina]
/// wasm-target = "wasm32-wasip3"
/// ```
///
/// No key gives `wasm32-wasip2`. A `wasm32-wasip3` build is a WASI 0.3
/// component. Its task and trigger members are async exports, so a member can
/// wait without a host thread (for a timer or a wasi:http call). A
/// `wasm32-wasip2` build keeps sync exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmTarget {
    /// `wasm32-wasip2`: a WASI 0.2 component (the default).
    Wasip2,
    /// `wasm32-wasip3`: a WASI 0.3 component with async exports.
    Wasip3,
}

impl WasmTarget {
    /// The Rust target triple.
    pub fn triple(self) -> &'static str {
        match self {
            WasmTarget::Wasip2 => "wasm32-wasip2",
            WasmTarget::Wasip3 => "wasm32-wasip3",
        }
    }
}

/// The key in `[package.metadata.cloacina]` that picks the WASM target.
pub(crate) const WASM_TARGET_KEY: &str = "wasm-target";

/// The [`WasmTarget`] a provider crate asks for in its `Cargo.toml`
/// (`[package.metadata.cloacina] wasm-target`). No key gives
/// [`WasmTarget::Wasip2`]. A value other than `wasm32-wasip2` or
/// `wasm32-wasip3` gives an error, so a typo does not build the wrong target.
pub(crate) fn wasm_target_for_crate(crate_dir: &Path) -> Result<WasmTarget, ProviderPackageError> {
    let path = crate_dir.join("Cargo.toml");
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| ProviderPackageError::Io(format!("read {}: {e}", path.display())))?;
    let table = raw
        .parse::<toml::Table>()
        .map_err(|e| ProviderPackageError::Io(format!("parse {}: {e}", path.display())))?;
    let value = table
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.get("cloacina"))
        .and_then(|c| c.get(WASM_TARGET_KEY));
    match value {
        None => Ok(WasmTarget::Wasip2),
        Some(v) => match v.as_str() {
            Some("wasm32-wasip2") => Ok(WasmTarget::Wasip2),
            Some("wasm32-wasip3") => Ok(WasmTarget::Wasip3),
            _ => Err(ProviderPackageError::Io(format!(
                "{}: [package.metadata.cloacina] {WASM_TARGET_KEY} = {v} is not \
                 \"wasm32-wasip2\" or \"wasm32-wasip3\"",
                path.display()
            ))),
        },
    }
}

/// What [`package_constructor_provider`] produced.
#[derive(Debug, Clone)]
pub struct ProviderPackageResult {
    /// Path to the packed `.cloacina` provider archive.
    pub archive: PathBuf,
    /// True when the archive holds a `package.sig` (a signed package).
    pub signed: bool,
    /// The provider name (fidius package name).
    pub provider_name: String,
    /// The provider version (from its `provider.json`).
    pub provider_version: String,
    /// Names of the member constructors the provider carries.
    pub constructors: Vec<String>,
    /// The WASM target of the build; `None` for a native provider.
    pub wasm_target: Option<WasmTarget>,
}

/// Errors of the assembly or the packing of a constructor provider package.
#[derive(Debug, thiserror::Error)]
pub enum ProviderPackageError {
    /// The crate directory or a build artifact is missing, or the code cannot
    /// read it.
    #[error("{0}")]
    Io(String),
    /// `cargo build` or `cargo run` failed.
    #[error("build step failed: {0}")]
    Build(String),
    /// The manifest JSON of the crate does not parse as a `ProviderManifest`,
    /// or the provider declares no members.
    #[error("provider manifest parse failed: {0}")]
    Manifest(String),
    /// The Ed25519 secret key is missing or is not exactly 32 bytes.
    #[error("signing key error: {0}")]
    SigningKey(String),
    /// The fidius pack step failed.
    #[error("pack failed: {0}")]
    Pack(String),
    /// The manifest of the provider names a dependency by a path that has no
    /// crate (CLOACINA-T-1394).
    #[error("{0}")]
    PathDependency(String),
}

/// Build and assemble a `#[constructor]` provider crate, sign it if asked, and
/// pack it into a provider package for distribution.
///
/// The steps follow `package_workflow`, but for the component of a constructor
/// suite:
/// 1. Build the component for `opts.runtime`. WASM: `cargo build --lib --target
///    wasm32-wasip2` or `wasm32-wasip3` (`wasm_target_for_crate`) gives a
///    `.wasm` component. NATIVE: `cargo build --lib --features native` gives a
///    host cdylib (CLOACINA-T-0903).
/// 2. Run `cargo run --bin <manifest_bin>` to get the manifest JSON of the
///    provider, and parse it into a [`ProviderManifest`]. This step writes
///    `provider.json`, which the macro cannot do itself.
/// 3. Put `package.toml`, the component and `provider.json` into a temp
///    directory. The `component` of `provider.json` names the built artifact,
///    and its `runtime` is `opts.runtime`. The fidius `package.toml` `runtime`
///    is `"wasm"` for WASM and `"rust"` for NATIVE. The cdylib runtime of
///    fidius has no `"native"` value; the `native` value of cloacina is in
///    `provider.json`.
/// 4. If `sign_key` has a value, write a `package.sig` (Ed25519 over the
///    package digest) in the signing scheme of fidius.
/// 5. Call [`fidius_core::package::pack_package`] to make the `.cloacina` archive.
///
/// The cargo children get the environment of the caller and no limit. This is
/// the entry point for the own machine of an author. A service that builds the
/// crate of another party uses [`package_constructor_provider_with`].
///
/// # Errors
/// Returns `Io` when the crate or a build artifact is missing, or the code cannot read it.
/// Returns `Build` when `cargo build` or `cargo run` fails, and `Manifest` when the manifest
/// does not parse.
/// Returns `PathDependency` when a path dependency has no crate.
/// Returns `SigningKey` when the signing key is not valid, and `Pack` when the fidius pack
/// fails.
pub fn package_constructor_provider(
    opts: &ProviderPackageOptions,
) -> Result<ProviderPackageResult, ProviderPackageError> {
    package_constructor_provider_with(opts, &ChildPolicy::inherit())
}

/// [`package_constructor_provider`], with `policy` as the limits of the cargo
/// children (CLOACINA-T-1054). The compiler service gives a confined policy.
/// So the build scripts and the manifest binary of the provider crate get an
/// empty environment, a time limit and resource limits.
///
/// # Errors
/// Returns `Io` when the crate or a build artifact is missing, or the code cannot read it.
/// Returns `Build` when `cargo build` or `cargo run` fails, and `Manifest` when the manifest
/// does not parse.
/// Returns `PathDependency` when a path dependency has no crate.
/// Returns `SigningKey` when the signing key is not valid, and `Pack` when the fidius pack
/// fails.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn package_constructor_provider_with(
    opts: &ProviderPackageOptions,
    policy: &ChildPolicy,
) -> Result<ProviderPackageResult, ProviderPackageError> {
    let crate_dir = &opts.crate_dir;
    if !crate_dir.join("Cargo.toml").exists() {
        return Err(ProviderPackageError::Io(format!(
            "no Cargo.toml in constructor provider crate dir {}",
            crate_dir.display()
        )));
    }

    // DEV hatch (CLOACINA-T-0887): build a copy of the crate against the local
    // cloacina crates. The copy keeps the provider's own tree as it is; the
    // build output stays in the provider's target folder, so a second build
    // is short.
    let dev_copy;
    let dev_policy;
    let (crate_dir, policy) = match policy.dev_workspace_path() {
        Some(workspace) => {
            dev_copy = tempfile::TempDir::new()
                .map_err(|e| ProviderPackageError::Io(format!("create dev copy dir: {e}")))?;
            copy_crate(crate_dir, dev_copy.path())
                .map_err(|e| ProviderPackageError::Io(format!("copy the provider crate: {e}")))?;
            // A relative `path` dependency means a folder beside the
            // provider, not beside the copy (CLOACINA-T-1394).
            if let Some(manifest) = absolute_path_dependencies(crate_dir)? {
                std::fs::write(dev_copy.path().join("Cargo.toml"), manifest).map_err(|e| {
                    ProviderPackageError::Io(format!("write the manifest of the copy: {e}"))
                })?;
            }
            // The lock names the crates of crates.io.
            let _ = std::fs::remove_file(dev_copy.path().join("Cargo.lock"));
            super::build_child::use_checkout_versions(dev_copy.path(), workspace);
            super::build_child::inject_dev_patch(dev_copy.path(), workspace);
            dev_policy = match policy.env_value("CARGO_TARGET_DIR") {
                Some(dir) if !dir.is_empty() => policy.clone(),
                _ => policy
                    .clone()
                    .env("CARGO_TARGET_DIR", crate_dir.join("target")),
            };
            (dev_copy.path(), &dev_policy)
        }
        None => {
            check_path_dependencies(crate_dir)?;
            (crate_dir.as_path(), policy)
        }
    };

    // CLOACINA-T-1759: builds of other providers can use the same folder. This
    // build holds the lock until it has staged its component and its manifest.
    let target_dir = target_dir_of(crate_dir, policy);
    let target_lock = lock_target_folder(&target_dir, policy.timeout())?;

    // 1. Build the component: a wasm32-wasip2 or wasm32-wasip3 component (WASM,
    //    by the crate's `wasm-target` key, CLOACINA-T-1305) or a host cdylib
    //    (NATIVE, CLOACINA-T-0903). Both yield the file staged into the package +
    //    named in the manifest's `component`.
    let wasm_target = match opts.runtime {
        ProviderRuntime::Wasm => Some(wasm_target_for_crate(crate_dir)?),
        ProviderRuntime::Native => None,
    };
    if policy.is_confined() {
        forget_last_build(crate_dir, wasm_target, opts.release, policy)?;
    }
    let component = match wasm_target {
        Some(target) => build_wasm_component(crate_dir, target, opts.release, policy)?,
        None => build_native_cdylib(crate_dir, opts.release, policy)?,
    };

    // 2. Emit + parse the provider manifest.
    let manifest_json = emit_manifest_json(
        crate_dir,
        &opts.manifest_bin,
        opts.runtime,
        opts.release,
        policy,
    )?;
    let mut provider = ProviderManifest::from_json(&manifest_json)
        .map_err(|e| ProviderPackageError::Manifest(e.to_string()))?;

    let head = provider
        .constructors
        .first()
        .ok_or_else(|| {
            ProviderPackageError::Manifest(format!(
                "provider '{}' declares no constructors",
                provider.name
            ))
        })?
        .clone();

    // 3. Stage the provider package directory.
    let staging = tempfile::TempDir::new()
        .map_err(|e| ProviderPackageError::Io(format!("create staging dir: {e}")))?;
    let pkg_dir = staging.path();

    // Component filename: keep the built artifact's own name so it is stable +
    // recognizable inside the archive, and make the manifest authoritative about it.
    let component_file = component
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "provider.wasm".to_string());

    std::fs::copy(&component, pkg_dir.join(&component_file))
        .map_err(|e| ProviderPackageError::Io(format!("copy provider component: {e}")))?;
    drop(target_lock);

    provider.component = component_file.clone();
    // Stamp the cloacina-side runtime discriminator the loader dispatches on
    // (the macro emits Wasm by default; native packaging flips it here).
    provider.runtime = opts.runtime;

    // The provider index the loader reads (`List[Constructor]`).
    let provider_name = provider.name.clone();
    let constructor_names: Vec<String> = provider
        .constructors
        .iter()
        .map(|c| c.name.clone())
        .collect();
    let provider_json = provider
        .to_json()
        .map_err(|e| ProviderPackageError::Manifest(format!("serialize provider.json: {e}")))?;
    std::fs::write(pkg_dir.join(PROVIDER_MANIFEST_FILE), provider_json)
        .map_err(|e| ProviderPackageError::Io(format!("write provider.json: {e}")))?;

    // The fidius wasm package header. `interface` / `interface_version` come from the
    // members (a homogeneous suite shares one) so the loader's descriptor + version
    // gate line up.
    let package_toml = render_package_toml(
        &provider_name,
        &provider.version,
        &head.interface,
        head.interface_version,
        head.primitive_kind,
        &component_file,
        opts.runtime,
    );
    std::fs::write(pkg_dir.join("package.toml"), package_toml)
        .map_err(|e| ProviderPackageError::Io(format!("write package.toml: {e}")))?;

    // 4. Optional signing — must happen before packing (the .sig is archived).
    let signed = if let Some(key_path) = &opts.sign_key {
        sign_package_dir(pkg_dir, key_path)?;
        true
    } else {
        false
    };

    // 5. Pack via fidius (same path as workflow packaging).
    let result = fidius_core::package::pack_package(pkg_dir, opts.output.as_deref())
        .map_err(|e| ProviderPackageError::Pack(e.to_string()))?;

    Ok(ProviderPackageResult {
        archive: result.path,
        signed,
        provider_name,
        provider_version: provider.version.clone(),
        constructors: constructor_names,
        wasm_target,
    })
}

/// Write the fidius `package.toml` header for a constructor provider.
///
/// NOTE: there are TWO manifests (CLOACINA-T-0903). The `runtime` of the fidius
/// `package.toml` is `rust`, `python` or `wasm`. It has NO `"native"` value,
/// and `runtime_strict()` of `fidius_core` REJECTS unknown values. A native
/// cdylib has the default fidius `runtime = "rust"` (cdylib + `PluginRegistry`),
/// which takes no `[wasm]` section.
///
/// The OWN runtime value of cloacina (`wasm` or `native`) is in
/// `provider.json` (`ProviderManifest.runtime`). The loader selects the load
/// path by that value. For a native provider, the loader opens the cdylib with
/// `dlopen` and does not read the runtime of this file.
#[allow(clippy::too_many_arguments)]
fn render_package_toml(
    name: &str,
    version: &str,
    interface: &str,
    interface_version: u32,
    primitive: PrimitiveKind,
    component_file: &str,
    runtime: ProviderRuntime,
) -> String {
    let header = format!(
        "# Generated by cloacina constructor packaging (CLOACI-T-0827).\n\
         [package]\n\
         name = \"{name}\"\n\
         version = \"{version}\"\n\
         interface = \"{interface}\"\n\
         interface_version = {iface_version}\n\
         extension = \"{ext}\"\n\
         runtime = \"{fidius_runtime}\"\n\n\
         [metadata]\n\
         category = \"constructor\"\n\
         primitive_kind = \"{primitive}\"\n",
        name = name,
        version = version,
        interface = interface,
        iface_version = interface_version,
        ext = PROVIDER_EXTENSION,
        fidius_runtime = fidius_runtime_str(runtime),
        primitive = primitive_kind_str(primitive),
    );
    match runtime {
        // WASM: fidius requires the `[wasm]` section with the component filename.
        ProviderRuntime::Wasm => {
            format!("{header}\n[wasm]\ncomponent = \"{component_file}\"\n")
        }
        // NATIVE (fidius `runtime = "rust"`): no `[wasm]`/`[python]` section is
        // permitted; the cdylib filename lives in provider.json's `component`.
        ProviderRuntime::Native => header,
    }
}

/// The fidius `package.toml` `runtime` string for a cloacina provider runtime.
/// `Wasm` gives `"wasm"`. `Native` gives `"rust"`: the cdylib runtime of
/// fidius, which has no `"native"` value.
fn fidius_runtime_str(runtime: ProviderRuntime) -> &'static str {
    match runtime {
        ProviderRuntime::Wasm => "wasm",
        ProviderRuntime::Native => "rust",
    }
}

fn primitive_kind_str(kind: PrimitiveKind) -> &'static str {
    match kind {
        PrimitiveKind::Task => "task",
        PrimitiveKind::Trigger => "trigger",
        PrimitiveKind::Accumulator => "accumulator",
        PrimitiveKind::Reactor => "reactor",
    }
}

/// Copy the files of a crate to `to`, without its `target` folder and its git
/// data.
fn copy_crate(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let dest = to.join(&name);
        if entry.file_type()?.is_dir() {
            copy_crate(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

/// The tables of a manifest that hold dependencies.
const DEPENDENCY_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// Fail when the provider crate at `crate_dir` names a dependency by a path
/// that has no crate (CLOACINA-T-1394). Cargo reports only the missing file.
/// This error names the provider, the dependency and the fix.
pub(crate) fn check_path_dependencies(crate_dir: &Path) -> Result<(), ProviderPackageError> {
    absolute_path_dependencies(crate_dir).map(|_| ())
}

/// The manifest of the provider crate at `crate_dir`, with an absolute path
/// for each relative `path` dependency. So a copy of the crate in another
/// folder builds against the same crates. `None` when the manifest has no
/// relative path dependency, or when the function cannot read it (cargo then
/// reports it). An error when a path dependency, relative or not, has no crate.
fn absolute_path_dependencies(crate_dir: &Path) -> Result<Option<String>, ProviderPackageError> {
    let Ok(raw) = std::fs::read_to_string(crate_dir.join("Cargo.toml")) else {
        return Ok(None);
    };
    let Ok(mut doc) = raw.parse::<toml::Table>() else {
        return Ok(None);
    };
    let provider = doc
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| crate_dir.display().to_string());
    let base = std::path::absolute(crate_dir)
        .map_err(|e| ProviderPackageError::Io(format!("{}: {e}", crate_dir.display())))?;

    let mut changed = false;
    absolute_paths_of(&mut doc, &base, &provider, &mut changed)?;
    if let Some(toml::Value::Table(targets)) = doc.get_mut("target") {
        for (_, target) in targets.iter_mut() {
            if let Some(target) = target.as_table_mut() {
                absolute_paths_of(target, &base, &provider, &mut changed)?;
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    toml::to_string(&doc)
        .map(Some)
        .map_err(|e| ProviderPackageError::Io(format!("write the manifest of {provider}: {e}")))
}

/// [`absolute_path_dependencies`] for the dependency tables of one table: the
/// manifest itself, or one `[target.<cfg>]` table.
fn absolute_paths_of(
    table: &mut toml::Table,
    base: &Path,
    provider: &str,
    changed: &mut bool,
) -> Result<(), ProviderPackageError> {
    for key in DEPENDENCY_TABLES {
        let Some(toml::Value::Table(deps)) = table.get_mut(key) else {
            continue;
        };
        for (name, spec) in deps.iter_mut() {
            let Some(toml::Value::String(path)) =
                spec.as_table_mut().and_then(|spec| spec.get_mut("path"))
            else {
                continue;
            };
            let resolved = lexical_join(base, Path::new(path.as_str()));
            if !resolved.join("Cargo.toml").exists() {
                return Err(ProviderPackageError::PathDependency(format!(
                    "provider `{provider}` names `{name}` by path (`{path}`), and there is \
                     no crate at {}. A bundled provider must name the core crates by \
                     version (a compiler with --dev-workspace builds them from its \
                     checkout), or the path must exist where the provider is built.",
                    resolved.display()
                )));
            }
            if Path::new(path.as_str()).is_relative() {
                *path = resolved.to_string_lossy().into_owned();
                *changed = true;
            }
        }
    }
    Ok(())
}

/// `base` joined with `path`. The function removes `.` and `..` by name, with
/// no file system call. The result is the folder that cargo means by a `path`
/// of a manifest in `base`.
fn lexical_join(base: &Path, path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in base.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The folder where cargo writes the build of `crate_dir`: the
/// `CARGO_TARGET_DIR` of the child, or else `<crate>/target`. A relative path
/// is relative to `crate_dir`, the folder where the build runs.
fn target_dir_of(crate_dir: &Path, policy: &ChildPolicy) -> PathBuf {
    match policy.env_value("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => crate_dir.join(dir),
        _ => crate_dir.join("target"),
    }
}

/// Wait for the lock of the target folder (CLOACINA-T-1759), up to `limit`.
fn lock_target_folder(
    target_dir: &Path,
    limit: Option<Duration>,
) -> Result<TargetFolderLock, ProviderPackageError> {
    let started = Instant::now();
    loop {
        match TargetFolderLock::try_take(target_dir) {
            Ok(Some(lock)) => return Ok(lock),
            Ok(None) if limit.is_some_and(|limit| started.elapsed() >= limit) => {
                return Err(ProviderPackageError::Build(format!(
                    "another build used the target folder {} for {:?}",
                    target_dir.display(),
                    started.elapsed()
                )));
            }
            Ok(None) => std::thread::sleep(LOCK_RETRY),
            Err(e) => {
                return Err(ProviderPackageError::Io(format!(
                    "lock the target folder {}: {e}",
                    target_dir.display()
                )));
            }
        }
    }
}

/// Remove the last build of the provider crate from the target folder with
/// `cargo clean --package`, so that cargo compiles the crate again
/// (CLOACINA-T-1759). The builds of its dependencies stay.
///
/// Cargo knows the crate by its name and its version. A crate from git or from
/// a folder can have other source with the same version. When its files are
/// older than the last build, cargo gives the component of the other source.
fn forget_last_build(
    crate_dir: &Path,
    wasm_target: Option<WasmTarget>,
    release: bool,
    policy: &ChildPolicy,
) -> Result<(), ProviderPackageError> {
    let name = package_name(crate_dir).ok_or_else(|| {
        ProviderPackageError::Io(format!(
            "no package name in the Cargo.toml of {}",
            crate_dir.display()
        ))
    })?;
    // The manifest binary builds for the host, so its last build goes too.
    let mut targets = vec![None];
    targets.extend(wasm_target.map(Some));
    for target in targets {
        let mut cmd = build_child_command("cargo", policy, ChildStep::Resolve);
        cmd.args(["clean", "--package", &name])
            .current_dir(crate_dir);
        if let Some(target) = target {
            cmd.args(["--target", target.triple()]);
        }
        if release {
            cmd.arg("--release");
        }
        let out = run_build_child(cmd, policy, true)
            .map_err(|e| ProviderPackageError::Build(format!("cargo clean: {e}")))?;
        if !out.status.success() {
            return Err(ProviderPackageError::Build(format!(
                "cargo clean --package {name} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    Ok(())
}

/// Run `cargo build --lib --target <target> [--release]` in `crate_dir`, then
/// find the `.wasm` component of the build.
///
/// The function reads `CARGO_TARGET_DIR`. As in cargo, a relative path is
/// relative to `crate_dir`. Some environments, such as the compiler service,
/// set a SHARED target directory. There the artifact is NOT under
/// `<crate>/target`. The first provider build in a container found this
/// (CLOACINA-T-0836).
fn build_wasm_component(
    crate_dir: &Path,
    target: WasmTarget,
    release: bool,
    policy: &ChildPolicy,
) -> Result<PathBuf, ProviderPackageError> {
    let triple = target.triple();
    let mut cmd = build_child_command("cargo", policy, ChildStep::Build);
    cmd.arg("build")
        .arg("--lib")
        .arg("--target")
        .arg(triple)
        .current_dir(crate_dir);
    let profile = if release {
        cmd.arg("--release");
        "release"
    } else {
        "debug"
    };

    let status = run_build_child(cmd, policy, false)
        .map_err(|e| ProviderPackageError::Build(format!("cargo build: {e}")))?
        .status;
    if !status.success() {
        return Err(ProviderPackageError::Build(format!(
            "cargo build --target {triple} failed with status {status}"
        )));
    }

    let out_dir = target_dir_of(crate_dir, policy).join(triple).join(profile);

    // Prefer the artifact named after the crate; fall back to the sole `.wasm`.
    let preferred = crate_name(crate_dir).map(|n| out_dir.join(format!("{n}.wasm")));
    if let Some(p) = &preferred
        && p.exists()
    {
        return Ok(p.clone());
    }

    let mut wasms: Vec<PathBuf> = std::fs::read_dir(&out_dir)
        .map_err(|e| ProviderPackageError::Io(format!("read {}: {e}", out_dir.display())))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("wasm"))
        .collect();
    wasms.sort();
    match wasms.len() {
        0 => Err(ProviderPackageError::Build(format!(
            "build succeeded but no .wasm component found in {}",
            out_dir.display()
        ))),
        1 => Ok(wasms.pop().unwrap()),
        _ => Err(ProviderPackageError::Build(format!(
            "multiple .wasm components in {} ({:?}); name the lib to match the crate",
            out_dir.display(),
            wasms
        ))),
    }
}

/// Run `cargo build --lib --features native [--release]` in `crate_dir`
/// (CLOACINA-T-0903), then find the host cdylib of the build.
///
/// This is the native form of [`build_wasm_component`]. It gives NO `--target`,
/// so cargo builds for the host triple. `--features native` makes the crate
/// emit its native provider shell. The `native` feature gates the glue code
/// that uses `fidius_core` (see the `Cargo.toml` of the fixture).
///
/// Host artifacts are in `<target>/<profile>/`, with no target-triple directory.
/// The platform library is `lib<crate>.{dylib|so}` or `<crate>.dll`. The
/// function reads `CARGO_TARGET_DIR` as the WASM path does.
fn build_native_cdylib(
    crate_dir: &Path,
    release: bool,
    policy: &ChildPolicy,
) -> Result<PathBuf, ProviderPackageError> {
    let mut cmd = build_child_command("cargo", policy, ChildStep::Build);
    cmd.arg("build")
        .arg("--lib")
        .args(["--features", "native"])
        .current_dir(crate_dir);
    let profile = if release {
        cmd.arg("--release");
        "release"
    } else {
        "debug"
    };

    let status = run_build_child(cmd, policy, false)
        .map_err(|e| ProviderPackageError::Build(format!("cargo build (native): {e}")))?
        .status;
    if !status.success() {
        return Err(ProviderPackageError::Build(format!(
            "cargo build --lib --features native failed with status {status}"
        )));
    }

    let out_dir = target_dir_of(crate_dir, policy).join(profile);

    // Prefer the artifact named after the crate for each platform's convention.
    if let Some(stem) = crate_name(crate_dir) {
        for candidate in [
            format!("lib{stem}.dylib"), // macOS
            format!("lib{stem}.so"),    // Linux
            format!("{stem}.dll"),      // Windows
        ] {
            let p = out_dir.join(&candidate);
            if p.exists() {
                return Ok(p);
            }
        }
    }

    // Fall back to the sole dynamic-library artifact in the profile dir.
    let mut libs: Vec<PathBuf> = std::fs::read_dir(&out_dir)
        .map_err(|e| ProviderPackageError::Io(format!("read {}: {e}", out_dir.display())))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            matches!(
                p.extension().and_then(|x| x.to_str()),
                Some("dylib") | Some("so") | Some("dll")
            )
        })
        .collect();
    libs.sort();
    match libs.len() {
        0 => Err(ProviderPackageError::Build(format!(
            "build succeeded but no cdylib found in {}",
            out_dir.display()
        ))),
        1 => Ok(libs.pop().unwrap()),
        _ => Err(ProviderPackageError::Build(format!(
            "multiple cdylibs in {} ({:?}); name the lib to match the crate",
            out_dir.display(),
            libs
        ))),
    }
}

/// The crate name (`[package].name`, with `-` as `_`) that names the artifact.
/// `None` when the function cannot read it.
fn crate_name(crate_dir: &Path) -> Option<String> {
    Some(package_name(crate_dir)?.replace('-', "_"))
}

/// `[package].name` of the crate. `None` when the function cannot read it.
fn package_name(crate_dir: &Path) -> Option<String> {
    let toml = std::fs::read_to_string(crate_dir.join("Cargo.toml")).ok()?;
    let value = toml::Value::Table(toml.parse::<toml::Table>().ok()?);
    Some(value.get("package")?.get("name")?.as_str()?.to_string())
}

/// The cargo arguments that run the host binary of the crate that writes the
/// manifest.
///
/// For a native provider, the `native` cargo feature gates the native glue of
/// the crate. So the binary runs with `--features native`. The manifest does
/// not change: no feature gates `__provider_manifest()`. But the build unit
/// stays the same as that of the packaged cdylib, and cargo does not build it
/// again.
///
/// The profile is the profile of the component (CLOACINA-T-1394). Without
/// `--release`, a release package built the crate and each dependency again in
/// the dev profile, only to write the manifest. For a native provider, that is
/// a second build of its native library, with debug information that the
/// release build does not have.
fn manifest_run_args(manifest_bin: &str, runtime: ProviderRuntime, release: bool) -> Vec<String> {
    let mut args: Vec<String> = ["run", "--quiet", "--bin", manifest_bin]
        .map(String::from)
        .to_vec();
    if runtime == ProviderRuntime::Native {
        args.extend(["--features", "native"].map(String::from));
    }
    if release {
        args.push("--release".to_string());
    }
    args
}

/// Run the host binary of the crate that writes the manifest, and capture the
/// JSON on its stdout.
fn emit_manifest_json(
    crate_dir: &Path,
    manifest_bin: &str,
    runtime: ProviderRuntime,
    release: bool,
    policy: &ChildPolicy,
) -> Result<String, ProviderPackageError> {
    let mut cmd = build_child_command("cargo", policy, ChildStep::Build);
    cmd.args(manifest_run_args(manifest_bin, runtime, release));
    cmd.current_dir(crate_dir);
    let out = run_build_child(cmd, policy, true)
        .map_err(|e| ProviderPackageError::Build(format!("cargo run --bin {manifest_bin}: {e}")))?;
    if !out.status.success() {
        return Err(ProviderPackageError::Build(format!(
            "`cargo run --bin {manifest_bin}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    String::from_utf8(out.stdout)
        .map_err(|e| ProviderPackageError::Manifest(format!("manifest stdout not UTF-8: {e}")))
}

/// Sign a staged package directory in place, in the scheme of fidius. The
/// function writes an Ed25519 signature over
/// [`fidius_core::package::package_digest`] to `package.sig`. The bytes are the
/// same as those that `fidius_host::verify_package` reads. So cloacina uses
/// the signing and the verification of fidius, not a scheme of its own.
fn sign_package_dir(pkg_dir: &Path, key_path: &Path) -> Result<(), ProviderPackageError> {
    let key_bytes: [u8; 32] = std::fs::read(key_path)
        .map_err(|e| ProviderPackageError::SigningKey(format!("read {}: {e}", key_path.display())))?
        .try_into()
        .map_err(|_| {
            ProviderPackageError::SigningKey("secret key must be exactly 32 bytes".to_string())
        })?;
    let signing_key = SigningKey::from_bytes(&key_bytes);

    let digest = fidius_core::package::package_digest(pkg_dir)
        .map_err(|e| ProviderPackageError::Pack(format!("compute package digest: {e}")))?;
    let signature = signing_key.sign(&digest);

    std::fs::write(pkg_dir.join("package.sig"), signature.to_bytes())
        .map_err(|e| ProviderPackageError::Io(format!("write package.sig: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_constructor_contract::ConstructorManifest;

    fn member(name: &str) -> ConstructorManifest {
        ConstructorManifest {
            name: name.into(),
            version: "0.1.0".into(),
            primitive_kind: PrimitiveKind::Task,
            interface: "task-constructor".into(),
            interface_version: 1,
            params: vec![],
            config_fields: vec![],
            dependencies: vec![],
            description: None,
            author: None,
        }
    }

    /// A native provider crate `t1759-provider` 0.1.0 with no dependencies, in
    /// a folder of its own. Its library and its manifest hold `mark`.
    fn marked_provider(root: &Path, mark: &str) -> PathBuf {
        let dir = root.join(mark).join("t1759-provider");
        std::fs::create_dir_all(dir.join("src/bin")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\n\n[package]\nname = \"t1759-provider\"\nversion = \"0.1.0\"\n\
             edition = \"2024\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n[features]\nnative = []\n",
        )
        .unwrap();
        let text = format!("t1759 provider {mark}");
        std::fs::write(
            dir.join("src/lib.rs"),
            format!(
                "#[unsafe(no_mangle)]\npub static T1759_MARK: [u8; {}] = *b\"{text}\";\n",
                text.len()
            ),
        )
        .unwrap();
        let mut head = member("probe");
        head.description = Some(text);
        let manifest = ProviderManifest {
            name: "t1759-provider".into(),
            version: "0.1.0".into(),
            runtime: ProviderRuntime::Native,
            component: String::new(),
            constructors: vec![head],
        };
        std::fs::write(
            dir.join("src/bin/emit_manifest.rs"),
            format!(
                "fn main() {{ println!(\"{{}}\", {:?}); }}\n",
                manifest.to_json().unwrap()
            ),
        )
        .unwrap();
        dir
    }

    /// Pack the provider as the compiler does, into the shared `target_dir`.
    /// Gives the library and the manifest of the package.
    fn pack_marked(crate_dir: &Path, target_dir: &Path) -> (Vec<u8>, String) {
        let out = tempfile::tempdir().unwrap();
        let archive = out.path().join("p.cloacina");
        let limits = crate::packaging::build_child::ChildRlimits {
            cpu_s: 600,
            mem_bytes: 8 << 30,
            files: 4096,
            procs: 4096,
        };
        let policy = ChildPolicy::confined(std::time::Duration::from_secs(300), limits)
            .env("CARGO_TARGET_DIR", target_dir);
        let opts = ProviderPackageOptions {
            crate_dir: crate_dir.to_path_buf(),
            output: Some(archive.clone()),
            sign_key: None,
            manifest_bin: "emit_manifest".into(),
            release: false,
            runtime: ProviderRuntime::Native,
        };
        package_constructor_provider_with(&opts, &policy).unwrap();
        let options = fidius_core::package::UnpackOptions {
            max_ratio: 1000,
            ..Default::default()
        };
        let dir = fidius_core::package::unpack_package_with_options(&archive, out.path(), &options)
            .unwrap();
        let manifest = std::fs::read_to_string(dir.join(PROVIDER_MANIFEST_FILE)).unwrap();
        let component = ProviderManifest::from_json(&manifest).unwrap().component;
        (std::fs::read(dir.join(component)).unwrap(), manifest)
    }

    /// CLOACINA-T-1759: two provider crates have one name, one version and
    /// different source. Their builds share a target folder, one after the
    /// other and then at the same time. Each package has the library and the
    /// manifest of its own source.
    #[test]
    fn provider_builds_that_share_a_target_folder_keep_their_own_library() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let check = |mark: &str, (library, manifest): (Vec<u8>, String)| {
            let text = format!("t1759 provider {mark}");
            assert!(
                library.windows(text.len()).any(|w| w == text.as_bytes()),
                "the package of {mark} has the library of another provider"
            );
            assert!(manifest.contains(&text), "{mark}: {manifest}");
        };
        // The files of `second` are older than the build of `first`.
        let marks = ["first", "second", "left", "right"];
        let dirs = marks.map(|m| marked_provider(tmp.path(), m));
        check("first", pack_marked(&dirs[0], &target));
        check("second", pack_marked(&dirs[1], &target));
        let (left, right) = std::thread::scope(|s| {
            let left = s.spawn(|| pack_marked(&dirs[2], &target));
            let right = s.spawn(|| pack_marked(&dirs[3], &target));
            (left.join().unwrap(), right.join().unwrap())
        });
        check("left", left);
        check("right", right);
    }

    /// A folder tree `<root>/crates/core-crate` and
    /// `<root>/providers/a-provider`. The manifest of the provider names
    /// `core-crate` by the relative path `core_path`, as the providers of this
    /// repository do.
    fn provider_with_path_dep(root: &Path, core_path: &str) -> PathBuf {
        let core = root.join("crates/core-crate");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::write(
            core.join("Cargo.toml"),
            "[package]\nname = \"core-crate\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let provider = root.join("providers/a-provider");
        std::fs::create_dir_all(&provider).unwrap();
        std::fs::write(
            provider.join("Cargo.toml"),
            format!(
                "[workspace]\n\n[package]\nname = \"a-provider\"\nversion = \"0.1.0\"\n\n\
                 [dependencies]\nserde = \"1\"\n\
                 core-crate = {{ path = \"{core_path}\", features = [\"http\"] }}\n\n\
                 [target.'cfg(unix)'.dependencies]\nother = {{ path = \"{core_path}\", package = \"core-crate\" }}\n"
            ),
        )
        .unwrap();
        provider
    }

    /// The manifest binary runs in the profile of the component. So a release
    /// package does not build the provider again in the dev profile
    /// (CLOACINA-T-1394).
    #[test]
    fn the_manifest_binary_runs_in_the_profile_of_the_component() {
        assert_eq!(
            manifest_run_args("emit_manifest", ProviderRuntime::Native, true),
            [
                "run",
                "--quiet",
                "--bin",
                "emit_manifest",
                "--features",
                "native",
                "--release"
            ]
        );
        assert_eq!(
            manifest_run_args("emit_manifest", ProviderRuntime::Wasm, true),
            ["run", "--quiet", "--bin", "emit_manifest", "--release"]
        );
        assert_eq!(
            manifest_run_args("emit", ProviderRuntime::Native, false),
            ["run", "--quiet", "--bin", "emit", "--features", "native"]
        );
    }

    /// With `--dev-workspace`, the build uses a copy in another folder. Each
    /// relative path of the manifest becomes the absolute path of the crate
    /// beside the provider. The rest of the dependency stays (CLOACINA-T-1394).
    #[test]
    fn a_relative_path_dependency_becomes_absolute_for_the_copy() {
        let root = tempfile::TempDir::new().unwrap();
        let provider = provider_with_path_dep(root.path(), "../../crates/core-crate");
        let manifest = absolute_path_dependencies(&provider)
            .unwrap()
            .expect("a manifest with a relative path changes");
        let doc: toml::Table = manifest.parse().unwrap();
        let want = root.path().join("crates/core-crate");
        let dep = &doc["dependencies"]["core-crate"];
        assert_eq!(dep["path"].as_str(), Some(want.to_str().unwrap()));
        assert_eq!(dep["features"][0].as_str(), Some("http"));
        assert_eq!(doc["dependencies"]["serde"].as_str(), Some("1"));
        let other = &doc["target"]["cfg(unix)"]["dependencies"]["other"];
        assert_eq!(other["path"].as_str(), Some(want.to_str().unwrap()));
        assert!(check_path_dependencies(&provider).is_ok());
    }

    /// A manifest with no relative path does not change.
    #[test]
    fn a_manifest_with_no_relative_path_does_not_change() {
        let root = tempfile::TempDir::new().unwrap();
        let core = root.path().join("crates/core-crate");
        let provider = provider_with_path_dep(root.path(), core.to_str().unwrap());
        assert_eq!(absolute_path_dependencies(&provider).unwrap(), None);
    }

    /// A path with no crate fails before cargo runs, with or without
    /// `--dev-workspace`. The error names the provider, the dependency, the
    /// folder and the fix (CLOACINA-T-1394).
    #[test]
    fn a_path_dependency_with_no_crate_is_named_with_the_fix() {
        let root = tempfile::TempDir::new().unwrap();
        let provider = provider_with_path_dep(root.path(), "../../../crates/core-crate");
        let opts = ProviderPackageOptions::new(provider.clone());
        let missing = root.path().parent().unwrap().join("crates/core-crate");
        for policy in [
            ChildPolicy::inherit(),
            ChildPolicy::inherit().dev_workspace(root.path()),
        ] {
            let err = package_constructor_provider_with(&opts, &policy).unwrap_err();
            assert!(
                matches!(err, ProviderPackageError::PathDependency(_)),
                "{err:?}"
            );
            let text = err.to_string();
            for part in [
                "provider `a-provider`",
                "`core-crate` by path (`../../../crates/core-crate`)",
                missing.to_str().unwrap(),
                "by version",
                "--dev-workspace",
            ] {
                assert!(text.contains(part), "no {part:?} in: {text}");
            }
        }
    }

    #[test]
    fn provider_manifest_round_trips() {
        let p = ProviderManifest {
            name: "cloacina-provider-fs".into(),
            version: "0.1.0".into(),
            component: "cloacina_provider_fs.wasm".into(),
            runtime: Default::default(),
            constructors: vec![member("read_file"), member("write_file")],
        };
        let s = p.to_json().unwrap();
        let back = ProviderManifest::from_json(&s).unwrap();
        assert_eq!(p, back);
        assert_eq!(back.constructors.len(), 2);
        assert_eq!(back.constructor("write_file").unwrap().name, "write_file");
    }

    #[test]
    fn package_toml_has_wasm_runtime_and_component() {
        let toml = render_package_toml(
            "cloacina-provider-fs",
            "0.1.0",
            "task-constructor",
            1,
            PrimitiveKind::Task,
            "cloacina_provider_fs.wasm",
            ProviderRuntime::Wasm,
        );
        assert!(toml.contains("runtime = \"wasm\""));
        assert!(toml.contains("component = \"cloacina_provider_fs.wasm\""));
        assert!(toml.contains("interface = \"task-constructor\""));
        assert!(toml.contains("name = \"cloacina-provider-fs\""));
        assert!(toml.contains("extension = \"cloacina\""));
        // Parses as valid TOML.
        let _: toml::Table = toml.parse().expect("rendered package.toml is valid TOML");
    }

    #[test]
    fn native_package_toml_uses_rust_runtime_and_no_wasm_section() {
        // CLOACINA-T-0903: fidius's package.toml runtime vocabulary is
        // rust/python/wasm — a native cdylib is fidius `runtime = "rust"`, and a
        // `[wasm]` section is REJECTED by fidius `validate_runtime()` for rust.
        // cloacina's own `native` discriminator lives in provider.json, not here.
        let toml = render_package_toml(
            "cloacina-provider-fs-native",
            "0.1.0",
            "task-constructor",
            1,
            PrimitiveKind::Task,
            "libcloacina_provider_fs_native.dylib",
            ProviderRuntime::Native,
        );
        assert!(toml.contains("runtime = \"rust\""));
        assert!(
            !toml.contains("[wasm]"),
            "native package.toml: no [wasm] section"
        );
        assert!(
            !toml.contains("runtime = \"native\""),
            "not a fidius runtime value"
        );
        assert!(toml.contains("primitive_kind = \"task\""));
        // Parses as valid TOML.
        let _: toml::Table = toml
            .parse()
            .expect("rendered native package.toml is valid TOML");
    }

    /// CLOACINA-T-1305: the crate's `wasm-target` key picks the WASM target;
    /// no key gives wasm32-wasip2, and an unknown value is an error.
    #[test]
    fn wasm_target_comes_from_the_crate_metadata() {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |extra: &str| {
            std::fs::write(
                dir.path().join("Cargo.toml"),
                format!("[package]\nname = \"p\"\nversion = \"0.1.0\"\n{extra}"),
            )
            .unwrap();
        };

        write("");
        assert_eq!(
            wasm_target_for_crate(dir.path()).unwrap(),
            WasmTarget::Wasip2
        );

        write("\n[package.metadata.cloacina]\nruntime = \"wasm\"\n");
        assert_eq!(
            wasm_target_for_crate(dir.path()).unwrap(),
            WasmTarget::Wasip2
        );

        write("\n[package.metadata.cloacina]\nwasm-target = \"wasm32-wasip3\"\n");
        assert_eq!(
            wasm_target_for_crate(dir.path()).unwrap(),
            WasmTarget::Wasip3
        );
        assert_eq!(WasmTarget::Wasip3.triple(), "wasm32-wasip3");

        write("\n[package.metadata.cloacina]\nwasm-target = \"wasm32-wasip2\"\n");
        assert_eq!(
            wasm_target_for_crate(dir.path()).unwrap(),
            WasmTarget::Wasip2
        );

        write("\n[package.metadata.cloacina]\nwasm-target = \"wasip3\"\n");
        let err = wasm_target_for_crate(dir.path()).unwrap_err().to_string();
        assert!(err.contains("wasm-target"), "{err}");
    }
}
