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

//! The describe step: a child process reads the metadata of a built package
//! (CLOACINA-T-1074, CLOACINA-A-0019 decision 6).
//!
//! The metadata of a package is in its code. To open a Rust library runs its
//! load-time code, and to import a Python package runs the module. The
//! compiler process holds a database URL, so it does neither. It starts a
//! child. The child reads the metadata and writes one [`PackageDescription`]
//! document to a file. Then the compiler stores the document.
//!
//! This file has two halves:
//!
//! - [`describe`], the half of the compiler: it writes the inputs into the
//!   scratch folder of the build, starts the child and reads the document.
//! - [`run_child`], the half of the child: what `cloacina-compiler describe …`
//!   runs.
//!
//! The child is the compiler binary, started again in describe mode. So it
//! opens a library with the same fidius version and build profile as the
//! build of the library. It is a build child, as `cargo` and `uv` are.
//! `cloacina::packaging::build_child::build_child_command` makes it with a
//! confined policy. So it gets a cleared environment (no database URL), its
//! own process group, the resource limits and the time limit
//! `--describe-timeout-s`.
//!
//! The document goes to a file, not to the stdout of the child, because the
//! code of the package can print.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cloacina::packaging::build_child::{
    ChildError, ChildPolicy, ChildStep, build_child_command, run_build_child,
};
use cloacina::registry::loader::extra_ca;
use cloacina::registry::package_description::PackageDescription;

use crate::config::CompilerConfig;

/// The first argument that puts the compiler binary in describe mode.
pub const DESCRIBE_MODE: &str = "describe";

/// The tenant under which the child registers a Python package. The document
/// holds no tenant: task ids are local, and templates keep `{tenant}`.
const DESCRIBE_TENANT: &str = "public";

/// The maximum length of the stderr of the child in an error.
const MAX_ERR: usize = 16 * 1024;

/// What the child reads.
pub(crate) enum DescribeInput<'a> {
    /// A built Rust library.
    Rust {
        /// The bytes of the cdylib.
        library: &'a [u8],
        /// The bundled constructor providers of the package: name and
        /// archive.
        providers: &'a [(String, Vec<u8>)],
    },
    /// A Python package.
    Python {
        /// The uploaded archive.
        archive: &'a [u8],
        /// The vendored dependencies for the platform of the compiler, when
        /// the registry holds a set for it.
        vendored_set: Option<&'a [u8]>,
        /// The bundled constructor providers of the package: name and
        /// archive.
        providers: &'a [(String, Vec<u8>)],
        /// The package is a new version: see [`refuse_workflow_builders`].
        new_version: bool,
    },
}

/// The confined policy of the describe child: the resource limits of the
/// compiler and the describe time limit. The memory limit is on the writable
/// memory of the child, not on its address space (CLOACINA-T-1625). The import
/// of a Python package can start WASM guests of its providers. The policy passes only two
/// variables by name. One is the unpack limit, when the compiler does not use
/// the default. The other is the path of the file of extra CA certificates,
/// when the compiler has one (CLOACINA-T-1398).
pub(crate) fn describe_policy(config: &CompilerConfig) -> ChildPolicy {
    // CLOACINA-T-1733: no limit above the compiler's own hard limit, as for the
    // other children of a build.
    let mut policy =
        ChildPolicy::confined(config.describe_timeout, config.build_rlimits.of_child())
            .limit_writable_memory()
            .capped_at_own_limits();
    if let Some(limit) = cloacina_workflow_plugin::unpack_limit::child_env_value() {
        policy = policy.env(
            cloacina_workflow_plugin::unpack_limit::MAX_UNPACKED_BYTES_ENV,
            limit,
        );
    }
    if let Some(path) = extra_ca::child_env_value() {
        policy = policy.env(extra_ca::EXTRA_CA_BUNDLE_ENV, path);
    }
    policy
}

