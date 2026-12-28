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

//! The shared reader of `package.toml` for the package verbs
//! (CLOACINA-T-0665).
//!
//! Cloacina declares the language of a package in `[metadata].language`, in
//! the closed `CloacinaMetadata` schema. It does not use the
//! `[package].runtime` field of fidius. The `build`, `pack` and `publish`
//! verbs use the language to choose. For Rust they run `cargo`. For Python
//! they only archive the source tree.
//!
//! The parse through `CloacinaMetadata` also refuses `package_type` and
//! `[[metadata.triggers]]` (`#[serde(deny_unknown_fields)]`). So the error
//! comes at pack time, not at the upload to the server.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use cloacina_workflow_plugin::CloacinaMetadata;

use crate::shared::error::CliError;

/// The source language of the package, from `[metadata].language`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackageLanguage {
    Rust,
    Python,
}

/// Read `<dir>/package.toml` and check it against the closed
/// `CloacinaMetadata` schema. A schema error becomes a CLI error for the
/// user. Examples are an unknown key such as `package_type`, a
/// `[[metadata.triggers]]` table, or no `language`. It returns the full
/// manifest: the `[package]` header and `[metadata]`.
pub(crate) fn read_manifest(
    dir: &Path,
) -> Result<fidius_core::package::PackageManifest<CloacinaMetadata>, CliError> {
    if !dir.join("package.toml").exists() {
        return Err(CliError::UserError(format!(
            "{} has no package.toml — not a cloacina package source",
            dir.display()
        )));
    }
    // CLOACINA-T-0735: the shared resolver defaults the constant fidius header
    // triple and infers language/entry_module from layout — a minimal
    // manifest (name + version + workflow_name) is valid from here on.
    cloacina_workflow_plugin::manifest::load_resolved_manifest(dir).map_err(CliError::UserError)
}

/// Read only the `[metadata]` table. See [`read_manifest`].
pub(crate) fn read_metadata(dir: &Path) -> Result<CloacinaMetadata, CliError> {
    Ok(read_manifest(dir)?.metadata)
}

/// Resolve the package language from `[metadata].language`.
pub(crate) fn language(meta: &CloacinaMetadata) -> Result<PackageLanguage, CliError> {
    match meta.language.as_str() {
        "rust" => Ok(PackageLanguage::Rust),
        "python" => Ok(PackageLanguage::Python),
        other => Err(CliError::UserError(format!(
            "unknown [metadata].language \"{other}\" — expected \"rust\" or \"python\""
        ))),
    }
}

/// Read `package.toml` and return its language in one step.
pub(crate) fn read_language(dir: &Path) -> Result<PackageLanguage, CliError> {
    language(&read_metadata(dir)?)
}

/// Check that the source of a Python package has the layout of the server
/// loader. The package root must have a `workflow/` directory. The dotted
/// path `entry_module` must resolve to a module under it. So the common
/// "top-level module" mistake fails at pack time. Else it fails at upload,
/// with `Missing workflow source directory`.
pub(crate) fn validate_python_layout(dir: &Path, meta: &CloacinaMetadata) -> Result<(), CliError> {
    let entry = meta.entry_module.as_deref().ok_or_else(|| {
        CliError::UserError(
            "python package requires `entry_module` in [metadata] (dotted path relative to workflow/)"
                .to_string(),
        )
    })?;

    let workflow = dir.join("workflow");
    if !workflow.is_dir() {
        return Err(CliError::UserError(format!(
            "python package is missing its `workflow/` source directory ({} not found). \
             The module tree must live under workflow/ — a top-level module is rejected \
             by the server loader (\"Missing workflow source directory\").",
            workflow.display()
        )));
    }

    // `entry_module` is a dotted path relative to workflow/, e.g.
    // "data_pipeline.tasks" -> workflow/data_pipeline/tasks.py (a module) or
    // workflow/data_pipeline/tasks/__init__.py (a package).
    let mut base = workflow.clone();
    for part in entry.split('.') {
        base = base.join(part);
    }
    let as_module = base.with_extension("py");
    let as_package = base.join("__init__.py");
    if as_module.exists() || as_package.exists() {
        return Ok(());
    }

    Err(CliError::UserError(format!(
        "entry_module \"{entry}\" does not resolve under workflow/ — expected {} or {}. \
         entry_module is a dotted path relative to workflow/.",
        as_module.display(),
        as_package.display()
    )))
}

