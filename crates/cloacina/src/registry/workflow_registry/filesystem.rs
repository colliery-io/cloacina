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

//! A workflow registry on the filesystem, for the daemon.
//!
//! It implements `WorkflowRegistry`: it scans directories for `.cloacina`
//! package files. The packages are files on disk, and the filesystem is the
//! package store. SQLite keeps the operational state (schedules, executions).

use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::registry::error::RegistryError;
use crate::registry::traits::WorkflowRegistry;
use crate::registry::types::{LoadedWorkflow, WorkflowMetadata, WorkflowPackageId};

/// A `WorkflowRegistry` that reads directories of `.cloacina` files.
///
/// The daemon uses this registry, not the database registry. The registry
/// finds packages in a scan of the watch directories. It reads the package
/// data from disk when a caller asks for it. The database keeps no package
/// blobs.
///
/// A user can give more than one watch directory, for example
/// `~/.cloacina/packages/`, `/opt/workflows/` and `~/my-project/packages/`.
pub struct FilesystemWorkflowRegistry {
    /// The directories that the registry scans for `.cloacina` package files.
    watch_dirs: Vec<PathBuf>,
}

impl FilesystemWorkflowRegistry {
    /// Creates a filesystem registry that watches the given directories.
    ///
    /// For a directory that does not exist, the registry logs a warning and
    /// keeps the directory. A user can create it later, for example with the
    /// first package.
    pub fn new(watch_dirs: Vec<PathBuf>) -> Self {
        for dir in &watch_dirs {
            if !dir.exists() {
                warn!(
                    "Watch directory does not exist (will be watched if created later): {}",
                    dir.display()
                );
            }
        }
        Self { watch_dirs }
    }

    /// Scans all watch directories for `.cloacina` files.
    ///
    /// Returns a map of `(package_name, version)` -> `(path, metadata)`.
    /// The registry logs and skips a file that it cannot read. When two
    /// directories hold the same name and version, the first file found wins.
    // Cognitive complexity 59 (limit 25), 10 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    fn scan_packages(&self) -> HashMap<(String, String), (PathBuf, WorkflowMetadata)> {
        let mut packages = HashMap::new();

        for dir in &self.watch_dirs {
            if !dir.exists() {
                debug!("Skipping non-existent watch directory: {}", dir.display());
                continue;
            }

            let entries = match std::fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(e) => {
                    warn!("Failed to read watch directory {}: {}", dir.display(), e);
                    continue;
                }
            };

            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        warn!("Failed to read directory entry: {}", e);
                        continue;
                    }
                };

                let path = entry.path();

                // Only process .cloacina files
                if path.extension().and_then(|e| e.to_str()) != Some("cloacina") {
                    continue;
                }

                // Unpack archive to a temp dir and read package.toml
                let tmp = match tempfile::TempDir::new() {
                    Ok(t) => t,
                    Err(e) => {
                        warn!("Failed to create temp dir for {}: {}", path.display(), e);
                        continue;
                    }
                };

                let source_dir =
                    match cloacina_workflow_plugin::unpack_limit::unpack_package(&path, tmp.path())
                    {
                        Ok(d) => d,
                        Err(e) => {
                            warn!("Skipping unreadable package {}: {}", path.display(), e);
                            continue;
                        }
                    };

                match cloacina_workflow_plugin::manifest::load_resolved_manifest(&source_dir) {
                    Ok(manifest) => {
                        let package_name = manifest.package.name.clone();
                        let version = manifest.package.version.clone();

                        // Derive a stable package ID from name+version
                        let fingerprint = format!("{}:{}", package_name, version);
                        let id = uuid_from_fingerprint(&fingerprint);

                        let now = chrono::Utc::now();
                        let metadata = WorkflowMetadata {
                            id,
                            registry_id: id, // Same as id for filesystem registry
                            workflow_name: manifest
                                .metadata
                                .workflow_name
                                .clone()
                                .filter(|w| !w.is_empty())
                                .unwrap_or_else(|| package_name.clone()),
                            package_name: package_name.clone(),
                            version: version.clone(),
                            description: manifest.metadata.description.clone(),
                            author: manifest.metadata.author.clone(),
                            tasks: vec![],
                            task_graph: vec![],
                            schedules: Vec::new(),
                            created_at: now,
                            updated_at: now,
                            // Filesystem registry has no DB pause state.
                            paused: false,
                            // Filesystem registry doesn't surface declared params.
                            declared_params: Vec::new(),
                            declared_surfaces: Vec::new(),
                            workflow_triggers: Vec::new(),
                        };

                        debug!(
                            "Found package: {} v{} at {}",
                            package_name,
                            version,
                            path.display()
                        );

                        // If duplicate (same name+version in different dirs), first one wins
                        packages
                            .entry((package_name, version))
                            .or_insert((path.clone(), metadata));
                    }
                    Err(e) => {
                        warn!("Skipping unreadable package {}: {}", path.display(), e);
                    }
                }
            }
        }

        packages
    }

    /// Finds the file path of a package by name and version.
    fn find_package_path(&self, package_name: &str, version: &str) -> Option<PathBuf> {
        let packages = self.scan_packages();
        packages
            .get(&(package_name.to_string(), version.to_string()))
            .map(|(path, _)| path.clone())
    }
}

