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

//! Task state management and dependency checks.
//!
//! This module checks the dependencies of tasks. From the dependency states and
//! the trigger rules, it updates the readiness of tasks. The scheduler loop
//! dispatches the Ready tasks separately.

use cloacina_api_types::TaskWaitReason;
use tracing::{debug, info, warn};

use std::collections::HashMap;
use std::sync::Arc;

use crate::Runtime;
use crate::dal::DAL;
use crate::dal::unified::workflow_packages::VersionTaskEdges;
use crate::database::universal_types::UniversalUuid;
use crate::error::ValidationError;
use crate::models::task_execution::TaskExecution;
use crate::models::workflow_execution::WorkflowExecutionRecord;
use crate::task::TaskNamespace;

use super::context_manager::ContextManager;
use super::scheduler_loop::{ReadinessErrors, ReadinessLog};
use super::trigger_rules::{TriggerCondition, TriggerRule};

/// The edges of the version that each pinned execution runs on. The
/// scheduler loop keeps them across its passes (CLOACINA-T-1146). After the
/// planner writes a pin, the pin does not change. The task list of a row does not
/// change either. Thus the loop reads each execution once.
///
/// `None`: the pinned row stores no task list, or the tasks of the execution
/// are from no package.
pub(super) type PinnedEdgeCache =
    std::sync::Mutex<HashMap<UniversalUuid, Option<Arc<VersionTaskEdges>>>>;

/// State management operations for the scheduler.
pub(super) struct StateManager<'a> {
    dal: &'a DAL,
    runtime: Arc<Runtime>,
    edge_cache: Option<&'a PinnedEdgeCache>,
    /// The record of the executions with a missing dependency task. The
    /// scheduler loop keeps it across its passes (CLOACINA-T-1259).
    missing_dependency_log: Option<&'a std::sync::Mutex<ReadinessErrors>>,
}

impl<'a> StateManager<'a> {
    /// Creates a new `StateManager`.
    pub(super) fn new(dal: &'a DAL, runtime: Arc<Runtime>) -> Self {
        Self {
            dal,
            runtime,
            edge_cache: None,
            missing_dependency_log: None,
        }
    }

    /// Keep the pinned edges of each execution in `cache` (CLOACINA-T-1146).
    /// Without it, each pass reads the pin of each execution again.
    pub(super) fn with_edge_cache(mut self, cache: &'a PinnedEdgeCache) -> Self {
        self.edge_cache = Some(cache);
        self
    }

    /// Log the missing dependency tasks of an execution through `log`
    /// (CLOACINA-T-1259): once, then at most once a minute with a count.
    /// Without it, each pass logs a warning for each missing dependency.
    pub(super) fn with_missing_dependency_log(
        mut self,
        log: &'a std::sync::Mutex<ReadinessErrors>,
    ) -> Self {
        self.missing_dependency_log = Some(log);
        self
    }

