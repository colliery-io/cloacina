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
//! file, record its git source, and with `--sign` put a signature in it.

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

pub(crate) async fn run(
    dir: &Path,
    out: Option<&Path>,
    sign: Option<&Path>,
    record_source: RecordSource,
) -> Result<(), CliError> {
    let produced = pack_to(dir, out, sign, record_source).await?;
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
///
/// CLOACINA-T-1780: with the key file `sign`, the archive has the signature of
/// its files. The archive passes the checks of the server before the function
/// writes it to `out`. So a refused package leaves no archive.
pub(crate) async fn pack_to(
    dir: &Path,
    out: Option<&Path>,
    sign: Option<&Path>,
    record_source: RecordSource,
) -> Result<PathBuf, CliError> {
    let source = manifest::read_manifest(dir)?;
    manifest::check_version(&source)?;
    let (name, meta) = (source.package.name, source.metadata);
    let lang = manifest::language(&meta)?;
    match lang {
        PackageLanguage::Python => {
            manifest::validate_python_layout(dir, &meta)?;
            // CLOACINA-T-1048: the Python version and the vendored platforms.
            manifest::validate_python_env(dir, &name, &meta, None)?;
            // CLOACINA-T-1073: dependencies ship as a lock file for the
            // compiler, or in vendor/.
            super::vendor::check_dependencies_ship(dir, &name)?;
        }
        PackageLanguage::Rust => manifest::validate_rust_layout(dir)?,
    }
    manifest::check_paths(dir, &meta)?;
    manifest::lint_footguns(dir, lang, &meta)?;
    let files = super::files::PackageFiles::read(dir)?;
    files.check()?;

    // The archive is packed from a copy that holds the files of the size check
    // and the RESOLVED manifest (CLOACINA-T-0735). fidius parses the manifest
    // with its strict header schema, and a consumer of the archive never
    // depends on a resolution.
    let raw = std::fs::read_to_string(dir.join("package.toml"))
        .map_err(|e| CliError::UserError(format!("read package.toml: {e}")))?;
    let mut resolved = cloacina_workflow_plugin::manifest::resolve_manifest_str(&raw, dir)
        .map_err(CliError::UserError)?;
    if record_source == RecordSource::FromGit
        && let Some(source) = super::source::read_git_source(dir)
    {
        add_source(&mut resolved, &source)?;
    }

    let stage =
        tempfile::tempdir().map_err(|e| CliError::UserError(format!("staging dir: {e}")))?;
    files.copy(dir, stage.path())?;
    // SPIKE CLOACINA-T-1831: the version of the archive is `<number>+<hash>`.
    let hash = files.candidate_hash(stage.path(), &resolved)?;
    if let Some(version) = resolved
        .get_mut("package")
        .and_then(|p| p.as_table_mut())
        .and_then(|p| p.get_mut("version"))
        && let Some(number) = version.as_str().filter(|v| !v.contains('+'))
    {
        *version = toml::Value::String(format!("{number}+{hash}"));
    }
    // A manifest that is resolved already keeps its text.
    if toml::from_str::<toml::Value>(&raw).ok().as_ref() != Some(&resolved) {
        std::fs::write(
            stage.path().join("package.toml"),
            toml::to_string_pretty(&resolved)
                .map_err(|e| CliError::UserError(format!("serialize manifest: {e}")))?,
        )
        .map_err(|e| CliError::UserError(format!("write resolved manifest: {e}")))?;
    }
    let pack_failed = |e| CliError::UserError(format!("pack_package failed: {e}"));
    if let Some(key_file) = sign {
        // What `pack_package` adds must be there before the signature.
        fidius_core::package::prepare_package(stage.path()).map_err(pack_failed)?;
        super::sign::sign_folder(stage.path(), key_file)?;
    }
    let header = fidius_core::package::load_manifest_untyped(stage.path())
        .map_err(pack_failed)?
        .package;
    let file_name = format!("{}-{}.{}", header.name, header.version, header.extension());
    let work = tempfile::tempdir().map_err(CliError::Io)?;
    let packed = fidius_core::package::pack_package(stage.path(), Some(&work.path().join("a")))
        .map_err(pack_failed)?
        .path;
    check_archive(&packed).await?;
    // With no `out`, the archive goes to the current directory.
    let out = out.map_or_else(|| PathBuf::from(file_name), Path::to_path_buf);
    std::fs::copy(&packed, &out)
        .map_err(|e| CliError::UserError(format!("cannot write {}: {e}", out.display())))?;
    Ok(out)
}

/// The checks of the server at an upload, on this machine: an author finds the
/// error before the upload (CLOACINA-T-1780).
pub(crate) async fn check_archive(archive: &Path) -> Result<(), CliError> {
    let bytes = std::fs::read(archive).map_err(CliError::Io)?;
    cloacina::registry::workflow_registry::check_archive(bytes)
        .await
        .map_err(|e| CliError::UserError(e.to_string()))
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
    async fn packed_source(dir: &Path, record: RecordSource) -> Option<PackageSource> {
        let out_dir = tempfile::tempdir().unwrap();
        let archive = out_dir.path().join("pkg.cloacina");
        let produced = pack_to(dir, Some(&archive), None, record).await.unwrap();
        let extract = out_dir.path().join("x");
        std::fs::create_dir_all(&extract).unwrap();
        let source_dir =
            cloacina_workflow_plugin::unpack_limit::unpack_package(&produced, &extract).unwrap();
        cloacina_workflow_plugin::manifest::load_resolved_manifest(&source_dir)
            .unwrap()
            .metadata
            .source
    }

    #[tokio::test]
    async fn a_clean_checkout_records_remote_commit_and_path() {
        for lang in [ScaffoldLang::Rust, ScaffoldLang::Python] {
            let (repo, dir) = repo_with_package(lang, "");
            let source = packed_source(&dir, RecordSource::FromGit).await.unwrap();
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

    #[tokio::test]
    async fn a_package_in_a_subfolder_records_its_path() {
        for lang in [ScaffoldLang::Rust, ScaffoldLang::Python] {
            let (_repo, dir) = repo_with_package(lang, "packages/jobs");
            let source = packed_source(&dir, RecordSource::FromGit).await.unwrap();
            assert_eq!(source.path.as_deref(), Some("packages/jobs"));
            assert_eq!(source.dirty, Some(false));
        }
    }

    #[tokio::test]
    async fn uncommitted_changes_mark_the_package_dirty() {
        for lang in [ScaffoldLang::Rust, ScaffoldLang::Python] {
            let (_repo, dir) = repo_with_package(lang, "packages/jobs");
            let manifest = dir.join("package.toml");
            let text = std::fs::read_to_string(&manifest).unwrap();
            std::fs::write(&manifest, format!("{text}\n# changed\n")).unwrap();
            let source = packed_source(&dir, RecordSource::FromGit).await.unwrap();
            assert_eq!(source.dirty, Some(true));
        }
    }

    #[tokio::test]
    async fn no_source_flag_and_a_folder_outside_git_record_none() {
        let (_repo, dir) = repo_with_package(ScaffoldLang::Python, "packages/jobs");
        assert_eq!(packed_source(&dir, RecordSource::Off).await, None);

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
            assert_eq!(packed_source(&dir, RecordSource::FromGit).await, None);
        }
    }

    #[tokio::test]
    async fn a_source_written_by_hand_is_kept() {
        let (_repo, dir) = repo_with_package(ScaffoldLang::Python, "packages/jobs");
        let manifest = dir.join("package.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        let text = text.replacen(
            "[metadata]",
            "[metadata]\nsource = { repository = \"https://git.example.com/other.git\" }",
            1,
        );
        std::fs::write(&manifest, text).unwrap();
        let source = packed_source(&dir, RecordSource::FromGit).await.unwrap();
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
    #[tokio::test]
    async fn a_rust_package_with_two_versions_does_not_pack() {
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
        let err = pack_to(&dir, Some(&archive), None, RecordSource::Off)
            .await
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
    #[tokio::test]
    async fn a_path_dependency_outside_the_package_folder_does_not_pack() {
        let (tmp, dir) = package_with_provider("../provider");
        let archive = tmp.path().join("pkg.cloacina");
        let err = pack_to(&dir, Some(&archive), None, RecordSource::Off)
            .await
            .unwrap_err()
            .to_string();
        for part in ["`provider`", "../provider", "outside the package folder"] {
            assert!(err.contains(part), "{part} not in: {err}");
        }
        assert!(!archive.exists(), "no archive for a refused package");
    }

    /// CLOACINA-T-1662: `validate`, `pack` and `build` make the same check.
    /// They refuse a relative provider path of `package.toml`. They refuse a
    /// path dependency that leaves the folder. They refuse a key of a
    /// `[workspace]` above the folder.
    #[tokio::test]
    async fn validate_pack_and_build_refuse_what_the_archive_does_not_hold() {
        let changes: [(&str, &str, &str); 3] = [
            (
                "package.toml",
                "\n[metadata.providers]\nfiles = { path = \"../files\" }\n",
                "`files`",
            ),
            ("Cargo.toml", "files = { path = \"../files\" }\n", "`files`"),
            (
                "Cargo.toml",
                "files.workspace = true\n",
                "`dependencies.files`",
            ),
        ];
        for (file, added, named) in changes {
            let (tmp, dir) = package_with_provider("/workspace/provider");
            let text = std::fs::read_to_string(dir.join(file)).unwrap();
            std::fs::write(dir.join(file), format!("{text}{added}")).unwrap();

            let archive = tmp.path().join("pkg.cloacina");
            for result in [
                crate::nouns::package::validate::run(&dir, None).await,
                pack_to(&dir, Some(&archive), None, RecordSource::Off)
                    .await
                    .map(drop),
                crate::nouns::package::build::run(&dir, false, &Default::default()),
            ] {
                let err = result.expect_err(added).to_string();
                assert!(err.contains(file) && err.contains(named), "{err}");
            }
            assert!(!archive.exists(), "no archive for a refused package");
        }
    }

    /// CLOACINA-T-1611: `pack` follows a symbolic link in the package folder.
    /// The archive holds a copy of the folder that the link names, so a path
    /// dependency through the link builds on the server.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_symbolic_link_in_the_package_folder_is_packed_as_a_copy() {
        let (tmp, dir) = package_with_provider("provider");
        std::os::unix::fs::symlink("../provider", dir.join("provider")).unwrap();

        let archive = tmp.path().join("pkg.cloacina");
        let produced = pack_to(&dir, Some(&archive), None, RecordSource::Off)
            .await
            .unwrap();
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
    #[tokio::test]
    async fn a_rust_package_with_one_version_packs() {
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
        pack_to(&dir, Some(&archive), None, RecordSource::Off)
            .await
            .unwrap();
        assert!(archive.exists());
    }
}
