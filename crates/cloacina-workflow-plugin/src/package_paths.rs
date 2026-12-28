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

//! The check of the paths that a package names (CLOACINA-T-1662).
//!
//! A package is a source archive of one folder. A path that leaves the folder
//! names a file of the machine that builds the package. The compiler builds
//! packages of a tenant, and the errors of cargo quote the file that it
//! cannot read. So [`check_package_paths`] refuses each relative path that
//! leaves the folder, before cargo runs. `cloacinactl` makes the same check
//! before the upload, to tell the author.
//!
//! The function accepts an absolute path: a provider or a crate can be on the disk
//! of the compiler. The function gives it back, and `cloacinactl` warns.

use std::path::{Component, Path, PathBuf};

/// The dependency tables. Cargo also takes the old spelling with `_`.
const DEPENDENCY_TABLES: [&str; 3] = ["dependencies", "build-dependencies", "build_dependencies"];
const DEV_DEPENDENCY_TABLES: [&str; 2] = ["dev-dependencies", "dev_dependencies"];

/// An absolute path that a package names. The archive does not hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsolutePath {
    /// Where the path is, for example ``Cargo.toml: the dependency `jobs` ``.
    pub place: String,
    /// The path.
    pub path: String,
}

/// Check each path that the package in `dir` names. `language` is the
/// resolved `[metadata].language`.
///
/// - `[metadata.providers]` of `package.toml`: a `path` must be absolute. The
///   compiler resolves the providers in a folder of its own, so a relative
///   path never finds a crate of the package.
/// - `Cargo.toml` of a Rust package, and of each crate in the folder that it
///   uses by `path`. A path must not leave the package folder. A key with
///   `workspace = true` needs a `[workspace]` in the package folder.
///
/// The check reads the text of each path. It does not follow symbolic links.
/// It skips a file that it cannot read or parse: the build reports that.
///
/// It returns the absolute paths.
///
/// # Errors
///
/// Returns a message that names the file and the path, for the first path or
/// key that the package cannot have.
pub fn check_package_paths(dir: &Path, language: &str) -> Result<Vec<AbsolutePath>, String> {
    let mut absolute = Vec::new();
    check_providers(dir, &mut absolute)?;
    // The compiler runs cargo for each language that is not Python.
    if language != "python" {
        let root = read_toml(&dir.join("Cargo.toml"));
        let workspace = root.is_some_and(|cargo| cargo.contains_key("workspace"));
        let mut crates = vec![PathBuf::new()];
        let mut next = 0;
        while let Some(folder) = crates.get(next).cloned() {
            next += 1;
            for used in check_crate(dir, &folder, workspace, &mut absolute)? {
                if !crates.contains(&used) {
                    crates.push(used);
                }
            }
        }
    }
    Ok(absolute)
}

fn read_toml(path: &Path) -> Option<toml::Table> {
    std::fs::read_to_string(path).ok()?.parse().ok()
}

fn check_providers(dir: &Path, absolute: &mut Vec<AbsolutePath>) -> Result<(), String> {
    let manifest = read_toml(&dir.join("package.toml"));
    let Some(providers) = manifest
        .as_ref()
        .and_then(|m| m.get("metadata")?.get("providers")?.as_table())
    else {
        return Ok(());
    };
    for (name, spec) in providers {
        let Some(path) = spec.get("path").and_then(|p| p.as_str()) else {
            continue;
        };
        let place = format!("package.toml: the provider `{name}`");
        if !Path::new(path).is_absolute() {
            return Err(format!(
                "{place} has the relative path \"{path}\". The compiler does not resolve a \
                 provider path from the package folder. Use a version or a git dependency, or \
                 the absolute path of the provider on the machine of the compiler."
            ));
        }
        absolute.push(AbsolutePath {
            place,
            path: path.to_string(),
        });
    }
    Ok(())
}