    /// Log the missing dependency tasks that one readiness pass of `run`
    /// found (CLOACINA-T-1259). `missing` holds one text for each missing
    /// dependency of a task that waits.
    ///
    /// With the record of the scheduler loop, this logs a new set at once. It logs
    /// the same set at most once a minute, with the count of passes since the last line.
    /// It logs one line when the execution has no missing task again.
    /// Without the record, it logs each text, as before.
    // Cognitive complexity 32 (limit 25), 4 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    fn report_missing_dependencies(&self, run: UniversalUuid, missing: Vec<String>) {
        let Some(log) = self.missing_dependency_log else {
            for text in missing {
                warn!("{}", text);
            }
            return;
        };
        let mut record = log.lock().unwrap_or_else(|e| e.into_inner());
        if missing.is_empty() {
            if let Some(passes) = record.recovered(run) {
                info!(
                    workflow_execution_id = %run,
                    "No dependency task is missing in workflow execution {} any more, \
                     after {} passes",
                    run, passes
                );
            }
            return;
        }
        let text = missing.join("; ");
        match record.failed(run, text.clone(), std::time::Instant::now()) {
            ReadinessLog::New => warn!(
                workflow_execution_id = %run,
                "{} in workflow execution {} (logged again at most once a minute while \
                 it repeats)",
                text, run
            ),
            ReadinessLog::Reminder { passes, for_secs } => warn!(
                workflow_execution_id = %run,
                passes,
                for_secs,
                "Still: {} in workflow execution {} ({} more passes since the last line, \
                 for {} s)",
                text,
                run,
                passes,
                for_secs
            ),
            ReadinessLog::Quiet => {}
        }
    }

    /// The edges of the version of the pin of `workflow_execution`
    /// (CLOACINA-T-1146). It is `None` in three cases. Its tasks did not come from a
    /// package. It has no pin yet. The pinned row stores no task list. Readiness
    /// then uses the loaded workflow.
    ///
    /// The pin counts for each loaded version (CLOACINA-T-1639). A new version
    /// can lack a task of the execution. In the middle of a change, the
    /// runtime has no version.
    ///
    /// A read that fails is an error: the execution waits for the next pass.
    /// It does not use the edges of another version.
    async fn pinned_edges(
        &self,
        workflow_execution: &WorkflowExecutionRecord,
        pending_tasks: &[TaskExecution],
    ) -> Result<Option<Arc<VersionTaskEdges>>, ValidationError> {
        let Some(first) = pending_tasks.first() else {
            return Ok(None);
        };
        let Ok(namespace) = TaskNamespace::from_string(&first.task_name) else {
            return Ok(None);
        };
        if let Some(cache) = self.edge_cache {
            let cache = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(edges) = cache.get(&workflow_execution.id) {
                return Ok(edges.clone());
            }
        }
        let packages = self.dal.workflow_packages();
        let pin = packages
            .get_execution_pin(workflow_execution.id, &namespace.package_name)
            .await
            .map_err(|e| ValidationError::DatabaseQuery {
                message: format!("version pin of execution {}: {e}", workflow_execution.id),
            })?;
        let Some(pin) = pin else {
            // The planner pins an execution at its start. One with no pin and
            // no loaded version is from no package: the next passes do not
            // read again. With a loaded version, the first dispatch can still
            // write the pin.
            if self.runtime.task_version(&namespace).is_none() {
                self.remember_edges(workflow_execution.id, None);
            }
            return Ok(None);
        };
        let edges = packages
            .version_task_edges(pin.package_id.0)
            .await
            .map_err(|e| ValidationError::DatabaseQuery {
                message: format!(
                    "edges of version {} of package `{}`: {e}",
                    pin.version, pin.package_name
                ),
            })?
            .map(Arc::new);
        if edges.is_none() {
            debug!(
                "Version {} of package `{}` stores no task list; execution {} uses the \
                 loaded edges",
                pin.version, pin.package_name, workflow_execution.id
            );
        }
        self.remember_edges(workflow_execution.id, edges.clone());
        Ok(edges)
    }

    /// Keeps `edges` for the next passes, when the caller gave a cache.
    fn remember_edges(&self, run: UniversalUuid, edges: Option<Arc<VersionTaskEdges>>) {
        if let Some(cache) = self.edge_cache {
            cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(run, edges);
        }
    }

    /// Updates the task readiness of one workflow execution, with tasks that the caller loaded.
    ///
    /// When a task becomes ready, this marks it as Ready in the database. When its
    /// dependencies have ended but its trigger rules fail, this marks it as Skipped.
    /// The `dispatch_ready_tasks()` method of the scheduler loop dispatches the
    /// tasks to the executors separately.
    ///
    /// Gives the reason when this process has no code for a task that waits
    /// (CLOACINA-T-1787): the execution cannot continue here.
    pub(super) async fn update_workflow_task_readiness(
        &self,
        workflow_execution: &WorkflowExecutionRecord,
        pending_tasks: &[TaskExecution],
        statuses: &HashMap<String, String>,
    ) -> Result<Option<String>, ValidationError> {
        let workflow_execution_id = workflow_execution.id;
        // CLOACINA-T-1146: the edges of the version the execution is pinned to.
        let pinned = self.pinned_edges(workflow_execution, pending_tasks).await?;
        // CLOACINA-T-1259: the missing dependency tasks of this pass, logged
        // once for the run at the end.
        let mut missing = Vec::new();
        for task_execution in pending_tasks {
            // CLOACINA-T-0745: dependency gating resolves from the pre-loaded
            // per-execution status map — no per-task DB round-trips.
            let dependencies = match self.task_dependencies(
                task_execution,
                workflow_execution,
                pinned.as_deref(),
            )? {
                Ok(dependencies) => dependencies,
                Err(not_loaded) => return Ok(Some(not_loaded)),
            };
            if task_execution.wait_reason.as_deref() == Some(TaskWaitReason::TASK_NOT_LOADED) {
                self.dal
                    .task_execution()
                    .clear_not_loaded(workflow_execution_id)
                    .await?;
            }

            if dependencies_ended(task_execution, &dependencies, statuses, &mut missing) {
                // All dependencies are in terminal states, now evaluate trigger rules
                let trigger_rules_satisfied = self
                    .evaluate_trigger_rules(task_execution, &dependencies, statuses)
                    .await?;

                if trigger_rules_satisfied {
                    // Mark ready in database - dispatch is handled separately by scheduler_loop
                    self.dal
                        .task_execution()
                        .mark_ready(task_execution.id)
                        .await?;
                    info!(
                        "Task ready: {} (workflow execution: {}, dependencies satisfied, trigger rules passed)",
                        task_execution.task_name, workflow_execution_id
                    );
                } else {
                    // Dependencies satisfied + trigger rules fail -> Mark Skipped
                    self.dal
                        .task_execution()
                        .mark_skipped(task_execution.id, "Trigger rules not satisfied")
                        .await?;
                    info!(
                        "Task skipped: {} (workflow execution: {}, dependencies satisfied, trigger rules failed)",
                        task_execution.task_name, workflow_execution_id
                    );
                }
            }
        }
        self.report_missing_dependencies(workflow_execution_id, missing);

        Ok(None)
    }

    /// The dependencies of a task in its execution.
    ///
    /// CLOACINA-T-0745: the caller gives the `WorkflowExecutionRecord` that it
    /// loaded, so this function makes no round trip to the database.
    ///
    /// CLOACINA-T-1146: `pinned` holds the edges of the version of the pin of the
    /// execution. With it, the dependencies of a task are those of that version.
    /// A task that the version does not list, or no `pinned`, uses the loaded workflow.
    ///
    /// The inner error is the reason when the loaded workflow does not have the
    /// task (CLOACINA-T-1787).
    fn task_dependencies(
        &self,
        task_execution: &TaskExecution,
        workflow_execution: &WorkflowExecutionRecord,
        pinned: Option<&VersionTaskEdges>,
    ) -> Result<Result<Vec<TaskNamespace>, String>, ValidationError> {
        // Parse the task name string to TaskNamespace
        let task_namespace = TaskNamespace::from_string(&task_execution.task_name)
            .map_err(ValidationError::InvalidTaskName)?;

        match pinned.map(|edges| edges.dependencies_of(&task_namespace)) {
            Some(Ok(dependencies)) => return Ok(Ok(dependencies)),
            // The task fails at dispatch, which reads the same version.
            Some(Err(e)) => warn!(
                "{}; task '{}' uses the edges of the loaded workflow",
                e, task_execution.task_name
            ),
            None => {}
        }
        let dependencies = self
            .runtime
            .get_workflow(&workflow_execution.workflow_name)
            .and_then(|workflow| {
                let dependencies = workflow.get_dependencies(&task_namespace).ok()?;
                Some(dependencies.to_vec())
            });
        Ok(dependencies.ok_or_else(|| self.runtime.why_not_loaded(&task_namespace)))
    }

    /// Evaluates trigger rules for a task based on its configuration.
    // Cognitive complexity 99 (limit 25), 8 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn evaluate_trigger_rules(
        &self,
        task_execution: &TaskExecution,
        dependencies: &[TaskNamespace],
        statuses: &HashMap<String, String>,
    ) -> Result<bool, ValidationError> {
        let trigger_rule: TriggerRule = serde_json::from_str(&task_execution.trigger_rules)
            .map_err(|e| ValidationError::InvalidTriggerRule(e.to_string()))?;

        match &trigger_rule {
            TriggerRule::Always => {
                debug!(
                    "Trigger rule evaluation: Always -> true (task: {})",
                    task_execution.task_name
                );
                Ok(true)
            }
            TriggerRule::All { conditions } => {
                debug!(
                    "Trigger rule evaluation: All({} conditions) (task: {})",
                    conditions.len(),
                    task_execution.task_name
                );
                for (i, condition) in conditions.iter().enumerate() {
                    let condition_result = self
                        .evaluate_condition(condition, task_execution, dependencies, statuses)
                        .await?;
                    debug!(
                        "  └─ Condition {}: {:?} -> {}",
                        i + 1,
                        condition,
                        condition_result
                    );
                    if !condition_result {
                        debug!(
                            "Trigger rule result: All -> false (condition {} failed)",
                            i + 1
                        );
                        return Ok(false);
                    }
                }
                debug!("Trigger rule result: All -> true (all conditions passed)");
                Ok(true)
            }
            TriggerRule::Any { conditions } => {
                debug!(
                    "Trigger rule evaluation: Any({} conditions) (task: {})",
                    conditions.len(),
                    task_execution.task_name
                );
                for (i, condition) in conditions.iter().enumerate() {
                    let condition_result = self
                        .evaluate_condition(condition, task_execution, dependencies, statuses)
                        .await?;
                    debug!(
                        "  └─ Condition {}: {:?} -> {}",
                        i + 1,
                        condition,
                        condition_result
                    );
                    if condition_result {
                        debug!(
                            "Trigger rule result: Any -> true (condition {} passed)",
                            i + 1
                        );
                        return Ok(true);
                    }
                }
                debug!("Trigger rule result: Any -> false (no conditions passed)");
                Ok(false)
            }
            TriggerRule::None { conditions } => {
                debug!(
                    "Trigger rule evaluation: None({} conditions) (task: {})",
                    conditions.len(),
                    task_execution.task_name
                );
                for (i, condition) in conditions.iter().enumerate() {
                    let condition_result = self
                        .evaluate_condition(condition, task_execution, dependencies, statuses)
                        .await?;
                    debug!(
                        "  └─ Condition {}: {:?} -> {}",
                        i + 1,
                        condition,
                        condition_result
                    );
                    if condition_result {
                        debug!(
                            "Trigger rule result: None -> false (condition {} passed)",
                            i + 1
                        );
                        return Ok(false);
                    }
                }
                debug!("Trigger rule result: None -> true (no conditions passed)");
                Ok(true)
            }
        }
    }

    /// The status of the task that `task_name`, in the rule of
    /// `task_execution`, names. CLOACINA-T-1246: the function resolves the name in
    /// the namespace of `task_execution`, so a short name is the task of the
    /// same workflow. CLOACINA-T-0745: it reads the status map of the execution that
    /// the caller loaded. It queries the database only if the map does not have the task.
    async fn rule_task_status(
        &self,
        task_name: &str,
        task_execution: &TaskExecution,
        statuses: &HashMap<String, String>,
    ) -> Result<String, ValidationError> {
        let resolved = TaskNamespace::from_string(&task_execution.task_name)
            .ok()
            .and_then(|gated| TriggerCondition::resolve_task(&gated, task_name))
            .map(|named| named.to_string())
            .unwrap_or_else(|| task_name.to_string());
        if let Some(status) = statuses.get(&resolved) {
            return Ok(status.clone());
        }
        if let Some(status) = statuses.get(task_name) {
            return Ok(status.clone());
        }
        self.dal
            .task_execution()
            .get_task_status(task_execution.workflow_execution_id, &resolved)
            .await
    }

    /// Evaluates a specific trigger condition.
    // Cognitive complexity 55 (limit 25), 6 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn evaluate_condition(
        &self,
        condition: &TriggerCondition,
        task_execution: &TaskExecution,
        dependencies: &[TaskNamespace],
        statuses: &HashMap<String, String>,
    ) -> Result<bool, ValidationError> {
        match condition {
            TriggerCondition::TaskSuccess { task_name } => {
                tracing::debug!(
                    "[DEBUG] Scheduler evaluating TaskSuccess trigger rule: looking up task_name '{}' in workflow execution {}",
                    task_name,
                    task_execution.workflow_execution_id
                );
                let status = self
                    .rule_task_status(task_name, task_execution, statuses)
                    .await?;
                let result = status == "Completed";
                debug!(
                    "    TaskSuccess('{}') -> {} (status: {})",
                    task_name, result, status
                );
                Ok(result)
            }
            TriggerCondition::TaskFailed { task_name } => {
                tracing::debug!(
                    "[DEBUG] Scheduler evaluating TaskFailed trigger rule: looking up task_name '{}' in workflow execution {}",
                    task_name,
                    task_execution.workflow_execution_id
                );
                let status = self
                    .rule_task_status(task_name, task_execution, statuses)
                    .await?;
                let result = status == "Failed";
                debug!(
                    "    TaskFailed('{}') -> {} (status: {})",
                    task_name, result, status
                );
                Ok(result)
            }
            TriggerCondition::TaskSkipped { task_name } => {
                tracing::debug!(
                    "[DEBUG] Scheduler evaluating TaskSkipped trigger rule: looking up task_name '{}' in workflow execution {}",
                    task_name,
                    task_execution.workflow_execution_id
                );
                let status = self
                    .rule_task_status(task_name, task_execution, statuses)
                    .await?;
                let result = status == "Skipped";
                debug!(
                    "    TaskSkipped('{}') -> {} (status: {})",
                    task_name, result, status
                );
                Ok(result)
            }
            TriggerCondition::ContextValue {
                key,
                operator,
                value,
            } => {
                let context = ContextManager::new(self.dal)
                    .load_context_for_task(task_execution, dependencies)
                    .await?;
                let actual_value = context.get(key);
                let result =
                    ContextManager::evaluate_context_condition(&context, key, operator, value)?;
                debug!(
                    "    ContextValue('{}', {:?}, {}) -> {} (actual: {:?})",
                    key, operator, value, result, actual_value
                );
                Ok(result)
            }
        }
    }
}