/// Check the Python environment of a Python package (CLOACINA-T-1048).
/// `validate`, `pack` and `publish` do this before the server sees the
/// package:
///
/// - `requires_python` allows the Python that runs the package. The vendored
///   dependencies are for that Python. That Python is `python_version` when
///   given. Else it is the version in `[metadata.vendored]`. Else it is the
///   Python of the official agent image.
/// - Each platform of `[metadata.vendored]` has its `vendor/<platform>/`
///   folder. A record that says "no compiled code" must be true.
pub(crate) fn validate_python_env(
    dir: &Path,
    package: &str,
    meta: &CloacinaMetadata,
    python_version: Option<&str>,
) -> Result<(), CliError> {
    use cloacina_workflow_plugin::python_env;

    let (python, runner) = match (python_version, meta.vendored.as_ref()) {
        (Some(v), _) => (v.to_string(), "the target (--python-version)"),
        (None, Some(v)) => (v.python_version.clone(), "the build target"),
        (None, None) => (
            python_env::DEFAULT_PYTHON_VERSION.to_string(),
            "the official agent image",
        ),
    };
    python_env::check_python(
        package,
        meta.requires_python.as_deref(),
        meta.vendored.as_ref(),
        &python,
        runner,
    )
    .map_err(CliError::UserError)?;

    if let Some(v) = &meta.vendored {
        for platform in &v.platforms {
            let folder = dir.join("vendor").join(platform);
            if !folder.is_dir() {
                return Err(CliError::UserError(format!(
                    "package.toml records vendored dependencies for {platform}, and \
                     vendor/{platform}/ does not exist. Run `cloacinactl package build` again."
                )));
            }
            if !v.native
                && let Some(file) = python_env::native_files(&folder, 1).first()
            {
                return Err(CliError::UserError(format!(
                    "package.toml records no compiled code in vendor/, and \
                     vendor/{platform}/{file} is a compiled file. Run `cloacinactl \
                     package build` again."
                )));
            }
        }
    }
    if dir.join("vendor").is_dir() {
        let limits = cloacina_workflow_plugin::unpack_limit::unpack_options();
        check_unpacked_size(dir, limits.max_decompressed, u64::from(limits.max_entries))?;
    }
    Ok(())
}

/// Refuse a package source that is larger than the unpack limit of an
/// archive. The server and the loader unpack an archive with these limits.
/// So they would refuse a larger package after the upload. `max_bytes` is the
/// setting `--max-unpacked-bytes` or `CLOACINA_MAX_UNPACKED_BYTES`.
fn check_unpacked_size(dir: &Path, max_bytes: u64, max_entries: u64) -> Result<(), CliError> {
    fn walk(dir: &Path, bytes: &mut u64, entries: &mut u64) {
        let Ok(read) = fs::read_dir(dir) else { return };
        for entry in read.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if matches!(
                name.as_ref(),
                "target" | ".git" | "node_modules" | "__pycache__"
            ) || name.ends_with(".cloacina")
            {
                continue;
            }
            *entries += 1;
            match entry.metadata() {
                Ok(m) if m.is_dir() => walk(&entry.path(), bytes, entries),
                Ok(m) => *bytes += m.len(),
                Err(_) => {}
            }
        }
    }
    let (mut bytes, mut entries) = (0u64, 0u64);
    walk(dir, &mut bytes, &mut entries);
    let mib = |b: u64| format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0));
    if bytes > max_bytes {
        return Err(CliError::UserError(format!(
            "the package is {} unpacked, and a package archive can hold {} unpacked. \
             Vendor for fewer platforms (`cloacinactl package build --arch`), or remove \
             dependencies. An operator who raised the limit of the server and the agents \
             (--max-unpacked-bytes or CLOACINA_MAX_UNPACKED_BYTES) gives the same value \
             here.",
            mib(bytes),
            mib(max_bytes)
        )));
    }
    if entries > max_entries {
        return Err(CliError::UserError(format!(
            "the package has {entries} files and folders, and a package archive can hold \
             {max_entries}. Vendor for fewer platforms (`cloacinactl package build --arch`), \
             or remove dependencies."
        )));
    }
    Ok(())
}

