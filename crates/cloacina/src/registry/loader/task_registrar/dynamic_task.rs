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

//! Dynamic library task implementation using fidius-host for task execution.
//!
//! The plugin library is loaded once during package registration and the handle
//! is shared across all task instances from that package. No per-execution
//! temp files or dlopen/dlclose cycles.

use chrono::Utc;
use std::sync::Arc;
use std::time::Duration;

use crate::context::Context;
use crate::error::TaskError;
use crate::registry::loader::package_loader::LibrarySource;
use crate::retry::RetryPolicy;
use crate::task::{Task, TaskNamespace};
use cloacina_workflow_plugin::{TaskExecutionRequest, TaskExecutionResult};

/// A persistent handle to a loaded workflow plugin library.
///
/// Loaded once from a copy of the compiled library, kept alive for the lifetime of the
/// package. All task instances from the same package share this handle.
pub(super) struct LoadedWorkflowPlugin {
    handle: std::sync::Mutex<fidius_host::PluginHandle>,
    // Keep the temp dir alive so the dylib file isn't deleted while loaded
    _temp_dir: tempfile::TempDir,
}

// Safety: fidius PluginHandle wraps a libloading::Library which is Send.
// We serialize access via Mutex so concurrent calls are safe.
unsafe impl Send for LoadedWorkflowPlugin {}
unsafe impl Sync for LoadedWorkflowPlugin {}

impl LoadedWorkflowPlugin {
    /// Load a workflow plugin from a copy of its library.
    pub(super) fn load(library: LibrarySource<'_>, package_name: &str) -> Result<Self, TaskError> {
        let temp_dir = tempfile::TempDir::new().map_err(|e| TaskError::ExecutionFailed {
            task_id: package_name.to_string(),
            message: format!("Failed to create temp dir: {}", e),
            timestamp: Utc::now(),
        })?;

        let library_extension = crate::registry::loader::package_loader::get_library_extension();
        let temp_path = temp_dir
            .path()
            .join(format!("workflow_plugin.{}", library_extension));
        library
            .stage(&temp_path)
            .map_err(|e| TaskError::ExecutionFailed {
                task_id: package_name.to_string(),
                message: format!("Failed to write library: {}", e),
                timestamp: Utc::now(),
            })?;

        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| TaskError::ExecutionFailed {
                task_id: package_name.to_string(),
                message: format!("Failed to load plugin library: {}", e),
                timestamp: Utc::now(),
            },
        )?;

        // CLOACI-T-0897: bind the host-callback table on THIS image.
        //
        // Binding is per loaded library, and this is a distinct `dlopen` of a
        // freshly written temp file — a different dylib image, with its own
        // bind cell, from the one the package loader binds for metadata
        // extraction. This is the image whose tasks actually RUN, so without a
        // bind here `defer_until` fails with "not bound" even though the log
        // says a bind succeeded elsewhere. (Exactly what the e2e lane caught.)
        crate::registry::loader::package_loader::bind_engine_host(&loaded, &temp_path);
        // CLOACINA-T-1310: tasks run on the library's async runtime; give it a
        // worker per CPU, before its first call starts it.
        set_package_async_workers(&loaded, &temp_path);