#[async_trait]
impl WorkflowRegistry for FilesystemWorkflowRegistry {
    async fn register_workflow(
        &mut self,
        package_data: Vec<u8>,
    ) -> Result<WorkflowPackageId, RegistryError> {
        // Unpack to temp dir and read package.toml to get package name/version
        let tmp = tempfile::TempDir::new()
            .map_err(|e| RegistryError::Internal(format!("Failed to create temp dir: {}", e)))?;
        let archive_path = tmp.path().join("pkg.cloacina");
        std::fs::write(&archive_path, &package_data)
            .map_err(|e| RegistryError::Internal(format!("Failed to write archive: {}", e)))?;
        let extract_dir = tmp.path().join("source");
        std::fs::create_dir_all(&extract_dir)
            .map_err(|e| RegistryError::Internal(format!("Failed to create extract dir: {}", e)))?;
        let source_dir =
            cloacina_workflow_plugin::unpack_limit::unpack_package(&archive_path, &extract_dir)
                .map_err(|e| {
                    RegistryError::Internal(format!(
                        "Failed to read manifest from package data: {}",
                        e
                    ))
                })?;
        let manifest = cloacina_workflow_plugin::manifest::load_resolved_manifest(&source_dir)
            .map_err(|e| {
                RegistryError::Internal(format!("Failed to read manifest from package data: {}", e))
            })?;

        let filename = format!(
            "{}-{}.cloacina",
            manifest.package.name, manifest.package.version
        );

        // Copy to the first watch directory
        let target_dir = self.watch_dirs.first().ok_or_else(|| {
            RegistryError::Internal("No watch directories configured".to_string())
        })?;

        // Create directory if needed
        if !target_dir.exists() {
            std::fs::create_dir_all(target_dir).map_err(|e| {
                RegistryError::Internal(format!(
                    "Failed to create watch directory {}: {}",
                    target_dir.display(),
                    e
                ))
            })?;
        }

        let target_path = target_dir.join(&filename);

        // Check for existing package
        if target_path.exists() {
            return Err(RegistryError::PackageExists {
                package_name: manifest.package.name,
                version: manifest.package.version,
            });
        }

        std::fs::write(&target_path, &package_data).map_err(|e| {
            RegistryError::Internal(format!(
                "Failed to write package to {}: {}",
                target_path.display(),
                e
            ))
        })?;

        let fingerprint = format!("{}:{}", manifest.package.name, manifest.package.version);
        let id = uuid_from_fingerprint(&fingerprint);

        info!(
            "Registered package {} v{} at {}",
            manifest.package.name,
            manifest.package.version,
            target_path.display()
        );

        Ok(id)
    }

    async fn get_workflow(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Option<LoadedWorkflow>, RegistryError> {
        let packages = self.scan_packages();

        match packages.get(&(package_name.to_string(), version.to_string())) {
            Some((path, metadata)) => {
                let package_data = std::fs::read(path).map_err(|e| {
                    RegistryError::Internal(format!(
                        "Failed to read package file {}: {}",
                        path.display(),
                        e
                    ))
                })?;

                Ok(Some(LoadedWorkflow {
                    metadata: metadata.clone(),
                    package_data,
                    compiled_data: None,
                }))
            }
            None => Ok(None),
        }
    }

    /// CLOACINA-T-1230: the packages are files, and the database of the
    /// runner holds no row for them.
    fn keeps_package_rows(&self) -> bool {
        false
    }

    async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
        let packages = self.scan_packages();
        Ok(packages
            .into_values()
            .map(|(_, metadata)| metadata)
            .collect())
    }