/// Check the `Cargo.toml` in `folder`, a path from the package folder. It
/// returns the folders of the crates that this crate uses by `path`.
/// `workspace`: the package has a `[workspace]`, so the crates in its folder
/// are members, and cargo reads their `[dev-dependencies]` too.
fn check_crate(
    dir: &Path,
    folder: &Path,
    workspace: bool,
    absolute: &mut Vec<AbsolutePath>,
) -> Result<Vec<PathBuf>, String> {
    let file = folder.join("Cargo.toml");
    let Some(cargo) = read_toml(&dir.join(&file)) else {
        return Ok(Vec::new());
    };
    let file = file.display().to_string();
    let is_root = folder.as_os_str().is_empty();

    if let Some(key) = inherited_key(&cargo)
        && !folder.ancestors().any(|parent| {
            read_toml(&dir.join(parent).join("Cargo.toml"))
                .is_some_and(|c| c.contains_key("workspace"))
        })
    {
        return Err(format!(
            "{file}: `{key}` comes from a Cargo workspace (`workspace = true`), and the package \
             folder has no `[workspace]`. A package archive holds the package folder only, so \
             the build on the server cannot find the workspace. Copy the value of `{key}` from \
             the `Cargo.toml` of the workspace into this file, and do the same for each other \
             key with `workspace = true`."
        ));
    }

    let mut crates = Vec::new();
    for (what, path, is_crate) in crate_paths(&cargo, is_root, is_root || workspace) {
        if Path::new(&path).is_absolute() {
            absolute.push(AbsolutePath {
                place: format!("{file}: {what}"),
                path,
            });
            continue;
        }
        let Some(inside) = join_inside(folder, Path::new(&path)) else {
            return Err(format!(
                "{file}: {what} has the path \"{path}\", which is outside the package folder. A \
                 package archive holds the package folder only, so the build on the server \
                 cannot find this path. Move the crate or the file into the package folder, or \
                 use a version or a git dependency."
            ));
        };
        if is_crate {
            crates.push(inside);
        }
    }
    Ok(crates)
}

/// The first key of a `Cargo.toml` that inherits from a `[workspace]`:
/// `package.edition`, `lints`, or a dependency such as `dependencies.serde`.
fn inherited_key(cargo: &toml::Table) -> Option<String> {
    let inherits =
        |value: &toml::Value| value.get("workspace").and_then(|w| w.as_bool()) == Some(true);
    if cargo.get("lints").is_some_and(inherits) {
        return Some("lints".to_string());
    }
    let mut tables: Vec<(String, &toml::Table)> = Vec::new();
    if let Some(package) = cargo.get("package").and_then(|p| p.as_table()) {
        tables.push(("package".to_string(), package));
    }
    for (name, table) in dependency_tables(cargo, true) {
        tables.push((name, table));
    }
    tables.iter().find_map(|(name, table)| {
        table
            .iter()
            .find(|(_, value)| inherits(value))
            .map(|(key, _)| format!("{name}.{key}"))
    })
}

/// The dependency tables of a `Cargo.toml` and of each `[target.<cfg>]`, with
/// their names. `dev`: also the `dev-dependencies`.
fn dependency_tables(cargo: &toml::Table, dev: bool) -> Vec<(String, &toml::Table)> {
    let mut parents = vec![(String::new(), cargo)];
    if let Some(targets) = cargo.get("target").and_then(|t| t.as_table()) {
        for (cfg, target) in targets {
            if let Some(target) = target.as_table() {
                parents.push((format!("target.{cfg}."), target));
            }
        }
    }
    let mut out = Vec::new();
    for (prefix, parent) in parents {
        let dev_tables: &[&str] = if dev { &DEV_DEPENDENCY_TABLES } else { &[] };
        for kind in DEPENDENCY_TABLES.iter().chain(dev_tables) {
            if let Some(table) = parent.get(*kind).and_then(|t| t.as_table()) {
                out.push((format!("{prefix}{kind}"), table));
            }
        }
    }
    out
}

