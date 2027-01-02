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

//! The build of one package: unpack the source, run the build step of its
//! language, and give back the cdylib bytes. The main loop of the compiler
//! calls it once for each claimed build.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use cloacina::UniversalUuid;
use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::packaging::build_child::{
    ChildPolicy, ChildStep, build_child_command, kill_child_group,
};
use cloacina::packaging::target_folder::{LOCK_RETRY, TargetFolderLock};
use cloacina::registry::package_description::{PackageDescription, PackageDocs};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::security::audit;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tracing::{debug, info, warn};

use crate::config::CompilerConfig;
use crate::describe::DescribeInput;

/// The result of one build attempt.
pub enum BuildOutcome {
    Success {
        /// The compiled cdylib bytes. They are empty for a pure Python package.
        artifact: Vec<u8>,
        /// CLOACINA-T-0752: the "what and why" docs of each task, from the
        /// package source, keyed by the local task id. Empty when no task has
        /// docs.
        task_docs:
            std::collections::HashMap<String, cloacina::registry::loader::package_loader::TaskDocs>,
        /// CLOACINA-T-0760: the declared workflow params, from the package source
        /// (Python `cloaca.workflow_params(...)`). Empty for Rust, which gives
        /// its params through the FFI input-interface entry point. Empty for a
        /// Python package that declares none.
        declared_params: Vec<cloacina::input_interface::InputSlot>,
        /// CLOACINA-T-0770: the declared boundary surfaces of the computation
        /// graph, from the package source (Python `cloaca.boundary_schema(...)`
        /// on accumulators). Empty for Rust, which gives its surfaces through
        /// the FFI input-interface. Empty for a Python package with no boundary
        /// schema.
        declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,
        /// CLOACINA-T-1074: the full metadata document from the describe
        /// child, with the source parse above already in it. `None` for a
        /// per-target build (`--build-target`). That build fills a library for
        /// one architecture and does not describe the package.
        document: Option<Box<PackageDescription>>,
    },
    Failed(String),
    /// The cargo subprocess passed `CompilerConfig::build_timeout`, and the
    /// compiler killed it. The heartbeat of the build row stops. On its next
    /// tick, the stale-build sweeper sets the row back to `pending`. Do NOT
    /// call `mark_build_failed` for this outcome: a compiler claims the row
    /// again, because it has not failed for good. CLOACINA-T-0573 / OPS-10.
    TimedOut {
        elapsed: Duration,
    },
}

/// The internal error of a build step. `cargo_build` returns it, so that
/// `run_build` can tell a clean failure from a build that took too long.
/// `run_build` then turns it into a `BuildOutcome`. It carries the cargo exit
/// data for the audit `finished` event of CLOACINA-T-0576.
#[derive(Debug)]
enum BuildError {
    Failed {
        reason: String,
        /// `Some(code)` when cargo exits normally. `None` for an error before
        /// the spawn (target_dir mkdir, spawn failure) and for a cargo exit
        /// on a signal.
        exit_status: Option<i32>,
        /// The signal name, for example `Some("SIGKILL")`, when a signal
        /// stopped cargo.
        exit_signal: Option<String>,
    },
    TimedOut {
        elapsed: Duration,
    },
}

impl BuildError {
    /// A failure before the spawn: no cargo subprocess ran, so the exit
    /// fields are `None`. The build uses it for filesystem, registry and
    /// unpack errors.
    fn internal(reason: impl Into<String>) -> Self {
        Self::Failed {
            reason: reason.into(),
            exit_status: None,
            exit_signal: None,
        }
    }
}

/// A cargo run that succeeds. It carries the artifact and the exit data for
/// the audit `finished` event of CLOACINA-T-0576.
#[derive(Debug)]
struct CargoBuildSuccess {
    artifact: Vec<u8>,
    /// Cargo exits with `Some(0)` on success. The build keeps the value, so
    /// that each audit event has the same shape.
    exit_status: Option<i32>,
}

/// Run the build of one package id.
///
/// It reads the source bytes from the registry, unpacks them, and runs the
/// build step of the package language. It returns the cdylib bytes, or the
/// end of the error output. The bytes are empty for a pure Python package.
pub async fn execute_build(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
) -> BuildOutcome {
    match run_build(registry, package_id, config).await {
        Ok((artifact, task_docs, declared_params, declared_surfaces, document)) => {
            BuildOutcome::Success {
                artifact,
                task_docs,
                declared_params,
                declared_surfaces,
                document: document.map(Box::new),
            }
        }
        Err(BuildError::Failed { reason, .. }) => {
            BuildOutcome::Failed(name_memory_limit(reason, config))
        }
        Err(BuildError::TimedOut { elapsed }) => BuildOutcome::TimedOut { elapsed },
    }
}

/// What a process prints when the kernel gives it no more memory. The texts are
/// those of `ENOMEM`, the dynamic linker, the WASM engine, the Rust allocator,
/// Python and LLVM.
const OUT_OF_MEMORY_TEXTS: [&str; 6] = [
    "Cannot allocate memory",
    "failed to map segment from shared object",
    "mmap failed to reserve",
    "memory allocation of ",
    "MemoryError",
    "LLVM ERROR: out of memory",
];

/// Puts the memory limit and its flag before the reason of a failed build
/// (CLOACINA-T-1625). It does so only when a process got no more memory.
/// Only Linux applies the limit.
pub(crate) fn name_memory_limit(reason: String, config: &CompilerConfig) -> String {
    if cfg!(target_os = "linux") {
        with_memory_limit(reason, config.build_rlimits.mem_bytes)
    } else {
        reason
    }
}

fn with_memory_limit(reason: String, limit: u64) -> String {
    if !OUT_OF_MEMORY_TEXTS.iter().any(|t| reason.contains(t)) {
        return reason;
    }
    let size = [("G", 1 << 30), ("M", 1 << 20), ("K", 1 << 10)]
        .into_iter()
        .find(|(_, unit)| limit >= *unit && limit.is_multiple_of(*unit))
        .map_or_else(
            || limit.to_string(),
            |(suffix, unit)| format!("{}{suffix}", limit / unit),
        );
    format!(
        "a process of the build got no more memory. The limit of each process is {size}, from \
         --build-rlimit-mem (CLOACINA_COMPILER_BUILD_RLIMIT_MEM). If the package needs more, \
         raise the limit of its compiler.\n{reason}"
    )
}

/// The SHA-256 of the bytes of a file, in hex. `Ok(None)` when the file does
/// not exist. The audit events of CLOACINA-T-0576 use it to record where the source
/// tree comes from.
fn sha256_hex_if_present(path: &Path) -> std::io::Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    Ok(Some(hex::encode(digest)))
}

/// Give the name of a signal number, for the audit `exit_signal` field. It
/// names only the signals that the compiler sees: SIGHUP, SIGINT, SIGABRT,
/// SIGKILL, SIGSEGV, SIGTERM and SIGXCPU. For any other signal, it gives
/// `signal(<number>)`.
#[cfg(unix)]
fn signal_name(num: i32) -> String {
    match num {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        6 => "SIGABRT".into(),
        9 => "SIGKILL".into(),
        11 => "SIGSEGV".into(),
        15 => "SIGTERM".into(),
        24 => "SIGXCPU".into(),
        other => format!("signal({other})"),
    }
}

type TaskDocsMap =
    std::collections::HashMap<String, cloacina::registry::loader::package_loader::TaskDocs>;

/// What a finished build gives: the library, the source parse (docs, params,
/// surfaces) and the metadata document.
type BuildParts = (
    Vec<u8>,
    TaskDocsMap,
    Vec<cloacina::input_interface::InputSlot>,
    Vec<cloacina_api_types::DeclaredSurface>,
    Option<PackageDescription>,
);

/// A bundled provider for `store_package_providers`: name, version, runtime
/// and archive.
type ProviderRow = (String, String, String, Vec<u8>);

/// The parts of a built package that the describe step reads.
struct BuiltPackage<'a> {
    /// The built cdylib. Empty for a Python package.
    library: &'a [u8],
    /// The uploaded package.
    archive: &'a [u8],
    /// The bundled constructor providers: name and archive.
    providers: &'a [(String, Vec<u8>)],
}

/// Describe a built package in a child process (CLOACINA-T-1074).
///
/// For a Rust package, the child reads the library. For a Python package, it
/// reads the archive. It also gets the dependencies that the registry holds
/// for the platform of the compiler. For the two languages, the child gets the
/// bundled providers.
///
/// The build calls it. The pass over old packages also calls it: packages
/// built before the document existed, or with an older format. An `Err`
/// holds the reason, in the words that the publisher reads.
///
/// `new_version`: the build of an upload. The describe step then also refuses
/// a Python package that uses `cloaca.WorkflowBuilder` (CLOACINA-T-1731). A
/// version that is in service already keeps its document.
async fn describe_stored(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    meta: &cloacina::registry::types::WorkflowMetadata,
    new_version: bool,
    built: BuiltPackage<'_>,
    work: &Path,
    config: &CompilerConfig,
) -> Result<PackageDescription, String> {
    use cloacina::registry::WorkflowRegistry;

    let BuiltPackage {
        library,
        archive,
        providers,
    } = built;
    let (package_name, version) = (meta.package_name.as_str(), meta.version.as_str());
    let document = if !library.is_empty() {
        crate::describe::describe(DescribeInput::Rust { library, providers }, work, config).await?
    } else {
        let platform = cloacina_workflow_plugin::python_env::host_platform();
        let vendored_set = registry
            .get_python_vendor(package_name, version, &platform)
            .await
            .map_err(|e| format!("failed to read the vendored dependencies for {platform}: {e}"))?;
        crate::describe::describe(
            DescribeInput::Python {
                archive,
                vendored_set: vendored_set.as_deref(),
                providers,
                new_version,
            },
            work,
            config,
        )
        .await?
    };
    for warning in &document.warnings {
        warn!(package = %package_name, %version, "{warning}");
    }
    Ok(document)
}

/// What the compiler reads from the unpacked package source. It does not run
/// the source. It reads the docs: of each task, of the workflow, and of the
/// graphs and their nodes. It also reads the declared params and secrets,
/// and the declared surfaces.
fn parse_source(
    source_dir: &Path,
    manifest: &toml::Value,
    language: &str,
) -> (
    TaskDocsMap,
    PackageDocs,
    Vec<cloacina::input_interface::InputSlot>,
    Vec<cloacina_api_types::DeclaredSurface>,
) {
    // CLOACINA-T-0752, CLOACINA-T-1531: parse the docs from the unpacked
    // source while we still have it. Best-effort and independent of the
    // cargo build.
    let metadata_str = |key: &str| {
        manifest
            .get("metadata")
            .and_then(|m| m.get(key))
            .and_then(|v| v.as_str())
    };
    let docs = crate::doc_parse::parse_docs(
        source_dir,
        &crate::doc_parse::DocSource {
            language,
            entry_module: metadata_str("entry_module"),
            graph_name: metadata_str("graph_name"),
        },
    );

    // CLOACINA-T-0760: parse declared workflow params from the source too. For
    // Python this is the *only* source of declared params (no cdylib FFI); for
    // Rust it's empty (the FFI input-interface entrypoint is authoritative).
    let mut declared_params = crate::param_parse::parse_workflow_params(source_dir, language);

    // CLOACINA-T-0859: parse declared workflow SECRETS (Python
    // `cloaca.workflow_secrets(...)`) and carry them as encrypted slots in the
    // same declared-params list, so the manifest records which secrets the
    // workflow requires. Empty for Rust (its secrets ride the FFI interface).
    declared_params.extend(crate::param_parse::parse_workflow_secrets(
        source_dir, language,
    ));

    // CLOACINA-T-0770: parse declared CG boundary surfaces (Python
    // `cloaca.boundary_schema(...)`) from the same source. Empty for Rust.
    let declared_surfaces = crate::param_parse::parse_boundary_schemas(source_dir, language);

    (docs.tasks, docs.package, declared_params, declared_surfaces)
}

/// Describe a package that is already built and in service
/// (CLOACINA-T-1074): a package built before the metadata document existed.
/// No build runs. A child process describes the stored library, or the
/// stored archive of a Python package. Then this function adds the source
/// parse, as a build does. An `Err` holds the reason that the package has
/// no description.
pub(crate) async fn describe_existing(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
) -> Result<PackageDescription, String> {
    use cloacina::registry::WorkflowRegistry;

    let (meta, source_bytes) = registry
        .get_source_for_build(package_id)
        .await
        .map_err(|e| format!("failed to load the package source: {e}"))?
        .ok_or_else(|| "the package is no longer in the registry".to_string())?;
    let library = registry
        .get_compiled_data_by_id(package_id)
        .await
        .map_err(|e| format!("failed to load the built library: {e}"))?
        .unwrap_or_default();

    let tmp_root = config.tmp_root_or_default();
    std::fs::create_dir_all(&tmp_root)
        .map_err(|e| format!("failed to ensure tmp_root {}: {e}", tmp_root.display()))?;
    let work = TempDir::new_in(&tmp_root)
        .map_err(|e| format!("failed to create a scratch folder: {e}"))?;

    let archive_path = work.path().join("pkg.cloacina");
    std::fs::write(&archive_path, &source_bytes)
        .map_err(|e| format!("failed to stage the archive: {e}"))?;
    let extract_dir = work.path().join("source");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("failed to prepare the extract folder: {e}"))?;
    let source_dir = tokio::task::spawn_blocking(move || {
        cloacina_workflow_plugin::unpack_limit::unpack_package(&archive_path, &extract_dir)
    })
    .await
    .map_err(|e| format!("unpack task panicked: {e}"))?
    .map_err(|e| format!("unpack of the package archive failed: {e}"))?;
    let manifest = load_manifest(&source_dir)?;
    let language = manifest_language(&manifest);
    if language != "python" && library.is_empty() {
        return Err("the package row holds no built library".to_string());
    }

    let providers = registry
        .get_package_providers(&meta.package_name, &meta.version)
        .await
        .map_err(|e| format!("failed to read the bundled providers: {e}"))?;
    let mut document = describe_stored(
        registry,
        &meta,
        false,
        BuiltPackage {
            library: if language == "python" { &[] } else { &library },
            archive: &source_bytes,
            providers: &providers,
        },
        work.path(),
        config,
    )
    .await?;
    let (task_docs, package_docs, declared_params, declared_surfaces) =
        parse_source(&source_dir, &manifest, &language);
    document.overlay_source_parse(
        &task_docs,
        &package_docs,
        &declared_params,
        &declared_surfaces,
    );
    Ok(document)
}

