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

//! Cloacina plugin interface for the fidius plugin system.
//!
//! This crate defines the plugin contract between cloacina workflow packages
//! (compiled as cdylib plugins) and the cloacina host engine. Both sides
//! depend on this crate. It is the single source of truth for the FFI ABI.
//!
//! # For plugin authors
//!
//! Use `#[workflow]` with `features = ["packaged"]`, and call
//! `cloacina::package!()` once at the crate root. The `package!()` shell
//! generates the `#[plugin_impl(CloacinaPlugin)]` code. You do not implement
//! this trait directly.
//!
//! # For host integration
//!
//! Use `fidius-host` to load plugins and call methods through `PluginHandle`.
//! The host calls each method of [`CloacinaPlugin`] by its position index:
//!
//! | Index | Method | Optional since |
//! |---|---|---|
//! | 0 | `get_task_metadata` | always present |
//! | 1 | `execute_task` | always present |
//! | 2 | `get_graph_metadata` | always present |
//! | 3 | `execute_graph` | always present |
//! | 4 | `get_reactor_metadata` | version 2 |
//! | 5 | `get_trigger_metadata` | version 2 |
//! | 6 | `invoke_trigger_poll` | version 2 |
//! | 7 | `get_triggerless_graph_metadata` | version 2 |
//! | 8 | `invoke_triggerless_graph` | version 2 |
//! | 9 | `get_input_interface` | version 3 |
//! | 10 | `get_constructor_metadata` | version 4 |
//! | 11 | `invoke_accumulator_poll` | version 9 |
//!
//! The `METHOD_*` constants hold these indices. The host treats
//! `CallError::NotImplemented` from an optional method as "declares none".
//!
//! # ABI and versions
//!
//! The fidius crates own the ABI. The ABI is the descriptor layout, the magic
//! bytes `FIDIUS\0\0`, the FNV-1a interface hash of the trait shape, and the
//! wire format, bincode. The wire format is positional.
//!
//! The interface version is 10. The workflow loaders do not check the
//! interface hash. They read the interface version from the library
//! descriptor, and refuse a library of another version. The error starts
//! with `plugin interface mismatch` and names both versions.
//!
//! - Increase the version when the fidius ABI changes. The server finds the
//!   packages to build again, and the agents that load a package, by this
//!   number only.
//! - Do not delete or reorder a method: that breaks each built package.
//! - To add a method, in one edit: increase the version, mark the new
//!   method `#[optional(since = N)]`, and add its `METHOD_*` constant.
//! - A new field in a wire struct changes its layout. It goes at the end,
//!   and it needs a new version unless no release shipped the current one.

#![warn(missing_docs)]
// The `#[fidius::plugin_interface]` macro on `CloacinaPlugin` emits a
// `#[cfg(host)]` gate that the check-cfg lint flags as unknown. The warning is
// internal to the fidius macro and not actionable at our call site.
#![allow(unexpected_cfgs)]

/// `[metadata.build]` and the operator's default and cap (CLOACINA-T-1485).
pub mod build_limits;
/// Log lines of a packaged task go to the host's log (CLOACINA-T-1099).
pub mod host_log;
pub mod inventory_entries;
pub mod manifest;
pub mod package_paths;
pub mod python_env;
pub mod python_vendor;
/// Packaged counterpart of the engine's `TaskHandle` (CLOACINA-T-0897).
pub mod task_handle;
pub mod types;
pub mod unpack_limit;

pub use task_handle::{TaskExecutionIdGuard, TaskHandle};

pub use build_limits::{BuildLimits, BuildPolicy, BuildValues};

#[cfg(not(target_family = "wasm"))]
pub use host_log::CloacinaLogBinding;
pub use host_log::{CloacinaLog, CloacinaLogClient};

pub use inventory_entries::{
    AccumulatorEntry, AccumulatorPollFuture, ComputationGraphEntry, ConstructorEntry,
    PollingAccumulatorEntry, ProviderMemberTrigger, ReactorEntry, TaskEntry, TriggerEntry,
    TriggerMemberEntry, TriggerlessGraph, TriggerlessGraphEntry, TriggerlessGraphFn,
    TriggerlessGraphRegistration, WorkflowDescriptorEntry,
};

// Re-export the interface types for convenience
pub use types::{
    AccumulatorDeclarationEntry, AccumulatorPollRequest, AccumulatorPollResult, CloacinaMetadata,
    ConstructorPackageMetadata, GraphExecutionRequest, GraphExecutionResult, GraphPackageMetadata,
    InputInterfaceDescriptor, InputInterfaceEntry, PackageSource, PackageTasksMetadata,
    ProviderDep, ProviderMemberRef, ReactorPackageMetadata, ReactorSubscriptionDecl,
    TaskExecutionRequest, TaskExecutionResult, TaskMetadataEntry, TriggerInvokeRequest,
    TriggerInvokeResult, TriggerPackageMetadata, TriggerlessGraphInvokeRequest,
    TriggerlessGraphInvokeResult, TriggerlessGraphMetadataEntry,
};

// Re-export fidius crates so generated code can reference them
pub use fidius;
pub use fidius_core;

/// Compile-time proof that `#[host_interface]` generated BOTH ends of the
/// `CloacinaHost` channel, under the names that the engine and the packaged
/// shell use (CLOACINA-T-0897).
///
/// The test pins this, because different gates control the two halves. The
/// macro always emits the client, because packaged cdylibs need it. The
/// binding and its load-time gate constants exist only under the `host`
/// feature of this crate, which pulls `fidius/host`. Without this test, a
/// silent change to a gate shows much later, as an unclear missing-symbol
/// error in an unrelated crate.
#[cfg(test)]
mod host_interface_surface {
    #[test]
    fn client_and_binding_are_generated() {
        // Plugin side — always present.
        fn _client_type_exists(_c: &super::CloacinaHostClient) {}

        // Host side — only under `host`. The gate constants are what the
        // loader compares against a plugin's advertised imports.
        #[cfg(feature = "host")]
        {
            let _v: u32 = super::CloacinaHostBinding::INTERFACE_VERSION;
            let _h: u64 = super::CloacinaHostBinding::INTERFACE_HASH;
            assert_eq!(
                super::CloacinaHostBinding::INTERFACE_VERSION,
                1,
                "host interface version must match the declared #[host_interface(version = 1)]"
            );
        }
    }
}

// Re-export serde_json so the `#[workflow]` macro's PACKAGED `ConstructorEntry`
// emission can lower `constructor!(config = { .. })` values via
// `::cloacina_workflow_plugin::serde_json::json!` without the packaged cdylib
// needing its own serde_json dependency (CLOACINA-T-0832).
pub use serde_json;

// Re-export fidius modules needed by generated code when crate = "cloacina_workflow_plugin"
// CLOACINA-T-1310: the async entry point of `execute_task` runs on this
// library's async runtime.
#[cfg(not(target_family = "wasm"))]
pub use fidius_core::async_runtime;
pub use fidius_core::descriptor;
pub use fidius_core::inventory;
pub use fidius_core::registry;
pub use fidius_core::status;
pub use fidius_core::wire;

// Re-export fidius types that plugin authors need
pub use fidius::plugin_impl;
pub use fidius_core::error::PluginError;
pub use fidius_core::package::{PackageHeader, PackageManifest};

// Re-export the plugin registry macro
pub use fidius::fidius_plugin_registry;

/// CLOACINA-T-0737: the `package!()` expansion reaches the computation-graph
/// types through this re-export (`$crate::`). So a package does not need a
/// direct `cloacina-computation-graph` dependency for the shell.
#[doc(hidden)]
pub use cloacina_computation_graph as __cg;

