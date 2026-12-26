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

//! The build side of packaged constructors: it **finds** the providers of a
//! package and **packs** them into it (CLOACINA-T-0836, CLOACINA-D-0015, CLOACINA-A-0010).
//!
//! A constructor provider is an ordinary **Cargo dependency** of the consumer
//! workflow crate (`from = "<exact package name>"`). A packaged workflow must be
//! HERMETIC: a server loads and runs a workflow that uses `constructor!` with no
//! provider directory and no network. So the build of the consumer resolves each
//! provider dependency and builds it (a WASM component or a native cdylib). It
//! then packs the provider into the package under `providers/<crate>-<version>/`.
//! The loader resolves the `from` references of `constructor!` against that
//! directory. It is the layout that
//! [`crate::registry::loader::provider_search_path`] expects.
//!
//! The compiler calls these functions:
//!   * [`resolve_provider_crate`] finds a provider crate in the resolved
//!     dependency graph of the consumer with `cargo metadata`. crates.io, path
//!     and git dependencies all resolve the same way.
//!   * [`bundle_providers`] resolves, builds and unpacks every referenced
//!     provider into a `providers/` tree. It returns one [`BundledProvider`]
//!     for each provider.
//!   * [`pack_providers_with`] and [`pack_providers_from_specs`] resolve and build
//!     the providers, and return the packed archives.
//!
//! [`resolve_provider_crate`]: provider_bundle::resolve_provider_crate
//! [`bundle_providers`]: provider_bundle::bundle_providers
//! [`BundledProvider`]: provider_bundle::BundledProvider
//! [`pack_providers_with`]: provider_bundle::pack_providers_with
//! [`pack_providers_from_specs`]: provider_bundle::pack_providers_from_specs
//! [`super::constructor_provider::package_constructor_provider`]: <crate::packaging::constructor_provider::package_constructor_provider>
//!
//! The `constructor-packaging` feature (the serde-only contract path) turns
//! this module on. It builds through
//! [`super::constructor_provider::package_constructor_provider`]. It unpacks
//! with `cloacina_workflow_plugin::unpack_limit::unpack_package`, the fidius
//! unpack with size limits. Neither adds wasmtime; only the *loader* does.

use std::path::{Path, PathBuf};

use cloacina_constructor_contract::ProviderManifest;

use super::build_child::{ChildPolicy, ChildStep, build_child_command, run_build_child};
use super::constructor_provider::{
    PROVIDER_MANIFEST_FILE, ProviderPackageError, ProviderPackageOptions,
    package_constructor_provider, package_constructor_provider_with,
};

/// The subdirectory of a package that holds the unpacked provider packages,
/// one in each `providers/<crate>-<version>/`.
pub(crate) const PROVIDERS_DIR: &str = "providers";

/// A provider reference on a `constructor!`, `#[reactor]` or `#[trigger]`
/// declaration of a consumer: the `from = "<name>[@version]"` string, split
/// into parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRef {
    /// The exact Cargo package name the consumer depends on.
    pub name: String,
    /// Optional `@version` suffix. It is an advisory pin: the resolved
    /// dependency must agree with it. `None` if the consumer wrote only
    /// `from = "<name>"`.
    pub version: Option<String>,
}

impl ProviderRef {
    /// Parse a `from = "name[@version]"` reference.
    pub fn parse(from: &str) -> Self {
        match from.split_once('@') {
            Some((name, ver)) => Self {
                name: name.to_string(),
                version: Some(ver.to_string()),
            },
            None => Self {
                name: from.to_string(),
                version: None,
            },
        }
    }
}