/// Open a stored Rust library in the describe child, to see whether it has
/// the plugin interface of this build (CLOACINA-T-1085). `Ok` when the
/// library opens and the child describes it. An `Err` holds the reason of
/// the child. When the interface is the cause, the reason names the two
/// interface versions.
pub(crate) async fn open_stored_library(
    library: &[u8],
    config: &CompilerConfig,
) -> Result<(), String> {
    let tmp_root = config.tmp_root_or_default();
    std::fs::create_dir_all(&tmp_root)
        .map_err(|e| format!("failed to ensure tmp_root {}: {e}", tmp_root.display()))?;
    let work = TempDir::new_in(&tmp_root)
        .map_err(|e| format!("failed to create a scratch folder: {e}"))?;
    let input = DescribeInput::Rust {
        library,
        providers: &[],
    };
    crate::describe::describe(input, work.path(), config)
        .await
        .map(|_| ())
}

/// The source of a claimed package, unpacked in a scratch folder of this
/// build. Dropping this value removes the folder.
pub(crate) struct Unpacked {
    pub meta: cloacina::registry::types::WorkflowMetadata,
    pub source_bytes: Vec<u8>,
    pub work: TempDir,
    pub source_dir: PathBuf,
    pub manifest: toml::Value,
    pub language: String,
}

/// Read the source of `package_id` and unpack it. The build and the fetch
/// step (CLOACINA-T-1484) start here.
pub(crate) async fn unpack_claimed(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
) -> Result<Unpacked, String> {
    let (meta, source_bytes) = registry
        .get_source_for_build(package_id)
        .await
        .map_err(|e| format!("failed to load source for {package_id}: {e}"))?
        .ok_or_else(|| format!("package {package_id} disappeared between claim and build"))?;

    let tmp_root = config.tmp_root_or_default();
    std::fs::create_dir_all(&tmp_root)
        .map_err(|e| format!("failed to ensure tmp_root {}: {e}", tmp_root.display()))?;

    let work =
        TempDir::new_in(&tmp_root).map_err(|e| format!("failed to create build tmpdir: {e}"))?;

    let archive_path = work.path().join("pkg.cloacina");
    std::fs::write(&archive_path, &source_bytes)
        .map_err(|e| format!("failed to stage archive: {e}"))?;

    let extract_dir = work.path().join("source");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("failed to prepare extract dir: {e}"))?;

    let archive_path_inner = archive_path.clone();
    let extract_dir_inner = extract_dir.clone();
    let source_dir = tokio::task::spawn_blocking(move || {
        cloacina_workflow_plugin::unpack_limit::unpack_package(
            &archive_path_inner,
            &extract_dir_inner,
        )
    })
    .await
    .map_err(|e| format!("unpack task panicked: {e}"))?
    .map_err(|e| format!("unpack of the package archive failed: {e}"))?;

    let manifest = load_manifest(&source_dir)?;
    let language = manifest_language(&manifest);
    // CLOACINA-T-1662: before cargo reads a path of the package, also in the
    // fetch container, which has the credentials of the package sources.
    // CLOACINA-T-1728: a path on this machine only in a folder that the
    // operator allows.
    let paths =
        cloacina_workflow_plugin::package_paths::check_package_paths(&source_dir, &language)?;
    cloacina_workflow_plugin::package_paths::refuse_paths_outside(&config.local_paths(), &paths)?;
    Ok(Unpacked {
        meta,
        source_bytes,
        work,
        source_dir,
        manifest,
        language,
    })
}

/// Sets the modification time of each file under `dir` to now
/// (CLOACINA-T-1633).
///
/// The unpack gives each file the time it has in the archive. The builds
/// can share one cargo target folder. There, cargo knows a package by its
/// name and its version, not by its folder or its content. Cargo reads a
/// package as built when no source file is newer than the last build. So a
/// source with older file times got the library of the earlier source.
///
/// The build calls this function when it holds the lock of the target folder
/// (CLOACINA-T-1759). So each source is newer than each build that ended
/// before it.
fn mark_source_as_new(dir: &Path) -> std::io::Result<()> {
    let now = std::time::SystemTime::now();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                // The owner of a file can set its times through a handle
                // that is open for reading; a file that the archive marks
                // read-only keeps its mode.
                std::fs::File::open(entry.path())?.set_modified(now)?;
            }
        }
    }
    Ok(())
}

// Cognitive complexity 34 (limit 25), 13 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn run_build(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
) -> Result<BuildParts, BuildError> {
    let build_started_at = std::time::Instant::now();
    let build_claim_id = UniversalUuid(package_id);

    let Unpacked {
        meta,
        source_bytes,
        work,
        source_dir,
        manifest,
        language,
    } = unpack_claimed(registry, package_id, config)
        .await
        .map_err(BuildError::internal)?;

    let (task_docs, package_docs, declared_params, declared_surfaces) =
        parse_source(&source_dir, &manifest, &language);

    info!(
        %package_id,
        package_name = %meta.package_name,
        version = %meta.version,
        language = %language,
        "starting build"
    );

    // CLOACINA-T-0576: hash Cargo.toml / Cargo.lock for the audit `started`
    // event so operators have content-addressable provenance for every
    // build. Missing files are tolerated (Python packages have no
    // Cargo.toml; some packages have no Cargo.lock).
    let cargo_toml_hash = sha256_hex_if_present(&source_dir.join("Cargo.toml"))
        .map_err(|e| BuildError::internal(format!("failed to hash Cargo.toml: {e}")))?
        .unwrap_or_else(|| "<absent>".to_string());
    let cargo_lock_hash = sha256_hex_if_present(&source_dir.join("Cargo.lock"))
        .map_err(|e| BuildError::internal(format!("failed to hash Cargo.lock: {e}")))?;

    audit::log_compiler_build_started(
        build_claim_id,
        &meta.package_name,
        &meta.version,
        &cargo_toml_hash,
        cargo_lock_hash.as_deref(),
        config.compiler_instance_id,
    );

    let result = match language.as_str() {
        "python" => {
            // CLOACINA-T-1073: no cargo build. The dependencies of the lock
            // file are vendored, one stored set per platform; a package that
            // ships `vendor/` is used as it is.
            debug!("Python package: no cargo build, empty artifact");
            match vendor_python_dependencies(
                registry,
                package_id,
                &meta.package_name,
                &meta.version,
                &manifest,
                &source_dir,
                work.path(),
                config,
            )
            .await
            {
                Ok(()) => Ok(CargoBuildSuccess {
                    artifact: Vec::new(),
                    exit_status: Some(0),
                }),
                Err(reason) => Err(BuildError::Failed {
                    reason,
                    exit_status: None,
                    exit_signal: None,
                }),
            }
        }
        _ => cargo_build(package_id, &source_dir, config).await,
    };

    // Single emit-finished point: classify outcome, compute wall-clock,
    // call the audit fn, then return the original Result up the stack.
    let wall_clock_ms = build_started_at
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64;
    let final_result: Result<BuildParts, BuildError> = match result {
        Ok(success) => {
            use cloacina::packaging::constructor_provider::ProviderRuntime;
            // CLOACINA-T-0836/T-0831: bundle the constructor providers this package
            // consumes (resolve → build per the provider's declared runtime →
            // pack) into `package_providers`, so the reconciler can resolve its
            // constructor nodes hermetically at load. Discovery: RUST scans the
            // source for `constructor!`/`#[reactor]` `from` refs (Cargo.toml is
            // the dep source of truth) AND honors `[metadata.providers]`
            // additively (CLOACINA-T-0907 — e.g. a native kafka provider backing a
            // stream accumulator, kept out of the consumer's Cargo graph);
            // PYTHON reads the AUTHORITATIVE `[metadata.providers]` section (no
            // Cargo.toml — a scratch Cargo project is synthesized around the
            // specs). Either way, a declared-but-unbundleable provider FAILS the
            // build (fail closed — the package could never load).
            // Inner Result so a bundling failure still reaches the "failed"
            // audit emit below — a bare `?` here would short-circuit past BOTH
            // the success emit and the Err(..) match arms, leaving the CLOACINA-T-0576
            // audit stream with a started event and no finished event.
            let bundle_result: Result<Vec<ProviderRow>, BuildError> = async {
                // `[metadata.providers]` from the (untyped) manifest, deserialized
                // through the canonical ProviderDep schema. AUTHORITATIVE for
                // Python (no Cargo.toml); ADDITIVE for Rust (CLOACINA-T-0907): a
                // Rust consumer uses it to bundle providers it doesn't want in
                // its own Cargo graph — e.g. a NATIVE rdkafka provider backing a
                // `[[metadata.accumulators]] provider = ..` stream declaration.
                let providers: std::collections::HashMap<
                    String,
                    cloacina::cloacina_workflow_plugin::ProviderDep,
                > = match manifest
                    .get("metadata")
                    .and_then(|m| m.get("providers"))
                    .cloned()
                {
                    Some(v) => v.try_into().map_err(|e| {
                        BuildError::internal(format!(
                            "invalid [metadata.providers] in {} v{}: {e}",
                            meta.package_name, meta.version
                        ))
                    })?,
                    None => Default::default(),
                };
                let specs: Vec<(String, String)> = providers
                    .iter()
                    .map(|(name, dep)| (name.clone(), dep.to_toml_value()))
                    .collect();

                let mut packed = if language == "rust" {
                    let refs =
                        cloacina::packaging::provider_bundle::discover_provider_refs(&source_dir);
                    if refs.is_empty() {
                        Vec::new()
                    } else {
                        info!(
                            %package_id,
                            providers = ?refs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
                            "bundling constructor providers referenced by the package"
                        );
                        let src = source_dir.clone();
                        // CLOACINA-T-1054: the provider crate is the package's
                        // choice, and bundling builds it and runs its manifest
                        // binary. Those children get the same cleared
                        // environment and limits as the build.
                        let policy = provider_child_policy(config);
                        tokio::task::spawn_blocking(move || {
                            cloacina::packaging::provider_bundle::pack_providers_with(
                                &src, &refs, true, &policy,
                            )
                        })
                        .await
                        .map_err(|e| BuildError::internal(format!("provider bundle join: {e}")))?
                        .map_err(|e| {
                            BuildError::internal(format!(
                                "failed to bundle constructor provider(s) for {} v{}: {e}",
                                meta.package_name, meta.version
                            ))
                        })?
                    }
                } else {
                    Vec::new()
                };

                if !specs.is_empty() {
                    info!(
                        %package_id,
                        providers = ?specs.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
                        "bundling [metadata.providers] declared by the package"
                    );
                    let policy = provider_child_policy(config);
                    let from_specs = tokio::task::spawn_blocking(move || {
                        cloacina::packaging::provider_bundle::pack_providers_from_specs_with(
                            &specs, true, &policy,
                        )
                    })
                    .await
                    .map_err(|e| BuildError::internal(format!("provider bundle join: {e}")))?
                    .map_err(|e| {
                        BuildError::internal(format!(
                            "failed to bundle [metadata.providers] for {} v{}: {e}",
                            meta.package_name, meta.version
                        ))
                    })?;
                    // A provider both Cargo-referenced AND spec-declared bundles once.
                    for p in from_specs {
                        if !packed.iter().any(|q| q.provider_name == p.provider_name) {
                            packed.push(p);
                        }
                    }
                }
                // CLOACINA-T-0908: a PRIMARY compile (no build_target) stores
                // NULL-triple rows for every provider; a PER-TARGET compile
                // stores triple-keyed rows for NATIVE providers only — wasm
                // bundles are arch-neutral, the primary row serves all archs.
                Ok(packed
                    .into_iter()
                    .filter(|p| {
                        config.build_target.is_none() || p.runtime == ProviderRuntime::Native
                    })
                    .map(|p| {
                        let runtime = match p.runtime {
                            ProviderRuntime::Native => "native".to_string(),
                            ProviderRuntime::Wasm => "wasm".to_string(),
                        };
                        (p.provider_name, p.version, runtime, p.archive)
                    })
                    .collect())
            }
            .await;
            // CLOACINA-T-1074: read the package's metadata in a child process
            // and keep the document. After the bundling: a Python import
            // resolves its bundled providers. A describe that fails, or
            // passes its time limit, fails the build with the reason; the
            // inner Result keeps the "failed" audit emit below.
            let described: Result<Option<PackageDescription>, BuildError> = async {
                let rows = bundle_result?;
                // A per-target compiler fills a library; the primary
                // compiler describes the package.
                let document = if config.build_target.is_some() {
                    None
                } else {
                    let providers: Vec<(String, Vec<u8>)> = rows
                        .iter()
                        .map(|(name, _, _, archive)| (name.clone(), archive.clone()))
                        .collect();
                    let described = describe_stored(
                        registry,
                        &meta,
                        true,
                        BuiltPackage {
                            library: &success.artifact,
                            archive: &source_bytes,
                            providers: &providers,
                        },
                        work.path(),
                        config,
                    )
                    .await
                    .map_err(|reason| {
                        BuildError::internal(format!(
                            "describe of {} v{} failed: {reason}",
                            meta.package_name, meta.version
                        ))
                    })?;
                    Some(described)
                };
                // CLOACINA-T-1734: after the describe. A rebuild of a package
                // in service that fails keeps the providers of its library.
                if !rows.is_empty() {
                    registry
                        .store_package_providers(
                            &meta.package_name,
                            &meta.version,
                            config.build_target.as_deref(),
                            rows,
                        )
                        .await
                        .map_err(|e| {
                            BuildError::internal(format!(
                                "failed to store bundled providers for {} v{}: {e}",
                                meta.package_name, meta.version
                            ))
                        })?;
                }
                Ok(document)
            }
            .await;
            let mut document = match described {
                Ok(document) => document,
                Err(err) => {
                    let reason = match &err {
                        BuildError::Failed { reason, .. } => reason.clone(),
                        other => format!("{other:?}"),
                    };
                    audit::log_compiler_build_finished(
                        build_claim_id,
                        &meta.package_name,
                        &meta.version,
                        &cargo_toml_hash,
                        cargo_lock_hash.as_deref(),
                        config.compiler_instance_id,
                        "failed",
                        success.exit_status,
                        None,
                        wall_clock_ms,
                        Some(&reason),
                        // Build-process sandbox excised (2026-07-11); the field stays
                        // for audit-schema stability and states the truth.
                        "none",
                    );
                    return Err(err);
                }
            };

            audit::log_compiler_build_finished(
                build_claim_id,
                &meta.package_name,
                &meta.version,
                &cargo_toml_hash,
                cargo_lock_hash.as_deref(),
                config.compiler_instance_id,
                "success",
                success.exit_status,
                None,
                wall_clock_ms,
                None,
                // Build-process sandbox excised (2026-07-11); the field stays
                // for audit-schema stability and states the truth.
                "none",
            );
            info!(
                %package_id,
                artifact_bytes = success.artifact.len(),
                documented_tasks = task_docs.len(),
                declared_params = declared_params.len(),
                "build succeeded"
            );
            // The docs, and for Python the declared params, secrets and
            // surfaces, come from the source parse, not from the code.
            if let Some(doc) = document.as_mut() {
                doc.overlay_source_parse(
                    &task_docs,
                    &package_docs,
                    &declared_params,
                    &declared_surfaces,
                );
            }
            Ok((
                success.artifact,
                task_docs,
                declared_params,
                declared_surfaces,
                document,
            ))
        }
        Err(BuildError::Failed {
            reason,
            exit_status,
            exit_signal,
        }) => {
            audit::log_compiler_build_finished(
                build_claim_id,
                &meta.package_name,
                &meta.version,
                &cargo_toml_hash,
                cargo_lock_hash.as_deref(),
                config.compiler_instance_id,
                "failed",
                exit_status,
                exit_signal.as_deref(),
                wall_clock_ms,
                Some(&reason),
                // Build-process sandbox excised (2026-07-11); the field stays
                // for audit-schema stability and states the truth.
                "none",
            );
            Err(BuildError::Failed {
                reason,
                exit_status,
                exit_signal,
            })
        }
        Err(BuildError::TimedOut { elapsed }) => {
            audit::log_compiler_build_finished(
                build_claim_id,
                &meta.package_name,
                &meta.version,
                &cargo_toml_hash,
                cargo_lock_hash.as_deref(),
                config.compiler_instance_id,
                "timeout_killed",
                None,
                Some("SIGKILL"),
                wall_clock_ms,
                Some(&format!(
                    "cargo build exceeded build_timeout after {}s",
                    elapsed.as_secs()
                )),
                // Build-process sandbox excised (2026-07-11); the field stays
                // for audit-schema stability and states the truth.
                "none",
            );
            Err(BuildError::TimedOut { elapsed })
        }
    };
    final_result
}