/// Each path of a `Cargo.toml` that cargo reads for a build: what it is, the
/// path, and whether it is the folder of a crate. Cargo reads `[patch]`,
/// `[replace]` and `[workspace]` of the package itself only (`is_root`), not
/// of a crate that it uses. `dev`: cargo reads the `[dev-dependencies]`.
fn crate_paths(cargo: &toml::Table, is_root: bool, dev: bool) -> Vec<(String, String, bool)> {
    let mut tables: Vec<&toml::Table> = dependency_tables(cargo, dev)
        .into_iter()
        .map(|(_, table)| table)
        .collect();
    if is_root {
        tables.extend(cargo.get("replace").and_then(|t| t.as_table()));
        tables.extend(
            cargo
                .get("workspace")
                .and_then(|w| w.get("dependencies")?.as_table()),
        );
        if let Some(patches) = cargo.get("patch").and_then(|t| t.as_table()) {
            tables.extend(patches.values().filter_map(|t| t.as_table()));
        }
    }
    let mut out = Vec::new();
    for table in tables {
        for (name, spec) in table {
            if let Some(path) = spec.get("path").and_then(|p| p.as_str()) {
                out.push((format!("the dependency `{name}`"), path.to_string(), true));
            }
        }
    }
    if is_root
        && let Some(members) = cargo
            .get("workspace")
            .and_then(|w| w.get("members")?.as_array())
    {
        out.extend(members.iter().filter_map(|m| {
            let what = "a member of `[workspace]`".to_string();
            Some((what, m.as_str()?.to_string(), true))
        }));
    }
    for (table, key) in [
        ("package", "workspace"),
        ("package", "build"),
        ("project", "workspace"),
        ("project", "build"),
        ("lib", "path"),
    ] {
        if let Some(path) = cargo
            .get(table)
            .and_then(|t| t.get(key))
            .and_then(|p| p.as_str())
        {
            out.push((format!("`{table}.{key}`"), path.to_string(), false));
        }
    }
    out
}