/// The plugin shell of a packaged Rust crate.
///
/// Call it once, at the crate root of a packaged cdylib:
///
/// ```rust,ignore
/// cloacina::package!();
/// ```
///
/// With the feature `packaged`, it emits:
///
/// 1. `pub mod _ffi` with the unit struct `CloacinaPackagePlugin`.
/// 2. A `#[plugin_impl]` block that exports the `CloacinaPlugin` trait
///    (interface version 9). Its methods give the metadata of the crate:
///    tasks, graphs, reactors, triggers, input interfaces and constructors.
///    They also run the tasks, the graphs, the trigger polls and the
///    accumulator polls. They read the inventory entries that the cloacina
///    macros register.
/// 3. The module `__cloacina_package_marker`. A second call in the same
///    crate does not compile, because the crate then has the module twice.
/// 4. `fidius_plugin_registry!()`, which exports the plugin.
///
/// `#[workflow]` and `#[computation_graph]` emit no plugin of their own, so
/// this shell is the only plugin of the crate.
#[macro_export]
macro_rules! package {
    () => {
        #[cfg(feature = "packaged")]
        pub mod _ffi {
            use $crate::CloacinaPlugin as _;
            use $crate::__fidius_CloacinaPlugin;

            // Single-emission guard: a duplicate `cloacina::package!()` in
            // the same crate produces "the name `__cloacina_package_marker`
            // is defined multiple times" at compile time.
            mod __cloacina_package_marker {
                pub struct Once;
            }

            pub struct CloacinaPackagePlugin;

            #[$crate::plugin_impl(CloacinaPlugin, crate = "cloacina_workflow_plugin")]
            impl $crate::CloacinaPlugin for CloacinaPackagePlugin {
                fn get_task_metadata(
                    &self,
                ) -> ::core::result::Result<$crate::PackageTasksMetadata, $crate::PluginError>
                {
                    let mut tasks: ::std::vec::Vec<$crate::TaskMetadataEntry> =
                        ::std::vec::Vec::new();
                    let mut workflow_name: ::std::string::String = ::std::string::String::new();
                    for (idx, entry) in $crate::inventory::iter::<$crate::TaskEntry>
                        .into_iter()
                        .enumerate()
                    {
                        let ns = (entry.namespace)();
                        if workflow_name.is_empty() {
                            workflow_name = ns.workflow_id.clone();
                        }
                        let task = (entry.constructor)();
                        let dependencies: ::std::vec::Vec<::std::string::String> =
                            cloacina_workflow::Task::dependencies(&*task)
                                .iter()
                                .map(|n| n.task_id.clone())
                                .collect();
                        tasks.push($crate::TaskMetadataEntry {
                            index: idx as u32,
                            id: cloacina_workflow::Task::id(&*task).to_string(),
                            namespaced_id_template: format!(
                                "{}::{}::{}::{}",
                                ns.tenant_id, ns.package_name, ns.workflow_id, ns.task_id,
                            ),
                            dependencies,
                            description: format!("Task: {}", cloacina_workflow::Task::id(&*task)),
                            source_location: format!("{}/lib.rs", env!("CARGO_PKG_NAME")),
                            trigger_rules: cloacina_workflow::Task::trigger_rules(&*task)
                                .to_string(),
                            // CLOACINA-T-0897: the host gates its whole handle
                            // path on this, and cannot see the packaged Task
                            // impl to ask. Read straight off the task here.
                            requires_handle: cloacina_workflow::Task::requires_handle(&*task),
                            // CLOACINA-T-1014: the retry policy and the time
                            // limit live in the packaged Task impl too. Carry
                            // them, or the host applies its defaults.
                            retry_policy: $crate::serde_json::to_string(
                                &cloacina_workflow::Task::retry_policy(&*task),
                            )
                            .unwrap_or_default(),
                            timeout_seconds: cloacina_workflow::Task::timeout(&*task)
                                .map(|limit| limit.as_secs()),
                            // CLOACINA-T-1027: the pool, the requests and the
                            // inline mark, as the author declared them.
                            pool: cloacina_workflow::Task::placement(&*task).pool,
                            cpu: cloacina_workflow::Task::placement(&*task).cpu,
                            memory: cloacina_workflow::Task::placement(&*task).memory,
                            inline: cloacina_workflow::Task::placement(&*task).inline,
                            // CLOACINA-T-1045: the task's own priority, and
                            // the priority of its workflow.
                            priority: cloacina_workflow::Task::placement(&*task).priority,
                            workflow_priority: $crate::inventory::iter::<
                                $crate::WorkflowDescriptorEntry,
                            >
                                .into_iter()
                                .next()
                                .and_then(|descriptor| descriptor.priority),
                        });
                    }
                    // Look up WorkflowDescriptorEntry for description / author /
                    // fingerprint / graph_data / triggers. Multiple workflows in
                    // the same cdylib aren't supported by the shell — the first
                    // descriptor wins; T-D fixtures verify single-workflow
                    // assumption.
                    let descriptor = $crate::inventory::iter::<$crate::WorkflowDescriptorEntry>
                        .into_iter()
                        .next();
                    // CLOACINA-T-1224: the reactors the workflow subscribes to.
                    let reactor_subscriptions = descriptor
                        .map(|d| (d.reactor_subscriptions)())
                        .unwrap_or_default();
                    let (description, author, fingerprint, graph_data_json, triggers) =
                        match descriptor {
                            Some(d) => (
                                if d.description.is_empty() {
                                    None
                                } else {
                                    Some(d.description.to_string())
                                },
                                if d.author.is_empty() {
                                    None
                                } else {
                                    Some(d.author.to_string())
                                },
                                if d.fingerprint.is_empty() {
                                    None
                                } else {
                                    Some(d.fingerprint.to_string())
                                },
                                if d.graph_data_json.is_empty() {
                                    None
                                } else {
                                    Some(d.graph_data_json.to_string())
                                },
                                (d.triggers)(),
                            ),
                            None => (None, None, None, None, ::std::vec::Vec::new()),
                        };
                    Ok($crate::PackageTasksMetadata {
                        workflow_name,
                        package_name: env!("CARGO_PKG_NAME").to_string(),
                        package_description: description,
                        package_author: author,
                        workflow_fingerprint: fingerprint,
                        graph_data_json,
                        tasks,
                        triggers,
                        reactor_subscriptions,
                    })
                }

                // CLOACINA-T-1310: an `async fn`. The host calls it with
                // `call_method_async`: the task runs on this library's async
                // runtime and holds no host thread while it waits, and a dropped
                // call stops it at its next await.
                async fn execute_task(
                    &self,
                    request: $crate::TaskExecutionRequest,
                ) -> ::core::result::Result<$crate::TaskExecutionResult, $crate::PluginError>
                {
                    use $crate::CloacinaPlugin as _;
                    // CLOACINA-T-1099: the task's `tracing` and `log` lines
                    // go to the host's log, in the host's span for the task.
                    $crate::host_log::install();

                    // Resolve the named task by walking inventory.
                    let task_arc_opt = $crate::inventory::iter::<$crate::TaskEntry>
                        .into_iter()
                        .map(|entry| (entry.constructor)())
                        .find(|t| cloacina_workflow::Task::id(&**t) == request.task_name);

                    let task = match task_arc_opt {
                        Some(t) => t,
                        None => {
                            return Ok($crate::TaskExecutionResult {
                                success: false,
                                context_json: None,
                                error: Some(format!("Unknown task: {}", request.task_name)),
                                removed_keys: ::std::vec::Vec::new(),
                            });
                        }
                    };

                    let mut context: cloacina_workflow::Context<::serde_json::Value> =
                        match cloacina_workflow::Context::from_json(request.context_json) {
                            Ok(c) => c,
                            Err(e) => {
                                return Err($crate::PluginError {
                                    code: "CONTEXT_ERROR".to_string(),
                                    message: format!("Failed to parse context: {}", e),
                                    details: None,
                                });
                            }
                        };

                    // CLOACINA-T-0895: the host resolved any `{"$secret"}`-referenced
                    // secrets before this call; attach them to the rebuilt scope so
                    // `context.secret(...)` resolves inside the package. Values live
                    // only in this resolver for this one invocation — never in the
                    // serialized context.
                    if !request.resolved_secrets.is_empty() {
                        context.set_secret_resolver(::std::sync::Arc::new(
                            cloacina_workflow::secret::MapSecretResolver::new(
                                request.resolved_secrets,
                            ),
                        ));
                    }

                    // CLOACINA-T-0897: this invocation's task-execution id, so a
                    // `defer_until` inside the task can name itself when calling
                    // back into the host. CLOACINA-T-1310: set for each poll of
                    // the task (it moves between the runtime's threads), and the
                    // task's log lines carry the host's log context.
                    let result = $crate::host_log::in_context(
                        request.log_context,
                        $crate::task_handle::with_task_execution_id(
                            request.task_execution_id.clone(),
                            async move { cloacina_workflow::Task::execute(&*task, context).await },
                        ),
                    )
                    .await;

                    match result {
                        Ok(updated) => {
                            let ctx_json = updated.to_json().map_err(|e| $crate::PluginError {
                                code: "SERIALIZATION_ERROR".to_string(),
                                message: format!("Failed to serialize context: {}", e),
                                details: None,
                            })?;
                            Ok($crate::TaskExecutionResult {
                                success: true,
                                context_json: Some(ctx_json),
                                error: None,
                                removed_keys: updated
                                    .removed_keys()
                                    .map(::std::string::String::from)
                                    .collect(),
                            })
                        }
                        Err(e) => Ok($crate::TaskExecutionResult {
                            success: false,
                            context_json: None,
                            error: Some(format!("Task '{}' failed: {:?}", request.task_name, e)),
                            removed_keys: ::std::vec::Vec::new(),
                        }),
                    }
                }

                fn get_graph_metadata(
                    &self,
                ) -> ::core::result::Result<$crate::GraphPackageMetadata, $crate::PluginError>
                {
                    let entries: ::std::vec::Vec<&$crate::ComputationGraphEntry> =
                        $crate::inventory::iter::<$crate::ComputationGraphEntry>
                            .into_iter()
                            .collect();
                    if entries.is_empty() {
                        return Err($crate::PluginError {
                            code: "NOT_SUPPORTED".to_string(),
                            message: "Package declares no computation graph".to_string(),
                            details: None,
                        });
                    }
                    if entries.len() > 1 {
                        return Err($crate::PluginError {
                            code: "MULTIPLE_GRAPHS".to_string(),
                            message: format!(
                                "Package declares {} computation graphs; the unified shell \
                                 supports at most one CG per cdylib",
                                entries.len()
                            ),
                            details: None,
                        });
                    }
                    let reg = (entries[0].constructor)();
                    // CLOACINA-T-0896 (Rust-cdylib side): report each accumulator's
                    // REAL kind + config from its `AccumulatorEntry` inventory
                    // entry, not a hardcoded `passthrough` that silently degraded
                    // every declared state/batch/polling accumulator.
                    let mut __acc_specs: ::std::collections::HashMap<
                        &'static str,
                        (&'static str, ::std::collections::HashMap<String, String>),
                    > = ::std::collections::HashMap::new();
                    for __e in $crate::inventory::iter::<$crate::AccumulatorEntry> {
                        __acc_specs.insert(__e.name, (__e.accumulator_type, (__e.config)()));
                    }
                    let accumulators: ::std::vec::Vec<$crate::AccumulatorDeclarationEntry> = reg
                        .accumulator_names
                        .iter()
                        .map(|name| match __acc_specs.get(name.as_str()) {
                            Some((__ty, __cfg)) => $crate::AccumulatorDeclarationEntry {
                                name: name.clone(),
                                accumulator_type: __ty.to_string(),
                                config: __cfg.clone(),
                            },
                            None => $crate::AccumulatorDeclarationEntry {
                                name: name.clone(),
                                accumulator_type: "passthrough".to_string(),
                                config: ::std::collections::HashMap::new(),
                            },
                        })
                        .collect();
                    let graph_data_json = if entries[0].graph_data_json.is_empty() {
                        None
                    } else {
                        Some(entries[0].graph_data_json.to_string())
                    };
                    Ok($crate::GraphPackageMetadata {
                        graph_name: entries[0].name.to_string(),
                        package_name: env!("CARGO_PKG_NAME").to_string(),
                        reaction_mode: reg.reaction_mode.clone(),
                        // CLOACINA-T-0918: the input strategy is NOT knowable
                        // inside the cdylib — `ComputationGraphRegistration`
                        // carries no strategy (the Rust authoring surface has
                        // no per-graph strategy attribute) and package.toml is
                        // not visible at FFI time. Emit the wire-format
                        // default; the host-side loader
                        // (`step_load_reactor_bound_cgs`) overrides it with
                        // the manifest's `[metadata] input_strategy` when the
                        // package declares one.
                        input_strategy: "latest".to_string(),
                        accumulators,
                        trigger_reactor: reg.trigger_reactor.clone(),
                        graph_data_json,
                    })
                }

                fn execute_graph(
                    &self,
                    request: $crate::GraphExecutionRequest,
                ) -> ::core::result::Result<$crate::GraphExecutionResult, $crate::PluginError>
                {
                    $crate::host_log::install();
                    static CDYLIB_RUNTIME: ::std::sync::OnceLock<
                        cloacina_workflow::__private::tokio::runtime::Runtime,
                    > = ::std::sync::OnceLock::new();
                    let rt = CDYLIB_RUNTIME.get_or_init(|| {
                        cloacina_workflow::__private::tokio::runtime::Builder::new_multi_thread()
                            .enable_all()
                            .worker_threads(2)
                            .thread_name("package-shell-cg-worker")
                            .build()
                            .expect("Failed to create cdylib tokio runtime for computation graph")
                    });

                    let entry_opt = $crate::inventory::iter::<$crate::ComputationGraphEntry>
                        .into_iter()
                        .next();
                    let entry = match entry_opt {
                        Some(e) => e,
                        None => {
                            return Err($crate::PluginError {
                                code: "NOT_SUPPORTED".to_string(),
                                message: "Package declares no computation graph".to_string(),
                                details: None,
                            });
                        }
                    };
                    let reg = (entry.constructor)();

                    let mut cache = $crate::__cg::InputCache::new();
                    for (source_name, json_str) in &request.cache {
                        let value: ::serde_json::Value =
                            ::serde_json::from_str(json_str).map_err(|e| $crate::PluginError {
                                code: "DESERIALIZATION_ERROR".to_string(),
                                message: format!(
                                    "Failed to parse cache entry '{}': {}",
                                    source_name, e
                                ),
                                details: None,
                            })?;
                        let bytes = $crate::__cg::serialize(&value).map_err(|e| {
                            $crate::PluginError {
                                code: "SERIALIZATION_ERROR".to_string(),
                                message: format!(
                                    "Failed to serialize cache entry '{}': {}",
                                    source_name, e
                                ),
                                details: None,
                            }
                        })?;
                        cache.update(
                            $crate::__cg::SourceName::new(source_name),
                            bytes,
                        );
                    }

                    let result = rt.block_on(async { (reg.graph_fn)(cache).await });

                    match result {
                        $crate::__cg::GraphResult::Completed { outputs, .. } => {
                            let terminal_json: ::std::vec::Vec<::std::string::String> = outputs
                                .iter()
                                .filter_map(|o| {
                                    o.downcast_ref::<::serde_json::Value>()
                                        .map(|v| ::serde_json::to_string(v).unwrap_or_default())
                                })
                                .collect();
                            Ok($crate::GraphExecutionResult {
                                success: true,
                                terminal_outputs_json: if terminal_json.is_empty() {
                                    None
                                } else {
                                    Some(terminal_json)
                                },
                                error: None,
                            })
                        }
                        $crate::__cg::GraphResult::Error(e) => {
                            Ok($crate::GraphExecutionResult {
                                success: false,
                                terminal_outputs_json: None,
                                error: Some(format!("{}", e)),
                            })
                        }
                    }
                }

                fn get_reactor_metadata(
                    &self,
                ) -> ::core::result::Result<
                    ::std::vec::Vec<$crate::ReactorPackageMetadata>,
                    $crate::PluginError,
                > {
                    let mut out: ::std::vec::Vec<$crate::ReactorPackageMetadata> =
                        ::std::vec::Vec::new();
                    let mut __acc_specs: ::std::collections::HashMap<
                        &'static str,
                        (&'static str, ::std::collections::HashMap<String, String>),
                    > = ::std::collections::HashMap::new();
                    for __e in $crate::inventory::iter::<$crate::AccumulatorEntry> {
                        __acc_specs.insert(__e.name, (__e.accumulator_type, (__e.config)()));
                    }
                    for entry in $crate::inventory::iter::<$crate::ReactorEntry> {
                        let reg = (entry.constructor)();
                        // CLOACINA-T-0896 (Rust-cdylib side): real kind + config per
                        // accumulator from its inventory entry, not hardcoded
                        // passthrough.
                        let accumulators: ::std::vec::Vec<$crate::AccumulatorDeclarationEntry> =
                            reg.accumulator_names
                                .iter()
                                .map(|name| match __acc_specs.get(name.as_str()) {
                                    Some((__ty, __cfg)) => $crate::AccumulatorDeclarationEntry {
                                        name: name.clone(),
                                        accumulator_type: __ty.to_string(),
                                        config: __cfg.clone(),
                                    },
                                    None => $crate::AccumulatorDeclarationEntry {
                                        name: name.clone(),
                                        accumulator_type: "passthrough".to_string(),
                                        config: ::std::collections::HashMap::new(),
                                    },
                                })
                                .collect();
                        out.push($crate::ReactorPackageMetadata {
                            name: reg.name,
                            package_name: env!("CARGO_PKG_NAME").to_string(),
                            reaction_mode: reg.reaction_mode.as_str().to_string(),
                            accumulators,
                            criteria_accumulators: reg.criteria_accumulators,
                            // CLOACINA-T-1292: the provider member that decides
                            // when the reactor fires, if any. Config values are
                            // JSON-encoded strings on the bincode wire.
                            member: reg.constructor.map(|c| $crate::ProviderMemberRef {
                                from: c.from,
                                constructor: c.constructor,
                                config: c
                                    .config
                                    .into_iter()
                                    .map(|(k, v)| (k, v.to_string()))
                                    .collect(),
                                grants: c.grants,
                            }),
                        });
                    }
                    Ok(out)
                }

                fn get_trigger_metadata(
                    &self,
                ) -> ::core::result::Result<
                    ::std::vec::Vec<$crate::TriggerPackageMetadata>,
                    $crate::PluginError,
                > {
                    let mut out: ::std::vec::Vec<$crate::TriggerPackageMetadata> =
                        ::std::vec::Vec::new();
                    for entry in $crate::inventory::iter::<$crate::TriggerEntry> {
                        let trigger = (entry.constructor)();
                        let poll_interval = format!(
                            "{}ms",
                            cloacina_workflow::Trigger::poll_interval(&*trigger).as_millis()
                        );
                        out.push($crate::TriggerPackageMetadata {
                            name: entry.name.to_string(),
                            workflow_name: cloacina_workflow::Trigger::workflow_name(&*trigger).to_string(),
                            package_name: env!("CARGO_PKG_NAME").to_string(),
                            poll_interval,
                            cron_expression: cloacina_workflow::Trigger::cron_expression(&*trigger),
                            allow_concurrent: cloacina_workflow::Trigger::allow_concurrent(
                                &*trigger,
                            ),
                            timezone: cloacina_workflow::Trigger::cron_timezone(&*trigger),
                            catchup_policy: cloacina_workflow::Trigger::cron_catchup_policy(
                                &*trigger,
                            ),
                            max_active_runs: cloacina_workflow::Trigger::cron_max_active_runs(
                                &*trigger,
                            ),
                            // CLOACINA-T-1292: a trigger that a provider member runs.
                            member: $crate::inventory::iter::<$crate::TriggerMemberEntry>
                                .into_iter()
                                .find(|m| m.name == entry.name)
                                .map(|m| (m.member)()),
                            // CLOACINA-T-1306: the time limit of one poll, when the
                            // trigger sets one.
                            poll_timeout: cloacina_workflow::Trigger::poll_wait(&*trigger)
                                .map(|d| format!("{}ms", d.as_millis())),
                        });
                    }
                    Ok(out)
                }

                fn invoke_trigger_poll(
                    &self,
                    request: $crate::TriggerInvokeRequest,
                ) -> ::core::result::Result<$crate::TriggerInvokeResult, $crate::PluginError>
                {
                    $crate::host_log::install();
                    static CDYLIB_TRIGGER_RUNTIME: ::std::sync::OnceLock<
                        cloacina_workflow::__private::tokio::runtime::Runtime,
                    > = ::std::sync::OnceLock::new();
                    let rt = CDYLIB_TRIGGER_RUNTIME.get_or_init(|| {
                        cloacina_workflow::__private::tokio::runtime::Builder::new_multi_thread()
                            .enable_all()
                            .worker_threads(2)
                            .thread_name("package-shell-trigger-worker")
                            .build()
                            .expect("Failed to create cdylib trigger tokio runtime")
                    });

                    let trigger_arc_opt = $crate::inventory::iter::<$crate::TriggerEntry>
                        .into_iter()
                        .find(|entry| entry.name == request.trigger_name)
                        .map(|entry| (entry.constructor)());

                    let trigger = match trigger_arc_opt {
                        Some(t) => t,
                        None => {
                            return Ok($crate::TriggerInvokeResult {
                                fire: false,
                                context_json: None,
                                error: Some(format!("Unknown trigger: {}", request.trigger_name)),
                                cursor_json: None,
                            });
                        }
                    };

                    // CLOACINA-T-1308: the trigger gets its last cursor and
                    // gives the next one back.
                    let cursor = match request.cursor_json.as_deref().map($crate::serde_json::from_str) {
                        None => None,
                        Some(Ok(value)) => Some(value),
                        Some(Err(e)) => {
                            return Ok($crate::TriggerInvokeResult {
                                fire: false,
                                context_json: None,
                                error: Some(format!(
                                    "Trigger '{}': read the cursor: {}",
                                    request.trigger_name, e
                                )),
                                cursor_json: None,
                            });
                        }
                    };

                    let poll_result = rt.block_on(async move {
                        cloacina_workflow::Trigger::poll_with_cursor(&*trigger, cursor).await
                    });

                    let (result, next_cursor) = match poll_result {
                        Ok(polled) => polled,
                        Err(e) => {
                            return Ok($crate::TriggerInvokeResult {
                                fire: false,
                                context_json: None,
                                error: Some(format!(
                                    "Trigger '{}' poll failed: {:?}",
                                    request.trigger_name, e
                                )),
                                cursor_json: None,
                            });
                        }
                    };
                    let cursor_json = match next_cursor.as_ref().map($crate::serde_json::to_string) {
                        None => None,
                        Some(Ok(text)) => Some(text),
                        Some(Err(e)) => {
                            return Err($crate::PluginError {
                                code: "SERIALIZATION_ERROR".to_string(),
                                message: format!("Failed to serialize trigger cursor: {}", e),
                                details: None,
                            });
                        }
                    };

                    match result {
                        cloacina_workflow::TriggerResult::Skip => Ok($crate::TriggerInvokeResult {
                            fire: false,
                            context_json: None,
                            error: None,
                            cursor_json,
                        }),
                        cloacina_workflow::TriggerResult::Fire(None) => {
                            Ok($crate::TriggerInvokeResult {
                                fire: true,
                                context_json: None,
                                error: None,
                                cursor_json,
                            })
                        }
                        cloacina_workflow::TriggerResult::Fire(Some(ctx)) => match ctx.to_json() {
                            Ok(ctx_json) => Ok($crate::TriggerInvokeResult {
                                fire: true,
                                context_json: Some(ctx_json),
                                error: None,
                                cursor_json,
                            }),
                            Err(e) => Err($crate::PluginError {
                                code: "SERIALIZATION_ERROR".to_string(),
                                message: format!("Failed to serialize trigger context: {}", e),
                                details: None,
                            }),
                        },
                    }
                }

                fn get_triggerless_graph_metadata(
                    &self,
                ) -> ::core::result::Result<
                    ::std::vec::Vec<$crate::TriggerlessGraphMetadataEntry>,
                    $crate::PluginError,
                > {
                    let mut out: ::std::vec::Vec<$crate::TriggerlessGraphMetadataEntry> =
                        ::std::vec::Vec::new();
                    for entry in $crate::inventory::iter::<$crate::TriggerlessGraphEntry> {
                        let reg = (entry.constructor)();
                        out.push($crate::TriggerlessGraphMetadataEntry {
                            name: entry.name.to_string(),
                            package_name: env!("CARGO_PKG_NAME").to_string(),
                            terminal_node_names: reg.terminal_node_names.clone(),
                        });
                    }
                    Ok(out)
                }

                fn invoke_triggerless_graph(
                    &self,
                    request: $crate::TriggerlessGraphInvokeRequest,
                ) -> ::core::result::Result<
                    $crate::TriggerlessGraphInvokeResult,
                    $crate::PluginError,
                > {
                    $crate::host_log::install();
                    static CDYLIB_TLCG_RUNTIME: ::std::sync::OnceLock<
                        cloacina_workflow::__private::tokio::runtime::Runtime,
                    > = ::std::sync::OnceLock::new();
                    let rt = CDYLIB_TLCG_RUNTIME.get_or_init(|| {
                        cloacina_workflow::__private::tokio::runtime::Builder::new_multi_thread()
                            .enable_all()
                            .worker_threads(2)
                            .thread_name("package-shell-tlcg-worker")
                            .build()
                            .expect("Failed to create cdylib trigger-less CG tokio runtime")
                    });

                    let entry_opt = $crate::inventory::iter::<$crate::TriggerlessGraphEntry>
                        .into_iter()
                        .find(|e| e.name == request.graph_name);
                    let entry = match entry_opt {
                        Some(e) => e,
                        None => {
                            return Ok($crate::TriggerlessGraphInvokeResult {
                                success: false,
                                terminal_outputs_json: None,
                                error: Some(format!(
                                    "Unknown trigger-less graph: {}",
                                    request.graph_name
                                )),
                            });
                        }
                    };

                    let context: cloacina_workflow::Context<::serde_json::Value> =
                        match cloacina_workflow::Context::from_json(request.context_json) {
                            Ok(c) => c,
                            Err(e) => {
                                return Err($crate::PluginError {
                                    code: "CONTEXT_ERROR".to_string(),
                                    message: format!(
                                        "Failed to parse context for graph '{}': {}",
                                        request.graph_name, e
                                    ),
                                    details: None,
                                });
                            }
                        };

                    let reg = (entry.constructor)();
                    let graph_fn = reg.graph_fn.clone();
                    let terminal_names = reg.terminal_node_names.clone();
                    let result = rt.block_on(async move { graph_fn(context).await });

                    match result {
                        $crate::__cg::GraphResult::Completed {
                            outputs,
                            terminal_names: run_names,
                            ..
                        } => {
                            let mut json_outputs: ::std::vec::Vec<::serde_json::Value> =
                                ::std::vec::Vec::with_capacity(outputs.len());
                            for boxed in outputs.iter() {
                                if let Some(value) = boxed.downcast_ref::<::serde_json::Value>() {
                                    json_outputs.push(value.clone());
                                } else {
                                    json_outputs.push(::serde_json::Value::Null);
                                }
                            }
                            // CLOACINA-T-1263: when the run names the terminal
                            // of each output, send an object keyed by those
                            // names, so the host does not match by position
                            // (a routing graph runs one branch's terminals
                            // only). Otherwise the array by position.
                            let wire: ::serde_json::Value = if run_names.is_empty() {
                                while json_outputs.len() < terminal_names.len() {
                                    json_outputs.push(::serde_json::Value::Null);
                                }
                                ::serde_json::Value::Array(json_outputs)
                            } else {
                                ::serde_json::Value::Object(
                                    run_names.into_iter().zip(json_outputs).collect(),
                                )
                            };
                            let outputs_json = match ::serde_json::to_string(&wire) {
                                Ok(s) => s,
                                Err(e) => {
                                    return Err($crate::PluginError {
                                        code: "SERIALIZATION_ERROR".to_string(),
                                        message: format!(
                                            "Failed to serialize terminal outputs: {}",
                                            e
                                        ),
                                        details: None,
                                    });
                                }
                            };
                            Ok($crate::TriggerlessGraphInvokeResult {
                                success: true,
                                terminal_outputs_json: Some(outputs_json),
                                error: None,
                            })
                        }
                        $crate::__cg::GraphResult::Error(err) => {
                            Ok($crate::TriggerlessGraphInvokeResult {
                                success: false,
                                terminal_outputs_json: None,
                                error: Some(format!(
                                    "Graph '{}' failed: {}",
                                    request.graph_name, err
                                )),
                            })
                        }
                    }
                }

                fn get_input_interface(
                    &self,
                ) -> ::core::result::Result<
                    $crate::InputInterfaceDescriptor,
                    $crate::PluginError,
                > {
                    let mut entries: ::std::vec::Vec<$crate::InputInterfaceEntry> =
                        ::std::vec::Vec::new();
                    for d in $crate::inventory::iter::<$crate::WorkflowDescriptorEntry> {
                        entries.push($crate::InputInterfaceEntry {
                            surface_kind: "workflow".to_string(),
                            surface_name: d.name.to_string(),
                            slots_json: (d.params)(),
                        });
                    }

                    // COLLIERY-I-0127 (CLOACINA-T-0758): computation-graph surfaces. Each CG
                    // contributes a "graph" entry (its per-source boundary slots)
                    // and, when reactor-triggered, a "reactor" entry under the
                    // reactor's name (the reactor fires with exactly the CG's
                    // sources). Track those reactor names so the ReactorEntry pass
                    // below doesn't duplicate them.
                    let mut __cg_reactor_names: ::std::vec::Vec<::std::string::String> =
                        ::std::vec::Vec::new();
                    for cg in $crate::inventory::iter::<$crate::ComputationGraphEntry> {
                        let slots_json = (cg.input_interface)();
                        entries.push($crate::InputInterfaceEntry {
                            surface_kind: "graph".to_string(),
                            surface_name: cg.name.to_string(),
                            slots_json: slots_json.clone(),
                        });
                        let reg = (cg.constructor)();
                        if let ::core::option::Option::Some(reactor) = reg.trigger_reactor {
                            __cg_reactor_names.push(reactor.clone());
                            entries.push($crate::InputInterfaceEntry {
                                surface_kind: "reactor".to_string(),
                                surface_name: reactor,
                                slots_json,
                            });
                        }
                    }

                    // Reactors with no CG in this package (e.g. a reactor declared
                    // standalone, its graph living elsewhere) get a names-only
                    // interface — one permissive slot per declared accumulator.
                    for entry in $crate::inventory::iter::<$crate::ReactorEntry> {
                        let reg = (entry.constructor)();
                        if __cg_reactor_names.iter().any(|n| n == &reg.name) {
                            continue;
                        }
                        let slots: ::std::vec::Vec<::cloacina_workflow::input_interface::InputSlot> =
                            reg.accumulator_names
                                .iter()
                                .map(|n| ::cloacina_workflow::input_interface::InputSlot::optional(
                                    n.clone(),
                                    ::serde_json::json!({}),
                                    ::core::option::Option::None,
                                ))
                                .collect();
                        entries.push($crate::InputInterfaceEntry {
                            surface_kind: "reactor".to_string(),
                            surface_name: reg.name,
                            slots_json: ::cloacina_workflow::input_interface::slots_to_json(&slots),
                        });
                    }

                    Ok($crate::InputInterfaceDescriptor { entries })
                }

                // NOTE: the fidius vtable is built in IMPL-BLOCK order, and the
                // host's METHOD_* index constants assume TRAIT-declaration order —
                // new methods MUST be appended at the END of this impl (matching
                // their position at the end of the trait), never inserted
                // mid-block. Inserting `get_constructor_metadata` mid-block
                // silently shifted methods 5-10 for every packaged cdylib (caught
                // by the first live CLOACINA-T-0836 exercise).
                fn get_constructor_metadata(
                    &self,
                ) -> ::core::result::Result<
                    ::std::vec::Vec<$crate::ConstructorPackageMetadata>,
                    $crate::PluginError,
                > {
                    // CLOACINA-T-0832: project each declared `constructor!(...)` node
                    // into metadata the host resolves (it links the WASM loader; this
                    // cdylib does not). Grants ride along for host-side enforcement.
                    // Config values are JSON-ENCODED per value: `serde_json::Value`
                    // cannot cross the bincode FFI wire (`deserialize_any`), so the
                    // string form travels and the host parses it back.
                    let mut out: ::std::vec::Vec<$crate::ConstructorPackageMetadata> =
                        ::std::vec::Vec::new();
                    for entry in $crate::inventory::iter::<$crate::ConstructorEntry> {
                        out.push($crate::ConstructorPackageMetadata {
                            workflow: entry.workflow.to_string(),
                            id: entry.id.to_string(),
                            from: entry.from.to_string(),
                            constructor: entry.constructor.to_string(),
                            config: (entry.config)()
                                .into_iter()
                                .map(|(k, v)| (k, v.to_string()))
                                .collect(),
                            grants: (entry.grants)(),
                            dependencies: (entry.dependencies)(),
                        });
                    }
                    Ok(out)
                }

                // CLOACINA-T-1378. Appended at the END: see the note above
                // `get_constructor_metadata`.
                fn invoke_accumulator_poll(
                    &self,
                    request: $crate::AccumulatorPollRequest,
                ) -> ::core::result::Result<$crate::AccumulatorPollResult, $crate::PluginError>
                {
                    $crate::host_log::install();
                    static CDYLIB_POLL_RUNTIME: ::std::sync::OnceLock<
                        cloacina_workflow::__private::tokio::runtime::Runtime,
                    > = ::std::sync::OnceLock::new();
                    let rt = CDYLIB_POLL_RUNTIME.get_or_init(|| {
                        cloacina_workflow::__private::tokio::runtime::Builder::new_multi_thread()
                            .enable_all()
                            .worker_threads(2)
                            .thread_name("package-shell-poll-worker")
                            .build()
                            .expect("Failed to create cdylib accumulator poll tokio runtime")
                    });
                    let failed = |error: ::std::string::String| {
                        Ok($crate::AccumulatorPollResult {
                            value_json: None,
                            error: Some(error),
                        })
                    };
                    let name = request.accumulator_name;
                    let poll = match $crate::inventory::iter::<$crate::PollingAccumulatorEntry>
                        .into_iter()
                        .find(|entry| entry.name == name)
                    {
                        Some(entry) => entry.poll,
                        None => return failed(format!("Unknown polling accumulator: {}", name)),
                    };
                    // The poll runs as a task of the package's runtime: a
                    // panic of the poll function ends the task, not the host,
                    // and a poll past the time limit is aborted at its next
                    // await.
                    let limit_ms = request.timeout_ms;
                    let polled = rt.block_on(async move {
                        let mut task = cloacina_workflow::__private::tokio::spawn(poll());
                        if limit_ms == 0 {
                            return (&mut task).await.map_err(|e| e.to_string());
                        }
                        let limit = ::std::time::Duration::from_millis(limit_ms);
                        match cloacina_workflow::__private::tokio::time::timeout(limit, &mut task)
                            .await
                        {
                            Ok(joined) => joined.map_err(|e| e.to_string()),
                            Err(_) => {
                                task.abort();
                                Err(format!("it passed its time limit of {} ms", limit_ms))
                            }
                        }
                    });
                    match polled {
                        Ok(Ok(value_json)) => Ok($crate::AccumulatorPollResult {
                            value_json,
                            error: None,
                        }),
                        Ok(Err(e)) => failed(format!(
                            "Polling accumulator '{}': its value is not JSON: {}",
                            name, e
                        )),
                        Err(e) => failed(format!("Polling accumulator '{}' poll failed: {}", name, e)),
                    }
                }
            }

            $crate::fidius_plugin_registry!();
        }
    };
}

/// Method index constants for the `CloacinaPlugin` trait. The fidius plugin
/// ABI dispatches by positional method index. So call sites on the host, and
/// any out-of-tree consumers, must use the order of the methods on the trait
/// below. These constants are in the canonical interface crate, so the host
/// and the plugin stay in lockstep. A reorder of the trait methods also
/// needs new numbers for these constants.
pub const METHOD_GET_TASK_METADATA: usize = 0;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_EXECUTE_TASK: usize = 1;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_GET_GRAPH_METADATA: usize = 2;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_EXECUTE_GRAPH: usize = 3;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_GET_REACTOR_METADATA: usize = 4;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_GET_TRIGGER_METADATA: usize = 5;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_INVOKE_TRIGGER_POLL: usize = 6;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_GET_TRIGGERLESS_GRAPH_METADATA: usize = 7;
/// See [`METHOD_GET_TASK_METADATA`].
pub const METHOD_INVOKE_TRIGGERLESS_GRAPH: usize = 8;
/// See [`METHOD_GET_TASK_METADATA`]. Injectable input interface (COLLIERY-I-0127),
/// optional since interface version 3.
pub const METHOD_GET_INPUT_INTERFACE: usize = 9;
/// See [`METHOD_GET_TASK_METADATA`]. Packaged `constructor!(...)` node declarations
/// (CLOACINA-T-0832), optional since interface version 4.
pub const METHOD_GET_CONSTRUCTOR_METADATA: usize = 10;
/// See [`METHOD_GET_TASK_METADATA`]. One poll of a packaged polling accumulator
/// (CLOACINA-T-1378), optional since interface version 9.
pub const METHOD_INVOKE_ACCUMULATOR_POLL: usize = 11;

/// Host services a packaged workflow can call back into (CLOACINA-T-0897).
///
/// This is the **reverse** direction from [`CloacinaPlugin`]: the host
/// implements it, and the plugin calls it during an execution. With it,
/// `handle.defer_until(..)` works in a packaged workflow, not only in an
/// embedded one. The condition of the task is plugin code. But the
/// concurrency slot of the task is host state: a semaphore permit and a DB
/// row. That state cannot cross the boundary as a value.
///
/// Each method takes the task-execution UUID as a string as its key. The host
/// has no other way to know *which* running task calls. The callback arrives
/// on a thread of the package, where the host cannot see the task-local
/// handle of the executor.
///
/// By the design of fidius, calls are **synchronous** at the boundary. The
/// host bridges to its own async internals. The packaged `TaskHandle` makes
/// each call on a blocking thread of the runtime of the package
/// (CLOACINA-T-1310). So a call that waits never holds a runtime thread of
/// the package or a thread of the runtime of the host.
///
/// A plugin that never defers imports nothing, and this interface has no
/// effect on it. `bind` then reports that the library does not use the
/// interface.
#[fidius::host_interface(version = 1)]
pub trait CloacinaHost: Send + Sync {
    /// Release the concurrency slot of the task, so another task can run while
    /// this task waits. Idempotent: a release of a slot that is already free
    /// is not an error.
    ///
    /// # Errors
    ///
    /// Returns a `PluginError` when the host has no running task with this id,
    /// or when the id is not a UUID.
    fn release_slot(&self, task_execution_id: String) -> Result<(), fidius::PluginError>;

    /// Reclaim a concurrency slot before the task continues its work. It can
    /// wait for capacity. It returns an error when the executor shuts down
    /// and the semaphore closes, so the task fails and does not hang.
    ///
    /// # Errors
    ///
    /// Returns a `PluginError` when the host has no running task with this id,
    /// or when the executor stops while the task waits for a slot.
    fn reclaim_slot(&self, task_execution_id: String) -> Result<(), fidius::PluginError>;

    /// Set the `sub_status` of the task (`"Deferred"` / `"Active"`), so
    /// operators can see that a deferred task waits and does not hang.
    ///
    /// # Errors
    ///
    /// Returns a `PluginError` when the host has no running task with this id,
    /// or when the host cannot write the `sub_status`.
    fn set_sub_status(
        &self,
        task_execution_id: String,
        sub_status: String,
    ) -> Result<(), fidius::PluginError>;
}

// `#[fidius::plugin_interface]` generates the module `__fidius_CloacinaPlugin`
// and the type `CloacinaPluginClient`. A doc comment cannot reach their items, so
// `missing_docs` is off in this module only. The trait itself keeps the lint.
#[allow(missing_docs)]
mod plugin_interface {
    use super::*;

    /// The plugin interface for cloacina workflow packages.
    ///
    /// Each packaged workflow implements this trait, through the `#[plugin_impl]`
    /// block that the `cloacina::package!()` shell generates. The host calls
    /// these methods through a fidius `PluginHandle`, never directly.
    ///
    /// ## Methods
    ///
    /// - `get_task_metadata`: returns the metadata of all tasks in the workflow
    ///   (IDs, dependencies, descriptions). The host calls it once, at
    ///   registration time.
    /// - `execute_task`: runs one task by name, with a JSON-serialized context.
    ///   Returns the updated context or an error.
    // version 4 → 5 (CLOACINA-T-0895): `TaskExecutionRequest` gained the
    // `resolved_secrets` wire field — a bincode layout change, so stale artifacts
    // must fail the version gate at load rather than mis-decode.
    // version 5 → 6 (CLOACINA-T-0897): `TaskExecutionRequest` gained
    // `task_execution_id`, so a packaged task can name itself when calling back
    // through `CloacinaHost` for a deferral. Same reasoning as 4 → 5 — bincode is
    // positional, so a v5 plugin's request would mis-decode against a v6 host. The
    // gate must reject rather than guess.
    // version 6 → 7 (CLOACINA-T-0897): `TaskMetadataEntry` gained `requires_handle`,
    // so the host learns a packaged task wants a `TaskHandle`. Positional bincode
    // again — the gate must reject a v6 plugin rather than mis-decode.
    // version 7 → 8 (CLOACINA-T-1019): `TriggerPackageMetadata` gained `timezone`,
    // so a packaged cron schedule is registered in its trigger's timezone and not
    // always in UTC. Positional bincode again — the gate must reject a v7 plugin.
    // version 8, no bump (CLOACINA-T-1020): `TriggerPackageMetadata` gained
    // `catchup_policy` and then `max_active_runs` at the end. Version 8 is not
    // released yet, so the new fields ride it; a plugin built from an earlier
    // commit of version 8 must be rebuilt.
    // version 8 also covers (CLOACINA-T-1014): `TaskMetadataEntry` gained
    // `retry_policy` and `timeout_seconds` at its end, so the host applies a
    // packaged task's own retry policy and time limit. No release shipped version 8
    // before these fields, so they did not need a new version. A package built
    // from a commit between the two changes must be built again.
    // version 8 also covers (CLOACINA-T-1027): `TaskMetadataEntry` gained `pool`,
    // `cpu`, `memory` and `inline` at its end, after `timeout_seconds`, so the host
    // learns a packaged task's agent pool, its CPU and memory requests and its
    // inline mark. Version 8 is still not released, so the fields ride it with no
    // new version. A package built from an earlier commit of version 8 must be
    // built again.
    // version 8 also covers (CLOACINA-T-1189): `ReactorPackageMetadata` gained
    // `criteria_accumulators` at its end, so the host learns which accumulators a
    // packaged reactor's criteria read. Version 8 is still not released; a package
    // built from an earlier commit of version 8 must be built again.
    // No change here for CLOACINA-T-1099: log lines go through the separate host
    // interface `host_log::CloacinaLog`, bound by name, so this trait and its
    // version stay as they are.
    // version 8 → 9 (CLOACINA-T-1310): `execute_task` is an `async fn` (fidius
    // async entry points; the host calls it with `call_method_async`), and
    // `TaskExecutionRequest` gained `log_context` at its end. Every package built
    // before must be built again.
    // version 9 also covers (CLOACINA-T-1378): the method
    // `invoke_accumulator_poll` at the end, index 11, so a host can run the poll
    // of a packaged Rust polling accumulator. Version 9 is not released, so the
    // method needs no new version. A package built from an earlier commit of
    // version 9 does not have the method: a host does not load its reactor with
    // a polling accumulator until the package is built again (CLOACINA-T-1397).
    // version 9 → 10 (CLOACINA-T-1734): the fidius ABI went from 600 to 700.
    // version 10 also covers (CLOACINA-T-1723): `TaskExecutionResult` gained
    // `removed_keys` at its end, so the host learns which keys a packaged task
    // removed. Version 10 is not released, so the field needs no new version. A
    // package built from an earlier commit of version 10 must be built again.
    #[fidius::plugin_interface(version = 10, buffer = PluginAllocated)]
    #[allow(async_fn_in_trait)]
    #[warn(missing_docs)]
    pub trait CloacinaPlugin: Send + Sync {
        /// Returns metadata about all tasks in this workflow package.
        /// Method index 0.
        ///
        /// # Errors
        ///
        /// The shell of the package returns no `PluginError`: it always gives the
        /// metadata.
        fn get_task_metadata(&self) -> Result<PackageTasksMetadata, PluginError>;

        /// Executes a task by name with the given context.
        /// Method index 1. Async since version 9 (CLOACINA-T-1310).
        async fn execute_task(
            &self,
            request: TaskExecutionRequest,
        ) -> Result<TaskExecutionResult, PluginError>;

        /// Returns metadata about the computation graph in this package.
        /// Method index 2. The host calls it only when the package declares a
        /// computation graph. A package without a graph returns an error or
        /// NotImplemented.
        ///
        /// # Errors
        ///
        /// Returns a `PluginError` when the package has no computation graph, or
        /// more than one.
        fn get_graph_metadata(&self) -> Result<GraphPackageMetadata, PluginError>;

        /// Executes the computation graph with the given cache state.
        /// Method index 3. The host calls it only when the package declares a
        /// computation graph. A package without a graph returns an error.
        ///
        /// # Errors
        ///
        /// Returns a `PluginError` when the package has no computation graph, or
        /// when a cache entry or an output does not serialize. A graph that fails
        /// comes back in `GraphExecutionResult::error`, not as an error.
        fn execute_graph(
            &self,
            request: GraphExecutionRequest,
        ) -> Result<GraphExecutionResult, PluginError>;

        /// Returns metadata about all reactors that this package declares.
        /// Method index 4. Optional (since version 2).
        ///
        /// A plugin for a version-1 host returns `CallError::NotImplemented`. The
        /// reconciler reads that as
        /// "package declares no reactors". The unified `cloacina::package!()`
        /// shell walks its local `inventory::iter::<ReactorEntry>`, and projects
        /// each entry into a `ReactorPackageMetadata` value. (T-A — COLLIERY-I-0101)
        ///
        /// # Errors
        ///
        /// A plugin that does not have the method returns `NotImplemented`. The
        /// host reads that as an empty answer.
        #[optional(since = 2)]
        fn get_reactor_metadata(&self) -> Result<Vec<ReactorPackageMetadata>, PluginError>;

        /// Returns metadata about all triggers that this package declares.
        /// Method index 5. Optional (since version 2), with the same
        /// NotImplemented fallback as `get_reactor_metadata`.
        ///
        /// The unified
        /// `cloacina::package!()` shell walks `inventory::iter::<TriggerEntry>`
        /// and calls the constructor of each entry. Then it reads
        /// `poll_interval()` / `cron_expression()` / `allow_concurrent()` from the
        /// `Arc<dyn Trigger>`. The reconciler sends each entry with a
        /// `cron_expression` to the cron scheduler, and the others to the runtime
        /// trigger registry. (T-A — COLLIERY-I-0101)
        ///
        /// # Errors
        ///
        /// A plugin that does not have the method returns `NotImplemented`. The
        /// host reads that as an empty answer.
        #[optional(since = 2)]
        fn get_trigger_metadata(&self) -> Result<Vec<TriggerPackageMetadata>, PluginError>;

        /// Polls a named trigger across the FFI boundary. Returns a wire-format
        /// `TriggerInvokeResult` that tells whether to fire the workflow of the
        /// trigger. Method index 6. Optional (since version 2).
        ///
        /// The `FfiTriggerImpl` adapter of the host calls this at each scheduled
        /// poll of a trigger from a packaged cdylib. `inventory` does not span
        /// linker boundaries, so the host cannot build a host-side
        /// `Arc<dyn Trigger>` directly. The unified `cloacina::package!()` shell
        /// finds the matching name in `inventory::iter::<TriggerEntry>` and calls
        /// the constructor. Then it runs `Trigger::poll()` on the shared tokio
        /// runtime of the cdylib.
        ///
        /// # Errors
        ///
        /// Returns a `PluginError` when the next cursor of the trigger does not
        /// serialize. An unknown trigger, a cursor that does not read and a poll
        /// that fails come back in `TriggerInvokeResult::error`, not as an error.
        /// A plugin that does not have the method returns `NotImplemented`.
        #[optional(since = 2)]
        fn invoke_trigger_poll(
            &self,
            request: TriggerInvokeRequest,
        ) -> Result<TriggerInvokeResult, PluginError>;

        /// Returns metadata about each trigger-less computation graph that this
        /// package declares. Method index 7. Optional (since version 2).
        ///
        /// A plugin from before the follow-up of CLOACINA-T-0553 returns
        /// `CallError::NotImplemented`. The reconciler reads that as "package
        /// declares no trigger-less graphs". The unified `cloacina::package!()`
        /// shell walks `inventory::iter::<TriggerlessGraphEntry>`. It projects the
        /// name and the terminal_node_names of each entry into a
        /// `TriggerlessGraphMetadataEntry`. `step_load_triggerless_cgs` uses it
        /// to register host-side `TriggerlessGraphRegistration` adapters. These
        /// adapters call `invoke_triggerless_graph` (method index 8).
        ///
        /// # Errors
        ///
        /// A plugin that does not have the method returns `NotImplemented`. The
        /// host reads that as an empty answer.
        #[optional(since = 2)]
        fn get_triggerless_graph_metadata(
            &self,
        ) -> Result<Vec<TriggerlessGraphMetadataEntry>, PluginError>;

        /// Invokes a named trigger-less computation graph across the FFI
        /// boundary and returns a wire-format result. Method index 8.
        /// Optional (since version 2). The `FfiTriggerlessGraph` adapter of the
        /// host calls this at each workflow-task invocation of a graph from a
        /// packaged cdylib. The shell finds the matching name in
        /// `inventory::iter::<TriggerlessGraphEntry>` and calls the constructor.
        /// Then it runs `graph_fn(ctx)` on the shared tokio runtime of the cdylib.
        ///
        /// # Errors
        ///
        /// Returns a `PluginError` when the context of the request does not read,
        /// or when an output does not serialize. An unknown graph comes back in
        /// `TriggerlessGraphInvokeResult::error`, not as an error.
        #[optional(since = 2)]
        fn invoke_triggerless_graph(
            &self,
            request: TriggerlessGraphInvokeRequest,
        ) -> Result<TriggerlessGraphInvokeResult, PluginError>;

        /// Returns the declared input interfaces of the injectable surfaces of
        /// this package: workflow params, and computation graph and reactor
        /// boundaries. Method index 9. Optional (since version 3).
        ///
        /// A plugin for an older host returns `CallError::NotImplemented`. The
        /// host reads that as "no declared interfaces" (empty). The unified
        /// `cloacina::package!()` shell calls the `params` fn of each
        /// `WorkflowDescriptorEntry`, and the `input_interface` fn of each
        /// `ComputationGraphEntry`. A reactor without a graph in the package gets
        /// one optional slot per accumulator.
        /// (COLLIERY-I-0127 / CLOACINA-T-0756)
        ///
        /// # Errors
        ///
        /// A plugin that does not have the method returns `NotImplemented`. The
        /// host reads that as an empty answer.
        #[optional(since = 3)]
        fn get_input_interface(&self) -> Result<InputInterfaceDescriptor, PluginError>;

        /// Returns the declared `constructor!(...)` DAG nodes of the workflows of
        /// this package. Method index 10. Optional (since version 4).
        ///
        /// A plugin for an older host returns `CallError::NotImplemented`. The
        /// host reads that as "package declares no constructor nodes" (empty). A
        /// packaged cdylib cannot link the WASM constructor loader, so it DECLARES
        /// each node here. The host links wasmtime, and resolves the node with
        /// `load_constructor_node(.., GrantSpec::from_pairs(grants))`. Then it puts
        /// the task into the rebuilt workflow DAG.
        ///
        /// The unified
        /// `cloacina::package!()` shell walks `inventory::iter::<ConstructorEntry>`
        /// and projects each entry into a `ConstructorPackageMetadata`.
        /// (CLOACINA-T-0832)
        ///
        /// # Errors
        ///
        /// A plugin that does not have the method returns `NotImplemented`. The
        /// host reads that as an empty answer.
        #[optional(since = 4)]
        fn get_constructor_metadata(&self) -> Result<Vec<ConstructorPackageMetadata>, PluginError>;

        /// Runs one poll of a polling accumulator of this package and returns its
        /// value as JSON text. Method index 11. Optional (since version 9). A
        /// host does not load a polling accumulator of a package from before the
        /// method (CLOACINA-T-1397).
        ///
        /// The unified `cloacina::package!()` shell finds the
        /// `PollingAccumulatorEntry` of the name. It runs the poll function on a
        /// runtime of the package, with the time limit of the request. A poll
        /// that panics or passes the limit comes back in
        /// `AccumulatorPollResult::error`. (CLOACINA-T-1378)
        ///
        /// # Errors
        ///
        /// The shell of the package returns no `PluginError`. An unknown
        /// accumulator, a poll that fails and a poll that passes its time limit
        /// come back in `AccumulatorPollResult::error`. A plugin that does not have
        /// the method returns `NotImplemented`.
        #[optional(since = 9)]
        fn invoke_accumulator_poll(
            &self,
            request: AccumulatorPollRequest,
        ) -> Result<AccumulatorPollResult, PluginError>;
    }
}

pub use plugin_interface::*;