/// The Python step of a build (CLOACINA-T-1073). It vendors the dependencies
/// that the lock file of the package names, and stores one set for each
/// platform. A package can ship `vendor/` or have no dependencies. Then the
/// step removes any set that an earlier build of the same version left. An
/// `Err` holds the build error.
///
/// A per-target compiler (`--build-target`) does nothing here. It fills
/// libraries for one architecture. The primary compiler vendors for each
/// platform of its settings.
#[allow(clippy::too_many_arguments)]
async fn vendor_python_dependencies(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    package_name: &str,
    version: &str,
    manifest: &toml::Value,
    source_dir: &Path,
    work: &Path,
    config: &CompilerConfig,
) -> Result<(), String> {
    use crate::python::VendorOutcome;

    if config.build_target.is_some() {
        return Ok(());
    }
    let requires_python = manifest
        .get("metadata")
        .and_then(|m| m.get("requires_python"))
        .and_then(|v| v.as_str());
    let outcome = crate::python::vendor_package(
        package_name,
        version,
        requires_python,
        source_dir,
        work,
        &config.python,
        &child_policy(config),
    )
    .await?;

    let stored = match outcome {
        VendorOutcome::Prebuilt | VendorOutcome::NoDependencies => {
            registry.clear_python_vendor(package_name, version).await
        }
        VendorOutcome::Vendored(sets) => {
            // The package runs where it has a set, and nowhere else.
            let platforms: Vec<String> = sets.iter().map(|s| s.platform.clone()).collect();
            let rows = sets.into_iter().map(|s| (s.platform, s.archive)).collect();
            registry
                .store_python_vendor(package_id, package_name, version, rows, Some(platforms))
                .await
        }
    };
    stored.map_err(|e| {
        format!("failed to store the vendored dependencies of {package_name} v{version}: {e}")
    })
}

fn load_manifest(source_dir: &Path) -> Result<toml::Value, String> {
    let manifest_path = source_dir.join("package.toml");
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    // CLOACINA-T-0735: resolve through the ONE shared resolver so the compiler
    // sees the same defaulted/inferred manifest every other site does — a
    // minimal manifest (no `language`) must branch correctly here too, or we
    // recreate the CLOACINA-T-0666 drift class.
    cloacina_workflow_plugin::manifest::resolve_manifest_str(&raw, source_dir)
        .map_err(|e| format!("failed to parse {}: {e}", manifest_path.display()))
}

fn manifest_language(manifest: &toml::Value) -> String {
    // `language` is canonically a `[metadata]` field — that's what the upload
    // schema accepts and what every example/fixture sets. (CLOACINA-T-0666: this
    // previously read `[package].language`, which is never populated, so every
    // packaged-Python build wrongly fell through to cargo and failed.) Keep a
    // `[package]` fallback for resilience against older hand-authored manifests.
    manifest
        .get("metadata")
        .and_then(|m| m.get("language"))
        .or_else(|| manifest.get("package").and_then(|p| p.get("language")))
        .and_then(|v| v.as_str())
        .unwrap_or("rust")
        .to_ascii_lowercase()
}

/// The status words of cargo's progress lines (CLOACINA-T-1508). Cargo
/// writes each one right-aligned in the first 12 columns, then a space.
const CARGO_PROGRESS_WORDS: &[&str] = &[
    "Adding",
    "Blocking",
    "Checking",
    "Compiling",
    "Downloaded",
    "Downloading",
    "Fresh",
    "Locking",
    "Updating",
];

/// True when `line` is a cargo progress line, such as
/// `   Compiling serde v1.0.0`. The status word must end at column 12, as
/// cargo writes it. Thus a word in an error block is not a match.
fn is_cargo_progress_line(line: &str) -> bool {
    let word = line.trim_start_matches(' ');
    let indent = line.len() - word.len();
    CARGO_PROGRESS_WORDS.iter().any(|w| {
        indent + w.len() == 12
            && word
                .strip_prefix(w)
                .is_some_and(|rest| rest.starts_with(' '))
    })
}

/// The build error of a failed `cargo build`, at most `max` bytes
/// (CLOACINA-T-1508). When the output has an error block, the text leaves
/// out each cargo progress line and says how many it left out. It keeps each
/// other line: the error and warning blocks and the end of the output. When
/// the output has no error block, the text keeps the output as it is. Then
/// the text keeps the end, cut on a character boundary. The first line and
/// the count stay in the cap.
fn cargo_build_failure_text(stderr: &str, max: usize) -> String {
    const HEAD: &str = "cargo build failed:\n";
    let has_error_block = stderr
        .lines()
        .any(|l| l.starts_with("error:") || l.starts_with("error["));
    let (note, body) = if has_error_block {
        let mut left_out = 0usize;
        let mut kept = String::with_capacity(stderr.len());
        for line in stderr.split_inclusive('\n') {
            if is_cargo_progress_line(line.trim_end_matches(['\n', '\r'])) {
                left_out += 1;
            } else {
                kept.push_str(line);
            }
        }
        let note = if left_out > 0 {
            format!("... {left_out} progress lines left out\n")
        } else {
            String::new()
        };
        (note, kept)
    } else {
        (String::new(), stderr.to_string())
    };
    let budget = max.saturating_sub(HEAD.len() + note.len());
    let mut start = body.len().saturating_sub(budget);
    while !body.is_char_boundary(start) {
        start += 1;
    }
    format!("{HEAD}{note}{}", &body[start..])
}

/// Turn a non-zero cargo exit into an error message that tells the operator
/// what to do. It knows the common failures of an offline build or a missing
/// vendor folder. It returns `None` when the stderr matches none of them.
/// Then the caller uses the end of the raw stderr.
///
/// The patterns are below. The words of cargo can change between releases,
/// so the match uses only short, stable substrings.
///
/// 1. **Missing crates.** `error: no matching package named \`<name>\` found`
///    appears once for each missing crate. The function puts the names in one
///    "dependencies not available offline" message.
/// 2. **A lock that cargo must not write.** See [`classify_lock_failure`].
/// 3. **Git source offline.** A build with a git dependency that is not in
///    the vendor cache fails with `failed to load source for dependency`
///    and the word "offline". The operator must vendor the dependency.
///
/// CLOACINA-T-0574 / SEC-06.
fn classify_offline_failure(stderr: &str) -> Option<String> {
    // 1. Missing-crate aggregation.
    let needle = "no matching package named `";
    let mut missing: Vec<String> = Vec::new();
    let mut cursor = stderr;
    while let Some(start) = cursor.find(needle) {
        let after = &cursor[start + needle.len()..];
        if let Some(end) = after.find('`') {
            let name = after[..end].to_string();
            if !missing.contains(&name) {
                missing.push(name);
            }
            cursor = &after[end..];
        } else {
            break;
        }
    }
    if !missing.is_empty() {
        return Some(format!(
            "dependencies not available offline: {}. \
             Operator workflow: `cargo vendor` against a source tree that \
             includes these crates, then point --vendor-dir at the \
             resulting cargo home.",
            missing.join(", ")
        ));
    }

    // 2. A lock that cargo must not write.
    if let Some(message) = classify_lock_failure(stderr) {
        return Some(message);
    }

    // 3. Git source unavailable offline.
    if stderr.contains("failed to load source for dependency") && stderr.contains("offline") {
        return Some(
            "Git dependency unavailable offline. Vendor the dependency \
             (`cargo vendor`) and point --vendor-dir at the result."
                .to_string(),
        );
    }

    None
}

/// Turn a cargo error about `Cargo.lock` under `--locked` or `--frozen` into
/// a message that tells the package author what to do (CLOACINA-T-1493). It
/// returns `None` when the stderr has no such error.
///
/// - **Stale lock.** `cannot update the lock file ... because --locked was
///   passed`: the lock does not agree with `Cargo.toml`.
/// - **Missing lock.** `cannot create the lock file ... because --frozen was
///   passed`: the package has no `Cargo.lock`.
fn classify_lock_failure(stderr: &str) -> Option<String> {
    let flag_passed =
        stderr.contains("--locked was passed") || stderr.contains("--frozen was passed");
    if !flag_passed {
        return None;
    }
    if stderr.contains("cannot update the lock file") {
        return Some(
            "Cargo.lock of the package does not agree with its Cargo.toml, and \
             the build uses the lock as it is (--locked or --frozen). Update \
             the lock in the package folder (`cargo check` writes it), then \
             pack and upload the package again."
                .to_string(),
        );
    }
    if stderr.contains("cannot create the lock file") {
        return Some(
            "Cargo.lock is missing from the package source, and the build \
             flags (--frozen, or --locked with --offline) need it. Add \
             `Cargo.lock` to the package and upload it again."
                .to_string(),
        );
    }
    None
}