/// One provider that [`bundle_providers`] resolved, built and unpacked into the
/// `providers/` tree.
#[derive(Debug, Clone)]
pub struct BundledProvider {
    /// The `from` name the consumer referenced (the exact Cargo package name).
    pub from: String,
    /// The resolved source directory of the provider crate (the directory of
    /// its `Cargo.toml`).
    pub crate_dir: PathBuf,
    /// The own name of the provider in its `provider.json` (usually the same
    /// as `from`).
    pub provider_name: String,
    /// The provider version (from `provider.json`).
    pub version: String,
    /// The directory `providers/<crate>-<version>/` under `dest`.
    pub bundled_dir: PathBuf,
    /// The member constructors the provider carries.
    pub constructors: Vec<String>,
}

/// Errors of the resolve, build or pack of a provider.
#[derive(Debug, thiserror::Error)]
pub enum ProviderBundleError {
    /// `cargo metadata` failed, or its output does not parse.
    #[error("cargo metadata failed: {0}")]
    Metadata(String),
    /// The resolved dependency graph of the consumer has no dependency with the
    /// `from` name (and version).
    #[error("{0}")]
    NotFound(String),
    /// The build or the pack of the provider failed.
    #[error(transparent)]
    Package(#[from] ProviderPackageError),
    /// An IO or unpack error.
    #[error("{0}")]
    Io(String),
}

/// The runtime that a provider crate declares for itself (CLOACINA-T-0907). A
/// NATIVE provider declares it in its own `Cargo.toml`. An example is a
/// provider with rdkafka, C code that cannot target `wasm32-wasip2`:
///
/// ```toml
/// [package.metadata.cloacina]
/// runtime = "native"
/// ```
///
/// With no marker, or a manifest that the function cannot read, the result is
/// WASM. So the sandboxed tier stays the default. Native is a choice of the
/// author; this module reads it and does not guess it.
pub(crate) fn provider_runtime_for_crate(
    crate_dir: &Path,
) -> cloacina_constructor_contract::ProviderRuntime {
    use cloacina_constructor_contract::ProviderRuntime;
    let Ok(raw) = std::fs::read_to_string(crate_dir.join("Cargo.toml")) else {
        return ProviderRuntime::Wasm;
    };
    let Ok(value) = raw.parse::<toml::Table>().map(toml::Value::Table) else {
        return ProviderRuntime::Wasm;
    };
    match value
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.get("cloacina"))
        .and_then(|c| c.get("runtime"))
        .and_then(|r| r.as_str())
    {
        Some("native") => ProviderRuntime::Native,
        _ => ProviderRuntime::Wasm,
    }
}

/// Find a provider crate in the resolved dependency graph of the consumer.
///
/// The function runs `cargo metadata --format-version 1` in `consumer_dir`. It
/// finds the package whose `name` is `provider.name`. When `provider.version`
/// has a value, the resolved version must agree with it. The check is an equal
/// version or a segment prefix; full semver requirements are future work. The
/// function returns the source directory of the crate (the parent of its
/// `Cargo.toml`). Path, git and crates.io dependencies resolve the same way,
/// because `cargo metadata` gives a `manifest_path` for each.
///
/// # Errors
/// Returns `Metadata` when `cargo metadata` fails or its output does not parse.
/// Returns `NotFound` when no dependency has the name, or no version matches the pin.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn resolve_provider_crate(
    consumer_dir: &Path,
    provider: &ProviderRef,
) -> Result<PathBuf, ProviderBundleError> {
    resolve_provider_crate_with(consumer_dir, provider, &ChildPolicy::inherit())
}

