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

//! The files of a package folder that `package pack` archives. `validate` and
//! `pack` read the same list, so the size check counts what the archive holds
//! (CLOACINA-T-1662).

use std::path::{Path, PathBuf};

use crate::shared::error::CliError;

/// One file of a package folder. Its path starts from the folder.
#[derive(Debug)]
struct PackageFile {
    path: PathBuf,
    bytes: u64,
}

/// What `package pack` archives of a package folder.
#[derive(Debug, Default)]
pub(crate) struct PackageFiles {
    files: Vec<PackageFile>,
    /// Each symbolic link that leaves the package folder, and its target.
    outside: Vec<(PathBuf, PathBuf)>,
    /// Each `*.sig` file. The archive does not hold it.
    signatures: Vec<PathBuf>,
}

impl PackageFiles {
    /// Read the package folder `dir` and its subfolders. The list has no
    /// build output and VCS folders (`target`, `.git`, `node_modules`,
    /// `__pycache__`), no `.cloacina` archives, no `*.sig` files and no empty
    /// folders. It follows symbolic links. It refuses a name that a signature
    /// cannot cover (CLOACINA-T-1780).
    pub(crate) fn read(dir: &Path) -> Result<Self, CliError> {
        let root = std::fs::canonicalize(dir)
            .map_err(|e| CliError::UserError(format!("read {}: {e}", dir.display())))?;
        let mut found = Self::default();
        found.walk(&root, Path::new(""), &mut vec![root.clone()])?;
        found.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(found)
    }

    /// `open`: the real path of each folder from the root to `folder`. A link
    /// to one of them has no end.
    fn walk(
        &mut self,
        root: &Path,
        folder: &Path,
        open: &mut Vec<PathBuf>,
    ) -> Result<(), CliError> {
        let failed = |path: &Path, e: std::io::Error| {
            CliError::UserError(format!("{}: {e}", path.display()))
        };
        let entries = std::fs::read_dir(root.join(folder)).map_err(|e| failed(folder, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| failed(folder, e))?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if matches!(
                name_str.as_ref(),
                "target" | ".git" | "node_modules" | "__pycache__"
            ) || name_str.ends_with(".cloacina")
            {
                continue;
            }
            let path = folder.join(&name);
            if name.to_str().is_none_or(|name| name.contains('\\')) {
                return Err(CliError::UserError(format!(
                    "the name of {} has a backslash, or is not UTF-8. The signature of a package \
                     cannot cover such a name, and the server refuses it. Rename the file.",
                    path.display()
                )));
            }
            if name_str.ends_with(".sig") {
                self.signatures.push(path);
                continue;
            }
            let real = std::fs::canonicalize(entry.path()).map_err(|e| failed(&path, e))?;
            let is_link = entry
                .file_type()
                .map_err(|e| failed(&path, e))?
                .is_symlink();
            if is_link && !real.starts_with(root) {
                self.outside.push((path.clone(), real.clone()));
            }
            let meta = std::fs::metadata(&real).map_err(|e| failed(&path, e))?;
            if meta.is_dir() {
                if open.contains(&real) {
                    return Err(CliError::UserError(format!(
                        "{} is a symbolic link to a folder that holds it. An archive holds a \
                         copy of what a link names, and this copy has no end. Remove the link.",
                        path.display()
                    )));
                }
                open.push(real);
                self.walk(root, &path, open)?;
                open.pop();
            } else {
                self.files.push(PackageFile {
                    path,
                    bytes: meta.len(),
                });
            }
        }
        Ok(())
    }

    /// Refuse a package that is larger than the unpack limits of this
    /// process, and warn of each link that leaves the package folder.
    pub(crate) fn check(&self) -> Result<(), CliError> {
        let limits = cloacina_workflow_plugin::unpack_limit::unpack_options();
        self.check_size(limits.max_decompressed, u64::from(limits.max_entries))?;
        for (link, target) in &self.outside {
            eprintln!(
                "warning: {} is a symbolic link to {}, which is outside the package folder. The \
                 package archive holds a copy of it.",
                link.display(),
                target.display()
            );
        }
        for path in &self.signatures {
            eprintln!(
                "warning: the package archive does not hold {}. No signature covers a `*.sig` \
                 file. `cloacinactl package pack --sign` writes the signature of the package.",
                path.display()
            );
        }
        Ok(())
    }

