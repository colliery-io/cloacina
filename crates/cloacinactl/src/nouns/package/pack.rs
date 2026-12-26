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

//! `cloacinactl package pack`: archive a package folder into a `.cloacina`
//! file, record its git source, and with `--sign` sign it.

use std::path::{Path, PathBuf};

use super::manifest::{self, PackageLanguage};
use crate::shared::error::CliError;

/// Whether `pack` writes the package's source into `[metadata] source`
/// (CLOACINA-T-1372).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordSource {
    /// From git, when the package folder is in a git checkout.
    FromGit,
    /// No source (`--no-source`).
    Off,
}

pub(crate) fn run(
    dir: &Path,
    out: Option<&Path>,
    sign: Option<&Path>,
    record_source: RecordSource,
) -> Result<(), CliError> {
    let produced = pack_to(dir, out, record_source)?;
    // CLOACINA-T-1062: `--sign` writes the signature beside the archive
    // (`<archive>.sig`). `package upload` sends it with the archive. The
    // archive's path stays the one line on stdout.
    if let Some(key_file) = sign {
        let signature = super::sign::sign_archive_to_file(&produced, key_file)?;
        eprintln!("signature: {}", signature.display());
    }
    println!("{}", produced.display());
    Ok(())
}

/// Check the package source and pack it into a `.cloacina` archive. It
/// returns the path of the archive. `pack` and `publish` both use it.
///
/// CLOACINA-T-0665: it uses `[metadata].language` to choose. For a Python
/// package, it first checks the `workflow/` layout of the server. So a module
/// with a bad layout fails here, not at upload. The read of the manifest
/// through `CloacinaMetadata` also refuses `package_type` and
/// `[[metadata.triggers]]`.
///
/// CLOACINA-T-1372: with `RecordSource::FromGit`, a package folder in a git
/// checkout gets `[metadata] source` in the `package.toml` of the archive. So
/// the content hash and the signature cover it. When the author wrote a
/// `source` in `package.toml`, the function keeps it with no change.
pub(crate) fn pack_to(
    dir: &Path,
    out: Option<&Path>,
    record_source: RecordSource,
) -> Result<PathBuf, CliError> {
    let meta = manifest::read_metadata(dir)?;
    let lang = manifest::language(&meta)?;
    match lang {
        PackageLanguage::Python => {
            manifest::validate_python_layout(dir, &meta)?;
            // CLOACINA-T-1048: the Python version and the vendored platforms.
            let name = manifest::read_manifest(dir)?.package.name;
            manifest::validate_python_env(dir, &name, &meta, None)?;
            // CLOACINA-T-1073: dependencies ship as a lock file for the
            // compiler, or in vendor/.
            super::vendor::check_dependencies_ship(dir, &name)?;
        }
        PackageLanguage::Rust => manifest::validate_rust_layout(dir)?,
    }
    manifest::lint_footguns(dir, lang, &meta)?;

    // CLOACINA-T-0735: fidius's pack re-parses the manifest with its strict
    // header schema, and the archive carries package.toml verbatim. When the
    // on-disk manifest is MINIMAL (resolver-defaulted), stage a copy with the
    // RESOLVED manifest so (a) fidius accepts it and (b) every produced
    // archive carries the fully-resolved form — consumers never depend on
    // resolution having happened.
    let raw = std::fs::read_to_string(dir.join("package.toml"))
        .map_err(|e| CliError::UserError(format!("read package.toml: {e}")))?;
    let mut resolved = cloacina_workflow_plugin::manifest::resolve_manifest_str(&raw, dir)
        .map_err(CliError::UserError)?;
    if record_source == RecordSource::FromGit
        && let Some(source) = super::source::read_git_source(dir)
    {
        add_source(&mut resolved, &source)?;
    }
    let raw_value: toml::Value = toml::from_str(&raw)
        .map_err(|e| CliError::UserError(format!("invalid package.toml: {e}")))?;

    let produced = if raw_value == resolved {
        fidius_core::package::pack_package(dir, out)
            .map_err(|e| CliError::UserError(format!("pack_package failed: {e}")))?
    } else {
        let stage =
            tempfile::tempdir().map_err(|e| CliError::UserError(format!("staging dir: {e}")))?;
        let stage_dir = stage.path().join(
            dir.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "package".to_string()),
        );
        copy_package_tree(dir, &stage_dir)?;
        std::fs::write(
            stage_dir.join("package.toml"),
            toml::to_string_pretty(&resolved)
                .map_err(|e| CliError::UserError(format!("serialize manifest: {e}")))?,
        )
        .map_err(|e| CliError::UserError(format!("write resolved manifest: {e}")))?;
        // Default output is the CURRENT directory (same as the unstaged
        // path), so staging doesn't change where the archive lands.
        fidius_core::package::pack_package(&stage_dir, out)
            .map_err(|e| CliError::UserError(format!("pack_package failed: {e}")))?
    };

    Ok(produced.path)
}

