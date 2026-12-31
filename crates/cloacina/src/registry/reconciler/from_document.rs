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

//! Loads a package from its metadata document (CLOACINA-T-1075).
//!
//! On a server, tenant code runs only on the agents of the tenant and in the
//! compiler of the tenant (CLOACINA-A-0019). When a process opens the library
//! of a package, the load-time code runs. When it imports a Python package,
//! the module runs. So the server does neither to learn what a package holds.
//! The compiler of the tenant describes each package in a child process and
//! stores the document (CLOACINA-T-1074). This module registers the package from it.
//!
//! This module registers these items from the document alone:
//! - each task, as a [`DescribedTask`]: its id, dependencies, trigger rules,
//!   retry policy, time limit and placement, and no code. An executor that
//!   sends work to agents reads these data. It sends the task to an agent,
//!   and the agent loads the package and runs the task;
//! - the workflow, which it makes from those tasks;
//! - each cron schedule (an expression, a timezone and a policy: data);
//! - each poll trigger, as a [`DispatchedTrigger`] and its schedule row
//!   (CLOACINA-T-1077). The scheduler polls the trigger at the interval of the
//!   document. Each poll runs on an agent of the tenant, which answers fire or skip.
//!
//! This module does not load the reactors of the package or the graph that
//! they feed. They go to the reactor host, which runs each reactor in a worker
//! process on an agent of the tenant (CLOACINA-A-0024). With no reactor host,
//! the reconciler refuses a package with a reactor or a graph.
//!
//! [`DispatchedTrigger`]: crate::trigger::DispatchedTrigger

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tracing::{info, warn};

use super::loading::PackageLoadView;
use super::{PackageState, RegistryReconciler};
use crate::context::Context;
use crate::error::TaskError;
use crate::registry::error::RegistryError;
use crate::registry::package_description::{PackageDescription, TaskDescription};
use crate::registry::types::WorkflowMetadata;
use crate::registry::workflow_registry::StoredDescription;
use crate::retry::RetryPolicy;
use crate::task::{Task, TaskNamespace};

/// A task of a package that the reconciler loads from its metadata document
/// (CLOACINA-T-1075). It holds the data that the scheduler and an executor that
/// sends work to agents read from a task. It holds no code:
/// [`Task::execute`] fails with a reason that says where the task runs.
#[derive(Debug, Clone)]
pub(super) struct DescribedTask {
    id: String,
    package_name: String,
    dependencies: Vec<TaskNamespace>,
    trigger_rules: serde_json::Value,
    requires_handle: bool,
    retry_policy: RetryPolicy,
    timeout: Option<Duration>,
    placement: cloacina_workflow::TaskPlacement,
    code_fingerprint: Option<String>,
}

impl DescribedTask {
    /// Returns the task of `description`. Its dependencies are already
    /// namespaces.
    pub(super) fn from_description(
        package_name: &str,
        description: &TaskDescription,
        dependencies: Vec<TaskNamespace>,
    ) -> Self {
        Self {
            id: description.id.clone(),
            package_name: package_name.to_string(),
            dependencies,
            trigger_rules: description.trigger_rules.clone(),
            requires_handle: description.requires_handle,
            retry_policy: description.retry_policy.clone(),
            timeout: description.timeout_seconds.map(Duration::from_secs),
            placement: description.placement(),
            code_fingerprint: description.code_fingerprint.clone(),
        }
    }

    /// Returns a constructor node of a package: a task with the default policies.
    pub(super) fn constructor_node(
        package_name: &str,
        id: &str,
        dependencies: Vec<TaskNamespace>,
    ) -> Self {
        Self {
            id: id.to_string(),
            package_name: package_name.to_string(),
            dependencies,
            trigger_rules: serde_json::json!({ "type": "Always" }),
            requires_handle: false,
            retry_policy: RetryPolicy::default(),
            timeout: None,
            placement: cloacina_workflow::TaskPlacement::default(),
            code_fingerprint: None,
        }
    }
}