    async fn unregister_workflow(
        &mut self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError> {
        match self.find_package_path(package_name, version) {
            Some(path) => {
                std::fs::remove_file(&path).map_err(|e| {
                    RegistryError::Internal(format!(
                        "Failed to remove package file {}: {}",
                        path.display(),
                        e
                    ))
                })?;

                info!(
                    "Unregistered package {} v{} (removed {})",
                    package_name,
                    version,
                    path.display()
                );

                Ok(())
            }
            None => Err(RegistryError::PackageNotFound {
                package_name: package_name.to_string(),
                version: version.to_string(),
            }),
        }
    }
}

/// Derives a deterministic UUID from a string fingerprint.
///
/// It uses UUID v5 (based on SHA-1) with a fixed namespace. The same
/// fingerprint always gives the same UUID.
fn uuid_from_fingerprint(fingerprint: &str) -> Uuid {
    // Use the URL namespace as a base — the fingerprint is our "name"
    Uuid::new_v5(&Uuid::NAMESPACE_URL, fingerprint.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Builds a minimal `.cloacina` source archive with fidius `pack_package`.
    fn build_test_archive(name: &str, version: &str) -> Vec<u8> {
        let tmp = TempDir::new().unwrap();
        let pkg_dir = tmp.path().join(format!("{}-src", name));
        std::fs::create_dir_all(pkg_dir.join("src")).unwrap();

        let toml_content = format!(
            r#"[package]
name = "{name}"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "{name}"
language = "rust"
description = "Test package"
"#
        );

        std::fs::write(pkg_dir.join("package.toml"), toml_content).unwrap();
        std::fs::write(pkg_dir.join("src/lib.rs"), "// stub").unwrap();

        let out_path = tmp.path().join(format!("{}-{}.cloacina", name, version));
        fidius_core::package::pack_package(&pkg_dir, Some(&out_path)).unwrap();
        std::fs::read(&out_path).unwrap()
    }

    #[tokio::test]
    async fn test_list_empty_directory() {
        let dir = TempDir::new().unwrap();
        let registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);
        let workflows = registry.list_workflows().await.unwrap();
        assert!(workflows.is_empty());
    }

    #[tokio::test]
    async fn test_list_discovers_packages() {
        let dir = TempDir::new().unwrap();

        let archive1 = build_test_archive("pkg-a", "1.0.0");
        let archive2 = build_test_archive("pkg-b", "2.0.0");
        std::fs::write(dir.path().join("pkg-a-1.0.0.cloacina"), &archive1).unwrap();
        std::fs::write(dir.path().join("pkg-b-2.0.0.cloacina"), &archive2).unwrap();

        let registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);
        let workflows = registry.list_workflows().await.unwrap();
        assert_eq!(workflows.len(), 2);

        let names: Vec<_> = workflows.iter().map(|w| w.package_name.as_str()).collect();
        assert!(names.contains(&"pkg-a"));
        assert!(names.contains(&"pkg-b"));
    }

    #[tokio::test]
    async fn test_list_multiple_directories() {
        let dir1 = TempDir::new().unwrap();
        let dir2 = TempDir::new().unwrap();

        std::fs::write(
            dir1.path().join("pkg-a.cloacina"),
            build_test_archive("pkg-a", "1.0.0"),
        )
        .unwrap();
        std::fs::write(
            dir2.path().join("pkg-b.cloacina"),
            build_test_archive("pkg-b", "1.0.0"),
        )
        .unwrap();

        let registry = FilesystemWorkflowRegistry::new(vec![
            dir1.path().to_path_buf(),
            dir2.path().to_path_buf(),
        ]);
        let workflows = registry.list_workflows().await.unwrap();
        assert_eq!(workflows.len(), 2);
    }

    #[tokio::test]
    async fn test_get_workflow_returns_archive_bytes() {
        let dir = TempDir::new().unwrap();
        let archive = build_test_archive("my-pkg", "1.0.0");
        std::fs::write(dir.path().join("my-pkg.cloacina"), &archive).unwrap();

        let registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);
        let loaded = registry.get_workflow("my-pkg", "1.0.0").await.unwrap();