/// CLOACINA-T-0737: add the standard build wiring when a minimal package does
/// not have it. The wiring is `[lib] crate-type = ["cdylib","rlib"]`, because
/// the compiler NEEDS a cdylib. It is also the `packaged` feature, which the
/// macro output uses in `cfg`. The function never changes a value that the
/// package sets. An error here does not stop the build: cargo then reports
/// the real problem with full context.
fn ensure_build_wiring(source_dir: &Path) {
    let manifest_path = source_dir.join("Cargo.toml");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return;
    };
    let Ok(mut doc) = raw.parse::<toml::Table>().map(toml::Value::Table) else {
        return;
    };
    let Some(root) = doc.as_table_mut() else {
        return;
    };
    let mut changed = false;

    let lib = root
        .entry("lib")
        .or_insert_with(|| toml::Value::Table(Default::default()));
    if let Some(lib) = lib.as_table_mut()
        && !lib.contains_key("crate-type")
    {
        lib.insert(
            "crate-type".into(),
            toml::Value::Array(vec![
                toml::Value::String("cdylib".into()),
                toml::Value::String("rlib".into()),
            ]),
        );
        changed = true;
    }

    let features = root
        .entry("features")
        .or_insert_with(|| toml::Value::Table(Default::default()));
    if let Some(features) = features.as_table_mut()
        && !features.contains_key("packaged")
    {
        features.insert("packaged".into(), toml::Value::Array(vec![]));
        changed = true;
    }

    if changed && let Ok(out) = toml::to_string(&doc) {
        let _ = std::fs::write(&manifest_path, out);
        tracing::info!(
            dir = %source_dir.display(),
            "injected minimal-package build wiring (crate-type/packaged feature) — CLOACI-T-0737"
        );
    }
}

/// The changes the compiler makes to a Rust source before cargo reads it:
/// the build wiring, and the dev patch with `--dev-workspace`.
fn prepare_cargo_source(source_dir: &Path, config: &CompilerConfig) {
    ensure_build_wiring(source_dir);
    // DEV hatch (CLOACINA-T-0887): resolve version-dep packages against the local
    // unpublished workspace crates. No-op unless `--dev-workspace` is set.
    if let Some(ws) = &config.dev_workspace {
        cloacina::packaging::build_child::inject_dev_patch(source_dir, ws);
    }
}

/// The operator's offline posture: `--frozen` or `--offline` in the cargo
/// flags. Then no fetch runs.
fn operator_offline(config: &CompilerConfig) -> bool {
    config
        .cargo_flags
        .iter()
        .any(|f| f == "--frozen" || f == "--offline")
}

/// `--locked` in the cargo flags, and the package has a `Cargo.lock`. Then
/// the fetch also runs with `--locked`, because the fetch writes the lock
/// that the build uses (CLOACINA-T-1493). A package with no `Cargo.lock`
/// gets one from the fetch, and the build with `--locked` uses it.
fn fetch_locked(source_dir: &Path, config: &CompilerConfig) -> bool {
    config.cargo_flags.iter().any(|f| f == "--locked") && source_dir.join("Cargo.lock").is_file()
}

/// The Rust half of the fetch container of a build Job (CLOACINA-T-1484).
/// It runs `cargo fetch` of the whole graph, git dependencies included.
/// cargo gets the environment of the package sources. `outside`: a folder
/// to run cargo in, so that it reads no configuration file of the package.
/// An `Err` holds the error of cargo.
pub(crate) async fn fetch_crates(
    package_id: uuid::Uuid,
    source_dir: &Path,
    config: &CompilerConfig,
    env: &[(String, String)],
    outside: Option<&Path>,
) -> Result<(), String> {
    prepare_cargo_source(source_dir, config);
    if operator_offline(config) {
        return Ok(());
    }
    let policy = env
        .iter()
        .fold(child_policy(config), |policy, (k, v)| policy.env(k, v));
    run_cargo_fetch(
        package_id,
        source_dir,
        &policy,
        config.build_timeout,
        FetchMode {
            offline: false,
            locked: fetch_locked(source_dir, config),
        },
        outside,
    )
    .await
    .map_err(|e| match e {
        BuildError::Failed { reason, .. } => reason,
        BuildError::TimedOut { elapsed } => format!("cargo fetch timed out after {elapsed:?}"),
    })
}

/// The flags of a `cargo fetch`.
#[derive(Debug, Clone, Copy)]
struct FetchMode {
    /// `--offline`: the fetch container of the build Job fetched already
    /// (CLOACINA-T-1484); this fetch only pins the graph from the cargo home.
    offline: bool,
    /// `--locked`: see [`fetch_locked`].
    locked: bool,
}

/// Phase 1 of the two-phase build (CLOACINA-T-0887): `cargo fetch`. The fetch
/// only resolves the dependency graph and downloads crates. No build script
/// or proc-macro runs. It needs the network and a writable `CARGO_HOME`.
///
/// So it is a `ChildStep::Resolve` child (CLOACINA-T-1054). It gets the
/// cleared environment of each build child, and the proxy, certificate and
/// cargo network variables, by name.
///
/// Package code (build.rs, proc-macros) runs in phase 2, `cargo build
/// --offline`. No process sandbox is around phase 2. The maintainers removed
/// the COLLIERY-I-0104 bwrap/landlock sandbox on 2026-07-11. The isolation of each
/// tenant is the security boundary. But `--offline` stops cargo from
/// resolving a crate that the fetch did not pin. The fetch also writes the
/// `Cargo.lock` of phase 2, so the two phases see one graph.
///
/// `mode`: see [`FetchMode`].
/// `outside`: run in this folder with `--manifest-path`, so cargo reads no
/// configuration file of the package (a fetch with credentials).
async fn run_cargo_fetch(
    package_id: uuid::Uuid,
    source_dir: &Path,
    policy: &ChildPolicy,
    timeout: Duration,
    mode: FetchMode,
    outside: Option<&Path>,
) -> Result<(), BuildError> {
    const MAX_ERR: usize = 16 * 1024;
    tracing::info!(
        package_id = %package_id,
        offline = mode.offline,
        locked = mode.locked,
        "two-phase build: cargo fetch (no package code runs in this phase)"
    );
    let mut cmd = cargo_child(policy, ChildStep::Resolve);
    cmd.arg("fetch");
    if mode.offline {
        cmd.arg("--offline");
    }
    if mode.locked {
        cmd.arg("--locked");
    }
    match outside {
        Some(dir) => {
            cmd.arg("--manifest-path")
                .arg(source_dir.join("Cargo.toml"))
                .current_dir(dir);
        }
        None => {
            cmd.current_dir(source_dir);
        }
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd
        .spawn()
        .map_err(|e| BuildError::internal(format!("failed to spawn cargo fetch: {e}")))?;
    let pid = child.id();
    let out = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(out) => {
            out.map_err(|e| BuildError::internal(format!("cargo fetch wait failed: {e}")))?
        }
        Err(_) => {
            // Dropping the wait kills cargo (kill_on_drop); the group kill
            // takes what cargo started (a git or credential helper) with it.
            if let Some(pid) = pid {
                kill_child_group(pid);
            }
            return Err(BuildError::internal(format!(
                "cargo fetch timed out after {timeout:?}"
            )));
        }
    };
    if !out.status.success() {
        let mut err = String::from_utf8_lossy(&out.stderr).to_string();
        if err.len() > MAX_ERR {
            err.truncate(MAX_ERR);
        }
        let reason = match classify_lock_failure(&err) {
            Some(message) => format!("{message}\ncargo fetch failed:\n{err}"),
            None => format!("cargo fetch failed:\n{err}"),
        };
        return Err(BuildError::Failed {
            reason,
            exit_status: out.status.code(),
            exit_signal: None,
        });
    }
    Ok(())
}

// Cognitive complexity 42 (limit 25), 14 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn cargo_build(
    package_id: uuid::Uuid,
    source_dir: &Path,
    config: &CompilerConfig,
) -> Result<CargoBuildSuccess, BuildError> {
    const MAX_ERR: usize = 64 * 1024;

    prepare_cargo_source(source_dir, config);
    // Two-phase build (CLOACINA-T-0887): `cargo fetch` resolves + downloads the
    // full graph and pins the Cargo.lock, then the compile runs with
    // `--offline` appended — deterministic (one resolution feeds both phases)
    // and fetch failures surface separately from compile failures. Operators
    // running the curated vendor posture (`--frozen`/`--offline` in
    // --cargo-flag) keep single-phase behavior: their registry is
    // authoritative and a fetch would defeat the curation.
    let operator_offline = operator_offline(config);
    if !operator_offline {
        // CLOACINA-T-1484: after the fetch container, offline from the cargo
        // home that it filled.
        run_cargo_fetch(
            package_id,
            source_dir,
            &child_policy(config),
            config.build_timeout,
            FetchMode {
                offline: config.fetched.is_some(),
                locked: fetch_locked(source_dir, config),
            },
            None,
        )
        .await?;
    }

    // The build-process sandbox (COLLIERY-I-0104: bwrap/landlock around this spawn)
    // was EXCISED by maintainer decision (2026-07-11): tenant-level isolation
    // is the security boundary; process sandboxing is a possible future layer
    // if needed. The build runs cargo directly.
    tracing::info!(package_id = %package_id, "spawning build");

    // CLOACINA-T-0918: untrusted build.rs / proc-macro code runs in this child,
    // so it must NOT inherit the compiler's ambient environment (which holds
    // DATABASE_URL among other secrets). `cargo_child` clears it and passes
    // only the allowlist, with the rlimits (CLOACINA-T-0575) and, through the
    // policy, the `--vendor-dir` CARGO_HOME (CLOACINA-T-0574); the deliberate
    // build-wiring vars are injected explicitly below.
    let mut cmd = cargo_child(&build_child_policy(config), ChildStep::Build);
    cmd.args(&config.cargo_flags);
    // CLOACINA-T-1502: turn on the `packaged` feature. `ensure_build_wiring`
    // made sure that the feature exists. Without it, the macros emit code that
    // names `::cloacina`, and a package with only `cloacina-workflow` fails.
    // Cargo accepts the feature again if an operator flag also names it.
    cmd.args(["--features", "packaged"]);
    if !operator_offline {
        // Phase 2 of the two-phase build: the fetch above resolved + pinned
        // the graph, so the compile resolves nothing new.
        cmd.arg("--offline");
    }
    cmd.current_dir(source_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The time limit covers the wait for the target folder and the build.
    let started = std::time::Instant::now();
    let timeout = config.build_timeout;

    // Share a cargo target cache across builds so transitive deps
    // (cloacina-workflow, cloacina-macros, tokio, …) compile once and are
    // reused by every subsequent package. Without this, every build is a
    // cold ~120-crate compile.
    // CLOACINA-T-1759: another compiler can use the same folder. This build
    // holds the lock until it has read its library.
    let _target_lock = match &config.cargo_target_dir {
        Some(target_dir) => {
            cmd.env("CARGO_TARGET_DIR", target_dir);
            Some(lock_target_folder(target_dir, started, timeout).await?)
        }
        None => None,
    };
    mark_source_as_new(source_dir).map_err(|e| {
        BuildError::internal(format!(
            "failed to set the file times of the unpacked source: {e}"
        ))
    })?;
    // Default the produced cdylibs to line-tables-only debuginfo. These are
    // deployment artifacts the agent/server dlopen — never debugged
    // interactively — so full `debuginfo=2` only buys an LLVM memory blowup
    // (OOMs the build of workflows that pull in the heavy `cloacina` lib),
    // slower builds, and a larger artifact to ship by digest. `line-tables-only`
    // keeps file:line in panic backtraces at a fraction of the cost. Only set
    // when the operator hasn't already pinned it via the environment (the demo
    // compose stack, for instance, can force `0`). COLLIERY-I-0123.
    if std::env::var_os("CARGO_PROFILE_DEV_DEBUG").is_none() {
        cmd.env("CARGO_PROFILE_DEV_DEBUG", "line-tables-only");
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| BuildError::internal(format!("failed to spawn cargo: {e}")))?;

    // Drain stdout + stderr concurrently with the wait. We want stderr available
    // both for the failure-tail message *and* for parsing missing-dep errors
    // (CLOACINA-T-0574) out of cargo's structured output.
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let drain_stdout = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut s, &mut buf).await;
        }
        buf
    });
    let drain_stderr = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut s, &mut buf).await;
        }
        buf
    });

    let exit_status: std::process::ExitStatus =
        match tokio::time::timeout(timeout.saturating_sub(started.elapsed()), child.wait()).await {
            Ok(Ok(status)) => status,
            Ok(Err(e)) => {
                return Err(BuildError::internal(format!("cargo wait failed: {e}")));
            }
            Err(_elapsed_err) => {
                // Timed out. Send SIGKILL to the cargo child and reap so we
                // don't leak a zombie. kill_on_drop would handle this on drop,
                // but doing it explicitly lets us reap *before* returning so the
                // post-condition is clean.
                let elapsed = started.elapsed();
                warn!(
                    %package_id,
                    elapsed_s = elapsed.as_secs(),
                    timeout_s = timeout.as_secs(),
                    "cargo build exceeded build_timeout; killing subprocess. \
                     Build row will be left for stale-build sweeper to reset."
                );
                // The group kill takes rustc and a running build script with
                // cargo (CLOACINA-T-1054); `child.kill()` then reaps cargo.
                if let Some(pid) = child.id() {
                    kill_child_group(pid);
                }
                if let Err(e) = child.kill().await {
                    warn!(%package_id, %e, "failed to SIGKILL timed-out cargo child");
                }
                // Reap. wait() after kill is bounded — the kernel has already
                // delivered SIGKILL by this point.
                let _ = child.wait().await;
                // Best-effort drain so the spawn handles don't hang their tasks.
                let _ = drain_stdout.await;
                let _ = drain_stderr.await;
                return Err(BuildError::TimedOut { elapsed });
            }
        };

    // Extract cargo's exit code / signal once for both the audit hand-off
    // and the failure-branch reporting. On Unix, signal-terminated children
    // have `code()` = None and `signal()` = Some(num); normal exits flip
    // that around.
    let cargo_exit_status_code: Option<i32> = exit_status.code();
    #[cfg(unix)]
    let cargo_exit_signal_name: Option<String> = {
        use std::os::unix::process::ExitStatusExt;
        exit_status.signal().map(signal_name)
    };
    #[cfg(not(unix))]
    let cargo_exit_signal_name: Option<String> = None;

    // Collect drained pipes (these complete after the child exits since the
    // kernel closes its write end on exit).
    let _stdout_bytes = drain_stdout.await.unwrap_or_default();
    let stderr_bytes = drain_stderr.await.unwrap_or_default();

    if !exit_status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        warn!(status = ?exit_status, %package_id, "cargo build failed");
        // CLOACINA-T-0574: try to classify the failure as an offline/vendor
        // issue first so the operator gets an actionable error instead of
        // a 64 KiB stderr tail.
        let reason = classify_offline_failure(&stderr).unwrap_or_else(|| {
            let text = cargo_build_failure_text(&stderr, MAX_ERR);
            // CLOACINA-T-1643: a `rustc` older than the crates need is a
            // fault of the compiler's toolchain. Name it before cargo's text.
            match crate::toolchain::classify_toolchain_failure(&stderr) {
                Some(message) => format!("{message}\n{text}"),
                None => text,
            }
        });
        return Err(BuildError::Failed {
            reason,
            exit_status: cargo_exit_status_code,
            exit_signal: cargo_exit_signal_name,
        });
    }

    let target_subdir = profile_for_flags(&config.cargo_flags);
    let target_root = config
        .cargo_target_dir
        .clone()
        .unwrap_or_else(|| source_dir.join("target"));
    let target_dir = target_root.join(target_subdir);
    // With a shared cargo_target_dir, multiple packages' cdylibs coexist.
    // Match on the Cargo.toml [package].name to pick the right one.
    let pkg_name = read_cargo_package_name(source_dir).map_err(BuildError::internal)?;
    let lib_path = find_cdylib(&target_dir, &pkg_name).map_err(BuildError::internal)?;
    let artifact = std::fs::read(&lib_path).map_err(|e| {
        BuildError::internal(format!(
            "failed to read compiled library {}: {e}",
            lib_path.display()
        ))
    })?;

    Ok(CargoBuildSuccess {
        artifact,
        exit_status: cargo_exit_status_code,
    })
}