/// Check that the source of a Rust package is there: a `Cargo.toml` and a
/// `src/lib.rs`. The compiler builds `src/` into a cdylib after the upload.
/// When `build.rs` (which calls `cloacina_build::configure()`) is not there,
/// the function gives a warning, not an error.
pub(crate) fn validate_rust_layout(dir: &Path) -> Result<(), CliError> {
    if !dir.join("Cargo.toml").exists() {
        return Err(CliError::UserError(format!(
            "rust package is missing Cargo.toml ({} not found)",
            dir.join("Cargo.toml").display()
        )));
    }
    if !dir.join("src/lib.rs").exists() {
        return Err(CliError::UserError(format!(
            "rust package is missing src/lib.rs ({} not found) — packaged workflows \
             are compiled as a cdylib from src/lib.rs",
            dir.join("src/lib.rs").display()
        )));
    }
    // CLOACINA-T-0737: build.rs is no longer part of the package shell — the
    // compiler injects the build wiring; no warning for its absence.
    check_rust_versions(dir)?;
    check_rust_path_dependencies(dir)
}

/// Where a `path` of a Cargo dependency points, from the text of the path
/// only.
#[derive(Debug, PartialEq, Eq)]
enum DependencyPath {
    /// In the package folder.
    Inside,
    /// A relative path that leaves the package folder.
    Outside,
    /// An absolute path.
    Absolute,
}

fn classify_dependency_path(path: &str) -> DependencyPath {
    use std::path::Component;

    let mut depth = 0usize;
    for part in Path::new(path).components() {
        match part {
            Component::Prefix(_) | Component::RootDir => return DependencyPath::Absolute,
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => match depth.checked_sub(1) {
                Some(up) => depth = up,
                None => return DependencyPath::Outside,
            },
        }
    }
    DependencyPath::Inside
}

/// The name and the `path` of each path dependency of a `Cargo.toml`. It
/// reads `[dependencies]`, `[dev-dependencies]` and `[build-dependencies]`,
/// the same tables of each `[target.<cfg>]`, and each `[patch.<source>]`.
fn dependency_paths(cargo: &toml::Value) -> Vec<(String, String)> {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

    fn collect(table: Option<&toml::Value>, out: &mut Vec<(String, String)>) {
        let Some(table) = table.and_then(|t| t.as_table()) else {
            return;
        };
        for (name, spec) in table {
            if let Some(path) = spec.get("path").and_then(|p| p.as_str()) {
                out.push((name.clone(), path.to_string()));
            }
        }
    }

    let mut out = Vec::new();
    for kind in KINDS {
        collect(cargo.get(kind), &mut out);
    }
    for parent in ["target", "patch"] {
        let Some(tables) = cargo.get(parent).and_then(|t| t.as_table()) else {
            continue;
        };
        for table in tables.values() {
            if parent == "patch" {
                collect(Some(table), &mut out);
            } else {
                for kind in KINDS {
                    collect(table.get(kind), &mut out);
                }
            }
        }
    }
    out
}

