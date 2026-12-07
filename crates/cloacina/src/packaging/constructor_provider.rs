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

//! Constructor **provider package** assembly + packing (CLOACI-T-0827 / A-0011).
//!
//! Turns a built `#[constructor]` **provider crate** (a *suite* of constructor
//! members, CLOACI-A-0011) into a distributable, signable **fidius provider
//! package** — the same machinery cloacina already uses to pack a workflow into a
//! `.cloacina` archive ([`super::package_workflow`] →
//! [`fidius_core::package::pack_package`]), reused for constructor providers rather
//! than a parallel format.
//!
//! ## What a provider package is
//!
//! A provider package is an ordinary fidius source package — a directory with a
//! `package.toml` header that fidius understands — carrying:
//!
//!   * the provider's single **component** — a `.wasm` component built to
//!     `wasm32-wasip2`, or to `wasm32-wasip3` when the crate asks for it (see
//!     [`wasm_target_for_crate`]) (fidius `runtime = "wasm"`), OR a host **cdylib** for a
//!     NATIVE provider (fidius `runtime = "rust"`, CLOACI-T-0903) — which exposes
//!     EVERY member constructor behind one per-kind fidius interface (the member is
//!     selected at load by name-in-configure), and
//!   * `provider.json`, the [`ProviderManifest`] (`List[Constructor]`) the loader
//!     reads to select a member by `constructor = "<name>"` — written here from the
//!     macro-generated `__provider_manifest()` (the step the macro cannot do).
//!
//! It is packed (tar + bzip2) into a `<name>-<version>.cloacina` archive and may be
//! **Ed25519-signed** (a `package.sig` over the package digest) reusing fidius's
//! signing scheme verbatim, so `fidius_host::verify_package` /
//! `fidius_core::package::package_digest` verify it unchanged.
//!
//! ## Providers carry N constructors (Airflow "provider" = package of operators)
//!
//! One provider crate compiles to ONE component exposing N members; the
//! `provider.json` is the `List[Constructor]` index over them. A homogeneous suite
//! (every member the same kind — the common case) exports one fidius interface, so
//! the `package.toml` header's `interface`/`interface_version` come from the
//! members (they share one). A mixed-kind suite (multiple interfaces in one
//! component) is a documented follow-on.
//!
//! ## Gating
//!
//! Behind the default-OFF `constructor-packaging` feature, which pulls only the
//! serde-only `cloacina-constructor-contract` crate. It deliberately does NOT
//! enable `fidius-host/wasm`, so building the *packaging* tool does not drag in
//! wasmtime — only the *loader* (`constructors-wasm`) does. Resolving a packed
//! provider back to a runnable primitive lives in the loader
//! (`registry::loader::constructor_loader::load_task_constructor_from_package`).

use std::path::{Path, PathBuf};

use super::build_child::{ChildPolicy, ChildStep, build_child_command, run_build_child};

use ed25519_dalek::{Signer, SigningKey};

use cloacina_constructor_contract::{PrimitiveKind, ProviderManifest};
// Re-exported so consumers of the packaging API (e.g. cloacinactl) can name the
// runtime discriminator without taking a direct dep on the contract crate
// (CLOACI-T-0903; see [[feedback_macro_generated_deps_invisible]]).
pub use cloacina_constructor_contract::ProviderRuntime;

/// The provider-index filename inside a provider package (the file the loader
/// reads). Mirrors `constructor_loader::PROVIDER_MANIFEST_FILE`.
pub const PROVIDER_MANIFEST_FILE: &str = "provider.json";

/// The archive extension cloacina packages use (vs fidius's default `fid`).
pub const PROVIDER_EXTENSION: &str = "cloacina";