/// Tells if each task of `dependencies` is in a terminal state (Completed,
/// Failed, or Skipped).
///
/// CLOACINA-T-0745: `statuses` is the `task_name -> status` map of the whole
/// execution, which the caller loaded.
///
/// CLOACINA-T-1259: a dependency task with no row in the execution has not
/// ended. Its text goes in `missing`, for the caller to log.
fn dependencies_ended(
    task_execution: &TaskExecution,
    dependencies: &[TaskNamespace],
    statuses: &HashMap<String, String>,
    missing: &mut Vec<String>,
) -> bool {
    dependencies.iter().all(|dependency| {
        statuses
            .get(&dependency.to_string())
            .map(|status| matches!(status.as_str(), "Completed" | "Failed" | "Skipped"))
            .unwrap_or_else(|| {
                missing.push(format!(
                    "Dependency task '{}' not found for task '{}'",
                    dependency, task_execution.task_name
                ));
                false
            })
    })
}

/// CLOACINA-T-1146: readiness uses the edges of the version of the pin of an
/// execution, not those of the workflow that the runtime holds now.
#[cfg(all(test, feature = "sqlite"))]
mod pinned_edge_tests {
    use super::*;
    use crate::database::universal_types::UniversalUuid;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;
    use crate::{Context, Task, TaskError};
    use async_trait::async_trait;