/// Wait for the lock of the shared target folder (CLOACINA-T-1759). The wait
/// is a part of the build, so it ends at the time limit of the build.
async fn lock_target_folder(
    target_dir: &Path,
    started: std::time::Instant,
    timeout: Duration,
) -> Result<TargetFolderLock, BuildError> {
    loop {
        match TargetFolderLock::try_take(target_dir) {
            Ok(Some(lock)) => return Ok(lock),
            Ok(None) if started.elapsed() >= timeout => {
                return Err(BuildError::TimedOut {
                    elapsed: started.elapsed(),
                });
            }
            Ok(None) => tokio::time::sleep(LOCK_RETRY).await,
            Err(e) => {
                return Err(BuildError::internal(format!(
                    "failed to lock the target folder {}: {e}",
                    target_dir.display()
                )));
            }
        }
    }
}

fn profile_for_flags(flags: &[String]) -> &'static str {
    if flags.iter().any(|f| f == "--release") {
        "release"
    } else {
        "debug"
    }
}

fn find_cdylib(target_dir: &Path, pkg_name: &str) -> Result<PathBuf, String> {
    let ext = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    // Cargo normalizes `-` to `_` in the emitted libfoo.dylib.
    let normalized = pkg_name.replace('-', "_");
    let expected = format!("lib{}.{}", normalized, ext);

    let candidate = target_dir.join(&expected);
    if candidate.exists() {
        return Ok(candidate);
    }

    Err(format!(
        "expected {} in {} (built package: {})",
        expected,
        target_dir.display(),
        pkg_name
    ))
}

fn read_cargo_package_name(source_dir: &Path) -> Result<String, String> {
    let cargo_toml = source_dir.join("Cargo.toml");
    let raw = std::fs::read_to_string(&cargo_toml)
        .map_err(|e| format!("failed to read {}: {e}", cargo_toml.display()))?;
    let value: toml::Value = toml::from_str(&raw)
        .map_err(|e| format!("failed to parse {}: {e}", cargo_toml.display()))?;
    value
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("[package].name missing in {}", cargo_toml.display()))
}

// ---------------------------------------------------------------------------
// CLOACINA-T-1054: one policy and one command for every child of a build
// ---------------------------------------------------------------------------

/// The policy for each child process that the compiler starts for a
/// package. The children are `cargo fetch`, the build, and the children of
/// provider bundling. Those are `cargo metadata`, the builds of the provider
/// crate, and its manifest binary.
///
/// The maintainers removed the COLLIERY-I-0104 process sandbox (2026-07-11). So the `build.rs` of a
/// package, its proc-macros and a provider crate that it names run with the
/// OS privileges of the compiler. For this reason, no child gets the
/// environment of the compiler (`DATABASE_URL`, credentials). The policy
/// clears the environment to
/// `cloacina::packaging::build_child::CHILD_ENV_ALLOWLIST` (CLOACINA-T-0918).
/// The wall-clock limit is `--build-timeout-s` (CLOACINA-T-0573). The rlimits
/// are `--build-rlimit-*` (CLOACINA-T-0575, Linux).
///
/// `--vendor-dir` sets `CARGO_HOME` for each child (CLOACINA-T-0574). So no
/// child resolves from a registry that the operator did not curate.
///
/// A build Job pod sets `CARGO_BUILD_JOBS` to its CPU limit (CLOACINA-T-1409).
/// When the value in the compiler environment is a positive whole number, the
/// policy passes it by name. Then cargo starts no more rustc processes than
/// the pod has CPUs. The policy drops any other value.
pub(crate) fn child_policy(config: &CompilerConfig) -> ChildPolicy {
    // CLOACINA-T-1498: no limit above the compiler's own hard limit. A
    // runtime with a hard process limit below the default (32768) would
    // otherwise make `setrlimit` fail, and no build would start.
    let mut policy = ChildPolicy::confined(config.build_timeout, config.build_rlimits.of_child())
        .capped_at_own_limits();
    if let Some(vendor) = &config.vendor_dir {
        policy = policy.env("CARGO_HOME", vendor);
    }
    if let Some(jobs) = build_jobs() {
        policy = policy.env("CARGO_BUILD_JOBS", jobs.to_string());
    }
    // CLOACINA-T-1484: after the fetch container, the index of each registry
    // and the cargo home that the fetch filled. No credential.
    if let Some(handoff) = &config.fetched {
        for (key, value) in handoff.env() {
            policy = policy.env(key, value);
        }
    }
    policy
}

/// [`child_policy`] for the cargo build of the package. With `--sccache`, it
/// also gets the variables of the build cache (CLOACINA-T-1411). Only this
/// child gets them. The fetch, the provider builds and the describe child do
/// not get them.
fn build_child_policy(config: &CompilerConfig) -> ChildPolicy {
    config
        .sccache_env
        .iter()
        .fold(child_policy(config), |policy, (k, v)| policy.env(k, v))
}

/// `CARGO_BUILD_JOBS` of the compiler's environment, when it is a positive
/// whole number.
fn build_jobs() -> Option<u32> {
    std::env::var("CARGO_BUILD_JOBS")
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|jobs| *jobs > 0)
}

/// [`child_policy`] for provider bundling. The provider children write to the
/// same place as before the policy cleared the environment. That place is the
/// `CARGO_TARGET_DIR` of the compiler environment, when the variable has a
/// value. The compiler image sets it to its warm cache. Else it is the `target/` folder
/// of the provider crate. The policy passes the value by name, and the
/// bundler reads it again to find the artifact.
fn provider_child_policy(config: &CompilerConfig) -> ChildPolicy {
    let policy = child_policy(config);
    let policy = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => policy.env("CARGO_TARGET_DIR", dir),
        _ => policy,
    };
    // DEV hatch (CLOACINA-T-0887): a bundled provider builds against the local
    // crates too, so a provider that needs a crate not released yet builds.
    match &config.dev_workspace {
        Some(workspace) => policy.dev_workspace(workspace),
        None => policy,
    }
}