/// [`resolve_provider_crate`], with `policy` as the limits of the
/// `cargo metadata` child (CLOACINA-T-1054). `cargo metadata` runs no package
/// code, but it downloads what the consumer names. So it is a
/// [`ChildStep::Resolve`] child.
pub(crate) fn resolve_provider_crate_with(
    consumer_dir: &Path,
    provider: &ProviderRef,
    policy: &ChildPolicy,
) -> Result<PathBuf, ProviderBundleError> {
    let mut cmd = build_child_command("cargo", policy, ChildStep::Resolve);
    cmd.args(["metadata", "--format-version", "1"])
        .current_dir(consumer_dir);
    let out = run_build_child(cmd, policy, true)
        .map_err(|e| ProviderBundleError::Metadata(format!("cargo metadata: {e}")))?;
    if !out.status.success() {
        return Err(ProviderBundleError::Metadata(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }

    let meta: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| ProviderBundleError::Metadata(format!("parse cargo metadata JSON: {e}")))?;
    let packages = meta
        .get("packages")
        .and_then(|p| p.as_array())
        .ok_or_else(|| ProviderBundleError::Metadata("cargo metadata has no `packages`".into()))?;

    // Every package matching the name, with its (version, manifest_path).
    let mut matches: Vec<(String, PathBuf)> = Vec::new();
    for pkg in packages {
        let name = pkg.get("name").and_then(|v| v.as_str()).unwrap_or_default();
        if name != provider.name {
            continue;
        }
        let version = pkg
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let manifest_path = pkg
            .get("manifest_path")
            .and_then(|v| v.as_str())
            .map(PathBuf::from);
        if let Some(mp) = manifest_path
            && let Some(dir) = mp.parent()
        {
            matches.push((version, dir.to_path_buf()));
        }
    }

    if matches.is_empty() {
        return Err(ProviderBundleError::NotFound(format!(
            "provider crate '{}' is not a dependency in the consumer's graph ({}). \
             Add it to [dependencies] in the Cargo.toml of the workflow crate. A \
             `from = \"{}..\"` reference of a Rust package needs the dependency: an \
             entry under [metadata.providers] in package.toml does not replace it.",
            provider.name,
            consumer_dir.display(),
            provider.name
        )));
    }

    // Version filter (advisory pin): keep exact-equal or SEGMENT-prefix matches
    // when a version was requested ("0.1" matches 0.1.x but NOT 0.10.x — hence
    // the trailing dot on the prefix). If nothing matches the pin but the name
    // exists, that is a hard error (the author asked for a version the graph
    // does not provide).
    if let Some(want) = &provider.version {
        let segment_prefix = format!("{want}.");
        let filtered: Vec<&(String, PathBuf)> = matches
            .iter()
            .filter(|(v, _)| v == want || v.starts_with(&segment_prefix))
            .collect();
        return match filtered.first() {
            Some((_, dir)) => Ok((*dir).clone()),
            None => Err(ProviderBundleError::NotFound(format!(
                "provider '{}@{}' — the resolved graph has '{}' at version(s) [{}], not {}",
                provider.name,
                want,
                provider.name,
                matches
                    .iter()
                    .map(|(v, _)| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                want
            ))),
        };
    }

    // No pin: take the single (or first) match.
    Ok(matches.into_iter().next().unwrap().1)
}

/// Resolve, build and unpack every referenced provider into `dest/providers/`.
///
/// For each unique [`ProviderRef`], the function does these steps:
/// 1. It resolves the crate ([`resolve_provider_crate`]).
/// 2. It builds and packs the crate ([`package_constructor_provider`]) to a
///    temp archive.
/// 3. It unpacks the archive into `dest/providers/`. fidius names the unpacked
///    directory `<name>-<version>/`.
///
/// [`crate::registry::loader::set_provider_search_path`] points the loader at
/// this `providers/` tree. So the constructors of the package resolve with no
/// external provider directory.
///
/// `release` selects the build profile. The function builds a duplicate `from`
/// name only once.
///
/// # Errors
/// Returns `Metadata` or `NotFound` when a provider crate does not resolve.
/// Returns `Package` when the build or the pack of a provider fails.
/// Returns `Io` when the code cannot make, read or write a file or a folder.
/// Returns `Io` when a bundled `provider.json` does not parse.
pub fn bundle_providers(
    consumer_dir: &Path,
    provider_refs: &[ProviderRef],
    dest: &Path,
    release: bool,
) -> Result<Vec<BundledProvider>, ProviderBundleError> {
    let providers_dir = dest.join(PROVIDERS_DIR);
    std::fs::create_dir_all(&providers_dir).map_err(|e| {
        ProviderBundleError::Io(format!(
            "create providers dir {}: {e}",
            providers_dir.display()
        ))
    })?;

    // De-duplicate by name (a provider referenced by multiple nodes is built once).
    let mut seen: Vec<String> = Vec::new();
    let mut bundled: Vec<BundledProvider> = Vec::new();

    for provider in provider_refs {
        if seen.contains(&provider.name) {
            continue;
        }
        seen.push(provider.name.clone());

        let crate_dir = resolve_provider_crate(consumer_dir, provider)?;

        // Build + pack the provider to a temp archive.
        let staging = tempfile::TempDir::new()
            .map_err(|e| ProviderBundleError::Io(format!("create staging dir: {e}")))?;
        let archive = staging.path().join(format!("{}.cloacina", provider.name));
        let opts = ProviderPackageOptions {
            crate_dir: crate_dir.clone(),
            output: Some(archive.clone()),
            sign_key: None,
            manifest_bin: "emit_manifest".to_string(),
            release,
            // CLOACINA-T-0907: the provider crate's own `[package.metadata.cloacina]
            // runtime` marker picks native vs wasm (rdkafka etc. can't be wasm).
            runtime: provider_runtime_for_crate(&crate_dir),
        };
        let result = package_constructor_provider(&opts)?;

        // Unpack it into the bundle's providers/ tree (fidius makes `<name>-<ver>/`).
        let bundled_dir =
            cloacina_workflow_plugin::unpack_limit::unpack_package(&archive, &providers_dir)
                .map_err(|e| {
                    ProviderBundleError::Io(format!(
                        "unpack provider '{}' into bundle: {e}",
                        provider.name
                    ))
                })?;

        // Read the bundled provider.json back for the authoritative name/version.
        let manifest_path = bundled_dir.join(PROVIDER_MANIFEST_FILE);
        let manifest_raw = std::fs::read_to_string(&manifest_path).map_err(|e| {
            ProviderBundleError::Io(format!("read bundled {}: {e}", manifest_path.display()))
        })?;
        let manifest = ProviderManifest::from_json(&manifest_raw)
            .map_err(|e| ProviderBundleError::Io(format!("parse bundled provider.json: {e}")))?;

        bundled.push(BundledProvider {
            from: provider.name.clone(),
            crate_dir,
            provider_name: manifest.name.clone(),
            version: manifest.version.clone(),
            bundled_dir,
            constructors: result.constructors,
        });
    }

    Ok(bundled)
}

/// One provider that the function resolved, built and PACKED (not unpacked).
/// The compiler stores this form in `package_providers`; the reconciler
/// unpacks it at load.
#[derive(Debug, Clone)]
pub struct PackedProvider {
    /// The `from` name the consumer referenced (the exact Cargo package name).
    pub from: String,
    /// The own name of the provider in its `provider.json`.
    pub provider_name: String,
    /// The provider version (from `provider.json`).
    pub version: String,
    /// The member constructors the provider carries.
    pub constructors: Vec<String>,
    /// The packed provider `.cloacina` archive bytes.
    pub archive: Vec<u8>,
    /// CLOACINA-T-0908: the runtime of the provider build. `Wasm` is a component
    /// for any architecture. `Native` is a host cdylib for ONE architecture;
    /// the compiler of each target builds it again for its triple.
    pub runtime: cloacina_constructor_contract::ProviderRuntime,
}

/// Resolve, build and PACK every referenced provider, and return the archives.
///
/// This is the compiler form of [`bundle_providers`]. The resolve and the build
/// are the same. But the output is bytes for the `package_providers` store, not
/// an unpacked `providers/` tree. The function builds a duplicate `from` name
/// only once. `policy` gives the limits of every cargo child
/// (CLOACINA-T-1054). The compiler service calls this function.
///
/// # Errors
/// Returns `Metadata` or `NotFound` when a provider crate does not resolve.
/// Returns `Package` when the build or the pack of a provider fails.
/// Returns `Io` when the code cannot make, read or write a file or a folder.
pub fn pack_providers_with(
    consumer_dir: &Path,
    provider_refs: &[ProviderRef],
    release: bool,
    policy: &ChildPolicy,
) -> Result<Vec<PackedProvider>, ProviderBundleError> {
    let mut seen: Vec<String> = Vec::new();
    let mut packed: Vec<PackedProvider> = Vec::new();

    // DEV hatch (CLOACINA-T-0887): `cargo metadata` resolves the providers'
    // own dependencies too. A provider that needs the cloacina version under
    // test (not yet on crates.io) resolves only with the local crates, so the
    // patch goes in before the first `cargo metadata`, not only before the
    // build (CLOACINA-T-1368).
    if let Some(workspace) = policy.dev_workspace_path() {
        super::build_child::inject_dev_patch(consumer_dir, workspace);
    }

    for provider in provider_refs {
        if seen.contains(&provider.name) {
            continue;
        }
        seen.push(provider.name.clone());

        let crate_dir = resolve_provider_crate_with(consumer_dir, provider, policy)?;

        let staging = tempfile::TempDir::new()
            .map_err(|e| ProviderBundleError::Io(format!("create staging dir: {e}")))?;
        let archive_path = staging.path().join(format!("{}.cloacina", provider.name));
        let runtime = provider_runtime_for_crate(&crate_dir);
        let opts = ProviderPackageOptions {
            crate_dir,
            output: Some(archive_path.clone()),
            sign_key: None,
            manifest_bin: "emit_manifest".to_string(),
            release,
            // CLOACINA-T-0907: honor the provider's own runtime marker.
            runtime,
        };
        let result = package_constructor_provider_with(&opts, policy)?;

        let archive = std::fs::read(&archive_path).map_err(|e| {
            ProviderBundleError::Io(format!(
                "read packed provider archive for '{}': {e}",
                provider.name
            ))
        })?;

        packed.push(PackedProvider {
            from: provider.name.clone(),
            provider_name: result.provider_name,
            version: result.provider_version,
            constructors: result.constructors,
            archive,
            runtime,
        });
    }

    Ok(packed)
}

/// Resolve, build and PACK providers from **manifest dependency specs**, not
/// from a Cargo project. PYTHON consumers use this path (CLOACINA-T-0831),
/// because they have no `Cargo.toml`.
///
/// Each spec is `(provider_name, toml_dep_value)`. The value is the literal
/// TOML dependency expression from the `[providers]` section of the package
/// manifest (for example `"0.1"`, `{ path = "/abs" }`, `{ git = "…" }`). The
/// function puts it VERBATIM into a temporary Cargo project. So version, path
/// and git providers all resolve through cargo.
///
/// The cargo children get the environment of the caller and no limit. A
/// service that packs the providers of another party uses
/// [`pack_providers_from_specs_with`].
///
/// # Errors
/// Returns an error when [`pack_providers_from_specs_with`] fails.
#[cfg(any(test, feature = "test-support"))]
pub fn pack_providers_from_specs(
    specs: &[(String, String)],
    release: bool,
) -> Result<Vec<PackedProvider>, ProviderBundleError> {
    pack_providers_from_specs_with(specs, release, &ChildPolicy::inherit())
}

/// [`pack_providers_from_specs`], with `policy` as the limits of every cargo
/// child (CLOACINA-T-1054). The compiler service calls this function.
///
/// # Errors
/// Returns `Io` when the code cannot write the scratch consumer crate.
/// Returns an error when a path dependency of a provider has no crate.
/// Returns an error when [`pack_providers_with`] fails.
pub fn pack_providers_from_specs_with(
    specs: &[(String, String)],
    release: bool,
    policy: &ChildPolicy,
) -> Result<Vec<PackedProvider>, ProviderBundleError> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }

    // Synthesize the scratch consumer: an empty [workspace] table keeps cargo from
    // capturing any parent workspace; the stub lib.rs satisfies target checks.
    let scratch = tempfile::TempDir::new()
        .map_err(|e| ProviderBundleError::Io(format!("create scratch consumer dir: {e}")))?;
    let mut manifest = String::from(
        "# Synthesized by cloacina provider bundling (CLOACI-T-0836/T-0831) to resolve\n\
         # a Python package's [providers] deps through cargo.\n\
         [workspace]\n\n\
         [package]\n\
         name = \"cloacina-provider-fetch\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\n\
         [dependencies]\n",
    );
    for (name, spec) in specs {
        // A provider named by path: say which of its own path dependencies
        // has no crate, before `cargo metadata` stops at the missing file
        // (CLOACINA-T-1394).
        if let Some(dir) = spec_path(spec) {
            super::constructor_provider::check_path_dependencies(&dir)?;
        }
        manifest.push_str(&format!("{name} = {spec}\n"));
    }
    std::fs::write(scratch.path().join("Cargo.toml"), manifest)
        .map_err(|e| ProviderBundleError::Io(format!("write scratch Cargo.toml: {e}")))?;
    std::fs::create_dir_all(scratch.path().join("src"))
        .map_err(|e| ProviderBundleError::Io(format!("create scratch src: {e}")))?;
    std::fs::write(
        scratch.path().join("src/lib.rs"),
        "// provider fetch stub\n",
    )
    .map_err(|e| ProviderBundleError::Io(format!("write scratch lib.rs: {e}")))?;

    let refs: Vec<ProviderRef> = specs
        .iter()
        .map(|(name, _)| ProviderRef {
            name: name.clone(),
            version: None, // pinning is expressed in the dep spec itself
        })
        .collect();
    pack_providers_with(scratch.path(), &refs, release, policy)
}