    const PACKAGE: &str = "edges_pkg";
    const WORKFLOW: &str = "edges_wf";

    fn ns(task: &str) -> TaskNamespace {
        TaskNamespace::new("public", PACKAGE, WORKFLOW, task)
    }

    struct EdgeTask {
        id: String,
        deps: Vec<TaskNamespace>,
    }

    #[async_trait]
    impl Task for EdgeTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            Ok(context)
        }
        fn id(&self) -> &str {
            &self.id
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &self.deps
        }
    }

    /// A built row of the package at `version` whose stored task list is
    /// `tasks` (local id, local ids it depends on). This row replaces the rows
    /// made before it: it is the active version.
    async fn built_row(dal: &DAL, version: &str, tasks: &[(&str, &[&str])]) -> uuid::Uuid {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalBool;
        use diesel::prelude::*;
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table)
                .set(workflow_packages::superseded.eq(UniversalBool(true)))
                .execute(conn)
        })
        .unwrap();
        let tasks: Vec<serde_json::Value> = tasks
            .iter()
            .enumerate()
            .map(|(i, (id, deps))| {
                serde_json::json!({
                    "index": i,
                    "local_id": id,
                    "namespaced_id_template": format!("{{tenant}}::{PACKAGE}::{WORKFLOW}::{id}"),
                    "dependencies": deps,
                    "description": "",
                    "source_location": "",
                })
            })
            .collect();
        let metadata = serde_json::from_value(serde_json::json!({
            "package_name": PACKAGE,
            "workflow_name": WORKFLOW,
            "version": version,
            "description": null,
            "author": null,
            "tasks": tasks,
            "graph_data": null,
            "architecture": "any",
            "symbols": [],
        }))
        .unwrap();
        let id = dal
            .workflow_packages()
            .store_package_metadata(
                &uuid::Uuid::new_v4().to_string(),
                &metadata,
                crate::models::workflow_packages::StorageType::Database,
                None,
            )
            .await
            .unwrap();
        let pid = UniversalUuid(id);
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table.find(pid))
                .set(workflow_packages::build_status.eq("success"))
                .execute(conn)
        })
        .unwrap();
        id
    }

    /// A runtime that holds the workflow of the loaded version: `tasks` with
    /// their edges. The runtime records that each task came from row `loaded_row`.
    fn loaded(tasks: &[(&str, &[&str])], loaded_row: uuid::Uuid) -> Arc<Runtime> {
        let runtime = Arc::new(Runtime::empty());
        let mut workflow = crate::workflow::Workflow::new(WORKFLOW);
        workflow.set_package(PACKAGE);
        for (id, deps) in tasks {
            workflow
                .add_task(Arc::new(EdgeTask {
                    id: id.to_string(),
                    deps: deps.iter().map(|d| ns(d)).collect(),
                }))
                .unwrap();
            runtime.set_task_version(
                ns(id),
                crate::runtime::LoadedTaskVersion {
                    package_id: loaded_row,
                    version: "2.0.0".to_string(),
                },
            );
        }
        runtime.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
        runtime
    }

    async fn dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    /// An execution with a row of each `(task, status)`.
    async fn execution(
        dal: &DAL,
        rows: &[(&str, &str)],
    ) -> (WorkflowExecutionRecord, HashMap<String, TaskExecution>) {
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: WORKFLOW.into(),
                workflow_version: "1.0.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap();
        let mut out = HashMap::new();
        for (task, status) in rows {
            let row = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: ns(task).to_string(),
                    status: status.to_string(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
            out.insert(task.to_string(), row);
        }
        (run, out)
    }

    async fn readiness_pass(
        dal: &DAL,
        runtime: Arc<Runtime>,
        run: &WorkflowExecutionRecord,
        rows: &HashMap<String, TaskExecution>,
        pending: &str,
    ) -> String {
        let statuses: HashMap<String, String> = rows
            .values()
            .map(|r| (r.task_name.clone(), r.status.clone()))
            .collect();
        let manager = StateManager::new(dal, runtime);
        manager
            .update_workflow_task_readiness(run, &[rows[pending].clone()], &statuses)
            .await
            .unwrap();
        dal.task_execution()
            .get_by_id(rows[pending].id)
            .await
            .unwrap()
            .status
    }

    /// CLOACINA-T-1639: the edges of the pin count while the runtime has no
    /// version, and when the loaded version lacks the task that waits.
    #[tokio::test]
    async fn the_pinned_edges_count_when_the_loaded_version_lacks_the_task() {
        let dal = dal().await;
        let v1 = built_row(&dal, "1.0.0", &[("extract", &[]), ("load", &["extract"])]).await;
        let v2 = built_row(&dal, "2.0.0", &[("other", &[])]).await;
        for (runtime, when) in [
            (Arc::new(Runtime::empty()), "no version is loaded"),
            (loaded(&[("other", &[])], v2), "2.0.0 is loaded"),
        ] {
            let (run, rows) =
                execution(&dal, &[("extract", "Completed"), ("load", "NotStarted")]).await;
            dal.workflow_packages()
                .pin_execution_to_version(run.id, PACKAGE, UniversalUuid(v1), "1.0.0")
                .await
                .unwrap();
            let status = readiness_pass(&dal, runtime, &run, &rows, "load").await;
            assert_eq!(status, "Ready", "{when}");
        }
    }

    /// Version 1.0.0 has `load` depend on `extract`; version 2.0.0, loaded
    /// now, drops the edge. An execution pinned to 1.0.0 keeps `load`
    /// waiting while `extract` runs.
    #[tokio::test]
    async fn a_version_that_removes_an_edge_does_not_make_a_task_ready_early() {
        let dal = dal().await;
        let v1 = built_row(&dal, "1.0.0", &[("extract", &[]), ("load", &["extract"])]).await;
        let v2 = built_row(&dal, "2.0.0", &[("extract", &[]), ("load", &[])]).await;
        let runtime = loaded(&[("extract", &[]), ("load", &[])], v2);
        let (run, rows) = execution(&dal, &[("extract", "Running"), ("load", "NotStarted")]).await;
        dal.workflow_packages()
            .pin_execution_to_version(run.id, PACKAGE, UniversalUuid(v1), "1.0.0")
            .await
            .unwrap();

        let status = readiness_pass(&dal, runtime, &run, &rows, "load").await;
        assert_eq!(
            status, "NotStarted",
            "`load` depends on `extract` in the pinned version 1.0.0, which still runs"
        );
    }

    /// Version 2.0.0, loaded now, adds a task `audit` and has `load` depend
    /// on it. An execution pinned to 1.0.0 has no row for `audit`: `load`
    /// is ready once `extract`, its one dependency in 1.0.0, ends.
    #[tokio::test]
    async fn a_version_that_adds_an_edge_does_not_leave_a_task_waiting_for_a_missing_row() {
        let dal = dal().await;
        let v1 = built_row(&dal, "1.0.0", &[("extract", &[]), ("load", &["extract"])]).await;
        let v2 = built_row(
            &dal,
            "2.0.0",
            &[
                ("extract", &[]),
                ("audit", &[]),
                ("load", &["extract", "audit"]),
            ],
        )
        .await;
        let runtime = loaded(
            &[
                ("extract", &[]),
                ("audit", &[]),
                ("load", &["extract", "audit"]),
            ],
            v2,
        );
        let (run, rows) =
            execution(&dal, &[("extract", "Completed"), ("load", "NotStarted")]).await;
        dal.workflow_packages()
            .pin_execution_to_version(run.id, PACKAGE, UniversalUuid(v1), "1.0.0")
            .await
            .unwrap();

        let status = readiness_pass(&dal, runtime, &run, &rows, "load").await;
        assert_eq!(
            status, "Ready",
            "`load` has no `audit` in the pinned version 1.0.0"
        );
    }

    /// A pinned row that stores no task list (metadata from before rows stored
    /// the list) uses the edges of the loaded workflow. A second pass with
    /// the cache gives the same answer.
    #[tokio::test]
    async fn a_pinned_version_with_no_task_list_uses_the_loaded_edges() {
        let dal = dal().await;
        let v1 = built_row(&dal, "1.0.0", &[]).await;
        let v2 = built_row(&dal, "2.0.0", &[("extract", &[]), ("load", &["extract"])]).await;
        let runtime = loaded(&[("extract", &[]), ("load", &["extract"])], v2);
        let (run, rows) = execution(&dal, &[("extract", "Running"), ("load", "NotStarted")]).await;
        dal.workflow_packages()
            .pin_execution_to_version(run.id, PACKAGE, UniversalUuid(v1), "1.0.0")
            .await
            .unwrap();

        let cache = PinnedEdgeCache::default();
        let statuses: HashMap<String, String> = rows
            .values()
            .map(|r| (r.task_name.clone(), r.status.clone()))
            .collect();
        for _ in 0..2 {
            StateManager::new(&dal, runtime.clone())
                .with_edge_cache(&cache)
                .update_workflow_task_readiness(&run, &[rows["load"].clone()], &statuses)
                .await
                .unwrap();
        }
        assert_eq!(cache.lock().unwrap().get(&run.id), Some(&None));
        let status = dal
            .task_execution()
            .get_by_id(rows["load"].id)
            .await
            .unwrap()
            .status;
        assert_eq!(
            status, "NotStarted",
            "the loaded `load` depends on `extract`"
        );
    }

    /// CLOACINA-T-1766: a dependent task waits while the task before it has
    /// another attempt. After the last attempt fails, the default rule
    /// `Always` lets it run, and `task_success` skips it.
    #[tokio::test]
    async fn a_dependent_task_waits_for_the_last_attempt_of_a_failed_task() {
        let dal = dal().await;
        let v1 = built_row(&dal, "1.0.0", &[("extract", &[]), ("load", &["extract"])]).await;
        let runtime = loaded(&[("extract", &[]), ("load", &["extract"])], v1);
        let on_success = r#"{"type":"All","conditions":[
            {"type":"TaskSuccess","task_name":"extract"}]}"#;
        for (extract, rule, expected) in [
            ("Ready", None, "NotStarted"),
            ("Failed", None, "Ready"),
            ("Failed", Some(on_success), "Skipped"),
        ] {
            let (run, mut rows) =
                execution(&dal, &[("extract", extract), ("load", "NotStarted")]).await;
            if let Some(rule) = rule {
                rows.get_mut("load").unwrap().trigger_rules = rule.into();
            }
            let status = readiness_pass(&dal, runtime.clone(), &run, &rows, "load").await;
            assert_eq!(status, expected, "extract is {extract}, rule {rule:?}");
        }
    }

    /// An execution with no pin yet uses the edges of the loaded workflow.
    #[tokio::test]
    async fn an_execution_with_no_pin_uses_the_loaded_edges() {
        let dal = dal().await;
        let v2 = built_row(&dal, "2.0.0", &[("extract", &[]), ("load", &[])]).await;
        let runtime = loaded(&[("extract", &[]), ("load", &[])], v2);
        let (run, rows) = execution(&dal, &[("extract", "Running"), ("load", "NotStarted")]).await;

        let status = readiness_pass(&dal, runtime, &run, &rows, "load").await;
        assert_eq!(status, "Ready");
    }
}