/// A `cargo` child of the async build path. The one function that makes
/// build children makes it. It has `kill_on_drop`: when the parent task stops
/// and drops the awaited future, tokio sends SIGKILL to cargo. Cargo does
/// not keep running alone.
fn cargo_child(policy: &ChildPolicy, step: ChildStep) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::from(build_child_command("cargo", policy, step));
    cmd.kill_on_drop(true);
    cmd
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BuildRlimits;
    use std::net::SocketAddr;
    use std::time::Instant;

    /// The stderr of a real failed `cargo build` of the fixture
    /// `examples/fixtures/publish-report-broken-rust` (CLOACINA-T-1508): 118
    /// `Compiling` lines, then the error.
    const FAILED_BUILD_STDERR: &str = include_str!("../tests/fixtures/cargo-build-failed.stderr");

    fn compiling_lines(text: &str) -> usize {
        text.lines()
            .filter(|l| l.trim_start().starts_with("Compiling "))
            .count()
    }

    /// CLOACINA-T-1508: the build error of a real failed build keeps the
    /// error block and leaves out each `Compiling` line, with a count.
    #[test]
    fn a_failed_build_keeps_the_error_and_leaves_out_progress_lines() {
        let before = format!("cargo build failed:\n{FAILED_BUILD_STDERR}");
        let after = cargo_build_failure_text(FAILED_BUILD_STDERR, 64 * 1024);
        println!("--- before ({} bytes) ---\n{before}", before.len());
        println!("--- after ({} bytes) ---\n{after}", after.len());

        assert_eq!(compiling_lines(&before), 118);
        assert_eq!(compiling_lines(&after), 0);
        assert!(after.starts_with("cargo build failed:\n... 118 progress lines left out\n"));
        assert!(after.contains(
            "error[E0425]: cannot find function `publish_report_total_that_does_not_exist` \
             in this scope\n  --> src/lib.rs:42:21\n   |\n42 |"
        ));
        assert!(
            after.contains("For more information about this error, try `rustc --explain E0425`.")
        );
        assert!(after.trim_end().ends_with(
            "error: could not compile `publish-report-rust` (lib) due to 1 previous error"
        ));
    }

    /// CLOACINA-T-1508: each line that is not a known progress line stays,
    /// warning blocks too. A word such as `Compiling` inside a block stays.
    #[test]
    fn the_filter_keeps_every_line_that_is_not_a_progress_line() {
        let stderr = "    Updating crates.io index\n\
                      \x20    Locking 3 packages to latest compatible versions\n\
                      \x20     Adding serde v1.0.0 (available: v1.0.1)\n\
                      \x20Downloading crates ...\n\
                      \x20 Downloaded serde v1.0.0\n\
                      \x20   Checking serde v1.0.0\n\
                      \x20      Fresh libc v0.2.0\n\
                      \x20  Compiling demo v0.1.0 (/build/demo)\n\
                      warning: demo@0.1.0:    Compiling the schema\n\
                      warning: unused variable: `x`\n\
                      \x20--> src/lib.rs:2:9\n\
                      \x20 |\n\
                      2 |     let x = \"   Compiling\";\n\
                      \x20 |         ^ help: prefix it with an underscore: `_x`\n\
                      \n\
                      error[E0308]: mismatched types\n\
                      \x20--> src/lib.rs:3:5\n\
                      Compiling at column 0 is not cargo's\n\
                      error: could not compile `demo` (lib) due to 1 previous error; 1 warning emitted\n";
        let after = cargo_build_failure_text(stderr, 64 * 1024);
        let expected = "cargo build failed:\n\
                        ... 8 progress lines left out\n\
                        warning: demo@0.1.0:    Compiling the schema\n\
                        warning: unused variable: `x`\n\
                        \x20--> src/lib.rs:2:9\n\
                        \x20 |\n\
                        2 |     let x = \"   Compiling\";\n\
                        \x20 |         ^ help: prefix it with an underscore: `_x`\n\
                        \n\
                        error[E0308]: mismatched types\n\
                        \x20--> src/lib.rs:3:5\n\
                        Compiling at column 0 is not cargo's\n\
                        error: could not compile `demo` (lib) due to 1 previous error; 1 warning emitted\n";
        assert_eq!(after, expected);
    }

    /// CLOACINA-T-1508: with no error block (a signal stopped cargo, for example)
    /// the build error is the end of the output, as before.
    #[test]
    fn with_no_error_block_the_output_is_kept_as_it_is() {
        let stderr = "   Compiling serde v1.0.0\n   Compiling demo v0.1.0 (/build/demo)\n\
                      warning: build failed, waiting for other jobs to finish...\n";
        let after = cargo_build_failure_text(stderr, 64 * 1024);
        assert_eq!(after, format!("cargo build failed:\n{stderr}"));
    }

    /// CLOACINA-T-1508: the build error stays in the size cap, cut on a
    /// character boundary. The head and the count stay; the end of the
    /// output stays.
    #[test]
    fn the_build_error_stays_in_the_size_cap() {
        let max = 64 * 1024;
        let mut stderr = String::new();
        for i in 0..500 {
            stderr.push_str(&format!("   Compiling crate{i} v1.0.0\n"));
        }
        stderr.push_str("error[E0308]: mismatched types\n");
        // A three-byte character on each line, so a byte cut can fall
        // inside one.
        for i in 0..3000 {
            stderr.push_str(&format!("  = note: line {i} \u{2026} of the error block\n"));
        }
        stderr.push_str("error: could not compile `demo` (lib) due to 1 previous error\n");
        let after = cargo_build_failure_text(&stderr, max);
        assert!(after.len() <= max, "{} > {max}", after.len());
        assert!(after.starts_with("cargo build failed:\n... 500 progress lines left out\n"));
        assert!(after.ends_with("error: could not compile `demo` (lib) due to 1 previous error\n"));
        assert_eq!(compiling_lines(&after), 0);
    }

    /// CLOACINA-T-0957: a minimal package gets the cdylib crate-type and the
    /// `packaged` feature. The function parses the manifest as a document,
    /// because toml 1.x reads `str::parse::<Value>` as a single value. That
    /// parse must not make the function do nothing.
    #[test]
    fn ensure_build_wiring_injects_crate_type_and_packaged_feature() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"minimal\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nserde_json = \"1.0\"\n",
        )
        .expect("write Cargo.toml");

        ensure_build_wiring(tmp.path());

        let doc: toml::Table = std::fs::read_to_string(tmp.path().join("Cargo.toml"))
            .expect("read Cargo.toml")
            .parse()
            .expect("valid TOML");
        let crate_type = doc["lib"]["crate-type"].as_array().expect("crate-type");
        assert!(crate_type.iter().any(|v| v.as_str() == Some("cdylib")));
        assert!(doc["features"].get("packaged").is_some());
        assert_eq!(doc["dependencies"]["serde_json"].as_str(), Some("1.0"));
    }

    /// Make a minimal cargo package with a `build.rs` that sleeps for
    /// `sleep_secs` seconds. The library is an empty cdylib. The build script
    /// is the slow part. It returns the package directory.
    fn synthetic_sleeper_package(work: &Path, sleep_secs: u64) -> PathBuf {
        let pkg = work.join("t0573-sleeper");
        std::fs::create_dir_all(pkg.join("src")).expect("mkdir src");
        std::fs::write(
            pkg.join("Cargo.toml"),
            "[package]\n\
             name = \"t0573-sleeper\"\n\
             version = \"0.0.0\"\n\
             edition = \"2024\"\n\
             \n\
             [lib]\n\
             crate-type = [\"cdylib\"]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(pkg.join("src/lib.rs"), "").expect("write src/lib.rs");
        std::fs::write(
            pkg.join("build.rs"),
            format!(
                "fn main() {{\n    \
                     std::thread::sleep(std::time::Duration::from_secs({sleep_secs}));\n\
                 }}\n"
            ),
        )
        .expect("write build.rs");
        pkg
    }

    fn test_config(home: &Path, build_timeout: Duration) -> CompilerConfig {
        CompilerConfig {
            home: home.to_path_buf(),
            bind: "127.0.0.1:0".parse::<SocketAddr>().expect("parse bind"),
            metrics_bind: None,
            database_url: "unused-in-this-test".to_string(),
            verbose: false,
            poll_interval: Duration::from_secs(1),
            heartbeat_interval: Duration::from_secs(5),
            stale_threshold: Duration::from_secs(30),
            sweep_interval: Duration::from_secs(15),
            cargo_flags: vec!["build".to_string()],
            tmp_root: None,
            cargo_target_dir: Some(home.join("target")),
            build_timeout,
            vendor_dir: None,
            dev_workspace: None,
            allow_local_paths: Vec::new(),
            // Generous rlimits for the regular tests so a normal cargo
            // build never trips them; rlimit-specific tests override the
            // relevant field explicitly.
            build_rlimits: BuildRlimits {
                cpu_s: 600,
                mem_bytes: 8 * 1024 * 1024 * 1024,
                files: 4096,
                procs: 4096,
            },
            compiler_instance_id: UniversalUuid::new_v4(),
            log_retention_days: 7,
            tenant_schema: None,
            build_target: None,
            build_target_package: None,
            python: Default::default(),
            describe_timeout: Duration::from_secs(60),
            describe_program: None,
            sccache_env: Vec::new(),
            fetched: None,
            builder_key: None,
        }
    }

    /// CLOACINA-T-0573: a build with a `build.rs` that passes
    /// `--build-timeout-s` returns `BuildError::TimedOut` in a bounded time.
    ///
    /// The test sets `build_timeout = 5s`, and `build.rs` sleeps for 60s. The
    /// timeout can fire while cargo starts, while it compiles `build.rs`, or
    /// while `build.rs` sleeps. The result is the same each time. Cargo gets
    /// SIGKILL, the drains finish, and `TimedOut` comes back in bounded time.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[tokio::test]
    #[serial_test::serial]
    async fn cargo_build_returns_timed_out_when_build_rs_sleeps_past_timeout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let package = synthetic_sleeper_package(tmp.path(), 60);
        let config = test_config(tmp.path(), Duration::from_secs(5));

        let started = Instant::now();
        let result = cargo_build(uuid::Uuid::new_v4(), &package, &config).await;
        let elapsed = started.elapsed();

        // Wall-clock must be bounded by build_timeout + a tolerance for the
        // SIGKILL + reap + drain steps. If the kill path is wrong (e.g. we
        // leak the child or fail to reap), this assertion catches it.
        assert!(
            elapsed < Duration::from_secs(20),
            "cargo_build hung past the configured 5s timeout (elapsed = {elapsed:?})"
        );

        match result {
            Err(BuildError::TimedOut { elapsed: reported }) => {
                // Reported elapsed should be in the same ballpark as the
                // configured timeout — Instant::elapsed inside cargo_build
                // measures from spawn to the timeout firing.
                assert!(
                    reported >= Duration::from_secs(4) && reported < Duration::from_secs(20),
                    "reported elapsed {reported:?} not in [4s, 20s)"
                );
            }
            other => panic!("expected BuildError::TimedOut, got {other:?}"),
        }
    }

    /// Make a cargo package with no dependencies. Its library does not
    /// compile without the `packaged` feature. `features` is the
    /// `[features]` table of the manifest, or empty for none.
    fn packaged_probe_package(work: &Path, features: &str) -> PathBuf {
        let pkg = work.join("t1502-probe");
        std::fs::create_dir_all(pkg.join("src")).expect("mkdir src");
        std::fs::write(
            pkg.join("Cargo.toml"),
            format!(
                "[package]\nname = \"t1502-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
                 {features}"
            ),
        )
        .expect("write Cargo.toml");
        std::fs::write(
            pkg.join("src/lib.rs"),
            "#[cfg(not(feature = \"packaged\"))]\n\
             compile_error!(\"the packaged feature is off\");\n",
        )
        .expect("write src/lib.rs");
        pkg
    }

    /// CLOACINA-T-1502: the build turns on the `packaged` feature. The
    /// package does not declare the feature, so the compiler adds it.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[tokio::test]
    #[serial_test::serial]
    async fn cargo_build_turns_on_the_packaged_feature() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let package = packaged_probe_package(tmp.path(), "");
        let config = test_config(tmp.path(), Duration::from_secs(300));

        let result = cargo_build(uuid::Uuid::new_v4(), &package, &config).await;

        assert!(result.is_ok(), "build failed: {:?}", result.err());
    }

    /// CLOACINA-T-1502: a package that turns `packaged` on by default still
    /// builds. An operator flag `--features packaged` is also accepted.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[tokio::test]
    #[serial_test::serial]
    async fn cargo_build_accepts_packaged_already_on() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let package = packaged_probe_package(
            tmp.path(),
            "[features]\ndefault = [\"packaged\"]\npackaged = []\n",
        );
        let mut config = test_config(tmp.path(), Duration::from_secs(300));
        config
            .cargo_flags
            .extend(["--features".to_string(), "packaged".to_string()]);

        let result = cargo_build(uuid::Uuid::new_v4(), &package, &config).await;

        assert!(result.is_ok(), "build failed: {:?}", result.err());
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1759: builds that share a target folder
    // -----------------------------------------------------------------------

    /// Make the package `t1759-probe` 0.0.0, in a folder of its own. Its
    /// library holds the text `t1759 source <mark>`.
    fn marked_package(work: &Path, mark: &str) -> PathBuf {
        let pkg = work.join(mark).join("t1759-probe");
        std::fs::create_dir_all(pkg.join("src")).expect("mkdir src");
        std::fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"t1759-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        )
        .expect("write Cargo.toml");
        let text = format!("t1759 source {mark}");
        std::fs::write(
            pkg.join("src/lib.rs"),
            format!(
                "#[unsafe(no_mangle)]\npub static T1759_MARK: [u8; {}] = *b\"{text}\";\n",
                text.len()
            ),
        )
        .expect("write src/lib.rs");
        pkg
    }

    /// True when the library holds the text of the source `mark`.
    fn holds_mark(library: &[u8], mark: &str) -> bool {
        let text = format!("t1759 source {mark}");
        library.windows(text.len()).any(|w| w == text.as_bytes())
    }

    /// CLOACINA-T-1759: two builds share a target folder and run at the same
    /// time. Their packages have one name, one version and different source.
    /// Each build gives the library of its own source.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial]
    async fn builds_that_share_a_target_folder_keep_their_own_library() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = test_config(tmp.path(), Duration::from_secs(300));
        for round in 0..3 {
            let marks = [format!("left-{round}"), format!("right-{round}")];
            let [left, right] = marks.each_ref().map(|m| marked_package(tmp.path(), m));
            let (left, right) = tokio::join!(
                cargo_build(uuid::Uuid::new_v4(), &left, &config),
                cargo_build(uuid::Uuid::new_v4(), &right, &config),
            );
            for (built, mark) in [left, right].into_iter().zip(&marks) {
                let library = built.expect("the build ends well").artifact;
                assert!(
                    holds_mark(&library, mark),
                    "the build of {mark} gave the library of the other build"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1493: `--locked` keeps the lock of the package
    // -----------------------------------------------------------------------

    /// The lock of `locked_probe_package`: it names `t1493-dep` 0.1.0.
    const LOCK_WITH_DEP_0_1_0: &str = "version = 4\n\n\
        [[package]]\nname = \"t1493-dep\"\nversion = \"0.1.0\"\n\n\
        [[package]]\nname = \"t1493-probe\"\nversion = \"0.0.0\"\n\
        dependencies = [\n \"t1493-dep\",\n]\n";

    /// Make a package with a path dependency `t1493-dep` of version
    /// `dep_version`. A path dependency needs no registry. With `lock`, the
    /// package has [`LOCK_WITH_DEP_0_1_0`]: it agrees with the manifest only
    /// when `dep_version` is `0.1.0`.
    fn locked_probe_package(work: &Path, dep_version: &str, lock: bool) -> PathBuf {
        let dep = work.join("t1493-dep");
        std::fs::create_dir_all(dep.join("src")).expect("mkdir dep/src");
        std::fs::write(
            dep.join("Cargo.toml"),
            format!(
                "[package]\nname = \"t1493-dep\"\nversion = \"{dep_version}\"\n\
                 edition = \"2024\"\n"
            ),
        )
        .expect("write dep/Cargo.toml");
        std::fs::write(dep.join("src/lib.rs"), "").expect("write dep/src/lib.rs");

        let pkg = work.join("t1493-probe");
        std::fs::create_dir_all(pkg.join("src")).expect("mkdir src");
        std::fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"t1493-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nt1493-dep = { path = \"../t1493-dep\" }\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(pkg.join("src/lib.rs"), "").expect("write src/lib.rs");
        if lock {
            std::fs::write(pkg.join("Cargo.lock"), LOCK_WITH_DEP_0_1_0).expect("write Cargo.lock");
        }
        pkg
    }

    /// The default flags of the Helm chart: a release build with `--locked`.
    fn locked_config(home: &Path) -> CompilerConfig {
        let mut config = test_config(home, Duration::from_secs(300));
        config.cargo_flags = ["build", "--release", "--lib", "--locked"]
            .map(String::from)
            .to_vec();
        config
    }

    /// CLOACINA-T-1493: with `--locked`, a lock that does not agree with the
    /// manifest fails the build with a clear message. The compiler does not
    /// write the lock.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[tokio::test]
    #[serial_test::serial]
    async fn a_stale_lock_fails_the_build_under_locked() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let package = locked_probe_package(tmp.path(), "0.2.0", true);
        let config = locked_config(tmp.path());

        let result = cargo_build(uuid::Uuid::new_v4(), &package, &config).await;

        match result {
            Err(BuildError::Failed { reason, .. }) => {
                assert!(
                    reason.starts_with(
                        "Cargo.lock of the package does not agree with its Cargo.toml"
                    ),
                    "unexpected reason: {reason}"
                );
                assert!(
                    reason.contains("--locked was passed"),
                    "no cargo error: {reason}"
                );
            }
            Err(other) => panic!("expected BuildError::Failed, got {other:?}"),
            Ok(_) => panic!("a stale lock built under --locked"),
        }
        let lock = std::fs::read_to_string(package.join("Cargo.lock")).expect("read Cargo.lock");
        assert_eq!(lock, LOCK_WITH_DEP_0_1_0, "the compiler wrote the lock");
    }

    /// CLOACINA-T-1493: with `--locked`, a lock that agrees with the manifest
    /// builds.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[tokio::test]
    #[serial_test::serial]
    async fn a_matching_lock_builds_under_locked() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let package = locked_probe_package(tmp.path(), "0.1.0", true);
        let config = locked_config(tmp.path());

        let result = cargo_build(uuid::Uuid::new_v4(), &package, &config).await;

        assert!(result.is_ok(), "build failed: {:?}", result.err());
    }

    /// CLOACINA-T-1493: with `--locked`, a package with no `Cargo.lock` still
    /// builds: the fetch writes the lock.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[tokio::test]
    #[serial_test::serial]
    async fn a_package_without_a_lock_builds_under_locked() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let package = locked_probe_package(tmp.path(), "0.2.0", false);
        let config = locked_config(tmp.path());

        let result = cargo_build(uuid::Uuid::new_v4(), &package, &config).await;

        assert!(result.is_ok(), "build failed: {:?}", result.err());
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0918 / CLOACINA-T-1054: every child's environment and limits
    // -----------------------------------------------------------------------

    /// Print the environment of a child. This function makes the child as the
    /// build path makes its cargo children, with `env` in place of `cargo`.
    async fn child_env(policy: &ChildPolicy, step: ChildStep) -> String {
        let mut cmd = tokio::process::Command::from(build_child_command("env", policy, step));
        let out = cmd.output().await.expect("spawn `env`");
        assert!(out.status.success(), "`env` exited nonzero");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn has_var(printed: &str, key: &str) -> bool {
        let prefix = format!("{key}=");
        printed.lines().any(|l| l.starts_with(&prefix))
    }

    /// CLOACINA-T-1498: `RLIMIT_NPROC` counts every task of the uid on the
    /// host, also those of other pods. While the uid holds more tasks than
    /// the old default of 256, a build child with the default limit still
    /// starts a process. Linux only, and only as a user other than root: the
    /// kernel does not apply the limit to root.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_build_child_starts_processes_while_the_uid_holds_many_tasks() {
        use crate::config::DEFAULT_BUILD_RLIMIT_PROCS;

        // The threads of other pods, as threads of this uid. Each waits for
        // the read lock until the write guard drops.
        let gate = std::sync::Arc::new(std::sync::RwLock::new(()));
        let closed = gate.write().expect("gate");
        let held: Vec<_> = (0..400)
            .map(|_| {
                let gate = gate.clone();
                std::thread::Builder::new()
                    .stack_size(64 * 1024)
                    .spawn(move || drop(gate.read()))
                    .expect("start a held thread")
            })
            .collect();

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), Duration::from_secs(30));
        config.build_rlimits.procs = DEFAULT_BUILD_RLIMIT_PROCS;
        let policy = child_policy(&config);
        let mut cmd = build_child_command("sh", &policy, ChildStep::Build);
        cmd.args(["-c", "sleep 0 & wait $!"]);
        let out = cloacina::packaging::build_child::run_build_child(cmd, &policy, true);

        drop(closed);
        for thread in held {
            thread.join().expect("join a held thread");
        }

        let out = out.expect("the build child starts");
        assert!(
            out.status.success(),
            "the build child could not start a process: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// CLOACINA-T-1484 (REQ-006): after the fetch container, each child of
    /// the build gets the index of each registry and the cargo home that the
    /// fetch filled. It gets no credential: no token, no git or SSH setting,
    /// no Python index.
    #[tokio::test]
    #[serial_test::serial]
    async fn after_the_fetch_the_build_children_get_no_credential() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cargo_home = tmp.path().join("fetch/cargo-home");
        let config = test_config(tmp.path(), Duration::from_secs(30)).with_handoff(
            crate::sources::Handoff {
                registries: [(
                    "corp-reg".to_string(),
                    "sparse+https://cargo.example.com/index/".to_string(),
                )]
                .into(),
                python_index_url: Some("https://pypi.example.com/simple".to_string()),
                cargo_home: Some(cargo_home.clone()),
                ..Default::default()
            },
        );
        for (policy, step) in [
            (child_policy(&config), ChildStep::Resolve),
            (build_child_policy(&config), ChildStep::Build),
            (provider_child_policy(&config), ChildStep::Build),
        ] {
            let printed = child_env(&policy, step).await;
            assert!(
                printed.contains(
                    "CARGO_REGISTRIES_CORP_REG_INDEX=sparse+https://cargo.example.com/index/"
                ),
                "{printed}"
            );
            assert!(
                printed.contains(&format!("CARGO_HOME={}", cargo_home.display())),
                "{printed}"
            );
            for name in [
                "CARGO_REGISTRIES_CORP_REG_TOKEN",
                "CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS",
                "GIT_CONFIG_GLOBAL",
                "UV_DEFAULT_INDEX",
            ] {
                assert!(!has_var(&printed, name), "{name} in {step:?}:\n{printed}");
            }
        }
    }

    /// No child of a build sees the variables of the compiler: not the fetch,
    /// not the build, not the children of provider bundling. `PATH` passes.
    #[tokio::test]
    #[serial_test::serial]
    async fn no_build_child_sees_the_compiler_environment() {
        let secrets = [
            ("DATABASE_URL", "postgres://user:secret@host/db"),
            ("CLOACINA_DATABASE_URL", "postgres://user:secret@host/db"),
            ("CLOACINA_T_1054_MARKER", "compiler-only"),
        ];
        for (k, v) in secrets {
            // SAFETY: serial test; no other thread of this test reads the env.
            unsafe { std::env::set_var(k, v) };
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), Duration::from_secs(30));
        config.database_url = "postgres://user:config-secret@host/db".to_string();
        let children = [
            ("cargo fetch", child_policy(&config), ChildStep::Resolve),
            ("cargo build", child_policy(&config), ChildStep::Build),
            (
                "cargo metadata (providers)",
                provider_child_policy(&config),
                ChildStep::Resolve,
            ),
            (
                "provider build and manifest binary",
                provider_child_policy(&config),
                ChildStep::Build,
            ),
        ];
        for (what, policy, step) in &children {
            let printed = child_env(policy, *step).await;
            for (k, _) in secrets {
                assert!(!has_var(&printed, k), "{k} reached {what}:\n{printed}");
            }
            assert!(
                !printed.contains("secret"),
                "a secret value reached {what}:\n{printed}"
            );
            assert!(
                has_var(&printed, "PATH"),
                "PATH must pass through to {what}:\n{printed}"
            );
            assert!(policy.is_confined(), "{what} must be confined");
            assert_eq!(
                policy.timeout(),
                Some(config.build_timeout),
                "{what} must carry the build time limit"
            );
        }

        for (k, _) in secrets {
            // SAFETY: as above.
            unsafe { std::env::remove_var(k) };
        }
    }

    /// A variable on the allowlist in the parent environment passes to the
    /// child with no change.
    #[tokio::test]
    #[serial_test::serial]
    async fn compile_env_passes_allowlisted_vars_through() {
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::set_var("CARGO_PROFILE_DEV_DEBUG", "0") };

        let tmp = tempfile::tempdir().expect("tempdir");
        let config = test_config(tmp.path(), Duration::from_secs(30));
        let printed = child_env(&child_policy(&config), ChildStep::Build).await;
        assert!(
            printed.lines().any(|l| l == "CARGO_PROFILE_DEV_DEBUG=0"),
            "allowlisted CARGO_PROFILE_DEV_DEBUG must pass through:\n{printed}"
        );

        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::remove_var("CARGO_PROFILE_DEV_DEBUG") };
    }

    /// The jobs limit of a build Job pod (CLOACINA-T-1409) gets to each cargo
    /// child as a number. A variable that is not on the list still does not.
    #[tokio::test]
    #[serial_test::serial]
    async fn build_jobs_limit_reaches_every_cargo_child() {
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe {
            std::env::set_var("CARGO_BUILD_JOBS", "2");
            std::env::set_var("CLOACINA_T_1409_MARKER", "compiler-only");
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = test_config(tmp.path(), Duration::from_secs(30));
        let children = [
            child_env(&child_policy(&config), ChildStep::Resolve).await,
            child_env(&child_policy(&config), ChildStep::Build).await,
            child_env(&provider_child_policy(&config), ChildStep::Resolve).await,
            child_env(&provider_child_policy(&config), ChildStep::Build).await,
        ];

        // A value that is not a positive whole number is dropped.
        // SAFETY: as above.
        unsafe { std::env::set_var("CARGO_BUILD_JOBS", "2 --other") };
        let bad = child_env(&child_policy(&config), ChildStep::Build).await;
        // SAFETY: as above.
        unsafe {
            std::env::remove_var("CARGO_BUILD_JOBS");
            std::env::remove_var("CLOACINA_T_1409_MARKER");
        }

        for printed in &children {
            assert!(
                printed.lines().any(|l| l == "CARGO_BUILD_JOBS=2"),
                "CARGO_BUILD_JOBS must reach the child:\n{printed}"
            );
            assert!(!has_var(printed, "CLOACINA_T_1409_MARKER"), "{printed}");
        }
        assert!(!has_var(&bad, "CARGO_BUILD_JOBS"), "{bad}");
    }

    /// `--vendor-dir` gets to each child as `CARGO_HOME`. The provider
    /// children get the `CARGO_TARGET_DIR` of the compiler, by name.
    #[tokio::test]
    #[serial_test::serial]
    async fn vendor_dir_and_target_dir_reach_children_by_name() {
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::set_var("CARGO_TARGET_DIR", "/compiler/target") };
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), Duration::from_secs(30));
        config.vendor_dir = Some(PathBuf::from("/curated/cargo-home"));

        let build = child_env(&child_policy(&config), ChildStep::Build).await;
        let provider = child_env(&provider_child_policy(&config), ChildStep::Build).await;
        // SAFETY: as above.
        unsafe { std::env::remove_var("CARGO_TARGET_DIR") };

        for printed in [&build, &provider] {
            assert!(
                printed
                    .lines()
                    .any(|l| l == "CARGO_HOME=/curated/cargo-home"),
                "{printed}"
            );
        }
        assert!(!has_var(&build, "CARGO_TARGET_DIR"), "{build}");
        assert!(
            provider
                .lines()
                .any(|l| l == "CARGO_TARGET_DIR=/compiler/target"),
            "{provider}"
        );
    }

    /// CLOACINA-T-1411: with `--sccache`, the cargo build of the package gets
    /// the sccache variables by name. The fetch and the provider children do
    /// not. Without the flag, no child gets them, even when the compiler has
    /// them.
    #[tokio::test]
    #[serial_test::serial]
    async fn only_the_cargo_build_gets_the_sccache_variables_and_only_when_on() {
        let vars = [
            ("RUSTC_WRAPPER", "sccache"),
            ("SCCACHE_BUCKET", "build-cache"),
            ("SCCACHE_REGION", "auto"),
            ("SCCACHE_ENDPOINT", "https://s3.example.com"),
            ("SCCACHE_S3_KEY_PREFIX", "cloacina/acme"),
            ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
            ("AWS_SECRET_ACCESS_KEY", "sccache-secret"),
        ];
        for (k, v) in vars {
            // SAFETY: serial test; no other thread of this test reads the env.
            unsafe { std::env::set_var(k, v) };
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), Duration::from_secs(30));

        // Off: the compiler's own variables reach no child.
        for (what, printed) in [
            (
                "build",
                child_env(&build_child_policy(&config), ChildStep::Build).await,
            ),
            (
                "fetch",
                child_env(&child_policy(&config), ChildStep::Resolve).await,
            ),
        ] {
            for (k, _) in vars {
                assert!(
                    !has_var(&printed, k),
                    "{k} reached the {what} with sccache off"
                );
            }
        }

        // On: the build gets each one; the others get none.
        config.sccache_env =
            crate::config::sccache_child_env(|k| std::env::var(k).ok()).expect("sccache env");
        for (k, _) in vars {
            // SAFETY: as above. The child must get them from the config.
            unsafe { std::env::remove_var(k) };
        }
        let build = child_env(&build_child_policy(&config), ChildStep::Build).await;
        for (k, v) in vars {
            assert!(
                build.lines().any(|l| l == format!("{k}={v}")),
                "{k}: {build}"
            );
        }
        for (what, printed) in [
            (
                "fetch",
                child_env(&child_policy(&config), ChildStep::Resolve).await,
            ),
            (
                "provider build",
                child_env(&provider_child_policy(&config), ChildStep::Build).await,
            ),
        ] {
            assert!(
                !printed.contains("sccache"),
                "sccache reached the {what}: {printed}"
            );
            assert!(!has_var(&printed, "AWS_SECRET_ACCESS_KEY"), "{printed}");
        }
    }

    /// CLOACINA-T-1054: the compiler starts a process only through
    /// `build_child_command`. This is true in its own source and in the
    /// packaging code that it calls. It also calls no bundling entry that
    /// gives a child the environment of the compiler. A new call site fails
    /// this test.
    #[test]
    fn compiler_starts_no_process_outside_the_one_function() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let compiler_src = manifest.join("src");
        let packaging = manifest.join("../cloacina/src/packaging");

        let spawn = ["Command", "::", "new"].concat();
        // test_script.rs is test support (CLOACINA-T-1415): it is built
        // only for tests and starts the one child that writes a test script.
        let mut hits = source_lines_with(&compiler_src, &[spawn.as_str()], &["test_script.rs"]);
        hits.extend(source_lines_with(
            &packaging,
            &[spawn.as_str()],
            &["build_child.rs"],
        ));
        assert!(
            hits.is_empty(),
            "process started outside packaging/build_child.rs:\n{}",
            hits.join("\n")
        );

        // The entries below give their children the caller's whole environment.
        let open_entries: Vec<String> = [
            ["ChildPolicy::", "inherit"].concat(),
            ["pack_providers_from_specs", "("].concat(),
            ["bundle_providers", "("].concat(),
            ["resolve_provider_crate", "("].concat(),
            ["package_constructor_provider", "("].concat(),
        ]
        .into_iter()
        .collect();
        let needles: Vec<&str> = open_entries.iter().map(String::as_str).collect();
        let hits = source_lines_with(&compiler_src, &needles, &[]);
        assert!(
            hits.is_empty(),
            "the compiler calls a bundling entry with an inherited environment:\n{}",
            hits.join("\n")
        );
    }

    /// CLOACINA-T-1074: the compiler process opens no built library. Only the
    /// describe child does, and its code is in `describe.rs`. The compiler
    /// also does not call the registry entries that open a library in the
    /// calling process.
    #[test]
    fn compiler_opens_no_library_outside_the_describe_child() {
        let compiler_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let opens: Vec<String> = [
            ["load_", "library"].concat(),
            ["extract_", "metadata"].concat(),
            ["extract_", "graph_metadata"].concat(),
            ["extract_", "reactor_metadata"].concat(),
            ["extract_", "trigger_metadata"].concat(),
            ["extract_", "constructor_metadata"].concat(),
            ["extract_", "triggerless_graph_metadata"].concat(),
            ["describe_", "library"].concat(),
            ["PackageLoader", "::new"].concat(),
            ["TaskRegistrar", "::new"].concat(),
            ["mark_build_success", "("].concat(),
            ["mark_build_success_with_docs", "("].concat(),
            ["load_workflow_", "package"].concat(),
            ["load_cg_", "package"].concat(),
        ]
        .into_iter()
        .collect();
        let needles: Vec<&str> = opens.iter().map(String::as_str).collect();
        let hits = source_lines_with(&compiler_src, &needles, &["describe.rs"]);
        assert!(
            hits.is_empty(),
            "the compiler opens a library, or imports a package, outside describe.rs:\n{}",
            hits.join("\n")
        );

        // In describe.rs they are in the child's half only: after the line
        // that starts it.
        let text = std::fs::read_to_string(compiler_src.join("describe.rs")).expect("describe.rs");
        let child_half = text
            .find("// The child's half")
            .expect("describe.rs marks the child's half");
        for needle in &needles {
            let in_parent_half = text[..child_half]
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .any(|l| l.contains(needle));
            assert!(
                !in_parent_half,
                "`{needle}` is in the compiler's half of describe.rs"
            );
        }
    }

    /// Lines of the `.rs` files under `dir` (recursive) that hold one of
    /// `needles`. Comment lines do not count. The function does not read the
    /// files that `skip` names.
    fn source_lines_with(dir: &Path, needles: &[&str], skip: &[&str]) -> Vec<String> {
        let mut hits = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        let mut files = 0;
        while let Some(d) = stack.pop() {
            let entries =
                std::fs::read_dir(&d).unwrap_or_else(|e| panic!("read dir {}: {e}", d.display()));
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !name.ends_with(".rs") || skip.contains(&name) {
                    continue;
                }
                files += 1;
                let text = std::fs::read_to_string(&path).expect("read source");
                for (i, line) in text.lines().enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    if needles.iter().any(|n| line.contains(n)) {
                        hits.push(format!("{}:{}: {}", path.display(), i + 1, line.trim()));
                    }
                }
            }
        }
        assert!(files > 0, "no source read under {}", dir.display());
        hits
    }

    /// The compiler kills a `cargo fetch` that runs past `--build-timeout-s`,
    /// and the build fails. The "cargo" here is a script that sleeps. The
    /// fetch child finds it first on `PATH`, which the allowlist passes.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn cargo_fetch_past_the_time_limit_is_killed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).expect("mkdir bin");
        let fake = bin.join("cargo");
        crate::test_script::write_script(&fake, "#!/bin/sh\nsleep 30\n");

        let old_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin.clone()];
        paths.extend(std::env::split_paths(&old_path));
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::set_var("PATH", std::env::join_paths(paths).expect("join PATH")) };

        let config = test_config(tmp.path(), Duration::from_secs(1));
        let started = Instant::now();
        let result = run_cargo_fetch(
            uuid::Uuid::new_v4(),
            tmp.path(),
            &child_policy(&config),
            config.build_timeout,
            FetchMode {
                offline: false,
                locked: false,
            },
            None,
        )
        .await;
        let elapsed = started.elapsed();

        // SAFETY: as above.
        unsafe { std::env::set_var("PATH", old_path) };

        let err = result.expect_err("a sleeping fetch must fail");
        assert!(
            format!("{err:?}").contains("timed out"),
            "expected a time-out, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(15),
            "the kill took {elapsed:?}"
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0574: offline-failure classifier
    // -----------------------------------------------------------------------

    #[test]
    fn classify_offline_failure_extracts_single_missing_crate() {
        let stderr = "\
error: no matching package named `unobtanium` found\n\
location searched: registry `crates-io`\n\
required by package `t0574-victim v0.0.0 (/tmp/t0574)`\n";
        let msg = classify_offline_failure(stderr).expect("should classify");
        assert!(
            msg.contains("unobtanium"),
            "classifier output should name the missing crate, got: {msg}"
        );
        assert!(
            msg.starts_with("dependencies not available offline:"),
            "should use the canonical missing-deps preamble, got: {msg}"
        );
    }

    #[test]
    fn classify_offline_failure_aggregates_multiple_missing_crates() {
        let stderr = "\
error: no matching package named `alpha` found\n\
required by package `victim v0.0.0`\n\
error: no matching package named `beta` found\n\
required by package `victim v0.0.0`\n";
        let msg = classify_offline_failure(stderr).expect("should classify");
        assert!(msg.contains("alpha"), "should name alpha, got: {msg}");
        assert!(msg.contains("beta"), "should name beta, got: {msg}");
    }

    #[test]
    fn classify_offline_failure_dedupes_repeated_missing_crate_mentions() {
        let stderr = "\
error: no matching package named `alpha` found\n\
error: no matching package named `alpha` found\n";
        let msg = classify_offline_failure(stderr).expect("should classify");
        // The crate should appear exactly once in the joined output (`, alpha`
        // would indicate a duplicate after the first).
        let occurrences = msg.matches("alpha").count();
        assert_eq!(occurrences, 1, "alpha should appear once, got: {msg}");
    }

    #[test]
    fn classify_offline_failure_recognizes_missing_lockfile() {
        // The words of cargo 1.100.
        let stderr = "\
error: cannot create the lock file /tmp/t0574/Cargo.lock because --frozen was passed to prevent this\n";
        let msg = classify_offline_failure(stderr).expect("should classify");
        assert!(
            msg.starts_with("Cargo.lock is missing"),
            "should say the lock is missing, got: {msg}"
        );
        assert!(
            msg.contains("--frozen"),
            "should mention --frozen, got: {msg}"
        );
    }

    /// CLOACINA-T-1493: the words of cargo 1.100 for a stale lock, under
    /// `--frozen` and under `--locked`.
    #[test]
    fn classify_offline_failure_recognizes_a_stale_lock() {
        for flag in ["--frozen", "--locked"] {
            let stderr = format!(
                "error: cannot update the lock file /tmp/t1493/Cargo.lock because {flag} was passed to prevent this\n"
            );
            let msg = classify_offline_failure(&stderr).expect("should classify");
            assert!(
                msg.starts_with("Cargo.lock of the package does not agree with its Cargo.toml"),
                "{flag}: got {msg}"
            );
        }
    }

    #[test]
    fn classify_offline_failure_recognizes_git_dep_offline() {
        let stderr = "\
error: failed to load source for dependency `mygit`\n\
Caused by:\n  attempting to make an HTTP request, but --offline was specified\n";
        let msg = classify_offline_failure(stderr).expect("should classify");
        assert!(
            msg.to_lowercase().contains("git"),
            "should mention git, got: {msg}"
        );
        assert!(
            msg.contains("--vendor-dir"),
            "should point at --vendor-dir, got: {msg}"
        );
    }

    #[test]
    fn classify_offline_failure_returns_none_for_unrelated_stderr() {
        // A regular compile error should not be misclassified as an
        // offline-failure — the caller falls back to the raw stderr tail.
        let stderr = "error[E0425]: cannot find value `foo` in this scope\n";
        assert!(classify_offline_failure(stderr).is_none());
    }

    /// CLOACINA-T-1625: the reason of a build that hit the memory limit names
    /// the limit and its flag. Another reason stays as it is.
    #[test]
    fn a_reason_with_no_memory_names_the_limit() {
        for text in [
            "= note: failed to mmap file: Cannot allocate memory (os error 12)",
            "wasm backend error: mmap failed to reserve 0x104000000 bytes",
            "memory allocation of 8589934592 bytes failed",
        ] {
            let named = with_memory_limit(text.to_string(), 8 << 30);
            assert!(named.contains("is 8G, from --build-rlimit-mem"), "{named}");
            assert!(named.ends_with(text), "{named}");
        }
        assert!(with_memory_limit("MemoryError".into(), 954 << 20).contains("is 954M,"));
        assert!(with_memory_limit("MemoryError".into(), 1025).contains("is 1025,"));
        let other = "error[E0308]: mismatched types".to_string();
        assert_eq!(with_memory_limit(other.clone(), 8 << 30), other);
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0575: setrlimit kills a build that overshoots its limits
    // -----------------------------------------------------------------------

    /// A `build.rs` that tries to allocate 8 GiB. Under RLIMIT_AS=2 GiB,
    /// the allocation stops the build.rs process. Cargo sees the failure of
    /// the build script and exits non-zero.
    #[cfg(target_os = "linux")]
    fn synthetic_memory_hog_package(work: &Path) -> PathBuf {
        let pkg = work.join("t0575-memhog");
        std::fs::create_dir_all(pkg.join("src")).expect("mkdir src");
        std::fs::write(
            pkg.join("Cargo.toml"),
            "[package]\n\
             name = \"t0575-memhog\"\n\
             version = \"0.0.0\"\n\
             edition = \"2024\"\n\
             \n\
             [lib]\n\
             crate-type = [\"cdylib\"]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(pkg.join("src/lib.rs"), "").expect("write src/lib.rs");
        std::fs::write(
            pkg.join("build.rs"),
            "fn main() {\n    \
                 // Try to reserve 8 GiB. With RLIMIT_AS well below this,\n    \
                 // the allocation aborts the process before main returns.\n    \
                 let big: Vec<u8> = vec![0u8; 8 * 1024 * 1024 * 1024];\n    \
                 // Touch a byte so the optimizer can't elide the alloc.\n    \
                 std::hint::black_box(&big[0]);\n\
             }\n",
        )
        .expect("write build.rs");
        pkg
    }

    /// CLOACINA-T-0575 (Linux only): the kernel kills a build with a `build.rs`
    /// that allocates past `RLIMIT_AS`. `cargo_build` gives
    /// `BuildError::Failed`. It does not give `TimedOut`, because the build
    /// stays far below the wall-clock limit.
    ///
    /// The test sets RLIMIT_AS to 2 GiB, which is enough for `cargo` and `rustc`. The build script tries an 8 GiB
    /// allocation. On Linux the kernel refuses it, glibc aborts, and cargo
    /// exits non-zero.
    ///
    /// Serial: another test of this module puts a stand-in `cargo` on `PATH`.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial]
    async fn cargo_build_fails_when_build_rs_overshoots_rlimit_as() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let package = synthetic_memory_hog_package(tmp.path());
        let mut config = test_config(tmp.path(), Duration::from_secs(60));
        // 2 GiB — well under the 8 GiB the build.rs wants. Keep CPU and
        // other limits generous so we only test the AS dimension.
        config.build_rlimits.mem_bytes = 2 * 1024 * 1024 * 1024;

        let started = std::time::Instant::now();
        let result = cargo_build(uuid::Uuid::new_v4(), &package, &config).await;
        let elapsed = started.elapsed();

        // The build should fail fast — well under the 60s wall-clock
        // budget. If we exceed 30s the test is suspicious (kernel didn't
        // enforce the limit, or pre_exec isn't actually wired).
        assert!(
            elapsed < Duration::from_secs(30),
            "build did not fail fast under RLIMIT_AS (elapsed = {elapsed:?})"
        );

        match result {
            // CLOACINA-T-1625: the error of a real process that hits the limit
            // names the limit and its flag.
            Err(BuildError::Failed { reason, .. }) => {
                let named = name_memory_limit(reason, &config);
                assert!(named.contains("is 2G, from --build-rlimit-mem"), "{named}");
                assert!(named.contains("memory allocation of"), "{named}");
            }
            Err(BuildError::TimedOut { .. }) => {
                panic!("RLIMIT_AS overshoot reported as TimedOut; kernel didn't enforce")
            }
            Ok(_) => panic!("RLIMIT_AS=2GiB should have aborted an 8 GiB allocation"),
        }
    }
}