/// Refuse a Rust package with a path dependency that leaves the package
/// folder (CLOACINA-T-1611). A package archive holds one folder, so the
/// build on the server does not find such a path. An absolute path gets a
/// warning: the compiler reads it on its own machine.
pub(crate) fn check_rust_path_dependencies(dir: &Path) -> Result<(), CliError> {
    let Some(cargo) = fs::read_to_string(dir.join("Cargo.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
    else {
        return Ok(());
    };
    for (name, path) in dependency_paths(&cargo) {
        match classify_dependency_path(&path) {
            DependencyPath::Inside => {}
            DependencyPath::Outside => {
                return Err(CliError::UserError(format!(
                    "Cargo.toml: the dependency `{name}` has the path \"{path}\", which is \
                     outside the package folder. A package archive holds the package folder \
                     only, so the build on the server cannot find this path. Move the crate \
                     into the package folder, or use a version or a git dependency."
                )));
            }
            DependencyPath::Absolute => eprintln!(
                "warning: Cargo.toml: the dependency `{name}` has the absolute path \
                 \"{path}\". The package archive does not hold it. The build reads this \
                 path on the machine of the compiler."
            ),
        }
    }
    Ok(())
}

/// Refuse a Rust package whose `Cargo.toml` version differs from its
/// `package.toml` version (CLOACINA-T-1506). The server reads the version
/// from `[package].version` of `package.toml` only. The check skips a
/// `Cargo.toml` with no version of its own (none, or
/// `version.workspace = true`).
pub(crate) fn check_rust_versions(dir: &Path) -> Result<(), CliError> {
    let Some(cargo_version) = fs::read_to_string(dir.join("Cargo.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|doc| {
            doc.get("package")?
                .get("version")?
                .as_str()
                .map(str::to_string)
        })
    else {
        return Ok(());
    };
    let manifest_version = read_manifest(dir)?.package.version;
    if cargo_version != manifest_version {
        return Err(CliError::UserError(format!(
            "the package version differs: Cargo.toml has {cargo_version}, \
             package.toml has {manifest_version}. The server reads the version \
             from package.toml. Set the same version in both files."
        )));
    }
    Ok(())
}

/// Lints for common author mistakes (CLOACINA-T-0680). `validate` and `pack`
/// run them, to find mistakes that else show only at upload or load:
/// - A `__WORKSPACE__` placeholder in `Cargo.toml` that has no real value.
/// - A package that builds a computation graph and does not declare
///   `graph_name`.
/// - A cron trigger that is also in `#[workflow(triggers = [...])]`. A cron
///   trigger binds through `on`, not through the poll-trigger list of the
///   workflow.
pub(crate) fn lint_footguns(
    dir: &Path,
    lang: PackageLanguage,
    meta: &CloacinaMetadata,
) -> Result<(), CliError> {
    match lang {
        PackageLanguage::Rust => lint_rust_source(dir, meta),
        PackageLanguage::Python => lint_python_source(dir, meta),
    }
}

fn lint_rust_source(dir: &Path, meta: &CloacinaMetadata) -> Result<(), CliError> {
    if let Ok(cargo) = fs::read_to_string(dir.join("Cargo.toml"))
        && cargo.contains("__WORKSPACE__")
    {
        return Err(CliError::UserError(
            "Cargo.toml contains an unrewritten `__WORKSPACE__` path placeholder — \
                 replace it with a published crate version (or a real path) before packing."
                .to_string(),
        ));
    }

    let lib = match fs::read_to_string(dir.join("src/lib.rs")) {
        Ok(s) => s,
        // A missing src/lib.rs is reported by validate_rust_layout, not here.
        Err(_) => return Ok(()),
    };

    if lib.contains("computation_graph(") && meta.graph_name.is_none() {
        return Err(CliError::UserError(
            "src/lib.rs defines a #[computation_graph] but [metadata].graph_name is unset — \
             a computation-graph package must declare graph_name."
                .to_string(),
        ));
    }

    let subscribed = workflow_trigger_names(&lib);
    for name in cron_trigger_names(&lib) {
        if subscribed.contains(&name) {
            return Err(CliError::UserError(format!(
                "cron trigger `{name}` is also listed in a #[workflow(triggers = [...])] — \
                 cron triggers bind to their workflow via `on` and must not be subscribed there. \
                 Remove `{name}` from the workflow's triggers list."
            )));
        }
    }
    Ok(())
}

fn lint_python_source(dir: &Path, meta: &CloacinaMetadata) -> Result<(), CliError> {
    let entry = match meta.entry_module.as_deref() {
        Some(e) => e,
        None => return Ok(()),
    };
    let mut base = dir.join("workflow");
    for part in entry.split('.') {
        base = base.join(part);
    }
    let src = [base.with_extension("py"), base.join("__init__.py")]
        .iter()
        .find_map(|p| fs::read_to_string(p).ok());
    let src = match src {
        Some(s) => s,
        None => return Ok(()),
    };

    // The manifest says what the package is. Without `graph_name`, the loader
    // loads the module as a workflow and never runs its graph. A
    // `cloaca.reactor` says nothing of a graph: a workflow subscribes to a
    // reactor with it, and a module can declare reactors only.
    let builds_a_graph = src
        .lines()
        .filter_map(|line| line.split('#').next())
        .any(|code| code.contains("ComputationGraphBuilder("));
    if builds_a_graph && meta.graph_name.is_none() {
        return Err(CliError::UserError(
            "the entry module uses ComputationGraphBuilder but [metadata].graph_name is unset — \
             a computation-graph package must declare graph_name."
                .to_string(),
        ));
    }
    Ok(())
}

/// The names of the triggers with a `cron = "..."` argument. The name is the
/// `name = "..."` attribute argument, when there is one. Else it is the
/// identifier of the decorated function.
fn cron_trigger_names(src: &str) -> Vec<String> {
    attr_invocations(src, "trigger")
        .into_iter()
        .filter(|(args, _)| kv_value(args, "cron").is_some())
        .filter_map(|(args, fn_name)| kv_value(&args, "name").or(fn_name))
        .collect()
}

/// The trigger names in all `#[workflow(triggers = [...])]` attributes.
fn workflow_trigger_names(src: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for (args, _) in attr_invocations(src, "workflow") {
        if let Some(list) = array_value(&args, "triggers") {
            // CLOACINA-T-1224: a `reactor("name", when = "...")` entry names
            // a reactor, not a trigger.
            for s in quoted_strings(&without_reactor_entries(&list)) {
                set.insert(s);
            }
        }
    }
    set
}

/// Find each `#[<attr>(...)]` or `#[cloacina_macros::<attr>(...)]` call. It
/// returns the argument text of each one, and the identifier of the next
/// `fn`.
fn attr_invocations(src: &str, attr: &str) -> Vec<(String, Option<String>)> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    for pat in [format!("#[{attr}("), format!("#[cloacina_macros::{attr}(")] {
        let mut from = 0;
        while let Some(rel) = src[from..].find(pat.as_str()) {
            let open = from + rel + pat.len() - 1; // index of the '('
            let mut depth = 0usize;
            let mut close = None;
            let mut i = open;
            while i < bytes.len() {
                match bytes[i] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            let close = match close {
                Some(c) => c,
                None => break,
            };
            let args = src[open + 1..close].to_string();
            let after = src[close..]
                .find(']')
                .map(|d| close + d + 1)
                .unwrap_or(close);
            let fn_name = src[after..].find("fn ").and_then(|p| {
                let start = after + p + 3;
                let ident: String = src[start..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                (!ident.is_empty()).then_some(ident)
            });
            out.push((args, fn_name));
            from = close + 1;
        }
    }
    out
}

/// The value of a `key = "..."` argument in the arguments of an attribute.
/// The match uses word bounds, so `name` does not match `filename`.
fn kv_value(args: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(rel) = args[from..].find(key) {
        let idx = from + rel;
        let prev_ok = idx == 0
            || !args[..idx]
                .chars()
                .next_back()
                .map(|c| c.is_alphanumeric() || c == '_')
                .unwrap_or(false);
        let after = &args[idx + key.len()..];
        if prev_ok && let Some(eq) = after.find('=') {
            let tail = &after[eq + 1..];
            if let Some(q1) = tail.find('"')
                && let Some(q2) = tail[q1 + 1..].find('"')
            {
                return Some(tail[q1 + 1..q1 + 1 + q2].to_string());
            }
        }
        from = idx + key.len();
    }
    None
}

/// The `[...]` text of a `key = [...]` argument.
fn array_value(args: &str, key: &str) -> Option<String> {
    let idx = args.find(key)?;
    let after = &args[idx + key.len()..];
    let eq = after.find('=')?;
    let lb = after[eq..].find('[')? + eq;
    let rb = after[lb..].find(']')? + lb;
    Some(after[lb + 1..rb].to_string())
}

/// `list` with each `reactor(...)` entry taken out (CLOACINA-T-1224). An
/// entry with no closing parenthesis takes the rest of the list.
fn without_reactor_entries(list: &str) -> String {
    let mut out = String::new();
    let mut rest = list;
    while let Some(start) = rest.find("reactor(") {
        out.push_str(&rest[..start]);
        let mut depth = 0usize;
        let mut in_string = false;
        let mut end = rest.len();
        for (i, c) in rest[start..].char_indices() {
            match c {
                '"' => in_string = !in_string,
                '(' if !in_string => depth += 1,
                ')' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        end = start + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// All the double-quoted string literals in `s`.
fn quoted_strings(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(q1) = rest.find('"') {
        let tail = &rest[q1 + 1..];
        if let Some(q2) = tail.find('"') {
            out.push(tail[..q2].to_string());
            rest = &tail[q2 + 1..];
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn py_meta(entry: Option<&str>) -> CloacinaMetadata {
        CloacinaMetadata {
            workflow_name: Some("data_pipeline".to_string()),
            graph_name: None,
            language: "python".to_string(),
            description: None,
            author: None,
            requires_python: None,
            entry_module: entry.map(str::to_string),
            reaction_mode: None,
            input_strategy: None,
            accumulators: Vec::new(),
            providers: Default::default(),
            vendored: None,
            source: None,
            build: None,
        }
    }

    #[test]
    fn language_parses_known_values() {
        let mut m = py_meta(None);
        assert_eq!(language(&m).unwrap(), PackageLanguage::Python);
        m.language = "rust".to_string();
        assert_eq!(language(&m).unwrap(), PackageLanguage::Rust);
        m.language = "node".to_string();
        assert!(language(&m).is_err());
    }

    #[test]
    fn python_layout_ok_when_module_file_present() {
        let tmp = TempDir::new().unwrap();
        let module = tmp.path().join("workflow/data_pipeline");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join("tasks.py"), b"# tasks").unwrap();

        let meta = py_meta(Some("data_pipeline.tasks"));
        validate_python_layout(tmp.path(), &meta).unwrap();
    }

    #[test]
    fn python_layout_ok_when_package_init_present() {
        let tmp = TempDir::new().unwrap();
        let pkg = tmp.path().join("workflow/data_pipeline");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("__init__.py"), b"# pkg").unwrap();

        // entry_module points at the package itself
        let meta = py_meta(Some("data_pipeline"));
        validate_python_layout(tmp.path(), &meta).unwrap();
    }

    #[test]
    fn python_layout_rejects_missing_workflow_dir() {
        let tmp = TempDir::new().unwrap();
        // top-level module layout — the documented footgun
        let module = tmp.path().join("data_pipeline");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join("tasks.py"), b"# tasks").unwrap();

        let meta = py_meta(Some("data_pipeline.tasks"));
        let err = validate_python_layout(tmp.path(), &meta).unwrap_err();
        assert!(format!("{err:?}").contains("workflow/"));
    }

    #[test]
    fn python_layout_rejects_missing_entry_module() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("workflow")).unwrap();
        let meta = py_meta(None);
        let err = validate_python_layout(tmp.path(), &meta).unwrap_err();
        assert!(format!("{err:?}").contains("entry_module"));
    }

    #[test]
    fn python_layout_rejects_unresolvable_entry_module() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("workflow/data_pipeline")).unwrap();
        // entry points at a module file that doesn't exist
        let meta = py_meta(Some("data_pipeline.missing"));
        let err = validate_python_layout(tmp.path(), &meta).unwrap_err();
        assert!(format!("{err:?}").contains("does not resolve"));
    }

    #[test]
    fn package_over_the_unpack_limits_is_refused() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("vendor/x86_64-linux")).unwrap();
        fs::write(
            tmp.path().join("vendor/x86_64-linux/a.py"),
            vec![b'x'; 2048],
        )
        .unwrap();
        fs::write(tmp.path().join("vendor/x86_64-linux/b.py"), b"x").unwrap();
        // Build output and caches do not count.
        fs::create_dir_all(tmp.path().join("target")).unwrap();
        fs::write(tmp.path().join("target/big"), vec![b'x'; 8192]).unwrap();

        check_unpacked_size(tmp.path(), 4096, 100).unwrap();
        let err = format!(
            "{:?}",
            check_unpacked_size(tmp.path(), 1024, 100).unwrap_err()
        );
        assert!(err.contains("unpacked"), "{err}");
        assert!(err.contains("--arch"), "{err}");
        assert!(err.contains("--max-unpacked-bytes"), "{err}");
        assert!(err.contains("CLOACINA_MAX_UNPACKED_BYTES"), "{err}");
        // vendor, x86_64-linux, a.py, b.py = 4 entries.
        check_unpacked_size(tmp.path(), 4096, 4).unwrap();
        let err = format!(
            "{:?}",
            check_unpacked_size(tmp.path(), 4096, 3).unwrap_err()
        );
        assert!(err.contains("4 files and folders"), "{err}");
    }

    // ---- footgun lints (CLOACINA-T-0680) ----

    fn meta(lang: &str, graph_name: Option<&str>, entry: Option<&str>) -> CloacinaMetadata {
        CloacinaMetadata {
            workflow_name: Some("demo".to_string()),
            graph_name: graph_name.map(str::to_string),
            language: lang.to_string(),
            description: None,
            author: None,
            requires_python: None,
            entry_module: entry.map(str::to_string),
            reaction_mode: None,
            input_strategy: None,
            accumulators: Vec::new(),
            providers: Default::default(),
            vendored: None,
            source: None,
            build: None,
        }
    }

    fn write_rust(dir: &Path, cargo: &str, lib: &str) {
        fs::write(dir.join("Cargo.toml"), cargo).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), lib).unwrap();
    }

    /// CLOACINA-T-1611: a path dependency that leaves the package folder
    /// does not validate. The error names the dependency and the path.
    #[test]
    fn a_path_dependency_outside_the_package_folder_is_refused() {
        for cargo in [
            "[dependencies]\nprovider = { path = \"../provider\" }\n",
            "[dev-dependencies]\nprovider = { path = \"crates/../../provider\" }\n",
            "[target.'cfg(unix)'.dependencies]\nprovider = { path = \"../provider\" }\n",
            "[patch.crates-io]\nprovider = { path = \"../provider\" }\n",
        ] {
            let tmp = TempDir::new().unwrap();
            write_rust(tmp.path(), cargo, "// nothing");
            let err = check_rust_path_dependencies(tmp.path())
                .expect_err(cargo)
                .to_string();
            for part in ["provider", "../provider", "outside the package folder"] {
                assert!(err.contains(part), "{part} not in: {err}");
            }
        }
    }

    /// CLOACINA-T-1611: a path that stays in the package folder validates.
    /// So does an absolute path: the compiler reads it on its own machine.
    #[test]
    fn a_path_dependency_inside_the_package_folder_is_accepted() {
        for path in [
            "provider",
            "./crates/provider",
            "crates/../provider",
            "/workspace/provider",
        ] {
            let tmp = TempDir::new().unwrap();
            write_rust(
                tmp.path(),
                &format!("[dependencies]\nprovider = {{ path = \"{path}\" }}\nserde = \"1\"\n"),
                "// nothing",
            );
            check_rust_path_dependencies(tmp.path()).expect(path);
        }
    }

    #[test]
    fn lint_rejects_unrewritten_workspace_placeholder() {
        let tmp = TempDir::new().unwrap();
        write_rust(
            tmp.path(),
            "cloacina-macros = { path = \"__WORKSPACE__/crates/cloacina-macros\" }",
            "// nothing",
        );
        let err = lint_footguns(tmp.path(), PackageLanguage::Rust, &meta("rust", None, None))
            .unwrap_err();
        assert!(format!("{err:?}").contains("__WORKSPACE__"));
    }

    #[test]
    fn lint_rust_cg_requires_graph_name() {
        let tmp = TempDir::new().unwrap();
        write_rust(
            tmp.path(),
            "[package]",
            "#[cloacina_macros::computation_graph(trigger = reactor(\"r\"))]\npub mod g {}",
        );
        let err = lint_footguns(tmp.path(), PackageLanguage::Rust, &meta("rust", None, None))
            .unwrap_err();
        assert!(format!("{err:?}").contains("graph_name"));
        // declaring graph_name clears it
        lint_footguns(
            tmp.path(),
            PackageLanguage::Rust,
            &meta("rust", Some("g"), None),
        )
        .unwrap();
    }

    #[test]
    fn lint_rejects_cron_trigger_in_workflow_triggers_list() {
        let tmp = TempDir::new().unwrap();
        write_rust(
            tmp.path(),
            "[package]",
            "#[trigger(on = \"wf\", cron = \"0 0 * * * *\")]\npub async fn nightly() {}\n\n\
             #[workflow(name = \"wf\", triggers = [\"nightly\"])]\npub mod wf {}",
        );
        let err = lint_footguns(tmp.path(), PackageLanguage::Rust, &meta("rust", None, None))
            .unwrap_err();
        assert!(format!("{err:?}").contains("nightly"));
    }

    /// CLOACINA-T-1224: a `reactor("..")` entry is not a trigger name, even
    /// when a cron trigger has the same name.
    #[test]
    fn lint_reads_a_reactor_entry_as_no_trigger_name() {
        let tmp = TempDir::new().unwrap();
        write_rust(
            tmp.path(),
            "[package]",
            "#[trigger(on = \"wf\", cron = \"0 0 * * * *\")]\npub async fn nightly() {}\n\n\
             #[workflow(name = \"wf\", triggers = [reactor(\"nightly\", when = \"payload.x > 1\")])]\n\
             pub mod wf {}",
        );
        lint_footguns(tmp.path(), PackageLanguage::Rust, &meta("rust", None, None)).unwrap();
        assert_eq!(
            quoted_strings(&without_reactor_entries(
                "\"a\", reactor(\"b\", when = \"f(x) > 1\"), \"c\""
            )),
            vec!["a", "c"]
        );
    }

    #[test]
    fn lint_allows_cron_trigger_bound_via_on() {
        let tmp = TempDir::new().unwrap();
        write_rust(
            tmp.path(),
            "[package]",
            "#[trigger(on = \"wf\", cron = \"0 0 * * * *\")]\npub async fn nightly() {}\n\n\
             #[workflow(name = \"wf\")]\npub mod wf {}",
        );
        lint_footguns(tmp.path(), PackageLanguage::Rust, &meta("rust", None, None)).unwrap();
    }

    #[test]
    fn lint_python_cg_requires_graph_name() {
        let tmp = TempDir::new().unwrap();
        let mod_dir = tmp.path().join("workflow/g");
        fs::create_dir_all(&mod_dir).unwrap();
        fs::write(
            mod_dir.join("graph.py"),
            "import cloaca\nwith cloaca.ComputationGraphBuilder(\"g\"):\n    pass\n",
        )
        .unwrap();
        let err = lint_footguns(
            tmp.path(),
            PackageLanguage::Python,
            &meta("python", None, Some("g.graph")),
        )
        .unwrap_err();
        assert!(format!("{err:?}").contains("graph_name"));
    }

    /// CLOACINA-T-1666: a reactor is no sign of a graph. A module that only
    /// declares reactors is a workflow package to the loader. A comment about
    /// a graph is not a graph.
    #[test]
    fn lint_python_reactor_needs_no_graph_name() {
        for source in [
            "import cloaca\ncloaca.workflow(triggers=[cloaca.reactor(\"prices\")])\n",
            "import cloaca\n@cloaca.reactor(name=\"r\", accumulators=[\"a\"])\nclass R:\n    pass\n",
            "import cloaca\n# The graph uses ComputationGraphBuilder(...)\n",
        ] {
            let tmp = TempDir::new().unwrap();
            fs::create_dir_all(tmp.path().join("workflow/w")).unwrap();
            fs::write(tmp.path().join("workflow/w/tasks.py"), source).unwrap();
            lint_footguns(
                tmp.path(),
                PackageLanguage::Python,
                &meta("python", None, Some("w.tasks")),
            )
            .expect(source);
        }
    }
}