#[async_trait::async_trait]
impl Task for DescribedTask {
    async fn execute(
        &self,
        _context: Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, TaskError> {
        Err(TaskError::ExecutionFailed {
            task_id: self.id.clone(),
            message: format!(
                "task '{}' of package '{}' runs only on the tenant's agents: this server \
                 loads packages from their metadata and runs no tenant code. Send work to \
                 the agent fleet (--default-executor fleet)",
                self.id, self.package_name
            ),
            timestamp: Utc::now(),
        })
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn dependencies(&self) -> &[TaskNamespace] {
        &self.dependencies
    }

    fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy.clone()
    }

    fn trigger_rules(&self) -> serde_json::Value {
        self.trigger_rules.clone()
    }

    fn code_fingerprint(&self) -> Option<String> {
        self.code_fingerprint.clone()
    }

    fn requires_handle(&self) -> bool {
        self.requires_handle
    }

    fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    fn placement(&self) -> cloacina_workflow::TaskPlacement {
        self.placement.clone()
    }
}

/// Returns the namespace of a dependency of a packaged task. It reads the
/// dependency as the task registrar reads it: a local id, or a namespace with
/// `{tenant}` to fill in.
fn dependency_namespace(
    dependency: &str,
    tenant: &str,
    package_name: &str,
    workflow_name: &str,
) -> Result<TaskNamespace, RegistryError> {
    if dependency.contains("::") {
        let full = dependency.replace("{tenant}", tenant);
        crate::parse_namespace(&full).map_err(|e| RegistryError::RegistrationFailed {
            message: format!("invalid dependency namespace '{full}': {e}"),
        })
    } else {
        Ok(TaskNamespace::new(
            tenant,
            package_name,
            workflow_name,
            dependency,
        ))
    }
}

impl RegistryReconciler {
    /// Gives the reactors of a package to the reactor host (CLOACINA-T-1317).
    /// It sends one part for each reactor that the package declares, and one
    /// for the reactor of its graph. The part of the graph has the accumulator
    /// settings and the input strategy of the manifest, as the load into a
    /// scheduler applies them. Returns the name of the graph, as that load does.
    async fn assign_reactors_to_host(
        &self,
        host: &dyn crate::reactor::host::ReactorHost,
        metadata: &WorkflowMetadata,
        view: &PackageLoadView,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
    ) -> Result<Option<String>, RegistryError> {
        use crate::reactor::host::HostedReactorPart;

        let graph = match view.graph.clone() {
            Some(mut graph) => {
                for manifest_acc in &manifest.accumulators {
                    if let Some(acc) = graph
                        .accumulators
                        .iter_mut()
                        .find(|a| a.name == manifest_acc.name)
                    {
                        acc.accumulator_type = manifest_acc.accumulator_type.clone();
                        acc.config = manifest_acc.config.clone();
                    }
                }
                if let Some(strategy) = &manifest.input_strategy {
                    graph.input_strategy = strategy.clone();
                }
                for acc in &graph.accumulators {
                    if let Err(reason) =
                        crate::computation_graph::packaging_bridge::check_accumulator_type(
                            &acc.name,
                            &acc.accumulator_type,
                        )
                    {
                        return Err(self
                            .refuse_for_code(
                                metadata,
                                &[format!(
                                    "computation graph '{}': {reason}",
                                    graph.graph_name
                                )],
                            )
                            .await);
                    }
                }
                Some(graph)
            }
            None => None,
        };
        // The reactor the graph runs on: the one it names, else one of its
        // own.
        let graph_reactor = graph.as_ref().map(|g| {
            g.trigger_reactor
                .clone()
                .unwrap_or_else(|| format!("__Reactor_{}", g.graph_name))
        });

        let mut parts: Vec<HostedReactorPart> = view
            .reactors
            .iter()
            .map(|reactor| HostedReactorPart {
                reactor_name: reactor.name.clone(),
                package_name: metadata.package_name.clone(),
                package_version: metadata.version.clone(),
                reactor: Some(reactor.clone()),
                graph: None,
                accumulator_overrides: manifest.accumulators.clone(),
                entry_module: manifest.entry_module.clone(),
            })
            .collect();
        if let (Some(graph), Some(reactor_name)) = (graph.as_ref(), graph_reactor) {
            match parts.iter_mut().find(|p| p.reactor_name == reactor_name) {
                Some(part) => part.graph = Some(graph.clone()),
                None => parts.push(HostedReactorPart {
                    reactor_name,
                    package_name: metadata.package_name.clone(),
                    package_version: metadata.version.clone(),
                    reactor: None,
                    graph: Some(graph.clone()),
                    accumulator_overrides: manifest.accumulators.clone(),
                    entry_module: manifest.entry_module.clone(),
                }),
            }
        }
        for part in parts {
            let reactor_name = part.reactor_name.clone();
            host.assign(&self.config.default_tenant_id, part)
                .await
                .map_err(|e| RegistryError::RegistrationFailed {
                    message: format!(
                        "package {} v{}: reactor '{}' could not be given to the graph runner: {e}",
                        metadata.package_name, metadata.version, reactor_name
                    ),
                })?;
        }
        Ok(graph.map(|g| g.graph_name))
    }