/// The absolute `path` of a dependency spec (`{ path = "/abs" }`), if it has one.
fn spec_path(spec: &str) -> Option<PathBuf> {
    let doc = format!("dep = {spec}").parse::<toml::Table>().ok()?;
    let path = PathBuf::from(doc.get("dep")?.get("path")?.as_str()?);
    path.is_absolute().then_some(path)
}

/// Find the provider references that the SOURCE of a consumer declares.
///
/// The function reads the `.rs` files for `constructor!( ... from = "<ref>" ... )`,
/// `#[reactor( ... from = "<ref>" ... )]` and `#[trigger( ... from = "<ref>" ... )]`
/// (CLOACINA-T-1292). This is the discovery rule of CLOACINA-D-0015: build and pack ONLY
/// what the package references. The search starts at the macro tokens. So a
/// `from = "..."` string in other code gives no false hit. A wrong reference
/// fails with a clear error at resolve.
pub fn discover_provider_refs(source_dir: &Path) -> Vec<ProviderRef> {
    let mut refs: Vec<ProviderRef> = Vec::new();
    let mut stack = vec![source_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // Skip build output; everything else is fair game.
                if path.file_name().and_then(|n| n.to_str()) != Some("target") {
                    stack.push(path);
                }
            } else if path.extension().and_then(|x| x.to_str()) == Some("rs") {
                let Ok(raw) = std::fs::read_to_string(&path) else {
                    continue;
                };
                // Drop whole-line comments (`//`, `///`, `//!`) so doc-comment
                // `constructor!` examples don't register phantom refs and
                // comment lines inside a macro body can't shadow the real
                // `from` field. Trailing mid-line comments are left alone
                // (truncating them could eat a string literal containing
                // `//`); extract_from_literal skips their contents instead.
                let text: String = raw
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect::<Vec<_>>()
                    .join("\n");
                for anchor in ["constructor!", "#[reactor(", "#[trigger("] {
                    let mut rest = text.as_str();
                    while let Some(pos) = rest.find(anchor) {
                        // Search a bounded window after the anchor for `from = "..."`.
                        let mut window = &rest[pos..rest.len().min(pos + 2048)];
                        // CLOACINA-T-1292: most `#[trigger(..)]` attributes have
                        // no `from` and sit on a function body, so the window ends
                        // at the attribute's `)]`: a `from = ".."` further down must
                        // not count.
                        if anchor == "#[trigger("
                            && let Some(end) = window.find(")]")
                        {
                            window = &window[..end];
                        }
                        if let Some(from) = extract_from_literal(window) {
                            let parsed = ProviderRef::parse(&from);
                            if !refs.iter().any(|r| r == &parsed) {
                                refs.push(parsed);
                            }
                        }
                        rest = &rest[pos + anchor.len()..];
                    }
                }
            }
        }
    }
    refs
}

