/*
 *  Copyright 2025-2026 Colliery Software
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

//! Task registrar: it puts the tasks of a packaged workflow into the task
//! registry of a runtime.
//!
//! The registrar reads the tasks of a package library that loads at run time.
//! It registers each task under a namespace of the tenant, the package and the
//! workflow. So the tasks of two packages or two tenants do not clash.

mod dynamic_task;
mod extraction;
mod types;

use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

use dynamic_task::DynamicLibraryTask;

use crate::Runtime;
use crate::registry::error::LoaderError;
use crate::registry::loader::package_loader::{LibrarySource, PackageMetadata};
use crate::task::{Task, TaskNamespace};

/// Task registrar for the tasks of package libraries that load at run time.
///
/// The registrar puts the tasks of a packaged workflow into the task registry
/// of a runtime, each under its own namespace. It keeps the plugin handles of
/// the libraries, so no library unloads while a task can still call it.
pub struct TaskRegistrar {
    /// Temporary directory for the library files.
    pub(super) temp_dir: TempDir,
    /// Map from package ID to the registered task namespaces, for the cleanup.
    registered_tasks: Arc<RwLock<HashMap<String, Vec<TaskNamespace>>>>,
    /// Shared cache of plugin handles. It stops a `dlclose` of a loaded library.
    /// The docs of `PluginHandleCache` give the full reason.
    handle_cache: crate::registry::loader::package_loader::PluginHandleCache,
}

impl TaskRegistrar {
    /// Create a task registrar with its own temporary directory and handle cache.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::TempDirectory` when the function cannot make the
    /// temporary directory.
    pub fn new() -> Result<Self, LoaderError> {
        let temp_dir = TempDir::new().map_err(|e| LoaderError::TempDirectory {
            error: e.to_string(),
        })?;

        Ok(Self {
            temp_dir,
            registered_tasks: Arc::new(RwLock::new(HashMap::new())),
            handle_cache: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }

    /// Create a task registrar with a shared handle cache.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::TempDirectory` when the function cannot make the
    /// temporary directory.
    pub fn with_handle_cache(
        cache: crate::registry::loader::package_loader::PluginHandleCache,
    ) -> Result<Self, LoaderError> {
        let temp_dir = TempDir::new().map_err(|e| LoaderError::TempDirectory {
            error: e.to_string(),
        })?;

        Ok(Self {
            temp_dir,
            registered_tasks: Arc::new(RwLock::new(HashMap::new())),
            handle_cache: cache,
        })
    }

    /// Register the tasks of a package in the task registry of `runtime`.
    ///
    /// The function reads the task metadata from the library itself, and the
    /// host holds the library.
    ///
    /// # Arguments
    ///
    /// * `package_id` - Unique ID of the package (for the cleanup records)
    /// * `package_data` - Binary data of the package library
    /// * `metadata` - Package metadata. The function does not read it; it stays
    ///   for compatibility.
    /// * `tenant_id` - Tenant ID of the namespace (default: "public")
    /// * `runtime` - The runtime whose task registry gets the tasks
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<TaskNamespace>)` - The namespaces of the registered tasks
    /// * `Err(LoaderError)` - If the registration fails
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the library does not write to a
    /// temporary file. Returns `LoaderError::LibraryLoad` when the library does not
    /// load, or its plugin interface version does not match. Returns
    /// `LoaderError::MetadataExtraction` when the task metadata does not read, or
    /// a dependency of a task does not parse.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) async fn register_package_tasks(
        &self,
        package_id: &str,
        package_data: &[u8],
        _metadata: &PackageMetadata,
        tenant_id: Option<&str>,
        runtime: &Arc<Runtime>,
    ) -> Result<Vec<TaskNamespace>, LoaderError> {
        self.register_tasks_of(
            package_id,
            LibrarySource::Bytes(package_data),
            tenant_id,
            runtime,
        )
        .await
    }

    /// `register_package_tasks` from the library file at `library`
    /// (CLOACINA-T-1505). The file system copies the file, and this process
    /// does not read its bytes. Thus the load costs the same memory for any
    /// size of library. An agent loads the library in its cache.
    ///
    /// # Errors
    ///
    /// Returns the errors of `register_package_tasks`. The
    /// `LoaderError::FileSystem` case is a failed copy of `library`.
    pub async fn register_package_tasks_from_file(
        &self,
        package_id: &str,
        library: &Path,
        tenant_id: Option<&str>,
        runtime: &Arc<Runtime>,
    ) -> Result<Vec<TaskNamespace>, LoaderError> {
        self.register_tasks_of(package_id, LibrarySource::File(library), tenant_id, runtime)
            .await
    }

    async fn register_tasks_of(
        &self,
        package_id: &str,
        library: LibrarySource<'_>,
        tenant_id: Option<&str>,
        runtime: &Arc<Runtime>,
    ) -> Result<Vec<TaskNamespace>, LoaderError> {
        let tenant_id = tenant_id.unwrap_or("public");

        // Extract task metadata from library using new FFI approach.
        // This returns owned data - all strings are copied before the library is unloaded.
        let task_metadata = self.extract_task_metadata_from_library(library).await?;

        // Load the plugin library once — all tasks from this package share the handle.
        let plugin = Arc::new(
            DynamicLibraryTask::load_plugin(library, &task_metadata.package_name).map_err(|e| {
                LoaderError::MetadataExtraction {
                    reason: format!("Failed to load plugin for task execution: {}", e),
                }
            })?,
        );

        // Register tasks in HOST global registry using metadata.
        let mut registered_namespaces = Vec::new();

        let workflow_name = &task_metadata.workflow_name;
        let package_name = &task_metadata.package_name;

        for task in &task_metadata.tasks {
            let task_id = &task.local_id;
            let dependencies_json = &task.dependencies_json;

            // Parse dependencies JSON to get dependency namespaces
            let dependency_namespaces: Vec<TaskNamespace> = if dependencies_json.trim() == "[]" {
                Vec::new()
            } else {
                let dep_names: Vec<String> =
                    serde_json::from_str(dependencies_json).map_err(|e| {
                        LoaderError::MetadataExtraction {
                            reason: format!(
                                "Failed to parse dependencies JSON '{}': {}",
                                dependencies_json, e
                            ),
                        }
                    })?;

                dep_names
                    .into_iter()
                    .map(|dep_name| {
                        if dep_name.contains("::") {
                            let full_name = dep_name.replace("{tenant}", tenant_id);
                            crate::parse_namespace(&full_name).map_err(|e| {
                                LoaderError::MetadataExtraction {
                                    reason: format!(
                                        "Invalid dependency namespace '{}': {}",
                                        full_name, e
                                    ),
                                }
                            })
                        } else {
                            Ok(TaskNamespace::new(
                                tenant_id,
                                package_name,
                                workflow_name,
                                &dep_name,
                            ))
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?
            };

            let namespace = TaskNamespace::new(tenant_id, package_name, workflow_name, task_id);

            // Trigger rules for conditional execution (CLOACINA-T-0721) — parsed
            // from the cdylib's FFI metadata so packaged workflows honour skips.
            // Falls back to Always on any parse issue.
            let trigger_rules: serde_json::Value = serde_json::from_str(&task.trigger_rules_json)
                .unwrap_or_else(|_| serde_json::json!({ "type": "Always" }));

            let plugin = plugin.clone();
            let task_name = task_id.to_string();
            let deps = dependency_namespaces.clone();

            // CLOACINA-T-0897: carry the handle requirement through to the task,
            // or the executor skips the handle path and defer_until cannot work.
            let requires_handle = task.requires_handle;

            // CLOACINA-T-1014: the packaged task's own retry policy and time
            // limit. Without them every packaged task got the trait defaults.
            let retry_policy = dynamic_task::parse_retry_policy(&task.retry_policy_json, task_id);
            let timeout = task.timeout_seconds.map(std::time::Duration::from_secs);
            // CLOACINA-T-1027: the packaged task's pool, requests and inline
            // mark, so the planner and the fleet read them off the loaded task.
            let placement = task.placement.clone();

            let constructor = Box::new(move || {
                Arc::new(
                    DynamicLibraryTask::new(
                        plugin.clone(),
                        task_name.clone(),
                        deps.clone(),
                        trigger_rules.clone(),
                        requires_handle,
                        retry_policy.clone(),
                        timeout,
                    )
                    .with_placement(placement.clone()),
                ) as Arc<dyn Task>
            });

            runtime.register_task(namespace.clone(), constructor);

            registered_namespaces.push(namespace);
        }

        // Track registered tasks for cleanup
        {
            let mut registered = self.registered_tasks.write();
            registered.insert(package_id.to_string(), registered_namespaces.clone());
        }

        tracing::info!(
            "Successfully registered {} tasks for package {} using host-managed approach",
            registered_namespaces.len(),
            package_name
        );

        Ok(registered_namespaces)
    }

    /// Forget the tasks of a package.
    ///
    /// The function removes the records of the package from this registrar. It
    /// does not remove the tasks from the task registry of the runtime. It logs
    /// a warning that names the package and the count of its tasks.
    ///
    /// # Arguments
    ///
    /// * `package_id` - The package ID of the registration
    ///
    /// # Returns
    ///
    /// * `Ok(())` - Always
    ///
    /// # Errors
    ///
    /// This function always returns `Ok(())`.
    pub fn unregister_package_tasks(&self, package_id: &str) -> Result<(), LoaderError> {
        // Remove from tracked registrations
        let namespaces = {
            let mut registered = self.registered_tasks.write();
            registered.remove(package_id)
        };

        if let Some(namespaces) = namespaces {
            // Unregister tasks from global registry
            // Note: The global registry doesn't currently support removal,
            // so we'll track this for future implementation
            tracing::warn!(
                "Task unregistration requested for package '{}' with {} tasks, but global registry doesn't support removal yet",
                package_id,
                namespaces.len()
            );
        }

        Ok(())
    }

    /// Get the list of task namespaces registered for a package.
    #[cfg(test)]
    pub(crate) fn get_registered_namespaces(&self, package_id: &str) -> Vec<TaskNamespace> {
        let registered = self.registered_tasks.read();
        registered.get(package_id).cloned().unwrap_or_default()
    }

    /// Get the total number of registered tasks of all packages.
    pub fn total_registered_tasks(&self) -> usize {
        let registered = self.registered_tasks.read();
        registered.values().map(|tasks| tasks.len()).sum()
    }

    /// Get the path of the temporary directory.
    pub fn temp_dir(&self) -> &Path {
        self.temp_dir.path()
    }
}

impl Default for TaskRegistrar {
    fn default() -> Self {
        Self::new().expect("Failed to create default TaskRegistrar")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::loader::package_loader::TaskMetadata as LoaderTaskMetadata;

    /// Make mock package metadata for the tests.
    fn create_mock_package_metadata(package_name: &str, task_count: usize) -> PackageMetadata {
        let tasks: Vec<LoaderTaskMetadata> = (0..task_count)
            .map(|i| LoaderTaskMetadata {
                index: i as u32,
                local_id: format!("task_{}", i),
                namespaced_id_template: format!("{{tenant_id}}/{{package_name}}/task_{}", i),
                dependencies: Vec::new(),
                description: format!("Test task {}", i),
                source_location: "test.rs:1".to_string(),
                doc_what: None,
                doc_why: None,
            })
            .collect();

        PackageMetadata {
            package_name: package_name.to_string(),
            workflow_name: package_name.to_string(),
            version: "1.0.0".to_string(),
            description: Some("Test package".to_string()),
            author: Some("Test Author".to_string()),
            tasks,
            graph_data: None,
            architecture: "x86_64".to_string(),
            symbols: vec!["fidius_get_registry".to_string()],
            workflow_triggers: Vec::new(),
            workflow_reactor_subscriptions: Vec::new(),
            declared_params: Vec::new(),
            declared_surfaces: Vec::new(),
            task_docs: Default::default(),
            python_platforms: None,
            source: None,
        }
    }

    /// Make mock binary data (not a real .so file).
    fn create_mock_binary_data() -> Vec<u8> {
        // This is just mock data - in real tests we'd need actual compiled .so files
        vec![0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01, 0x01, 0x00] // ELF header start
    }

    #[tokio::test]
    async fn test_task_registrar_creation() {
        let registrar = TaskRegistrar::new().expect("Failed to create TaskRegistrar");

        // Verify initial state
        assert_eq!(registrar.total_registered_tasks(), 0);
        assert!(registrar.temp_dir().exists());
    }

    #[tokio::test]
    async fn test_task_registrar_default() {
        let registrar = TaskRegistrar::default();
        assert_eq!(registrar.total_registered_tasks(), 0);
        assert!(registrar.temp_dir().exists());
    }

    #[tokio::test]
    async fn test_register_package_tasks_with_invalid_binary() {
        let registrar = TaskRegistrar::new().unwrap();
        let metadata = create_mock_package_metadata("test_package", 2);
        let invalid_data = b"not a valid library".to_vec();

        let result = registrar
            .register_package_tasks(
                "test_id",
                &invalid_data,
                &metadata,
                Some("test_tenant"),
                &Arc::new(Runtime::new()),
            )
            .await;

        // Should fail because the binary is invalid
        assert!(result.is_err());
        match result.unwrap_err() {
            LoaderError::LibraryLoad { .. } => {
                // Expected error type
            }
            other => panic!("Expected LibraryLoad error, got: {:?}", other),
        }
    }

    /// CLOACINA-T-1505: the file variant copies the file and loads the copy.
    /// A file that is not a library fails to load; a missing file fails to
    /// copy.
    #[tokio::test]
    async fn test_register_package_tasks_from_file() {
        let registrar = TaskRegistrar::new().unwrap();
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("not_a_library.bin");
        std::fs::write(&file, b"not a valid library").unwrap();
        let runtime = Arc::new(Runtime::new());

        let invalid = registrar
            .register_package_tasks_from_file("test_id", &file, Some("t"), &runtime)
            .await;
        assert!(
            matches!(invalid, Err(LoaderError::LibraryLoad { .. })),
            "{invalid:?}"
        );
        assert!(file.exists(), "the source file is left in place");

        let missing = registrar
            .register_package_tasks_from_file(
                "test_id",
                &dir.path().join("missing.bin"),
                Some("t"),
                &runtime,
            )
            .await;
        assert!(
            matches!(missing, Err(LoaderError::FileSystem { .. })),
            "{missing:?}"
        );
    }

    #[tokio::test]
    async fn test_register_package_tasks_with_missing_symbols() {
        let registrar = TaskRegistrar::new().unwrap();
        let metadata = create_mock_package_metadata("test_package", 1);
        let mock_data = create_mock_binary_data();

        let result = registrar
            .register_package_tasks(
                "test_id",
                &mock_data,
                &metadata,
                Some("test_tenant"),
                &Arc::new(Runtime::new()),
            )
            .await;

        // Should fail because mock data doesn't have required symbols
        assert!(result.is_err());
        match result.unwrap_err() {
            LoaderError::LibraryLoad { .. } | LoaderError::SymbolNotFound { .. } => {
                // Expected error types
            }
            other => panic!(
                "Expected LibraryLoad or SymbolNotFound error, got: {:?}",
                other
            ),
        }
    }

    #[tokio::test]
    async fn test_register_package_tasks_empty_metadata() {
        let registrar = TaskRegistrar::new().unwrap();
        let metadata = create_mock_package_metadata("empty_package", 0);
        let mock_data = create_mock_binary_data();

        let result = registrar
            .register_package_tasks(
                "empty_id",
                &mock_data,
                &metadata,
                Some("test_tenant"),
                &Arc::new(Runtime::new()),
            )
            .await;

        // Should still fail due to invalid binary, but test that empty task list is handled
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_unregister_nonexistent_package() {
        let registrar = TaskRegistrar::new().unwrap();

        let result = registrar.unregister_package_tasks("nonexistent_package");

        // Should succeed (idempotent operation)
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_get_registered_namespaces_empty() {
        let registrar = TaskRegistrar::new().unwrap();

        let namespaces = registrar.get_registered_namespaces("nonexistent_package");

        assert!(namespaces.is_empty());
    }

    #[tokio::test]
    async fn test_registrar_metrics() {
        let registrar = TaskRegistrar::new().unwrap();

        // Initial state
        assert_eq!(registrar.total_registered_tasks(), 0);

        // These counts won't change with failed registrations
        let metadata = create_mock_package_metadata("test", 3);
        let invalid_data = b"invalid".to_vec();
        let _ = registrar
            .register_package_tasks(
                "test",
                &invalid_data,
                &metadata,
                None,
                &Arc::new(Runtime::new()),
            )
            .await;

        assert_eq!(registrar.total_registered_tasks(), 0);
    }

    #[tokio::test]
    async fn test_concurrent_registrar_operations() {
        use std::sync::Arc;
        use tokio::task;

        let registrar = Arc::new(TaskRegistrar::new().unwrap());
        let mut handles = Vec::new();

        // Start multiple concurrent operations
        for i in 0..5 {
            let registrar_clone = Arc::clone(&registrar);
            let handle = task::spawn(async move {
                let metadata = create_mock_package_metadata(&format!("package_{}", i), 2);
                let mock_data = create_mock_binary_data();

                // All will fail but shouldn't cause race conditions
                let _ = registrar_clone
                    .register_package_tasks(
                        &format!("id_{}", i),
                        &mock_data,
                        &metadata,
                        Some("tenant"),
                        &Arc::new(Runtime::new()),
                    )
                    .await;

                // Test unregistration too
                let _ = registrar_clone.unregister_package_tasks(&format!("id_{}", i));

                i
            });
            handles.push(handle);
        }

        // Wait for all operations to complete
        for handle in handles {
            let task_id = handle.await.expect("Task should complete");
            assert!(task_id < 5);
        }

        // Registrar should still be in consistent state
        assert_eq!(registrar.total_registered_tasks(), 0);
    }

    #[tokio::test]
    async fn test_temp_directory_isolation() {
        let registrar1 = TaskRegistrar::new().unwrap();
        let registrar2 = TaskRegistrar::new().unwrap();

        // Each registrar should have its own temp directory
        assert_ne!(registrar1.temp_dir(), registrar2.temp_dir());
        assert!(registrar1.temp_dir().exists());
        assert!(registrar2.temp_dir().exists());
    }

    #[tokio::test]
    async fn test_package_id_tracking() {
        let registrar = TaskRegistrar::new().unwrap();

        // Test multiple unregistrations of the same package
        for _ in 0..3 {
            let result = registrar.unregister_package_tasks("same_package_id");
            assert!(result.is_ok());
        }

        // Should remain consistent
        assert_eq!(registrar.total_registered_tasks(), 0);
    }

    #[tokio::test]
    async fn test_tenant_isolation() {
        let registrar = TaskRegistrar::new().unwrap();
        let metadata = create_mock_package_metadata("shared_package", 1);
        let mock_data = create_mock_binary_data();

        // Try registering the same package for different tenants
        let result1 = registrar
            .register_package_tasks(
                "pkg1",
                &mock_data,
                &metadata,
                Some("tenant_a"),
                &Arc::new(Runtime::new()),
            )
            .await;
        let result2 = registrar
            .register_package_tasks(
                "pkg2",
                &mock_data,
                &metadata,
                Some("tenant_b"),
                &Arc::new(Runtime::new()),
            )
            .await;

        // Both should fail due to invalid binary, but test that tenant isolation is attempted
        assert!(result1.is_err());
        assert!(result2.is_err());
    }

    #[tokio::test]
    async fn test_default_tenant() {
        let registrar = TaskRegistrar::new().unwrap();
        let metadata = create_mock_package_metadata("test_package", 1);
        let mock_data = create_mock_binary_data();

        // Test with None tenant (should default to "public")
        let result = registrar
            .register_package_tasks(
                "test",
                &mock_data,
                &metadata,
                None,
                &Arc::new(Runtime::new()),
            )
            .await;

        assert!(result.is_err()); // Will fail due to invalid binary
    }

    #[tokio::test]
    async fn test_large_package_metadata() {
        let registrar = TaskRegistrar::new().unwrap();

        // Test with a package that has many tasks
        let metadata = create_mock_package_metadata("large_package", 100);
        let mock_data = create_mock_binary_data();

        let result = registrar
            .register_package_tasks(
                "large",
                &mock_data,
                &metadata,
                Some("test"),
                &Arc::new(Runtime::new()),
            )
            .await;

        // Should handle large metadata gracefully (though will fail due to invalid binary)
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_error_message_quality() {
        let registrar = TaskRegistrar::new().unwrap();
        let metadata = create_mock_package_metadata("test", 1);
        let invalid_data = b"definitely not a library".to_vec();

        let result = registrar
            .register_package_tasks(
                "test",
                &invalid_data,
                &metadata,
                Some("test"),
                &Arc::new(Runtime::new()),
            )
            .await;

        assert!(result.is_err());
        let error = result.unwrap_err();
        let error_string = format!("{}", error);

        // Error message should be informative
        assert!(!error_string.is_empty());
        assert!(error_string.contains("Failed to load library") || error_string.contains("Symbol"));
    }

    #[test]
    fn test_registrar_sync_creation() {
        // Test that we can create a registrar in non-async context
        let result = TaskRegistrar::new();
        assert!(result.is_ok());

        let registrar = result.unwrap();
        assert!(registrar.temp_dir().exists());
    }
}