/// `folder` joined with the relative `path`, by the text only. `None` when the
/// result leaves the package folder.
fn join_inside(folder: &Path, path: &Path) -> Option<PathBuf> {
    let mut out = folder.to_path_buf();
    for part in path.components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, text: &str) {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn check_cargo(cargo: &str) -> Result<Vec<AbsolutePath>, String> {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "Cargo.toml", cargo);
        check_package_paths(tmp.path(), "rust")
    }

    fn check_provider(spec: &str, language: &str) -> Result<Vec<AbsolutePath>, String> {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "package.toml",
            &format!("[metadata.providers]\njobs = {spec}\n"),
        );
        check_package_paths(tmp.path(), language)
    }

    /// The check refuses a relative provider path, for each language: the
    /// compiler would resolve it from a folder of its own.
    #[test]
    fn a_relative_provider_path_is_refused() {
        for language in ["python", "rust"] {
            for path in [
                "../jobs",
                "../../../../srv/jobs",
                "providers/jobs",
                "./jobs",
            ] {
                let err =
                    check_provider(&format!("{{ path = \"{path}\" }}"), language).expect_err(path);
                assert!(
                    err.contains("package.toml") && err.contains("jobs"),
                    "{err}"
                );
                assert!(err.contains(path), "{err}");
            }
        }
    }

    /// An absolute provider path is a crate on the machine of the compiler.
    #[test]
    fn an_absolute_provider_path_is_given_back() {
        let found = check_provider("{ path = \"/workspace/providers/jobs\" }", "python").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "/workspace/providers/jobs");
        for spec in ["\"0.1\"", "{ git = \"https://git.example.com/jobs\" }"] {
            assert_eq!(check_provider(spec, "python").unwrap(), vec![]);
        }
    }

    #[test]
    fn a_cargo_path_outside_the_package_folder_is_refused() {
        for (cargo, path) in [
            ("[dependencies]\njobs = { path = \"../jobs\" }", "../jobs"),
            (
                "[dev-dependencies]\njobs = { path = \"crates/../../jobs\" }",
                "crates/../../jobs",
            ),
            (
                "[target.'cfg(unix)'.dependencies]\njobs = { path = \"../jobs\" }",
                "../jobs",
            ),
            (
                "[patch.crates-io]\njobs = { path = \"../jobs\" }",
                "../jobs",
            ),
            (
                "[workspace.dependencies]\njobs = { path = \"../jobs\" }",
                "../jobs",
            ),
            ("[workspace]\nmembers = [\"../jobs\"]", "../jobs"),
            (
                "[dev_dependencies]\njobs = { path = \"../jobs\" }",
                "../jobs",
            ),
            ("[package]\nworkspace = \"..\"", ".."),
            ("[package]\nbuild = \"../build.rs\"", "../build.rs"),
            ("[lib]\npath = \"../lib.rs\"", "../lib.rs"),
        ] {
            let err = check_cargo(cargo).expect_err(cargo);
            assert!(err.contains("outside the package folder"), "{err}");
            assert!(err.contains(&format!("\"{path}\"")), "{err}");
        }
    }

    #[test]
    fn a_cargo_path_inside_the_package_folder_is_accepted() {
        for path in ["jobs", "./crates/jobs", "crates/../jobs"] {
            let cargo = format!("[dependencies]\njobs = {{ path = \"{path}\" }}\nserde = \"1\"\n");
            assert_eq!(check_cargo(&cargo).unwrap(), vec![], "{path}");
        }
        let found = check_cargo("[dependencies]\njobs = { path = \"/workspace/jobs\" }").unwrap();
        assert_eq!(found[0].path, "/workspace/jobs");
    }

    /// A crate in the package folder can leave the folder too. Its paths
    /// start from its own folder. Cargo reads its dev-dependencies only when
    /// the package has a `[workspace]`.
    #[test]
    fn a_crate_of_the_package_is_checked_too() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "Cargo.toml",
            "[dependencies]\njobs = { path = \"crates/jobs\" }",
        );
        let jobs = "crates/jobs/Cargo.toml";
        write(
            tmp.path(),
            jobs,
            "[dependencies]\nshared = { path = \"../../shared\" }\n\
             [dev-dependencies]\ntestkit = { path = \"../../../testkit\" }",
        );
        write(
            tmp.path(),
            "shared/Cargo.toml",
            "[dependencies]\njobs = { path = \"../crates/jobs\" }",
        );
        check_package_paths(tmp.path(), "rust").unwrap();

        let root = "[dependencies]\njobs = { path = \"crates/jobs\" }\n[workspace]";
        write(tmp.path(), "Cargo.toml", root);
        let err = check_package_paths(tmp.path(), "rust").unwrap_err();
        assert!(err.contains(jobs) && err.contains("testkit"), "{err}");

        write(
            tmp.path(),
            jobs,
            "[dependencies]\nshared = { path = \"../../../shared\" }",
        );
        let err = check_package_paths(tmp.path(), "rust").unwrap_err();
        assert!(err.contains(jobs) && err.contains("shared"), "{err}");
    }

    /// The check refuses a key from a `[workspace]` above the package folder,
    /// and the message names it. It accepts a `[workspace]` in the folder.
    #[test]
    fn a_key_of_a_workspace_outside_the_package_is_refused() {
        for (cargo, key) in [
            (
                "[package]\nname = \"p\"\nedition.workspace = true",
                "package.edition",
            ),
            (
                "[dependencies]\nserde = { workspace = true, features = [\"derive\"] }",
                "dependencies.serde",
            ),
            ("[lints]\nworkspace = true", "lints"),
        ] {
            let err = check_cargo(cargo).expect_err(cargo);
            assert!(err.contains(&format!("`{key}`")), "{err}");
            assert!(err.contains("Copy the value"), "{err}");
            check_cargo(&format!("{cargo}\n[workspace]\n")).expect(cargo);
        }

        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "Cargo.toml",
            "[workspace]\n[dependencies]\njobs = { path = \"crates/jobs\" }",
        );
        write(
            tmp.path(),
            "crates/jobs/Cargo.toml",
            "[package]\nedition.workspace = true",
        );
        check_package_paths(tmp.path(), "rust").unwrap();
    }
}