/// Get the `from = "<value>"` string literal out of a window of a macro body.
///
/// The function reads each `from` in turn; it does not stop at the first. A
/// `from` in an earlier value literal (`id = "reader_from_disk"`) or in a
/// trailing comment must not hide the real field. A hit counts only when it
/// starts at a token boundary AND an `=` comes next (after whitespace).
fn extract_from_literal(window: &str) -> Option<String> {
    let mut search = window;
    while let Some(idx) = search.find("from") {
        let boundary_ok = idx == 0
            || matches!(
                search.as_bytes()[idx - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b',' | b'(' | b'{'
            );
        let after = search[idx + 4..].trim_start();
        if boundary_ok && let Some(rest) = after.strip_prefix('=') {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('"') {
                let end = rest.find('"')?;
                return Some(rest[..end].to_string());
            }
        }
        search = &search[idx + 4..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Python package names a provider by path, and the provider names a
    /// crate by a path that has no crate. The error comes from cloacina, not
    /// from the missing file of `cargo metadata` (CLOACINA-T-1394).
    #[test]
    fn a_spec_provider_with_a_path_to_no_crate_is_named_before_cargo_runs() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"lonely-provider\"\nversion = \"0.1.0\"\n\n\
             [dependencies]\ncloacina-macros = { path = \"../../crates/cloacina-macros\" }\n",
        )
        .unwrap();
        let spec = format!("{{ path = {:?} }}", dir.path().to_str().unwrap());
        assert_eq!(spec_path(&spec).as_deref(), Some(dir.path()));
        assert_eq!(spec_path("\"0.1\""), None);
        let err =
            pack_providers_from_specs(&[("lonely-provider".to_string(), spec)], false).unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("provider `lonely-provider` names `cloacina-macros` by path"),
            "{text}"
        );
    }

    /// A Rust package names a provider with `from = ..` and does not have it
    /// in `[dependencies]`. The error names the provider and says where to add
    /// it. This is also true when `[metadata.providers]` has the provider
    /// (CLOACINA-T-1382).
    #[test]
    fn a_provider_that_is_not_a_dependency_is_named_with_the_fix() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\n\n[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "#[reactor(name = \"rx\", accumulators = [a], from = \"acme-provider@0.1.0\", constructor = \"quorum\")]\npub struct Rx;\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("package.toml"),
            "[metadata.providers]\nacme-provider = { path = \"/nowhere\" }\n",
        )
        .unwrap();

        let refs = discover_provider_refs(dir.path());
        assert_eq!(refs.len(), 1, "{refs:?}");
        let err = resolve_provider_crate(dir.path(), &refs[0]).expect_err("not a dependency");
        assert!(matches!(err, ProviderBundleError::NotFound(_)), "{err}");
        let text = err.to_string();
        assert!(text.contains("provider crate 'acme-provider'"), "{text}");
        assert!(
            text.contains("Add it to [dependencies] in the Cargo.toml"),
            "{text}"
        );
        assert!(text.contains("[metadata.providers]"), "{text}");
    }

    #[test]
    fn discovers_constructor_from_refs_in_source() {
        let src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/constructor-contract/packaged-consumer-fixture");
        let refs = discover_provider_refs(&src);
        assert_eq!(
            refs,
            vec![ProviderRef {
                name: "cloacina-provider-fs".into(),
                version: Some("0.1.1".into())
            }],
            "the packaged consumer fixture declares exactly one provider ref"
        );
    }

    /// CLOACINA-T-1292: a `#[trigger(from = ..)]` is a provider reference; a
    /// `from = ..` after the attribute of a trigger is not.
    #[test]
    fn discovers_trigger_from_refs_only_inside_the_attribute() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            r#"
