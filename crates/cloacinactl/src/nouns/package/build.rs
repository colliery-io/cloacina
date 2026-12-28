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

//! `cloacinactl package build`: run `cargo build` for a Rust package. For a
//! Python package, lock the dependencies, and with `--vendor` vendor them.

use std::path::Path;
use std::process::Command;

use super::manifest::{self, PackageLanguage};
use super::vendor::VendorArgs;
use crate::shared::error::CliError;

pub(crate) fn run(dir: &Path, release: bool, vendor: &VendorArgs) -> Result<(), CliError> {
    // A Python package has nothing to compile. Its build step locks the
    // dependencies that pyproject.toml declares into requirements.lock, and
    // with --vendor installs them into vendor/<platform>/ (CLOACINA-T-1048,
    // CLOACINA-T-1073). `publish` calls this, so a publish locks too.
    let meta = manifest::read_metadata(dir)?;
    // CLOACINA-T-1662: the check of `validate`. A local build finds a path
    // outside the package folder, and the build on the server does not.
    manifest::check_paths(dir, &meta)?;
    if manifest::language(&meta)? == PackageLanguage::Python {
        super::vendor::run(dir, vendor)?;
        println!(
            "built {} (python: nothing to compile; use `package pack` to archive it)",
            dir.display()
        );
        return Ok(());
    }

    if !dir.join("Cargo.toml").exists() {
        return Err(CliError::UserError(format!(
            "{} has no Cargo.toml",
            dir.display()
        )));
    }
    // CLOACINA-T-1506: two different versions stop the build before cargo
    // runs. `publish` builds first, so it stops here too.
    manifest::check_rust_versions(dir)?;

    let mut cmd = Command::new("cargo");
    cmd.args(cargo_args(dir, release)?).current_dir(dir);

    let status = cmd
        .status()
        .map_err(|e| CliError::UserError(format!("failed to spawn cargo: {e}")))?;

    if !status.success() {
        return Err(CliError::UserError(format!(
            "cargo build exited with status {status}"
        )));
    }

    let profile = if release { "release" } else { "debug" };
    println!("built {} in {} profile", dir.display(), profile);
    Ok(())
}

/// The cargo arguments of the build. The build always turns on the `packaged`
/// feature (CLOACINA-T-1502). Without it, the macros emit code that names
/// `::cloacina`, and a package with only `cloacina-workflow` fails.
///
/// A package that declares the feature gets `cargo build --features
/// packaged`. A package that does not declare it gets `cargo rustc --lib`,
/// with the feature `cfg` for its own crate only. The server compiler adds the
/// feature to the manifest itself. This command does not change the files of
/// the package.
fn cargo_args(dir: &Path, release: bool) -> Result<Vec<String>, CliError> {
    let manifest_path = dir.join("Cargo.toml");
    let raw = std::fs::read_to_string(&manifest_path).map_err(|e| {
        CliError::UserError(format!("failed to read {}: {e}", manifest_path.display()))
    })?;
    let manifest: toml::Table = raw.parse().map_err(|e| {
        CliError::UserError(format!("failed to parse {}: {e}", manifest_path.display()))
    })?;
    let declared = manifest
        .get("features")
        .and_then(|f| f.as_table())
        .is_some_and(|f| f.contains_key("packaged"));

    let mut args: Vec<String> = Vec::new();
    if declared {
        args.extend(["build", "--features", "packaged"].map(String::from));
    } else {
        args.extend(["rustc", "--lib"].map(String::from));
    }
    if release {
        args.push("--release".to_string());
    }
    if !declared {
        args.extend(
            [
                "--",
                "--cfg",
                "feature=\"packaged\"",
                "--check-cfg",
                "cfg(feature, values(\"packaged\"))",
            ]
            .map(String::from),
        );
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Make a Rust package with no dependencies. Its library does not compile
    /// without the `packaged` feature. `features` is the `[features]` table of
    /// `Cargo.toml`, or empty for none.
    fn packaged_probe_package(dir: &Path, features: &str) {
        std::fs::create_dir_all(dir.join("src")).expect("mkdir src");
        std::fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"t1502-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
                 {features}"
            ),
        )
        .expect("write Cargo.toml");
        std::fs::write(
            dir.join("package.toml"),
            "[package]\nname = \"t1502-probe\"\nversion = \"0.0.0\"\n\n\
             [metadata]\nworkflow_name = \"t1502_probe\"\n",
        )
        .expect("write package.toml");
        std::fs::write(
            dir.join("src/lib.rs"),
            "#[cfg(not(feature = \"packaged\"))]\n\
             compile_error!(\"the packaged feature is off\");\n",
        )
        .expect("write src/lib.rs");
    }

    /// CLOACINA-T-1502: the build turns on the `packaged` feature when the
    /// package does not declare it. The build does not change `Cargo.toml`.
    #[test]
    fn build_turns_on_an_undeclared_packaged_feature() {
        let tmp = tempfile::tempdir().expect("tempdir");
        packaged_probe_package(tmp.path(), "");
        let before = std::fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();

        let result = run(tmp.path(), false, &VendorArgs::default());

        assert!(result.is_ok(), "build failed: {:?}", result.err());
        let after = std::fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert_eq!(before, after, "the build changed Cargo.toml");
    }

    /// CLOACINA-T-1502: a package that declares `packaged` builds with it on.
    #[test]
    fn build_turns_on_a_declared_packaged_feature() {
        let tmp = tempfile::tempdir().expect("tempdir");
        packaged_probe_package(tmp.path(), "[features]\npackaged = []\n");

        let result = run(tmp.path(), false, &VendorArgs::default());

        assert!(result.is_ok(), "build failed: {:?}", result.err());
    }

    /// CLOACINA-T-1502: a package that turns `packaged` on by default still
    /// builds.
    #[test]
    fn build_accepts_packaged_on_by_default() {
        let tmp = tempfile::tempdir().expect("tempdir");
        packaged_probe_package(
            tmp.path(),
            "[features]\ndefault = [\"packaged\"]\npackaged = []\n",
        );

        let result = run(tmp.path(), false, &VendorArgs::default());

        assert!(result.is_ok(), "build failed: {:?}", result.err());
    }

    /// CLOACINA-T-1506: a Rust package whose `Cargo.toml` version differs
    /// from its `package.toml` version does not build. `publish` builds
    /// first, so it stops here before cargo runs.
    #[test]
    fn build_refuses_two_versions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        packaged_probe_package(tmp.path(), "");
        let cargo = tmp.path().join("Cargo.toml");
        let text = std::fs::read_to_string(&cargo).unwrap();
        std::fs::write(
            &cargo,
            text.replacen("version = \"0.0.0\"", "version = \"0.0.1\"", 1),
        )
        .unwrap();

        let err = run(tmp.path(), false, &VendorArgs::default())
            .unwrap_err()
            .to_string();

        for part in ["Cargo.toml", "package.toml", "0.0.1", "0.0.0"] {
            assert!(err.contains(part), "{part} not in: {err}");
        }
        assert!(!tmp.path().join("target").exists(), "cargo ran");
    }
}