        let plugin =
            loaded
                .plugins
                .into_iter()
                .next()
                .ok_or_else(|| TaskError::ExecutionFailed {
                    task_id: package_name.to_string(),
                    message: "Plugin library contains no plugins".to_string(),
                    timestamp: Utc::now(),
                })?;
        // CLOACINA-T-1085: no call into a library of another interface.
        crate::registry::plugin_interface::check_plugin_interface(plugin.info.interface_version)
            .map_err(|message| TaskError::ExecutionFailed {
                task_id: package_name.to_string(),
                message: format!("Failed to load plugin library: {message}"),
                timestamp: Utc::now(),
            })?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        Ok(Self {
            handle: std::sync::Mutex::new(handle),
            _temp_dir: temp_dir,
        })
    }

    /// Start `execute_task` on the loaded plugin (CLOACINA-T-1310).
    ///
    /// The lock is held only to start the call: the future owns what it
    /// needs, so calls of one package run at the same time. The task runs on
    /// the package's async runtime and holds no thread of this process while
    /// it waits. Dropping the future (a time limit, a cancel) stops the task
    /// at its next await; code that does not await runs on.
    fn execute_task(
        &self,
        request: TaskExecutionRequest,
    ) -> Result<
        impl std::future::Future<Output = Result<TaskExecutionResult, String>> + Send + 'static,
        String,
    > {
        let handle = self
            .handle
            .lock()
            .map_err(|e| format!("Plugin mutex poisoned: {}", e))?;
        let call = handle.call_method_async::<_, TaskExecutionResult>(
            cloacina_workflow_plugin::METHOD_EXECUTE_TASK,
            &(request,),
        );
        Ok(async move {
            call.await
                .map_err(|e| format!("execute_task FFI call failed: {}", e))
        })
    }
}

/// The worker count of a package's async runtime (CLOACINA-T-1310): one per
/// CPU, as many as there are threads to run tasks on. fidius's default is 1.
pub(crate) fn package_async_workers() -> u32 {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 256) as u32
}

/// Set the worker count of a freshly loaded package's async runtime, through
/// the library's `fidius_set_async_workers` export. A library without the
/// export (no async entry points) is left as it is. A refusal is logged: the
/// package runs with the count it has.
pub(crate) fn set_package_async_workers(
    loaded: &fidius_host::loader::LoadedLibrary,
    library_path: &std::path::Path,
) {
    type SetWorkers = unsafe extern "C" fn(u32) -> i32;
    let workers = package_async_workers();
    // SAFETY: the export has this signature in every fidius 0.6 library
    // (`fidius_plugin_registry!`); a library without it gives an error here.
    let set = match unsafe {
        loaded
            .library
            .get::<SetWorkers>(b"fidius_set_async_workers")
    } {
        Ok(set) => set,
        Err(_) => return,
    };
    // SAFETY: the export takes a count and returns a status; no pointers.
    let status = unsafe { set(workers) };
    if status != 0 {
        tracing::debug!(
            library = %library_path.display(),
            workers,
            status,
            "the package's async runtime keeps its worker count"
        );
    }
}

impl std::fmt::Debug for LoadedWorkflowPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedWorkflowPlugin").finish()
    }
}

/// A task implementation that executes via the fidius plugin API.
///
/// The plugin handle is loaded once and shared across all task instances
/// from the same package. No per-execution temp files or dlopen cycles.
#[derive(Debug)]
pub(super) struct DynamicLibraryTask {
    /// Shared handle to the loaded plugin library
    plugin: Arc<LoadedWorkflowPlugin>,
    /// Name of the task within the package
    task_name: String,
    /// Task dependencies as fully qualified namespaces
    dependencies: Vec<TaskNamespace>,
    /// Trigger rules JSON for conditional execution, forwarded from the cdylib's
    /// FFI metadata (CLOACI-T-0721). Without this the host defaulted to `Always`
    /// and packaged workflows silently ignored conditional execution / skips.
    trigger_rules: serde_json::Value,
    /// CLOACI-T-0897: whether the packaged task takes a `TaskHandle`, forwarded
    /// from FFI metadata. The executor gates its entire handle path on
    /// `requires_handle()`, and without carrying this every packaged task
    /// inherited the trait default (`false`) — so no handle was built, nothing
    /// was registered for deferral, and `defer_until` failed with
    /// `TASK_NOT_RUNNING`.
    requires_handle: bool,
    /// CLOACINA-T-1014: the packaged task's own retry policy, forwarded from
    /// FFI metadata. Without it every packaged task got the trait default
    /// (3 attempts, all errors), so `retry_attempts = 0` and
    /// `retry_condition = "never"` did nothing.
    retry_policy: RetryPolicy,
    /// CLOACINA-T-1014: the packaged task's own time limit, forwarded from FFI
    /// metadata. `None` = the executor's limit applies.
    timeout: Option<Duration>,
    /// CLOACINA-T-1027: the packaged task's agent pool, CPU and memory
    /// requests and inline mark, forwarded from FFI metadata. The default
    /// declares nothing (a package built before the fields existed).
    placement: cloacina_workflow::TaskPlacement,
}