    /// The server and the loader unpack an archive with these limits. So they
    /// would refuse a larger package after the upload. `max_bytes` is the
    /// setting `--max-unpacked-bytes` or `CLOACINA_MAX_UNPACKED_BYTES`.
    fn check_size(&self, max_bytes: u64, max_entries: u64) -> Result<(), CliError> {
        let bytes: u64 = self.files.iter().map(|f| f.bytes).sum();
        let mib = |b: u64| format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0));
        if bytes > max_bytes {
            return Err(CliError::UserError(format!(
                "the package is {} unpacked, and a package archive can hold {} unpacked. Remove \
                 large files. For vendored Python dependencies, vendor for fewer platforms \
                 (`cloacinactl package build --arch`), or remove dependencies. An operator who \
                 raised the limit of the server and the agents (--max-unpacked-bytes or \
                 CLOACINA_MAX_UNPACKED_BYTES) gives the same value here.",
                mib(bytes),
                mib(max_bytes)
            )));
        }
        let entries = self.files.len() as u64;
        if entries > max_entries {
            return Err(CliError::UserError(format!(
                "the package has {entries} files, and a package archive can hold {max_entries}. \
                 Remove files. For vendored Python dependencies, vendor for fewer platforms \
                 (`cloacinactl package build --arch`), or remove dependencies."
            )));
        }
        Ok(())
    }

    /// SPIKE CLOACINA-T-1831: the candidate hash: SHA-256 over each packed file
    /// (path, length, bytes) in path order, 12 hex. `package.toml` counts as
    /// its resolved values with no `[metadata] source` and with the plain
    /// version, so a new commit of the same files keeps the hash.
    pub(crate) fn candidate_hash(
        &self,
        stage: &Path,
        manifest: &toml::Value,
    ) -> Result<String, CliError> {
        use sha2::{Digest, Sha256};
        let mut doc = manifest.clone();
        if let Some(meta) = doc.get_mut("metadata").and_then(|m| m.as_table_mut()) {
            meta.remove("source");
        }
        let text = toml::to_string(&doc)
            .map_err(|e| CliError::UserError(format!("serialize manifest: {e}")))?;
        let mut hash = Sha256::new();
        let mut add = |path: &str, bytes: &[u8]| {
            hash.update((path.len() as u64).to_le_bytes());
            hash.update(path.as_bytes());
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        };
        add("package.toml", text.as_bytes());
        for file in &self.files {
            let path = file.path.to_string_lossy().replace('\\', "/");
            if path != "package.toml" {
                add(&path, &std::fs::read(stage.join(&file.path)).map_err(CliError::Io)?);
            }
        }
        Ok(hash.finalize().iter().take(6).map(|b| format!("{b:02x}")).collect())
    }

    /// Copy the files from the package folder `dir` into `dst`.
    pub(crate) fn copy(&self, dir: &Path, dst: &Path) -> Result<(), CliError> {
        for file in &self.files {
            let to = dst.join(&file.path);
            to.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::copy(dir.join(&file.path), &to).map(drop))
                .map_err(|e| {
                    CliError::UserError(format!("staging copy {}: {e}", file.path.display()))
                })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn package_over_the_unpack_limits_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("vendor/x86_64-linux");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.py"), vec![b'x'; 2048]).unwrap();
        fs::write(folder.join("b.py"), b"x").unwrap();
        // Build output and caches do not count.
        fs::create_dir_all(tmp.path().join("target")).unwrap();
        fs::write(tmp.path().join("target/big"), vec![b'x'; 8192]).unwrap();

        let files = PackageFiles::read(tmp.path()).unwrap();
        files.check_size(4096, 100).unwrap();
        let err = files.check_size(1024, 100).unwrap_err().to_string();
        for part in [
            "unpacked",
            "--arch",
            "--max-unpacked-bytes",
            "CLOACINA_MAX_UNPACKED_BYTES",
        ] {
            assert!(err.contains(part), "{part} not in: {err}");
        }
        // The archive holds files, and no entry for a folder.
        files.check_size(4096, 2).unwrap();
        let err = files.check_size(4096, 1).unwrap_err().to_string();
        assert!(err.contains("2 files"), "{err}");
    }

    /// CLOACINA-T-1662: the archive holds a copy of what a link names, so
    /// the size check counts it. The list has each link
    /// that leaves the folder.
    #[cfg(unix)]
    #[test]
    fn a_link_counts_as_the_files_that_it_names() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("jobs");
        fs::create_dir_all(pkg.join("data")).unwrap();
        fs::write(pkg.join("data/small"), b"x").unwrap();
        fs::create_dir_all(tmp.path().join("large")).unwrap();
        fs::write(tmp.path().join("large/file"), vec![b'x'; 4096]).unwrap();
        symlink("data", pkg.join("inside")).unwrap();
        symlink("../large", pkg.join("outside")).unwrap();

        let files = PackageFiles::read(&pkg).unwrap();
        files.check_size(4098, 3).unwrap();
        files.check_size(4097, 3).unwrap_err();
        files.check_size(4098, 2).unwrap_err();
        let links: Vec<_> = files.outside.iter().map(|(link, _)| link).collect();
        assert_eq!(links, [Path::new("outside")]);
    }

    /// A link to a folder above it has no end. The error names the link.
    #[cfg(unix)]
    #[test]
    fn a_link_to_its_own_folder_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("a")).unwrap();
        std::os::unix::fs::symlink("..", tmp.path().join("a/loop")).unwrap();
        let err = PackageFiles::read(tmp.path()).unwrap_err().to_string();
        assert!(err.contains("a/loop"), "{err}");
    }
}