#[trigger(on = "w", poll_interval = "5s", from = "cloacina-provider-sensor@0.1.0", constructor = "file_present")]
pub struct Ready;

#[trigger(on = "w", poll_interval = "5s")]
async fn own() -> Result<TriggerResult, TriggerError> {
    let s = Sample { from = "not-a-provider" };
    Ok(TriggerResult::Skip)
}
"#,
        )
        .unwrap();
        let refs = discover_provider_refs(dir.path());
        assert_eq!(
            refs,
            vec![ProviderRef {
                name: "cloacina-provider-sensor".into(),
                version: Some("0.1.0".into())
            }]
        );
    }

    #[test]
    fn discovery_ignores_unanchored_from_strings() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            r#"// from = "not-a-provider" (comment, no macro anchor)
               fn f() { let _x = ("from", "also-not"); }"#,
        )
        .unwrap();
        assert!(discover_provider_refs(dir.path()).is_empty());
    }

    #[test]
    fn discovery_survives_comments_and_preceding_from_substrings() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            r#"/// Doc example must NOT register a phantom ref:
               /// constructor!(from = "phantom-provider");
               fn consumer() {}
               constructor!(
                   // Reads from disk on startup
                   id = "reader_from_disk",
                   from = "real-provider",
               );"#,
        )
        .unwrap();
        let refs = discover_provider_refs(dir.path());
        assert_eq!(
            refs,
            vec![ProviderRef {
                name: "real-provider".into(),
                version: None
            }],
            "comment 'from's and value-literal 'from's must not shadow the real field, \
             and doc-comment examples must not false-positive"
        );
    }

    /// CLOACINA-T-0907: the build reads the own
    /// `[package.metadata.cloacina] runtime = "native"` marker of a provider
    /// crate. With no marker, or a manifest that it cannot read, the result is
    /// the sandboxed WASM tier.
    #[test]
    fn provider_runtime_marker_selects_native() {
        use cloacina_constructor_contract::ProviderRuntime;

        let dir = tempfile::TempDir::new().unwrap();
        // No Cargo.toml at all → wasm default.
        assert_eq!(
            provider_runtime_for_crate(dir.path()),
            ProviderRuntime::Wasm
        );

        // Plain crate, no marker → wasm.
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        assert_eq!(
            provider_runtime_for_crate(dir.path()),
            ProviderRuntime::Wasm
        );

        // Marker present → native.
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n\n\
             [package.metadata.cloacina]\nruntime = \"native\"\n",
        )
        .unwrap();
        assert_eq!(
            provider_runtime_for_crate(dir.path()),
            ProviderRuntime::Native
        );

        // Unknown value → wasm (never silently native).
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n\n\
             [package.metadata.cloacina]\nruntime = \"exotic\"\n",
        )
        .unwrap();
        assert_eq!(
            provider_runtime_for_crate(dir.path()),
            ProviderRuntime::Wasm
        );
    }

    #[test]
    fn provider_ref_parses_name_and_optional_version() {
        assert_eq!(
            ProviderRef::parse("cloacina-provider-fs"),
            ProviderRef {
                name: "cloacina-provider-fs".into(),
                version: None
            }
        );
        assert_eq!(
            ProviderRef::parse("cloacina-provider-fs@0.1.1"),
            ProviderRef {
                name: "cloacina-provider-fs".into(),
                version: Some("0.1.1".into())
            }
        );
    }
}