        assert!(loaded.is_some());
        let loaded = loaded.unwrap();
        assert_eq!(loaded.metadata.package_name, "my-pkg");
        assert_eq!(loaded.metadata.version, "1.0.0");
        assert_eq!(loaded.package_data, archive);
    }

    #[tokio::test]
    async fn test_get_workflow_not_found() {
        let dir = TempDir::new().unwrap();
        let registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);
        let result = registry.get_workflow("nonexistent", "1.0.0").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_register_writes_file() {
        let dir = TempDir::new().unwrap();
        let mut registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);

        let archive = build_test_archive("new-pkg", "0.1.0");
        let id = registry.register_workflow(archive.clone()).await.unwrap();

        // File should exist
        let expected_path = dir.path().join("new-pkg-0.1.0.cloacina");
        assert!(expected_path.exists());
        assert_eq!(std::fs::read(&expected_path).unwrap(), archive);

        // Should be discoverable
        let workflows = registry.list_workflows().await.unwrap();
        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].package_name, "new-pkg");

        // ID should be deterministic from name:version fingerprint
        let id2 = uuid_from_fingerprint("new-pkg:0.1.0");
        assert_eq!(id, id2);
    }

    #[tokio::test]
    async fn test_register_duplicate_rejected() {
        let dir = TempDir::new().unwrap();
        let mut registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);

        let archive = build_test_archive("dup-pkg", "1.0.0");
        registry.register_workflow(archive.clone()).await.unwrap();

        let result = registry.register_workflow(archive).await;
        assert!(matches!(result, Err(RegistryError::PackageExists { .. })));
    }

    #[tokio::test]
    async fn test_unregister_removes_file() {
        let dir = TempDir::new().unwrap();
        let archive = build_test_archive("rm-pkg", "1.0.0");
        std::fs::write(dir.path().join("rm-pkg-1.0.0.cloacina"), &archive).unwrap();

        let mut registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);

        assert!(
            registry
                .get_workflow("rm-pkg", "1.0.0")
                .await
                .unwrap()
                .is_some()
        );

        registry
            .unregister_workflow("rm-pkg", "1.0.0")
            .await
            .unwrap();

        assert!(
            registry
                .get_workflow("rm-pkg", "1.0.0")
                .await
                .unwrap()
                .is_none()
        );
        assert!(!dir.path().join("rm-pkg-1.0.0.cloacina").exists());
    }

    #[tokio::test]
    async fn test_unregister_not_found() {
        let dir = TempDir::new().unwrap();
        let mut registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);

        let result = registry.unregister_workflow("nonexistent", "1.0.0").await;
        assert!(matches!(result, Err(RegistryError::PackageNotFound { .. })));
    }

    #[tokio::test]
    async fn test_corrupt_file_skipped() {
        let dir = TempDir::new().unwrap();

        // Write a valid package
        std::fs::write(
            dir.path().join("good.cloacina"),
            build_test_archive("good", "1.0.0"),
        )
        .unwrap();

        // Write corrupt data
        std::fs::write(dir.path().join("bad.cloacina"), b"not a valid archive").unwrap();

        // Write a non-.cloacina file (should be ignored)
        std::fs::write(dir.path().join("readme.txt"), b"hello").unwrap();

        let registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);
        let workflows = registry.list_workflows().await.unwrap();

        // Only the good package should be listed
        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].package_name, "good");
    }

    #[tokio::test]
    async fn test_nonexistent_directory_handled() {
        let registry = FilesystemWorkflowRegistry::new(vec![PathBuf::from(
            "/tmp/definitely-does-not-exist-cloacina-test",
        )]);
        let workflows = registry.list_workflows().await.unwrap();
        assert!(workflows.is_empty());
    }

    #[tokio::test]
    async fn test_register_creates_directory() {
        let dir = TempDir::new().unwrap();
        let subdir = dir.path().join("packages");

        let mut registry = FilesystemWorkflowRegistry::new(vec![subdir.clone()]);
        let archive = build_test_archive("auto-dir", "1.0.0");
        registry.register_workflow(archive).await.unwrap();

        assert!(subdir.exists());
        assert!(subdir.join("auto-dir-1.0.0.cloacina").exists());
    }

    #[tokio::test]
    async fn test_deterministic_package_id() {
        let id1 = uuid_from_fingerprint("abc:1.0.0");
        let id2 = uuid_from_fingerprint("abc:1.0.0");
        let id3 = uuid_from_fingerprint("different:1.0.0");

        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
    }

    #[tokio::test]
    async fn test_package_with_triggers_in_manifest() {
        let dir = TempDir::new().unwrap();
        let pkg_dir = dir.path().join("trigger-pkg-src");
        std::fs::create_dir_all(pkg_dir.join("src")).unwrap();

        // T-E / COLLIERY-I-0101: legacy `[[metadata.triggers]]` removed; trigger
        // metadata flows through FFI now, not the manifest.
        let toml_content = r#"[package]
name = "trigger-pkg"
version = "1.0.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "trigger-pkg"
language = "rust"
"#;

        std::fs::write(pkg_dir.join("package.toml"), toml_content).unwrap();
        std::fs::write(pkg_dir.join("src/lib.rs"), "// stub").unwrap();

        let archive_path = dir.path().join("trigger-pkg.cloacina");
        fidius_core::package::pack_package(&pkg_dir, Some(&archive_path)).unwrap();

        let registry = FilesystemWorkflowRegistry::new(vec![dir.path().to_path_buf()]);
        let workflows = registry.list_workflows().await.unwrap();

        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].package_name, "trigger-pkg");
    }
}