/// CLOACINA-T-1246: a rule names a task by its short name, or by a full
/// name. The scheduler reads the status of that task of the execution. The
/// rows carry the names with namespaces that the server writes for a package
/// that it loads under tenant `team_a`.
#[cfg(all(test, feature = "sqlite"))]
mod rule_name_tests {
    use super::*;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;

    fn ns(task: &str) -> TaskNamespace {
        TaskNamespace::new("team_a", "driver-pkg", "driver_wf", task)
    }

    async fn dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    /// `plan` ends with `plan_status`; `act` waits with `rule`. Gives the
    /// rule's answer for `act`.
    async fn evaluate(plan_status: &str, rule: serde_json::Value) -> Result<bool, ValidationError> {
        let dal = dal().await;
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "driver_wf".into(),
                workflow_version: "1.0.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap();
        let mut statuses = HashMap::new();
        let mut act = None;
        for (task, status, rules) in [
            ("plan", plan_status, serde_json::json!({"type": "Always"})),
            ("act", "NotStarted", rule),
        ] {
            let row = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: ns(task).to_string(),
                    status: status.to_string(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: rules.to_string(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
            statuses.insert(row.task_name.clone(), row.status.clone());
            if task == "act" {
                act = Some(row);
            }
        }
        StateManager::new(&dal, Arc::new(Runtime::empty()))
            .evaluate_trigger_rules(&act.unwrap(), &[ns("plan")], &statuses)
            .await
    }

    fn all(condition: &str, task_name: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "All",
            "conditions": [{"type": condition, "task_name": task_name}],
        })
    }