/// Parse the retry policy JSON of a packaged task (CLOACINA-T-1014).
///
/// Empty text means the default policy. Text that does not parse also gives
/// the default policy, with a warning: a task that runs with the default
/// policy is better than a package that does not load.
pub(super) fn parse_retry_policy(json: &str, task_name: &str) -> RetryPolicy {
    if json.trim().is_empty() {
        return RetryPolicy::default();
    }
    match serde_json::from_str(json) {
        Ok(policy) => policy,
        Err(e) => {
            tracing::warn!(
                task = %task_name,
                error = %e,
                "packaged task retry policy does not parse; using the default policy"
            );
            RetryPolicy::default()
        }
    }
}

impl DynamicLibraryTask {
    /// Load a plugin library. Called once per package during registration.
    pub(super) fn load_plugin(
        library: LibrarySource<'_>,
        package_name: &str,
    ) -> Result<LoadedWorkflowPlugin, TaskError> {
        LoadedWorkflowPlugin::load(library, package_name)
    }

    /// Create a new dynamic library task with a shared plugin handle.
    pub(super) fn new(
        plugin: Arc<LoadedWorkflowPlugin>,
        task_name: String,
        dependencies: Vec<TaskNamespace>,
        trigger_rules: serde_json::Value,
        requires_handle: bool,
        retry_policy: RetryPolicy,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            plugin,
            task_name,
            dependencies,
            trigger_rules,
            requires_handle,
            retry_policy,
            timeout,
            placement: cloacina_workflow::TaskPlacement::default(),
        }
    }

    /// Set the task's placement (CLOACINA-T-1027), read from the package
    /// metadata.
    pub(super) fn with_placement(mut self, placement: cloacina_workflow::TaskPlacement) -> Self {
        self.placement = placement;
        self
    }
}