    /// Registers a package from its metadata document (CLOACINA-T-1075). See
    /// the module docs. The schedule ids that it makes go into
    /// `created_schedule_ids`, as for the in-process load. So a later failure
    /// in the load rolls them back.
    // Cognitive complexity 33 (limit 25), 19 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn load_package_from_document(
        &self,
        metadata: &WorkflowMetadata,
        manifest: &cloacina_workflow_plugin::CloacinaMetadata,
        created_schedule_ids: &mut Vec<String>,
    ) -> Result<(), RegistryError> {
        let document = self.stored_document(metadata).await?;
        for warning in &document.warnings {
            warn!(
                package = %metadata.package_name,
                version = %metadata.version,
                "package '{}': {warning}",
                metadata.package_name
            );
        }

        let runtime = self
            .runtime
            .clone()
            .ok_or_else(|| RegistryError::RegistrationFailed {
                message: format!(
                    "package {} received but the reconciler has no Runtime attached",
                    metadata.package_name
                ),
            })?;

        let view = PackageLoadView {
            triggers: document.triggers.clone(),
            reactors: document.reactors.clone(),
            graph: document.graph.clone(),
        };

        // Cron schedules: data.
        created_schedule_ids.extend(self.step_load_cron_triggers(metadata, &view).await?);
        // CLOACINA-T-1317, CLOACINA-A-0024: the reactors run on agents of the
        // tenant, in the graph runner. Nothing of them is loaded here. With
        // no graph runner a package with a reactor or a graph is refused.
        let graph_name = match self.reactor_host.clone() {
            Some(host) => {
                self.assign_reactors_to_host(host.as_ref(), metadata, &view, manifest)
                    .await?
            }
            None if view.reactors.is_empty() && view.graph.is_none() => None,
            None => {
                return Err(self
                    .refuse_for_code(
                        metadata,
                        &[
                            "its reactors and its computation graph run in the graph runner, \
                           and this process has none"
                                .to_string(),
                        ],
                    )
                    .await);
            }
        };

        // Tasks and the workflow.
        let (task_namespaces, workflow_name) =
            self.register_described_tasks(metadata, &document, &runtime)?;
        let unregister = |runtime: &Arc<crate::Runtime>| {
            for ns in &task_namespaces {
                runtime.unregister_task(ns);
            }
        };
        if let Err(refused) = self.check_task_placement(metadata, &task_namespaces).await {
            unregister(&runtime);
            return Err(refused);
        }
        if let Some(workflow_name) = workflow_name.as_deref()
            && let Err(e) = self.register_workflow_of_package(metadata, workflow_name)
        {
            unregister(&runtime);
            return Err(e);
        }
        if let Err(e) = self.validate_subscriptions_from_document(metadata, &document, &runtime) {
            if let Some(workflow_name) = workflow_name.as_deref() {
                runtime.unregister_workflow(workflow_name);
            }
            unregister(&runtime);
            return Err(e);
        }

        // Poll triggers (CLOACINA-T-1077): a trigger with no code here, whose
        // polls run on the tenant's agents, and the schedule row the
        // scheduler polls at the interval of the document. The rows go into
        // `created_schedule_ids`, so a failure rolls them back.
        let registered = match self.step_persist_poll_schedules(metadata, &view).await {
            Ok(ids) => {
                created_schedule_ids.extend(ids);
                self.register_dispatched_triggers(metadata, &document, &runtime)
            }
            Err(e) => Err(e),
        };
        let trigger_names = match registered {
            Ok(names) => names,
            Err(e) => {
                if let Some(workflow_name) = workflow_name.as_deref() {
                    runtime.unregister_workflow(workflow_name);
                }
                unregister(&runtime);
                return Err(e);
            }
        };

        // The task list the API and the UI show, and that a dispatch reads a
        // task's dependencies from. A Rust package's list was written with
        // its build, without its constructor nodes (CLOACINA-T-1371); a
        // Python package's was written at its load before the document
        // existed. So the list is written here for a Python package, and
        // for a Rust package with a constructor node. Best effort, as there.
        let nodes: Vec<(String, Vec<String>)> = document
            .constructors
            .iter()
            .filter(|node| !document.tasks.iter().any(|t| t.id == node.id))
            .map(|node| (node.id.clone(), node.dependencies.clone()))
            .collect();
        let written_here = if document.language == "python" {
            !document.tasks.is_empty()
        } else {
            !nodes.is_empty()
        };
        if written_here {
            let graph: Vec<(String, Vec<String>)> = document
                .tasks
                .iter()
                .map(|t| (t.id.clone(), t.dependencies.clone()))
                .chain(nodes)
                .collect();
            if let Err(e) = self.registry.persist_task_graph(metadata.id, graph).await {
                warn!(
                    package = %metadata.package_name,
                    error = %e,
                    "failed to persist the task graph of a package loaded from its document"
                );
            }
        }

        info!(
            "Package {} v{} loaded from its metadata document: {} task(s), workflow {:?}, \
             {} schedule(s), {} poll trigger(s) polled on agents, {} reactor(s), graph {:?}; \
             no tenant code was opened",
            metadata.package_name,
            metadata.version,
            task_namespaces.len(),
            workflow_name,
            created_schedule_ids.len(),
            trigger_names.len(),
            document.reactors.len(),
            graph_name,
        );

        // CLOACINA-T-1224: the reactor subscriptions the workflow declares,
        // last, as for the in-process load.
        if let Err(e) = self
            .step_write_reactor_subscriptions(
                metadata,
                workflow_name.as_deref(),
                &document.workflow_reactor_subscriptions,
            )
            .await
        {
            for name in &trigger_names {
                runtime.unregister_trigger(name);
            }
            if let Some(workflow_name) = workflow_name.as_deref() {
                runtime.unregister_workflow(workflow_name);
            }
            unregister(&runtime);
            return Err(e);
        }

        let state = PackageState {
            metadata: metadata.clone(),
            task_namespaces,
            workflow_name,
            builder_workflows: Vec::new(),
            trigger_names,
            graph_name,
            reactor_names: document.reactors.iter().map(|r| r.name.clone()).collect(),
            cron_schedule_ids: created_schedule_ids.clone(),
            triggerless_graph_names: Vec::new(),
        };
        self.record_task_versions(&state);
        self.loaded_packages
            .write()
            .await
            .insert(metadata.id, state);
        Ok(())
    }