    #[tokio::test]
    async fn a_short_name_in_task_success_is_met_when_the_task_completes() {
        let met = evaluate("Completed", all("TaskSuccess", "plan")).await;
        assert!(matches!(met, Ok(true)), "{met:?}");
        let met = evaluate("Failed", all("TaskSuccess", "plan")).await;
        assert!(matches!(met, Ok(false)), "{met:?}");
    }

    #[tokio::test]
    async fn a_short_name_in_task_failed_is_met_when_the_task_fails() {
        let met = evaluate("Failed", all("TaskFailed", "plan")).await;
        assert!(matches!(met, Ok(true)), "{met:?}");
        let met = evaluate("Completed", all("TaskFailed", "plan")).await;
        assert!(matches!(met, Ok(false)), "{met:?}");
    }

    #[tokio::test]
    async fn a_short_name_in_task_skipped_is_met_when_the_task_is_skipped() {
        let met = evaluate("Skipped", all("TaskSkipped", "plan")).await;
        assert!(matches!(met, Ok(true)), "{met:?}");
        let met = evaluate("Completed", all("TaskSkipped", "plan")).await;
        assert!(matches!(met, Ok(false)), "{met:?}");
    }

    /// The full name an embedded workflow writes keeps working.
    #[tokio::test]
    async fn a_full_name_is_read_as_given() {
        let met = evaluate("Completed", all("TaskSuccess", &ns("plan").to_string())).await;
        assert!(matches!(met, Ok(true)), "{met:?}");
    }

    /// The `#[workflow]` macro writes its build tenant into a packaged rule;
    /// the server loads the package under the team's tenant.
    #[tokio::test]
    async fn a_full_name_of_the_same_workflow_under_another_tenant_is_the_task_of_this_one() {
        let met = evaluate(
            "Completed",
            all("TaskSuccess", "public::driver-pkg::driver_wf::plan"),
        )
        .await;
        assert!(matches!(met, Ok(true)), "{met:?}");
    }
}