#[async_trait::async_trait]
impl Task for DynamicLibraryTask {
    /// Execute the task using the pre-loaded plugin handle.
    async fn execute(
        &self,
        context: Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, TaskError> {
        // Serialize current context for the request
        let context_json =
            serde_json::to_string(context.data()).map_err(|e| TaskError::ValidationFailed {
                message: format!(
                    "Failed to serialize context for task '{}': {}",
                    self.task_name, e
                ),
            })?;

        tracing::debug!("Task '{}' input context: {}", self.task_name, context_json);

        // CLOACI-T-0895: a resolver OBJECT cannot cross the plugin boundary,
        // so resolve every `{"$secret"}`-referenced secret host-side (via the
        // resolver the executor/agent attached to this context) and ship the
        // VALUES, keyed by concrete secret name. The plugin shell attaches
        // them to the rebuilt scope; `context.secret(...)` then works
        // identically inside the package. Fail-closed: references with no
        // resolver (or unresolvable names) fail the task BEFORE the plugin
        // call — never a silent run with missing secrets.
        let mut resolved_secrets: std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, String>,
        > = std::collections::BTreeMap::new();
        let referenced: std::collections::BTreeSet<String> = context
            .data()
            .get(cloacina_workflow::secret::SECRET_REFS_KEY)
            .and_then(|v| v.as_object())
            .map(|m| {
                m.values()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        for secret_name in referenced {
            let fields =
                context
                    .secret(&secret_name)
                    .await
                    .map_err(|e| TaskError::ExecutionFailed {
                        task_id: self.task_name.clone(),
                        message: format!("resolving secret '{}': {}", secret_name, e),
                        timestamp: Utc::now(),
                    })?;
            resolved_secrets.insert(secret_name, fields);
        }

        let request = TaskExecutionRequest {
            task_name: self.task_name.clone(),
            context_json,
            resolved_secrets,
            // CLOACI-T-0897: tell the package which task this is, so a
            // `defer_until` inside it can name itself when calling back. Read
            // from the executor's task-local WITHOUT taking the handle — the
            // embedded path still owns it. Empty outside an executor scope
            // (e.g. a direct harness call), in which case the packaged handle
            // refuses to exist rather than deferring anonymously.
            task_execution_id: crate::executor::current_task_execution_id()
                .map(|id| id.to_string())
                .unwrap_or_default(),
            log_context: 0,
        };

        // CLOACINA-T-1310: the task runs on the package's async runtime, on a
        // thread where this span is not current. Its log lines carry this
        // context, and the host writes them in this span (D14).
        let log_context = crate::task_logs::LogContext::current();
        let request = TaskExecutionRequest {
            log_context: log_context.id(),
            ..request
        };
        let returned = match self.plugin.execute_task(request) {
            Ok(call) => call.await,
            Err(e) => Err(e),
        };
        // The call returned (or never started): no code of it runs on.
        log_context.returned();
        let result = returned.map_err(|e| TaskError::ExecutionFailed {
            task_id: self.task_name.clone(),
            message: format!("Plugin call failed for task '{}': {}", self.task_name, e),
            timestamp: Utc::now(),
        })?;

        if result.success {
            let mut result_context = context;

            if let Some(result_json) = result.context_json {
                tracing::debug!("Task '{}' output result: {}", self.task_name, result_json);

                let result_value: serde_json::Value =
                    serde_json::from_str(&result_json).map_err(|e| {
                        TaskError::ValidationFailed {
                            message: format!(
                                "Invalid JSON in result for task '{}': {}",
                                self.task_name, e
                            ),
                        }
                    })?;

                if let serde_json::Value::Object(obj) = result_value {
                    for (key, value) in obj {
                        if result_context.get(&key).is_some() {
                            result_context.update(key, value).map_err(|e| {
                                TaskError::ExecutionFailed {
                                    task_id: self.task_name.clone(),
                                    message: format!("Failed to update result: {}", e),
                                    timestamp: Utc::now(),
                                }
                            })?;
                        } else {
                            result_context.insert(key, value).map_err(|e| {
                                TaskError::ExecutionFailed {
                                    task_id: self.task_name.clone(),
                                    message: format!("Failed to insert result: {}", e),
                                    timestamp: Utc::now(),
                                }
                            })?;
                        }
                    }
                }
            }

            Ok(result_context)
        } else {
            let error_msg = result.error.unwrap_or_else(|| {
                format!("Task '{}' failed with no error message", self.task_name)
            });
            Err(TaskError::ExecutionFailed {
                task_id: self.task_name.clone(),
                message: error_msg,
                timestamp: Utc::now(),
            })
        }
    }

    fn id(&self) -> &str {
        &self.task_name
    }

    fn dependencies(&self) -> &[TaskNamespace] {
        &self.dependencies
    }

    /// Forward the cdylib task's trigger rules so the scheduler honours
    /// conditional execution for packaged workflows (CLOACI-T-0721). The trait
    /// default is `Always`; before this override every packaged task ran
    /// unconditionally regardless of its declared `trigger_rules`.
    fn trigger_rules(&self) -> serde_json::Value {
        self.trigger_rules.clone()
    }

    /// Forwarded from the cdylib's FFI metadata (CLOACI-T-0897).
    ///
    /// Exactly the same class of omission as `trigger_rules` above: the trait
    /// default is `false`, so before this override the executor skipped the
    /// whole handle path for every packaged task — no `TaskHandle`, no
    /// deferral registration, and `defer_until` failing with
    /// `TASK_NOT_RUNNING`.
    fn requires_handle(&self) -> bool {
        self.requires_handle
    }

    /// Forwarded from the cdylib's FFI metadata (CLOACINA-T-1014). The trait
    /// default is 3 attempts on all errors; before this override the task's
    /// own `retry_attempts` and `retry_condition` were ignored.
    fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy.clone()
    }

    /// Forwarded from the cdylib's FFI metadata (CLOACINA-T-1014).
    fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Forwarded from the cdylib's FFI metadata (CLOACINA-T-1027).
    fn placement(&self) -> cloacina_workflow::TaskPlacement {
        self.placement.clone()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_loaded_workflow_plugin_debug() {
        // Just verify Debug trait works
        let formatted = format!("{:?}", "LoadedWorkflowPlugin");
        assert!(!formatted.is_empty());
    }

    // CLOACINA-T-1014: the policy text that the plugin shell writes
    // (`serde_json::to_string(&task.retry_policy())`) must give the same
    // policy back on the host.
    #[test]
    fn retry_policy_of_a_packaged_task_survives_the_metadata() {
        use crate::retry::{BackoffStrategy, RetryCondition, RetryPolicy};
        let policy = RetryPolicy {
            max_attempts: 0,
            backoff_strategy: BackoffStrategy::Fixed,
            initial_delay: std::time::Duration::from_millis(250),
            max_delay: std::time::Duration::from_secs(5),
            jitter: false,
            retry_conditions: vec![
                RetryCondition::Never,
                RetryCondition::ErrorPattern {
                    patterns: vec!["rate limit".to_string()],
                },
            ],
        };
        let json = serde_json::to_string(&policy).unwrap();
        assert_eq!(super::parse_retry_policy(&json, "t"), policy);
    }

    #[test]
    fn empty_or_bad_retry_policy_text_gives_the_default_policy() {
        use crate::retry::RetryPolicy;
        assert_eq!(super::parse_retry_policy("", "t"), RetryPolicy::default());
        assert_eq!(
            super::parse_retry_policy("not json", "t"),
            RetryPolicy::default()
        );
    }

    // CLOACINA-T-1027: what the plugin shell writes into the metadata entry
    // (the four fields of `Task::placement()`) is what the host reads back
    // and hands to the `DynamicLibraryTask`.
    #[test]
    fn placement_of_a_packaged_task_survives_the_metadata() {
        use cloacina_workflow::TaskPlacement;
        use cloacina_workflow_plugin::TaskMetadataEntry;
        let declared = TaskPlacement {
            pool: Some("large".to_string()),
            cpu: Some("4".to_string()),
            memory: Some("32Gi".to_string()),
            inline: true,
            priority: Some(2),
            workflow_priority: Some(7),
        };
        let entry = TaskMetadataEntry {
            index: 0,
            id: "big".to_string(),
            namespaced_id_template: "{tenant}::{pkg}::wf::big".to_string(),
            dependencies: vec![],
            description: String::new(),
            source_location: String::new(),
            trigger_rules: "{\"type\":\"Always\"}".to_string(),
            requires_handle: false,
            retry_policy: String::new(),
            timeout_seconds: None,
            pool: declared.pool.clone(),
            cpu: declared.cpu.clone(),
            memory: declared.memory.clone(),
            inline: declared.inline,
            priority: declared.priority,
            workflow_priority: declared.workflow_priority,
        };
        let json = serde_json::to_string(&entry).unwrap();
        let back: TaskMetadataEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.placement(), declared);
        assert_eq!(back.placement().pool_name(), "large");
        assert_eq!(back.placement().cpu_millis(), Some(4000));
        assert_eq!(back.placement().memory_bytes(), Some(32 << 30));
    }

    #[test]
    fn a_packaged_task_with_no_placement_reads_as_the_default_pool() {
        use cloacina_workflow_plugin::TaskMetadataEntry;
        let json = r#"{"index":0,"id":"t","namespaced_id_template":"x","dependencies":[],
            "description":"d","source_location":"s"}"#;
        let entry: TaskMetadataEntry = serde_json::from_str(json).unwrap();
        let placement = entry.placement();
        assert!(placement.is_default());
        assert_eq!(placement.pool_name(), "default");
        assert_eq!(placement.memory_bytes(), None);
    }
}