/// Inputs to [`package_constructor_provider`].
#[derive(Debug, Clone)]
pub struct ProviderPackageOptions {
    /// The `#[constructor]` provider crate directory to package.
    pub crate_dir: PathBuf,
    /// Output archive path. `None` → `<name>-<version>.cloacina` in the CWD.
    pub output: Option<PathBuf>,
    /// Ed25519 secret-key file (32 raw bytes) to sign the package with. `None`
    /// produces an unsigned provider.
    pub sign_key: Option<PathBuf>,
    /// Host binary in the crate that prints the provider manifest JSON to stdout
    /// (the `__provider_manifest()` emitter). Defaults to `emit_manifest`.
    pub manifest_bin: String,
    /// Build in release profile (default `true`).
    pub release: bool,
    /// Runtime to build + package for (CLOACI-T-0903). `Wasm` (default) builds a
    /// `wasm32-wasip2` component; `Native` builds a host cdylib (loaded in-process
    /// via the T-0902 native path).
    pub runtime: ProviderRuntime,
}

impl ProviderPackageOptions {
    /// Options for `crate_dir` with the conventional defaults
    /// (`emit_manifest` bin, release build, unsigned, CWD output, WASM runtime).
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

    /// As [`new`](Self::new) but building + packaging a NATIVE host cdylib
    /// (CLOACI-T-0903).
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
/// component: its task and trigger members are async exports, so a member can
/// wait (a timer, a wasi:http call) without a host thread. A `wasm32-wasip2`
/// build keeps sync exports.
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
pub const WASM_TARGET_KEY: &str = "wasm-target";

/// The [`WasmTarget`] a provider crate asks for in its `Cargo.toml`
/// (`[package.metadata.cloacina] wasm-target`). No key gives
/// [`WasmTarget::Wasip2`]. Any value other than `wasm32-wasip2` or
/// `wasm32-wasip3` is an error, so a typo does not build the wrong target.
pub fn wasm_target_for_crate(crate_dir: &Path) -> Result<WasmTarget, ProviderPackageError> {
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
    /// Whether the archive carries a `package.sig` (was signed).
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

/// Errors assembling/packing a constructor provider package.
#[derive(Debug, thiserror::Error)]
pub enum ProviderPackageError {
    /// The crate directory or an expected build artifact was missing/unreadable.
    #[error("{0}")]
    Io(String),
    /// `cargo build`/`cargo run` failed.
    #[error("build step failed: {0}")]
    Build(String),
    /// The emitted manifest JSON did not parse as a `ProviderManifest`, or the
    /// provider declared no members.
    #[error("provider manifest parse failed: {0}")]
    Manifest(String),
    /// The Ed25519 secret key was missing or not exactly 32 bytes.
    #[error("signing key error: {0}")]
    SigningKey(String),
    /// The underlying fidius pack step failed.
    #[error("pack failed: {0}")]
    Pack(String),
    /// The provider's manifest names a dependency by a path that has no crate
    /// (CLOACINA-T-1394).
    #[error("{0}")]
    PathDependency(String),
}

/// Build, assemble, (optionally sign,) and pack a `#[constructor]` provider crate
/// into a distributable provider package.
///
/// Steps, mirroring `package_workflow` but for a constructor suite component:
/// 1. Build the component per `opts.runtime`: WASM → `cargo build --lib --target
///    wasm32-wasip2` or `wasm32-wasip3` ([`wasm_target_for_crate`]) (a `.wasm`
///    component); NATIVE → `cargo build --lib --features
///    native` (a host cdylib, CLOACI-T-0903).
/// 2. `cargo run --bin <manifest_bin>` → the provider's manifest JSON, parsed into
///    a [`ProviderManifest`] (this is the packaging step writing `provider.json`,
///    which the macro cannot do itself).
/// 3. Stage `package.toml`, the component, and `provider.json` (its `component`
///    corrected to the actual built artifact, its `runtime` stamped to
///    `opts.runtime`) into a temp dir. The fidius `package.toml` `runtime` is
///    `"wasm"` for WASM and `"rust"` for NATIVE (fidius's cdylib runtime — it has
///    no `"native"` value; cloacina's `native` discriminator lives in
///    `provider.json`).
/// 4. If `sign_key` is set, write a `package.sig` (Ed25519 over the package
///    digest) reusing fidius's signing scheme.
/// 5. [`fidius_core::package::pack_package`] → the `.cloacina` archive.
///
/// The cargo children get the caller's environment and no limit: this is the
/// entry for an author's own machine. A service that builds another party's
/// crate uses [`package_constructor_provider_with`].
pub fn package_constructor_provider(
    opts: &ProviderPackageOptions,
) -> Result<ProviderPackageResult, ProviderPackageError> {
    package_constructor_provider_with(opts, &ChildPolicy::inherit())
}

/// [`package_constructor_provider`] with the cargo children held by `policy`
/// (CLOACINA-T-1054): the compiler service passes a confined policy, so the
/// provider crate's build scripts and its manifest binary get a cleared
/// environment, a time limit and resource limits.
pub fn package_constructor_provider_with(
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

    // DEV hatch (CLOACI-T-0887): build a copy of the crate against the local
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

    // 1. Build the component: a wasm32-wasip2 or wasm32-wasip3 component (WASM,
    //    by the crate's `wasm-target` key, CLOACINA-T-1305) or a host cdylib
    //    (NATIVE, CLOACI-T-0903). Both yield the file staged into the package +
    //    named in the manifest's `component`.
    let wasm_target = match opts.runtime {
        ProviderRuntime::Wasm => Some(wasm_target_for_crate(crate_dir)?),
        ProviderRuntime::Native => None,
    };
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

/// Render the fidius `package.toml` header for a constructor provider.
///
/// NOTE the TWO-manifest split (CLOACI-T-0903): the fidius `package.toml`
/// `runtime` vocabulary is `rust`/`python`/`wasm` — there is NO `"native"`, and
/// `fidius_core`'s `runtime_strict()` REJECTS unknown values. A native cdylib is
/// fidius's default `runtime = "rust"` (cdylib + `PluginRegistry`), which takes
/// no `[wasm]` section. cloacina's OWN discriminator (`wasm`/`native`) lives in
/// `provider.json` (`ProviderManifest.runtime`), which is what the loader
/// dispatches on — the loader `dlopen`s the cdylib directly and never consults
/// this file's runtime for native providers.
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
/// `Wasm` → `"wasm"`; `Native` → `"rust"` (fidius's cdylib runtime — it has no
/// `"native"` value).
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

/// Copy a crate's files to `to`, without its `target` folder and its git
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
/// that has no crate (CLOACINA-T-1394). Cargo reports the missing file only;
/// this error names the provider, the dependency and the way out.
pub(crate) fn check_path_dependencies(crate_dir: &Path) -> Result<(), ProviderPackageError> {
    absolute_path_dependencies(crate_dir).map(|_| ())
}

/// The manifest of the provider crate at `crate_dir` with each relative
/// `path` dependency made absolute, so a copy of the crate in another folder
/// builds against the same crates. `None` when the manifest has no relative
/// path dependency, or cannot be read (cargo then reports it). An error when
/// a path dependency, relative or not, has no crate.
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

/// `base` joined with `path`, with `.` and `..` taken out by name (no file
/// system call): the folder cargo means by a `path` of a manifest in `base`.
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

/// `cargo build --lib --target <target> [--release]` in `crate_dir`, then
/// locate the produced `.wasm` component.
///
/// Honors `CARGO_TARGET_DIR` (relative paths resolve against `crate_dir`, matching
/// cargo): environments like the compiler service set a SHARED target dir, so the
/// artifact does NOT land under `<crate>/target` there — caught live by the first
/// in-container provider bundle (CLOACI-T-0836).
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

    // Where cargo actually wrote the artifact: the CARGO_TARGET_DIR the child
    // had, if any (relative → against the build cwd, i.e. `crate_dir`), else
    // `<crate>/target`.
    let target_root = match policy.env_value("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => {
            let p = PathBuf::from(dir);
            if p.is_absolute() {
                p
            } else {
                crate_dir.join(p)
            }
        }
        _ => crate_dir.join("target"),
    };

    let out_dir = target_root.join(triple).join(profile);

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

/// `cargo build --lib --features native [--release]` in `crate_dir` (CLOACI-T-0903),
/// then locate the produced host cdylib.
///
/// The native analogue of [`build_wasm_component`]: NO `--target` (build for the
/// host triple), and `--features native` so the crate's native provider shell is
/// emitted (the `native` feature gates the `fidius_core`-referencing glue — see
/// the fixture Cargo.toml). Host artifacts land in `<target>/<profile>/` (no
/// target-triple subdir); the platform dylib is `lib<crate>.{dylib|so}` or
/// `<crate>.dll`. Honors `CARGO_TARGET_DIR` like the wasm path.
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

    let target_root = match policy.env_value("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => {
            let p = PathBuf::from(dir);
            if p.is_absolute() {
                p
            } else {
                crate_dir.join(p)
            }
        }
        _ => crate_dir.join("target"),
    };
    let out_dir = target_root.join(profile);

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

/// Best-effort crate name (`[package].name`, `-`→`_`) for artifact matching.
fn crate_name(crate_dir: &Path) -> Option<String> {
    let toml = std::fs::read_to_string(crate_dir.join("Cargo.toml")).ok()?;
    let value = toml::Value::Table(toml.parse::<toml::Table>().ok()?);
    let name = value.get("package")?.get("name")?.as_str()?;
    Some(name.replace('-', "_"))
}

/// The cargo arguments that run the crate's manifest-emitter host binary.
///
/// For a native provider the crate's native glue is behind its `native` cargo
/// feature, so the emitter is run with `--features native` (harmless for the
/// manifest itself — `__provider_manifest()` is not feature-gated — but keeps the
/// build unit consistent with the packaged cdylib and avoids a rebuild churn).
///
/// The profile is the profile of the component (CLOACINA-T-1394). Without
/// `--release`, a release package built the crate and each dependency a
/// second time in the dev profile only to print the manifest: for a native
/// provider that is a second build of its native library, with debug
/// information that the release build does not carry.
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

/// Run the crate's manifest-emitter host binary and capture its stdout JSON.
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

/// Sign a staged package directory in place, reusing fidius's scheme: an Ed25519
/// signature over [`fidius_core::package::package_digest`], written to
/// `package.sig`. This is byte-compatible with `fidius_host::verify_package`, so
/// we are reusing fidius's signing/verification rather than rolling our own.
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

    /// A folder tree `<root>/crates/core-crate` and
    /// `<root>/providers/a-provider`, whose manifest names `core-crate` by the
    /// relative path `core_path`, as the providers of this repository do.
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

    /// The manifest binary runs in the profile of the component: a release
    /// package does not build the provider a second time in the dev profile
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

    /// The copy that the dev workspace builds is in another folder: each
    /// relative path of the manifest becomes the absolute path of the crate
    /// beside the provider, and the rest of the dependency stays
    /// (CLOACINA-T-1394).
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

    /// A manifest with no relative path is left as it is.
    #[test]
    fn a_manifest_with_no_relative_path_does_not_change() {
        let root = tempfile::TempDir::new().unwrap();
        let core = root.path().join("crates/core-crate");
        let provider = provider_with_path_dep(root.path(), core.to_str().unwrap());
        assert_eq!(absolute_path_dependencies(&provider).unwrap(), None);
    }

    /// A path with no crate fails before cargo runs, with or without the dev
    /// workspace, and the error names the provider, the dependency, the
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
        // CLOACI-T-0903: fidius's package.toml runtime vocabulary is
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