/// Read the file of extra CA certificates at `path`, and make it the
/// setting of this process (CLOACINA-T-1398). `None` means no file. The
/// compiler calls it at start with `--extra-ca-bundle`. The describe child
/// calls it with the path from its parent.
pub fn install_extra_ca_bundle(path: Option<&Path>) -> Result<(), String> {
    // fidius builds a rustls client config from the bundle, which needs a
    // process default when more than one provider is compiled in.
    let _ = rustls::crypto::ring::default_provider().install_default();
    extra_ca::install_from_path(path)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Describe a package in a child process. `work` is the scratch folder of the
/// build. An `Err` holds the reason, in the words that the publisher reads.
pub(crate) async fn describe(
    input: DescribeInput<'_>,
    work: &Path,
    config: &CompilerConfig,
) -> Result<PackageDescription, String> {
    let dir = work.join(format!("describe-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let out = dir.join("description.json");

    let mut args: Vec<std::ffi::OsString> = vec![DESCRIBE_MODE.into()];
    let write = |path: &Path, bytes: &[u8]| {
        std::fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
    };
    let bundled = match input {
        DescribeInput::Rust { library, providers } => {
            let path = dir.join(format!(
                "package.{}",
                cloacina::registry::loader::package_loader::get_library_extension()
            ));
            write(&path, library)?;
            args.push("--library".into());
            args.push(path.into());
            providers
        }
        DescribeInput::Python {
            archive,
            vendored_set,
            providers,
            new_version,
        } => {
            let path = dir.join("package.cloacina");
            write(&path, archive)?;
            args.push("--python-archive".into());
            args.push(path.into());
            if let Some(set) = vendored_set {
                let path = dir.join("vendored.set");
                write(&path, set)?;
                args.push("--vendored-set".into());
                args.push(path.into());
            }
            if new_version {
                args.push("--new-version".into());
            }
            providers
        }
    };
    if !bundled.is_empty() {
        let providers_dir = dir.join("providers");
        std::fs::create_dir_all(&providers_dir)
            .map_err(|e| format!("create {}: {e}", providers_dir.display()))?;
        for (index, (_name, bytes)) in bundled.iter().enumerate() {
            write(&providers_dir.join(format!("{index}.cloacina")), bytes)?;
        }
        args.push("--providers-dir".into());
        args.push(providers_dir.into());
    }
    args.push("--out".into());
    args.push(out.clone().into());

    let policy = describe_policy(config);
    let program = config.describe_program_or_default()?;
    let mut cmd = build_child_command(&program.to_string_lossy(), &policy, ChildStep::Build);
    cmd.args(&args).current_dir(&dir);

    let limit = config.describe_timeout;
    let run_policy = policy.clone();
    let ran = tokio::task::spawn_blocking(move || run_build_child(cmd, &run_policy, true))
        .await
        .map_err(|e| format!("the describe step panicked: {e}"))?;
    let result = match ran {
        Ok(output) if output.status.success() => std::fs::read(&out)
            .map_err(|e| format!("the describe child wrote no document: {e}"))
            .and_then(|bytes| {
                serde_json::from_slice::<PackageDescription>(&bytes).map_err(|e| {
                    format!("the describe child wrote a document that does not parse: {e}")
                })
            }),
        Ok(output) => Err(format!(
            "the package could not be described ({}): {}",
            output.status,
            tail(&String::from_utf8_lossy(&output.stderr))
        )),
        Err(ChildError::TimedOut(_)) => Err(format!(
            "the describe step timed out after {limit:?} (--describe-timeout-s): reading the \
             package's metadata runs its load-time code, or its import for a Python package, \
             and that code did not finish"
        )),
        Err(e) => Err(format!(
            "the describe child `{}` could not be run: {e}",
            program.display()
        )),
    };
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// The end of a long error text.
fn tail(text: &str) -> String {
    let text = text.trim();
    if text.len() <= MAX_ERR {
        return text.to_string();
    }
    let mut start = text.len() - MAX_ERR;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

// ---------------------------------------------------------------------------
// The child's half
// ---------------------------------------------------------------------------

/// Arguments of `cloacina-compiler describe`.
#[derive(clap::Parser, Debug)]
#[command(name = "cloacina-compiler describe")]
#[command(about = "Read the metadata of one built package and write it as a document")]
struct DescribeArgs {
    /// A built Rust library to open.
    #[arg(long, conflicts_with = "python_archive")]
    library: Option<PathBuf>,

    /// A Python package archive to import.
    #[arg(long)]
    python_archive: Option<PathBuf>,

    /// The vendored dependencies of the Python package for this platform.
    #[arg(long, requires = "python_archive")]
    vendored_set: Option<PathBuf>,

    /// A folder with the archives of the package's bundled providers.
    #[arg(long)]
    providers_dir: Option<PathBuf>,

    /// The Python package is a new version, not one in service. Refuse it
    /// when its module uses `cloaca.WorkflowBuilder`.
    #[arg(long, requires = "python_archive")]
    new_version: bool,

    /// The file the document is written to.
    #[arg(long)]
    out: PathBuf,
}

/// Run describe mode. `args` are the arguments of the program after the mode
/// word. It returns the exit code of the process. An error goes to stderr,
/// where the compiler reads it.
pub fn run_child(args: Vec<std::ffi::OsString>) -> i32 {
    use clap::Parser;

    let mut argv: Vec<std::ffi::OsString> = vec!["cloacina-compiler describe".into()];
    argv.extend(args);
    let args = match DescribeArgs::try_parse_from(argv) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    // CLOACINA-T-1398: the bundle the compiler read at start, by its path.
    let bundle = std::env::var_os(extra_ca::EXTRA_CA_BUNDLE_ENV).map(PathBuf::from);
    if let Err(e) = install_extra_ca_bundle(bundle.as_deref()) {
        eprintln!("{}: {e}", extra_ca::EXTRA_CA_BUNDLE_ENV);
        return 1;
    }
    let described = match (&args.library, &args.python_archive) {
        (Some(library), None) => describe_rust(library, args.providers_dir.as_deref()),
        (None, Some(archive)) => {
            let described = describe_python(
                archive,
                args.vendored_set.as_deref(),
                args.providers_dir.as_deref(),
            );
            if args.new_version {
                refuse_workflow_builders(&cloacina_python::take_package_builders(), described)
            } else {
                described
            }
        }
        _ => Err("give one of --library and --python-archive".to_string()),
    };
    let written = described.and_then(|doc| {
        let json = serde_json::to_vec(&doc).map_err(|e| format!("serialize the document: {e}"))?;
        std::fs::write(&args.out, json).map_err(|e| format!("write {}: {e}", args.out.display()))
    });
    match written {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("{reason}");
            1
        }
    }
}

/// Refuses a new version of a Python package whose import made a
/// `WorkflowBuilder` for each name of `builders` (CLOACINA-T-1731). `described` is the result of the
/// import: when it failed too, the reason has both.
///
/// A package has one workflow, that of its manifest. The document of the
/// package, the server and the agents know no other one. The compiler does
/// not refuse a version that is in service already: its runs must go on.
fn refuse_workflow_builders<T>(
    builders: &[String],
    described: Result<T, String>,
) -> Result<T, String> {
    let Some(name) = builders.first() else {
        return described;
    };
    let mut reason = format!(
        "the module of the package makes the workflow '{name}' with cloaca.WorkflowBuilder. A \
         package has one workflow: its name is workflow_name in package.toml, and its tasks are \
         the @cloaca.task functions at the module level. Remove the WorkflowBuilder and keep the \
         functions with @cloaca.task. Put a second workflow into a package of its own. \
         WorkflowBuilder is for a workflow that your own program runs with DefaultRunner"
    );
    if let Err(e) = described {
        reason.push_str(&format!("\nThe import of the module failed: {e}"));
    }
    Err(reason)
}

fn describe_rust(
    library: &Path,
    providers_dir: Option<&Path>,
) -> Result<PackageDescription, String> {
    if let Some(dir) = providers_dir {
        let scratch =
            tempfile::TempDir::new().map_err(|e| format!("create a scratch folder: {e}"))?;
        stage_providers(dir, &scratch.path().join("providers"))?;
    }
    cloacina::registry::PackageLoader::describe_library(library).map_err(|e| e.to_string())
}

fn describe_python(
    archive: &Path,
    vendored_set: Option<&Path>,
    providers_dir: Option<&Path>,
) -> Result<PackageDescription, String> {
    use cloacina::python_runtime::PythonRuntime;

    let read =
        |path: &Path| std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()));
    let archive_data = read(archive)?;
    let vendored = vendored_set.map(read).transpose()?;

    let scratch = tempfile::TempDir::new().map_err(|e| format!("create a scratch folder: {e}"))?;
    let source_dir = cloacina_workflow_plugin::unpack_limit::unpack_package(
        archive,
        &scratch.path().join("source"),
    )
    .map_err(|e| format!("unpack the package archive: {e}"))?;
    let manifest = cloacina_workflow_plugin::manifest::load_resolved_manifest(&source_dir)
        .map_err(|e| format!("load package.toml: {e}"))?;
    if manifest.metadata.language != "python" {
        return Err(format!(
            "--python-archive is for a Python package; this one is `{}`",
            manifest.metadata.language
        ));
    }
    let package_name = manifest.package.name.clone();

    // `cloaca.constructor(...)` resolves a bundled provider during the
    // import, as it does when a server or an agent loads the package.
    let provider_root = match providers_dir {
        Some(dir) => Some(stage_providers(dir, &scratch.path().join("providers"))?),
        None => None,
    };
    let _provider_scope =
        cloacina::registry::loader::ScopedProviderSearch::for_staged_root(provider_root);

    // An empty runtime: what it holds after the import is this package's.
    let runtime = Arc::new(cloacina::Runtime::empty());
    let python = cloacina_python::CloacinaPythonRuntime;
    let python_version = python.python_version();

    // CLOACINA-T-1078: what each `cloaca.constructor(...)` declares goes into
    // the document; this process imports one package only.
    cloacina_python::constructor::record_declarations();
    let mut doc = if !manifest.metadata.has_computation_graph() {
        let loaded = python.load_workflow_package(
            &archive_data,
            vendored.as_deref(),
            &scratch.path().join("python-staging"),
            DESCRIBE_TENANT,
            &runtime,
        )?;
        PackageDescription::from_python_runtime(
            &runtime,
            &package_name,
            &loaded.workflow_name,
            &loaded.task_namespaces,
            &manifest.metadata,
            python_version,
        )
    } else {
        let (Some(graph_name), Some(entry_module)) = (
            manifest.metadata.graph_name.as_deref(),
            manifest.metadata.entry_module.as_deref(),
        ) else {
            return Err(
                "a Python computation graph package needs graph_name and entry_module in \
                 package.toml"
                    .to_string(),
            );
        };
        let mut declaration = python.load_cg_package(
            &archive_data,
            vendored.as_deref(),
            &scratch.path().join("python-cg-staging"),
            DESCRIBE_TENANT,
            graph_name,
            entry_module,
            &manifest.metadata.accumulators,
            &runtime,
        )?;
        // CLOACINA-T-1135: the manifest's input strategy, as the server's
        // in-process load applies it.
        if let Some(declaration) = declaration.as_mut() {
            cloacina::computation_graph::packaging_bridge::apply_manifest_input_strategy(
                declaration,
                manifest.metadata.input_strategy.as_deref(),
            );
        }
        let mut doc = PackageDescription::from_python_runtime(
            &runtime,
            &package_name,
            "",
            &[],
            &manifest.metadata,
            python_version,
        );
        // The declaration is what a server gives its graph scheduler: the
        // graph's data comes from it where the runtime walk has none.
        if let Some(declaration) = declaration {
            add_python_graph_declaration(
                &mut doc,
                &declaration,
                &package_name,
                &manifest.metadata.accumulators,
            );
        }
        doc
    };
    doc.constructors = cloacina_python::constructor::take_declarations();
    doc.warnings = cloacina_python::take_package_warnings();
    Ok(doc)
}

/// Put the data of a Python graph declaration into the document. That data
/// is the graph entry when the runtime walk gave none, the strategy of the
/// declaration, and the node and edge topology.
fn add_python_graph_declaration(
    doc: &mut PackageDescription,
    declaration: &cloacina::computation_graph::scheduler::ComputationGraphDeclaration,
    package_name: &str,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
) {
    use cloacina::reactor::runtime::{InputStrategy, ReactionMode};
    use cloacina_workflow_plugin::types::AccumulatorDeclarationEntry;

    // CLOACINA-T-1078: the authored kinds, as the graph's reactor entry has
    // them.
    let reactor_entry = declaration
        .reactor_name
        .as_deref()
        .and_then(|name| doc.reactors.iter().find(|r| r.name == name))
        .cloned();
    let graph = doc.graph.get_or_insert_with(|| {
        let accumulators = declaration
            .accumulators
            .iter()
            .map(|accumulator| {
                // The manifest entry of the accumulator, then the kind its
                // reactor was authored with, then a passthrough.
                let (accumulator_type, config) = accumulator_overrides
                    .iter()
                    .find(|cfg| cfg.name == accumulator.name)
                    .map(|cfg| (cfg.accumulator_type.clone(), cfg.config.clone()))
                    .or_else(|| {
                        reactor_entry.as_ref().and_then(|r| {
                            r.accumulators
                                .iter()
                                .find(|a| a.name == accumulator.name)
                                .map(|a| (a.accumulator_type.clone(), a.config.clone()))
                        })
                    })
                    .unwrap_or_else(|| ("passthrough".to_string(), Default::default()));
                AccumulatorDeclarationEntry {
                    name: accumulator.name.clone(),
                    accumulator_type,
                    config,
                }
            })
            .collect();
        cloacina_workflow_plugin::GraphPackageMetadata {
            graph_name: declaration.name.clone(),
            package_name: package_name.to_string(),
            reaction_mode: match declaration.reactor.criteria {
                ReactionMode::WhenAll => "when_all".to_string(),
                _ => "when_any".to_string(),
            },
            input_strategy: "latest".to_string(),
            accumulators,
            trigger_reactor: declaration.reactor_name.clone(),
            graph_data_json: None,
        }
    });
    graph.input_strategy = match declaration.reactor.strategy {
        InputStrategy::Sequential => "sequential".to_string(),
        InputStrategy::Latest => "latest".to_string(),
    };
    if graph.graph_data_json.is_none() {
        graph.graph_data_json = declaration.topology.clone();
    }
}

/// Unpack each provider archive of `dir` into `root`, the provider search
/// path of the import. Then open the library of each native provider: a
/// package with a provider library of another fidius ABI could not run
/// (CLOACINA-T-1734).
fn stage_providers(dir: &Path, root: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(root).map_err(|e| format!("create the providers folder: {e}"))?;
    let root = root.to_path_buf();
    let entries = std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("cloacina") {
            continue;
        }
        cloacina::registry::loader::unpack_provider_archive(&path, &root, &[])
            .map_err(|e| format!("unpack a bundled provider: {e}"))?;
    }
    cloacina::registry::loader::check_native_providers(&root).map_err(|e| e.to_string())?;
    Ok(root)
}