/// Put `source` in `[metadata]` of the resolved manifest, unless the manifest
/// has one.
fn add_source(
    doc: &mut toml::Value,
    source: &cloacina_workflow_plugin::PackageSource,
) -> Result<(), CliError> {
    let Some(meta) = doc.get_mut("metadata").and_then(|m| m.as_table_mut()) else {
        return Ok(());
    };
    if meta.contains_key("source") {
        return Ok(());
    }
    let value = toml::Value::try_from(source)
        .map_err(|e| CliError::UserError(format!("serialize the package source: {e}")))?;
    meta.insert("source".to_string(), value);
    Ok(())
}

/// Copy a package source tree and its subfolders into `dst`. It skips the
/// build output and VCS folders that do not go in an archive (`target`,
/// `.git`, `node_modules`, `__pycache__`). It also skips old archives.
fn copy_package_tree(src: &Path, dst: &Path) -> Result<(), CliError> {
    std::fs::create_dir_all(dst).map_err(|e| CliError::UserError(format!("staging copy: {e}")))?;
    for entry in
        std::fs::read_dir(src).map_err(|e| CliError::UserError(format!("staging copy: {e}")))?
    {
        let entry = entry.map_err(|e| CliError::UserError(format!("staging copy: {e}")))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            "target" | ".git" | "node_modules" | "__pycache__"
        ) || name_str.ends_with(".cloacina")
        {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_package_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)
                .map_err(|e| CliError::UserError(format!("staging copy {name_str}: {e}")))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! CLOACINA-T-1372: `pack` records the source of a package packed in a
    //! git checkout, for Rust and Python packages.

    use super::*;
    use crate::nouns::package::new::{ScaffoldKind, ScaffoldLang};
    use cloacina_workflow_plugin::PackageSource;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Robin",
                "-c",
                "user.email=robin@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn head(dir: &Path) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// A git repository with a new package at `sub` (`""` means the root), in a
    /// commit, with a remote URL that holds a token.
    fn repo_with_package(lang: ScaffoldLang, sub: &str) -> (tempfile::TempDir, PathBuf) {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        git(
            repo.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://robin:tok3n@git.example.com/team/jobs.git",
            ],
        );
        let dir = if sub.is_empty() {
            repo.path().join("pkg")
        } else {
            repo.path().join(sub)
        };
        crate::nouns::package::new::run("jobs-pkg", lang, ScaffoldKind::Workflow, Some(&dir))
            .unwrap();
        // The package at the root: move its files up.
        let dir = if sub.is_empty() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                std::fs::rename(entry.path(), repo.path().join(entry.file_name())).unwrap();
            }
            std::fs::remove_dir(&dir).unwrap();
            repo.path().to_path_buf()
        } else {
            dir
        };
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-q", "-m", "package"]);
        (repo, dir)
    }

    /// Pack `dir` and read `[metadata] source` back from the archive.
    fn packed_source(dir: &Path, record: RecordSource) -> Option<PackageSource> {
        let out_dir = tempfile::tempdir().unwrap();
        let archive = out_dir.path().join("pkg.cloacina");
        let produced = pack_to(dir, Some(&archive), record).unwrap();
        let extract = out_dir.path().join("x");
        std::fs::create_dir_all(&extract).unwrap();
        let source_dir =
            cloacina_workflow_plugin::unpack_limit::unpack_package(&produced, &extract).unwrap();
        cloacina_workflow_plugin::manifest::load_resolved_manifest(&source_dir)
            .unwrap()
            .metadata
            .source
    }

    #[test]
    fn a_clean_checkout_records_remote_commit_and_path() {
        for lang in [ScaffoldLang::Rust, ScaffoldLang::Python] {
            let (repo, dir) = repo_with_package(lang, "");
            let source = packed_source(&dir, RecordSource::FromGit).unwrap();
            assert_eq!(
                source.repository.as_deref(),
                Some("https://git.example.com/team/jobs.git"),
                "the token is stripped"
            );
            assert_eq!(source.commit.as_deref(), Some(head(repo.path()).as_str()));
            assert_eq!(source.path.as_deref(), Some("."));
            assert_eq!(source.dirty, Some(false));
        }
    }

    #[test]
    fn a_package_in_a_subfolder_records_its_path() {
        for lang in [ScaffoldLang::Rust, ScaffoldLang::Python] {
            let (_repo, dir) = repo_with_package(lang, "packages/jobs");
            let source = packed_source(&dir, RecordSource::FromGit).unwrap();
            assert_eq!(source.path.as_deref(), Some("packages/jobs"));
            assert_eq!(source.dirty, Some(false));
        }
    }

    #[test]
    fn uncommitted_changes_mark_the_package_dirty() {
        for lang in [ScaffoldLang::Rust, ScaffoldLang::Python] {
            let (_repo, dir) = repo_with_package(lang, "packages/jobs");
            let manifest = dir.join("package.toml");
            let text = std::fs::read_to_string(&manifest).unwrap();
            std::fs::write(&manifest, format!("{text}\n# changed\n")).unwrap();
            let source = packed_source(&dir, RecordSource::FromGit).unwrap();
            assert_eq!(source.dirty, Some(true));
        }
    }

    #[test]
    fn no_source_flag_and_a_folder_outside_git_record_none() {
        let (_repo, dir) = repo_with_package(ScaffoldLang::Python, "packages/jobs");
        assert_eq!(packed_source(&dir, RecordSource::Off), None);

        let plain = tempfile::tempdir().unwrap();
        let dir = plain.path().join("jobs");
        crate::nouns::package::new::run(
            "jobs-pkg",
            ScaffoldLang::Python,
            ScaffoldKind::Workflow,
            Some(&dir),
        )
        .unwrap();
        if super::super::source::read_git_source(&dir).is_none() {
            assert_eq!(packed_source(&dir, RecordSource::FromGit), None);
        }
    }

    #[test]
    fn a_source_written_by_hand_is_kept() {
        let (_repo, dir) = repo_with_package(ScaffoldLang::Python, "packages/jobs");
        let manifest = dir.join("package.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        let text = text.replacen(
            "[metadata]",
            "[metadata]\nsource = { repository = \"https://git.example.com/other.git\" }",
            1,
        );
        std::fs::write(&manifest, text).unwrap();
        let source = packed_source(&dir, RecordSource::FromGit).unwrap();
        assert_eq!(
            source,
            PackageSource {
                repository: Some("https://git.example.com/other.git".to_string()),
                ..Default::default()
            }
        );
    }

    /// CLOACINA-T-1506: a Rust package whose `Cargo.toml` version differs
    /// from its `package.toml` version does not pack. The error names both
    /// files and both versions.
    #[test]
    fn a_rust_package_with_two_versions_does_not_pack() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("jobs");
        crate::nouns::package::new::run(
            "jobs-pkg",
            ScaffoldLang::Rust,
            ScaffoldKind::Workflow,
            Some(&dir),
        )
        .unwrap();
        let cargo = dir.join("Cargo.toml");
        let text = std::fs::read_to_string(&cargo).unwrap();
        assert!(text.contains("version = \"0.1.0\""));
        std::fs::write(
            &cargo,
            text.replacen("version = \"0.1.0\"", "version = \"0.2.0\"", 1),
        )
        .unwrap();

        let archive = tmp.path().join("pkg.cloacina");
        let err = pack_to(&dir, Some(&archive), RecordSource::Off)
            .unwrap_err()
            .to_string();
        for part in ["Cargo.toml", "package.toml", "0.2.0", "0.1.0"] {
            assert!(err.contains(part), "{part} not in: {err}");
        }
        assert!(!archive.exists(), "no archive for a refused package");
    }

    /// A new Rust package at `<tmp>/jobs`, and a provider crate beside it at
    /// `<tmp>/provider`. The package depends on the provider at `path`.
    fn package_with_provider(path: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let provider = tmp.path().join("provider");
        std::fs::create_dir_all(provider.join("src")).unwrap();
        std::fs::write(
            provider.join("Cargo.toml"),
            "[package]\nname = \"provider\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(provider.join("src/lib.rs"), "").unwrap();

        let dir = tmp.path().join("jobs");
        crate::nouns::package::new::run(
            "jobs-pkg",
            ScaffoldLang::Rust,
            ScaffoldKind::Workflow,
            Some(&dir),
        )
        .unwrap();
        let cargo = dir.join("Cargo.toml");
        let text = std::fs::read_to_string(&cargo).unwrap();
        std::fs::write(
            &cargo,
            format!("{text}provider = {{ path = \"{path}\" }}\n"),
        )
        .unwrap();
        (tmp, dir)
    }

    /// CLOACINA-T-1611: a path dependency that leaves the package folder
    /// does not pack. The archive would not hold the crate.
    #[test]
    fn a_path_dependency_outside_the_package_folder_does_not_pack() {
        let (tmp, dir) = package_with_provider("../provider");
        let archive = tmp.path().join("pkg.cloacina");
        let err = pack_to(&dir, Some(&archive), RecordSource::Off)
            .unwrap_err()
            .to_string();
        for part in ["`provider`", "../provider", "outside the package folder"] {
            assert!(err.contains(part), "{part} not in: {err}");
        }
        assert!(!archive.exists(), "no archive for a refused package");
    }

    /// CLOACINA-T-1611: `pack` follows a symbolic link in the package folder.
    /// The archive holds a copy of the folder that the link names, so a path
    /// dependency through the link builds on the server.
    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_in_the_package_folder_is_packed_as_a_copy() {
        let (tmp, dir) = package_with_provider("provider");
        std::os::unix::fs::symlink("../provider", dir.join("provider")).unwrap();

        let archive = tmp.path().join("pkg.cloacina");
        let produced = pack_to(&dir, Some(&archive), RecordSource::Off).unwrap();
        let extract = tmp.path().join("x");
        std::fs::create_dir_all(&extract).unwrap();
        let unpacked =
            cloacina_workflow_plugin::unpack_limit::unpack_package(&produced, &extract).unwrap();

        let copy = unpacked.join("provider");
        assert!(
            copy.symlink_metadata().unwrap().file_type().is_dir(),
            "a folder, not a link"
        );
        assert!(copy.join("Cargo.toml").is_file());
        assert!(copy.join("src/lib.rs").is_file());
    }

    /// CLOACINA-T-1506: a Rust package whose two versions agree packs.
    #[test]
    fn a_rust_package_with_one_version_packs() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("jobs");
        crate::nouns::package::new::run(
            "jobs-pkg",
            ScaffoldLang::Rust,
            ScaffoldKind::Workflow,
            Some(&dir),
        )
        .unwrap();
        let archive = tmp.path().join("pkg.cloacina");
        pack_to(&dir, Some(&archive), RecordSource::Off).unwrap();
        assert!(archive.exists());
    }
}