    /// Returns the document of a package, or the reason that the package does
    /// not load. This function does not change a package with no document. The
    /// compiler describes it later, or has recorded why it could not.
    async fn stored_document(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Result<PackageDescription, RegistryError> {
        let stored = self.registry.get_package_description(metadata.id).await?;
        match stored {
            Some(StoredDescription {
                document: Some(document),
                ..
            }) => Ok(document),
            Some(StoredDescription {
                document: None,
                describe_error: Some(reason),
                ..
            }) => Err(RegistryError::ValidationError {
                reason: format!(
                    "package {} v{} is not loaded: its compiler could not describe it: {}. \
                     This server loads packages from their metadata only; build the package \
                     again, or run the server with --single-trust",
                    metadata.package_name, metadata.version, reason
                ),
            }),
            _ => Err(RegistryError::ValidationError {
                reason: format!(
                    "package {} v{} is not loaded: it has no metadata document yet. This \
                     server loads packages from their metadata only; the tenant's compiler \
                     describes the package on its next pass",
                    metadata.package_name, metadata.version
                ),
            }),
        }
    }

    /// Refuses a package whose code would run in this process. The reason
    /// goes where a publisher reads a failed build (build status `failed`,
    /// `build_error`). A placement refusal does the same (CLOACINA-T-1027).
    async fn refuse_for_code(
        &self,
        metadata: &WorkflowMetadata,
        reasons: &[String],
    ) -> RegistryError {
        let message = format!(
            "package {} v{} is refused: {}. This server loads packages from their metadata \
             and runs no tenant code (CLOACINA-A-0019); the package loads when this code runs \
             on agents, or on a server with --single-trust",
            metadata.package_name,
            metadata.version,
            reasons.join("; ")
        );
        warn!("{}", message);
        match self.registry.refuse_package(metadata.id, &message).await {
            Ok(_) => {}
            Err(e) => warn!(
                "could not record the refusal of package {} v{}: {}",
                metadata.package_name, metadata.version, e
            ),
        }
        RegistryError::ValidationError { reason: message }
    }

    /// Registers a [`DescribedTask`] for each task and constructor node of
    /// the document. Returns the namespaces and the workflow name (`None`
    /// for a package with no task).
    fn register_described_tasks(
        &self,
        metadata: &WorkflowMetadata,
        document: &PackageDescription,
        runtime: &Arc<crate::Runtime>,
    ) -> Result<(Vec<TaskNamespace>, Option<String>), RegistryError> {
        if document.tasks.is_empty() && document.constructors.is_empty() {
            return Ok((Vec::new(), None));
        }
        let tenant = self.config.default_tenant_id.as_str();
        let package_name = metadata.package_name.as_str();
        let workflow_name = if document.workflow_name.is_empty() {
            package_name.to_string()
        } else {
            document.workflow_name.clone()
        };

        let mut entries: Vec<(TaskNamespace, DescribedTask)> = Vec::new();
        for task in &document.tasks {
            let dependencies = task
                .dependencies
                .iter()
                .map(|d| dependency_namespace(d, tenant, package_name, &workflow_name))
                .collect::<Result<Vec<_>, _>>()?;
            let ns = TaskNamespace::new(tenant, package_name, &workflow_name, &task.id);
            entries.push((
                ns,
                DescribedTask::from_description(package_name, task, dependencies),
            ));
        }
        for node in &document.constructors {
            // A Python package's constructor nodes are tasks of its import
            // too (format 2, CLOACINA-T-1078): registered once, above.
            if document.tasks.iter().any(|t| t.id == node.id) {
                continue;
            }
            let workflow = if node.workflow.is_empty() {
                workflow_name.as_str()
            } else {
                node.workflow.as_str()
            };
            let dependencies = node
                .dependencies
                .iter()
                .map(|d| TaskNamespace::new(tenant, package_name, workflow, d))
                .collect();
            let ns = TaskNamespace::new(tenant, package_name, workflow, &node.id);
            entries.push((
                ns,
                DescribedTask::constructor_node(package_name, &node.id, dependencies),
            ));
        }

        let mut namespaces = Vec::with_capacity(entries.len());
        for (ns, task) in entries {
            let task = Arc::new(task);
            runtime.register_task(ns.clone(), move || task.clone() as Arc<dyn Task>);
            namespaces.push(ns);
        }
        Ok((namespaces, Some(workflow_name)))
    }

    /// Registers a [`DispatchedTrigger`](crate::trigger::DispatchedTrigger)
    /// for each poll trigger of the document (CLOACINA-T-1077). Returns the
    /// names that this package holds, for its unload. When a different package
    /// of the tenant holds a name, the load fails, as for the in-process load
    /// (CLOACINA-T-0924).
    fn register_dispatched_triggers(
        &self,
        metadata: &WorkflowMetadata,
        document: &PackageDescription,
        runtime: &Arc<crate::Runtime>,
    ) -> Result<Vec<String>, RegistryError> {
        let owner = crate::tenant_scope::TenantOwner::package(&metadata.package_name);
        let mut names = Vec::new();
        for t in document
            .triggers
            .iter()
            .filter(|t| t.cron_expression.is_none())
        {
            let free = runtime.may_claim_trigger(&owner, &t.name).map_err(|e| {
                RegistryError::RegistrationFailed {
                    message: e.to_string(),
                }
            })?;
            if !free {
                // Already in the runtime for this package.
                names.push(t.name.clone());
                continue;
            }
            let workflow_name = if t.workflow_name.is_empty() {
                t.name.clone()
            } else {
                t.workflow_name.clone()
            };
            let request = crate::trigger::PollRequest {
                tenant_id: self.config.default_tenant_id.clone(),
                package_name: metadata.package_name.clone(),
                package_version: metadata.version.clone(),
                trigger_name: t.name.clone(),
                workflow_name,
                // CLOACINA-T-1306: a trigger that a provider member runs has
                // its own poll limit, 60 s when it sets none. Any other
                // trigger has one when it sets one (CLOACINA-T-1495).
                poll_timeout: if t.member.is_some() {
                    Some(crate::trigger::member_poll_timeout(t))
                } else {
                    crate::trigger::declared_poll_timeout(t)
                },
            };
            let poll_interval = super::loading::parse_humantime_duration(&t.poll_interval)
                .unwrap_or_else(|| Duration::from_secs(60));
            let trigger = Arc::new(crate::trigger::DispatchedTrigger::new(
                request,
                poll_interval,
                t.allow_concurrent,
                self.poll_dispatcher.clone(),
            ));
            if let Err(e) = runtime.try_register_trigger(&owner, t.name.clone(), move || {
                trigger.clone() as Arc<dyn cloacina_workflow::Trigger>
            }) {
                for name in &names {
                    runtime.unregister_trigger(name);
                }
                return Err(RegistryError::RegistrationFailed {
                    message: e.to_string(),
                });
            }
            info!(
                "Package {} v{}: poll trigger '{}' (every {:?}) polls on the tenant's agents",
                metadata.package_name, metadata.version, t.name, poll_interval
            );
            names.push(t.name.clone());
        }
        Ok(names)
    }

    /// Checks that each trigger that the workflow subscribes to is a trigger of
    /// the document or of the runtime. The in-process load does the same check.
    fn validate_subscriptions_from_document(
        &self,
        metadata: &WorkflowMetadata,
        document: &PackageDescription,
        runtime: &Arc<crate::Runtime>,
    ) -> Result<(), RegistryError> {
        let missing: Vec<&String> = document
            .workflow_triggers
            .iter()
            .filter(|name| {
                runtime.get_trigger(name).is_none()
                    && !document.triggers.iter().any(|t| &t.name == *name)
            })
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(RegistryError::RegistrationFailed {
            message: format!(
                "Package {} v{} declares `#[workflow(triggers = [...])]` referencing \
                 trigger(s) not registered in this runtime: {:?}. Ensure the package \
                 declaring those triggers is loaded first, or remove the typo.",
                metadata.package_name, metadata.version, missing
            ),
        })
    }
}

#[cfg(test)]
mod tests;
