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

//! # Workflow Management
//!
//! This module gives the core functions that create and manage task workflows in Cloacina.
//! It implements a directed acyclic graph (DAG) of tasks, with dependency management,
//! validation and content-based versions.
//!
//! ## Core Components
//!
//! - `Workflow`: Main structure that manages task graphs and execution
//! - `WorkflowMetadata`: Version and metadata management
//! - `DependencyGraph`: Low-level dependency records and cycle detection
//! - `WorkflowBuilder`: Fluent interface for workflow construction
//!
//! ## Key Features
//!
//! - Directed acyclic graph (DAG) task dependencies
//! - Automatic cycle detection and validation
//! - Content-based versions for reliable workflow management
//! - Parallel execution plans
//! - Workflow constructors in a [`crate::Runtime`]
//!
//! ## Type Definitions
//!
//! ```rust,ignore
//! pub struct Workflow {
//!     name: String,
//!     tasks: HashMap<String, Arc<dyn Task>>,
//!     dependency_graph: DependencyGraph,
//!     metadata: WorkflowMetadata,
//! }
//!
//! pub struct WorkflowMetadata {
//!     pub created_at: DateTime<Utc>,
//!     pub version: String,
//!     pub description: Option<String>,
//!     pub tags: HashMap<String, String>,
//! }
//!
//! pub struct DependencyGraph {
//!     nodes: HashSet<String>,
//!     edges: HashMap<String, Vec<String>>,
//! }
//! ```
//!
//! ## Error Types
//!
//! - `WorkflowError`: Errors during workflow construction and management
//! - `ValidationError`: Errors during workflow validation
//! - `SubgraphError`: Errors during subgraph operations
//!
//! CLOACINA-T-0509 removed the process-global workflow registry. Now
//! [`crate::Runtime`] owns the workflow constructors and seeds them from
//! `inventory`.

mod builder;
mod constructor;
mod graph;
mod metadata;

// Re-export public types
pub use builder::WorkflowBuilder;
pub use constructor::WorkflowConstructor;
pub use graph::DependencyGraph;
pub use metadata::WorkflowMetadata;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::error::{SubgraphError, ValidationError, WorkflowError};
use crate::task::{Task, TaskNamespace};

/// Main Workflow structure, which holds and manages task graphs.
///
/// A Workflow contains a collection of tasks and their dependency relationships.
/// It makes sure that the graph stays acyclic. It gives methods for execution
/// plans and analysis.
///
/// # Fields
///
/// * `name`: String - Unique identifier for the workflow
/// * `tenant`: String - Unique identifier for the tenant
/// * `tasks`: `HashMap<TaskNamespace, Arc<dyn Task>>` - Map of task namespaces to task implementations
/// * `dependency_graph`: DependencyGraph - Internal representation of task dependencies
/// * `metadata`: WorkflowMetadata - Versioning and metadata information
///
/// # Implementation Details
///
/// The Workflow structure gives:
/// - Task dependency management
/// - Cycle detection and validation
/// - Content-based versions
/// - Parallel execution plans
/// - Subgraph operations
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::*;
///
/// # struct TestTask { id: String, deps: Vec<String> }
/// # impl TestTask { fn new(id: &str, deps: Vec<&str>) -> Self { Self { id: id.to_string(), deps: deps.into_iter().map(|s| s.to_string()).collect() } } }
/// # use async_trait::async_trait;
/// # #[async_trait]
/// # impl Task for TestTask {
/// #     async fn execute(&self, context: Context<serde_json::Value>) -> Result<Context<serde_json::Value>, TaskError> { Ok(context) }
/// #     fn id(&self) -> &str { &self.id }
/// #     fn dependencies(&self) -> &[String] { &self.deps }
/// # }
/// let workflow = Workflow::builder("test-workflow")
///     .description("Test workflow")
///     .add_task(TestTask::new("task1", vec![]))?
///     .add_task(TestTask::new("task2", vec!["task1"]))?
///     .build()?;
///
/// assert_eq!(workflow.name(), "test-workflow");
/// assert!(!workflow.metadata().version.is_empty());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct Workflow {
    name: String,
    pub(crate) tenant: String,
    package: String,
    tasks: HashMap<TaskNamespace, Arc<dyn Task>>,
    dependency_graph: DependencyGraph,
    metadata: WorkflowMetadata,
    /// The reactors that the workflow subscribes to (CLOACINA-T-1224).
    /// The import of a Python package registers the workflow. The reconciler
    /// and the describe command of the compiler read the reactors from it.
    /// The reconciler writes their rows when it loads the package.
    /// They are not part of the version.
    reactor_subscriptions: Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
}

impl std::fmt::Debug for Workflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workflow")
            .field("name", &self.name)
            .field("tenant", &self.tenant)
            .field("package", &self.package)
            .field("task_count", &self.tasks.len())
            .field("dependency_graph", &self.dependency_graph)
            .field("metadata", &self.metadata)
            .finish()
    }
}

impl Workflow {
    /// Create a new Workflow with the given name
    ///
    /// Most users use the `workflow!` macro or `Workflow::builder` instead.
    ///
    /// # Arguments
    ///
    /// * `name` - Unique name for the workflow
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use cloacina::Workflow;
    ///
    /// let workflow = Workflow::new("my_workflow");
    /// assert_eq!(workflow.name(), "my_workflow");
    /// ```
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            tenant: "public".to_string(),
            package: "embedded".to_string(),
            tasks: HashMap::new(),
            dependency_graph: DependencyGraph::new(),
            metadata: WorkflowMetadata::default(),
            reactor_subscriptions: Vec::new(),
        }
    }

    /// The reactors the workflow subscribes to (CLOACINA-T-1224).
    pub fn reactor_subscriptions(&self) -> &[cloacina_workflow_plugin::ReactorSubscriptionDecl] {
        &self.reactor_subscriptions
    }

    /// Set the reactors that the workflow subscribes to (CLOACINA-T-1224).
    /// They take effect when the reconciler loads the workflow from a
    /// package: it writes a subscription row for each.
    pub fn set_reactor_subscriptions(
        &mut self,
        subscriptions: Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
    ) {
        self.reactor_subscriptions = subscriptions;
    }

    /// Create a `WorkflowBuilder` for programmatic construction
    ///
    /// # Arguments
    ///
    /// * `name` - Unique name for the workflow
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use cloacina::*;
    ///
    /// let builder = Workflow::builder("my_workflow")
    ///     .description("Example workflow");
    /// ```
    pub fn builder(name: &str) -> WorkflowBuilder {
        WorkflowBuilder::new(name)
    }

    /// Get the Workflow name
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Get the Workflow tenant
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// Set the Workflow tenant
    pub fn set_tenant(&mut self, tenant: &str) {
        self.tenant = tenant.to_string();
    }

    /// Get the Workflow package
    pub fn package(&self) -> &str {
        &self.package
    }

    /// Set the Workflow package
    pub fn set_package(&mut self, package: &str) {
        self.package = package.to_string();
    }

    /// Get the Workflow metadata
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// let metadata = workflow.metadata();
    /// println!("Version: {}", metadata.version);
    /// println!("Created: {}", metadata.created_at);
    /// ```
    pub fn metadata(&self) -> &WorkflowMetadata {
        &self.metadata
    }

    /// Set the Workflow version manually
    ///
    /// Note: the `workflow!` macro and `WorkflowBuilder` calculate
    /// content-based versions automatically.
    pub fn set_version(&mut self, version: &str) {
        self.metadata.version = version.to_string();
    }

    /// Set the Workflow description
    pub fn set_description(&mut self, description: &str) {
        self.metadata.description = Some(description.to_string());
    }

    /// Set the priority of the workflow: 0 (the highest) to 10 (CLOACINA-T-1045).
    /// A value above 10 becomes 10. Each task of an execution takes it,
    /// unless the task declares its own.
    pub fn set_priority(&mut self, priority: u8) {
        self.metadata.priority = Some(priority.min(cloacina_api_types::LOWEST_PRIORITY));
    }

    /// The declared priority of the workflow. `None` when it declares none:
    /// the default priority, 5, applies.
    pub fn priority(&self) -> Option<u8> {
        self.metadata.priority
    }

    /// Add a metadata tag
    ///
    /// # Arguments
    ///
    /// * `key` - Tag key
    /// * `value` - Tag value
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let mut workflow = Workflow::new("test");
    /// workflow.add_tag("environment", "production");
    /// workflow.add_tag("team", "data-engineering");
    /// ```
    pub fn add_tag(&mut self, key: &str, value: &str) {
        self.metadata
            .tags
            .insert(key.to_string(), value.to_string());
    }

    /// Remove a tag from the workflow metadata
    ///
    /// # Arguments
    /// * `key` - Tag key to remove
    ///
    /// # Returns
    /// * `Some(String)` - The removed tag value if it existed
    /// * `None` - If no tag with that key existed
    ///
    /// # Examples
    /// ```
    /// use cloacina::Workflow;
    ///
    /// let mut workflow = Workflow::new("test-workflow");
    /// workflow.add_tag("environment", "staging");
    ///
    /// let removed = workflow.remove_tag("environment");
    /// assert_eq!(removed, Some("staging".to_string()));
    /// ```
    pub fn remove_tag(&mut self, key: &str) -> Option<String> {
        self.metadata.tags.remove(key)
    }

    /// Add a task to the Workflow
    ///
    /// # Arguments
    ///
    /// * `task` - Task to add
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the task is now in the workflow
    /// * `Err(WorkflowError)` - If the task ID is duplicate
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # use async_trait::async_trait;
    /// # struct MyTask;
    /// # #[async_trait]
    /// # impl Task for MyTask {
    /// #     async fn execute(&self, context: Context<serde_json::Value>) -> Result<Context<serde_json::Value>, TaskError> { Ok(context) }
    /// #     fn id(&self) -> &str { "my_task" }
    /// #     fn dependencies(&self) -> &[String] { &[] }
    /// # }
    /// let mut workflow = Workflow::new("test_workflow");
    /// let task = MyTask;
    ///
    /// workflow.add_task(task)?;
    /// assert!(workflow.get_task("my_task").is_some());
    /// # Ok::<(), WorkflowError>(())
    /// ```
    ///
    /// # Errors
    /// Returns `DuplicateTask` when the workflow has a task with the same namespace.
    pub fn add_task(&mut self, task: Arc<dyn Task>) -> Result<(), WorkflowError> {
        let task_namespace = TaskNamespace::new(&self.tenant, &self.package, &self.name, task.id());

        // Check for duplicate task namespace
        if self.tasks.contains_key(&task_namespace) {
            return Err(WorkflowError::DuplicateTask(task_namespace.to_string()));
        }

        // Add task to dependency graph
        self.dependency_graph.add_node(task_namespace.clone());

        // Add dependencies
        for dep in task.dependencies() {
            self.dependency_graph
                .add_edge(task_namespace.clone(), dep.clone());
        }

        // Store the task
        self.tasks.insert(task_namespace, task);

        Ok(())
    }

    /// Remove a task from the workflow
    ///
    /// This removes the task and all its dependency edges from the workflow.
    /// The other tasks stay. Returns the removed task if it existed.
    ///
    /// # Arguments
    /// * `task_id` - ID of the task to remove
    ///
    /// # Returns
    /// * `Some(Arc<dyn Task>)` - The removed task if it existed
    /// * `None` - If no task with that ID existed
    ///
    /// # Examples
    /// ```ignore
    /// use cloacina::*;
    /// use std::sync::Arc;
    ///
    /// let mut workflow = Workflow::new("test-workflow");
    /// let task = Arc::new(MockTask::new("task1", vec![]));
    /// workflow.add_task(task.clone())?;
    ///
    /// let removed = workflow.remove_task("task1");
    /// assert!(removed.is_some());
    /// assert!(workflow.get_task("task1").is_none());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn remove_task(&mut self, namespace: &TaskNamespace) -> Option<Arc<dyn Task>> {
        // Remove from dependency graph first
        self.dependency_graph.remove_node(namespace);

        // Remove and return the task
        self.tasks.remove(namespace)
    }

    /// Remove a dependency between two tasks
    ///
    /// This removes the dependency edge but keeps both tasks in the workflow.
    ///
    /// # Arguments
    /// * `from_task` - Task that currently depends on `to_task`
    /// * `to_task` - Task that `from_task` currently depends on
    ///
    /// # Examples
    /// ```ignore
    /// use cloacina::*;
    /// use std::sync::Arc;
    ///
    /// let mut workflow = Workflow::new("test-workflow");
    /// // Add tasks with dependency: task2 depends on task1
    /// workflow.add_task(Arc::new(MockTask::new("task1", vec![])))?;
    /// workflow.add_task(Arc::new(MockTask::new("task2", vec!["task1"])))?;
    ///
    /// // Remove the dependency (task2 no longer depends on task1)
    /// workflow.remove_dependency("task2", "task1");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn remove_dependency(&mut self, from_task: &TaskNamespace, to_task: &TaskNamespace) {
        self.dependency_graph.remove_edge(from_task, to_task);
    }

    /// Validate the Workflow structure
    ///
    /// Checks for:
    /// - Empty workflows
    /// - Missing dependencies
    /// - Circular dependencies
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If validation passes
    /// * `Err(ValidationError)` - If validation fails
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// match workflow.validate() {
    ///     Ok(()) => println!("Workflow is valid"),
    ///     Err(e) => println!("Validation error: {:?}", e),
    /// }
    /// ```
    ///
    /// # Errors
    /// Returns `EmptyWorkflow` when the workflow has no task.
    /// Returns `MissingDependency` when a dependency is not a task of the workflow.
    /// Returns `UnknownTriggerRuleTask` when a trigger rule names a task that is not in the
    /// workflow.
    /// Returns `CyclicDependency` when the dependencies form a cycle.
    pub fn validate(&self) -> Result<(), ValidationError> {
        // Check for empty Workflow
        if self.tasks.is_empty() {
            return Err(ValidationError::EmptyWorkflow);
        }

        // Check for missing dependencies
        for (task_namespace, task) in &self.tasks {
            for dependency in task.dependencies() {
                if !self.tasks.contains_key(dependency) {
                    return Err(ValidationError::MissingDependency {
                        task: task_namespace.to_string(),
                        dependency: dependency.to_string(),
                    });
                }
            }
        }

        // CLOACINA-T-1246: each task a trigger rule names is a task of the
        // workflow, or the task it gates would wait for ever.
        for (task_namespace, task) in &self.tasks {
            let Ok(rule) = serde_json::from_value::<crate::execution_planner::TriggerRule>(
                task.trigger_rules(),
            ) else {
                continue;
            };
            for condition in rule.conditions() {
                let Some(named) = condition.task_name() else {
                    continue;
                };
                let known =
                    crate::execution_planner::TriggerCondition::resolve_task(task_namespace, named)
                        .is_some_and(|resolved| self.tasks.contains_key(&resolved));
                if !known {
                    return Err(ValidationError::UnknownTriggerRuleTask {
                        task: task_namespace.to_string(),
                        named: named.to_string(),
                    });
                }
            }
        }

        // Check for cycles
        if self.dependency_graph.has_cycles() {
            let cycle = self
                .dependency_graph
                .find_cycle()
                .unwrap_or_default()
                .into_iter()
                .map(|ns| ns.to_string())
                .collect();
            return Err(ValidationError::CyclicDependency { cycle });
        }

        Ok(())
    }

    /// Get topological ordering of tasks
    ///
    /// Returns tasks in dependency-safe execution order.
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<String>)` - Task IDs in execution order
    /// * `Err(ValidationError)` - If the workflow is invalid
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// let execution_order = workflow.topological_sort()?;
    /// println!("Execute tasks in order: {:?}", execution_order);
    /// # Ok::<(), ValidationError>(())
    /// ```
    ///
    /// # Errors
    /// Returns the error of [`validate`](Self::validate) when the workflow is not valid.
    /// Returns `CyclicDependency` when the sort finds a cycle.
    pub fn topological_sort(&self) -> Result<Vec<TaskNamespace>, ValidationError> {
        self.validate()?;
        self.dependency_graph.topological_sort()
    }

    /// Get a task by namespace
    ///
    /// # Arguments
    ///
    /// * `namespace` - Task namespace to look up
    ///
    /// # Returns
    ///
    /// * `Ok(Arc<dyn Task>)` - If the task exists
    /// * `Err(WorkflowError)` - If no task with that namespace exists
    ///
    /// # Errors
    /// Returns `TaskNotFound` when no task has this namespace.
    pub fn get_task(&self, namespace: &TaskNamespace) -> Result<Arc<dyn Task>, WorkflowError> {
        self.tasks
            .get(namespace)
            .cloned()
            .ok_or_else(|| WorkflowError::TaskNotFound(namespace.to_string()))
    }

    /// Get dependencies for a task
    ///
    /// # Arguments
    ///
    /// * `namespace` - Task namespace to get dependencies for
    ///
    /// # Returns
    ///
    /// * `Ok(&[TaskNamespace])` - Array of dependency task namespaces
    /// * `Err(WorkflowError)` - If the task doesn't exist
    ///
    /// # Errors
    /// Returns `TaskNotFound` when no task has this namespace.
    pub fn get_dependencies(
        &self,
        namespace: &TaskNamespace,
    ) -> Result<&[TaskNamespace], WorkflowError> {
        self.tasks
            .get(namespace)
            .map(|task| task.dependencies())
            .ok_or_else(|| WorkflowError::TaskNotFound(namespace.to_string()))
    }

    /// Get dependents of a task
    ///
    /// Returns tasks that depend on the given task.
    ///
    /// # Arguments
    ///
    /// * `namespace` - Task namespace to get dependents for
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<TaskNamespace>)` - Vector of task namespaces that depend on the given task
    /// * `Err(WorkflowError)` - If the task doesn't exist
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// let namespace = TaskNamespace::new("public", "embedded", "test", "extract_data");
    /// let dependents = workflow.get_dependents(&namespace)?;
    /// println!("Tasks depending on extract_data: {:?}", dependents);
    /// # Ok::<(), WorkflowError>(())
    /// ```
    ///
    /// # Errors
    /// Returns `TaskNotFound` when no task has this namespace.
    pub fn get_dependents(
        &self,
        namespace: &TaskNamespace,
    ) -> Result<Vec<TaskNamespace>, WorkflowError> {
        // First check if the task exists
        if !self.tasks.contains_key(namespace) {
            return Err(WorkflowError::TaskNotFound(namespace.to_string()));
        }

        // Return dependents (may be empty if no tasks depend on this one)
        Ok(self.dependency_graph.get_dependents(namespace))
    }

    /// Create a subgraph containing only specified tasks and their dependencies
    ///
    /// # Arguments
    ///
    /// * `task_ids` - Tasks to include in the subgraph
    ///
    /// # Returns
    ///
    /// * `Ok(Workflow)` - New workflow containing only specified tasks
    /// * `Err(SubgraphError)` - If any tasks don't exist or other errors
    ///
    /// # Errors
    /// Returns `TaskNotFound` when a namespace in `task_namespaces` is not a task of the
    /// workflow.
    pub fn subgraph(&self, task_namespaces: &[&TaskNamespace]) -> Result<Workflow, SubgraphError> {
        let mut subgraph_tasks = HashSet::new();

        // Add specified tasks and recursively add their dependencies
        for &task_namespace in task_namespaces {
            if !self.tasks.contains_key(task_namespace) {
                return Err(SubgraphError::TaskNotFound(task_namespace.to_string()));
            }
            self.collect_dependencies(task_namespace, &mut subgraph_tasks);
        }

        // Create new Workflow with subset of tasks
        let mut workflow = Workflow::new(&format!("{}-subgraph", self.name));
        workflow.metadata = self.metadata.clone();

        for task_namespace in &subgraph_tasks {
            if let Some(task) = self.tasks.get(task_namespace) {
                // Clone the Arc<dyn Task> to share between workflows
                workflow.tasks.insert(task_namespace.clone(), task.clone());

                // Copy dependency graph edges for this task
                workflow.dependency_graph.add_node(task_namespace.clone());
                for dep in task.dependencies() {
                    if subgraph_tasks.contains(dep) {
                        workflow
                            .dependency_graph
                            .add_edge(task_namespace.clone(), dep.clone());
                    }
                }
            } else {
                return Err(SubgraphError::TaskNotFound(task_namespace.to_string()));
            }
        }

        Ok(workflow)
    }

    fn collect_dependencies(
        &self,
        task_namespace: &TaskNamespace,
        collected: &mut HashSet<TaskNamespace>,
    ) {
        if collected.contains(task_namespace) {
            return;
        }

        collected.insert(task_namespace.clone());

        if let Some(task) = self.tasks.get(task_namespace) {
            for dep in task.dependencies() {
                self.collect_dependencies(dep, collected);
            }
        }
    }

    /// Get execution levels (tasks that can run in parallel)
    ///
    /// Returns tasks grouped by execution level, where all tasks in a level
    /// can run in parallel with each other.
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<Vec<String>>)` - Tasks grouped by execution level
    /// * `Err(ValidationError)` - If the workflow is invalid
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// let levels = workflow.get_execution_levels()?;
    /// for (level, tasks) in levels.iter().enumerate() {
    ///     println!("Level {}: {} tasks can run in parallel", level, tasks.len());
    ///     for task in tasks {
    ///         println!("  - {}", task);
    ///     }
    /// }
    /// # Ok::<(), ValidationError>(())
    /// ```
    ///
    /// # Errors
    /// Returns the error of [`topological_sort`](Self::topological_sort) when the workflow is
    /// not valid.
    pub fn get_execution_levels(&self) -> Result<Vec<Vec<TaskNamespace>>, ValidationError> {
        let sorted = self.topological_sort()?;
        let mut levels = Vec::new();
        let mut remaining: HashSet<TaskNamespace> = sorted.into_iter().collect();
        let mut completed = HashSet::new();

        while !remaining.is_empty() {
            let mut current_level = Vec::new();

            // Find tasks with all dependencies completed
            for task_namespace in &remaining {
                if let Some(task) = self.tasks.get(task_namespace) {
                    let all_deps_done = task
                        .dependencies()
                        .iter()
                        .all(|dep| completed.contains(dep));

                    if all_deps_done {
                        current_level.push(task_namespace.clone());
                    }
                }
            }

            // Remove current level tasks from remaining
            for task_namespace in &current_level {
                remaining.remove(task_namespace);
                completed.insert(task_namespace.clone());
            }

            levels.push(current_level);
        }

        Ok(levels)
    }

    /// Get root tasks (tasks with no dependencies)
    ///
    /// # Returns
    ///
    /// Vector of task IDs that have no dependencies
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// let roots = workflow.get_roots();
    /// println!("Starting tasks: {:?}", roots);
    /// ```
    pub fn get_roots(&self) -> Vec<TaskNamespace> {
        self.tasks
            .iter()
            .filter_map(|(namespace, task)| {
                if task.dependencies().is_empty() {
                    Some(namespace.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Get leaf tasks (tasks with no dependents)
    ///
    /// # Returns
    ///
    /// Vector of task IDs that no other tasks depend on
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// let leaves = workflow.get_leaves();
    /// println!("Final tasks: {:?}", leaves);
    /// ```
    pub fn get_leaves(&self) -> Vec<TaskNamespace> {
        let all_dependencies: HashSet<TaskNamespace> = self
            .tasks
            .values()
            .flat_map(|task| task.dependencies().iter().cloned())
            .collect();

        self.tasks
            .keys()
            .filter(|&namespace| !all_dependencies.contains(namespace))
            .cloned()
            .collect()
    }

    /// Check if two tasks can run in parallel
    ///
    /// # Arguments
    ///
    /// * `task_a` - First task ID
    /// * `task_b` - Second task ID
    ///
    /// # Returns
    ///
    /// `true` if the tasks have no dependency relationship, `false` otherwise
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// if workflow.can_run_parallel("fetch_users", "fetch_orders") {
    ///     println!("These tasks can run simultaneously");
    /// }
    /// ```
    pub fn can_run_parallel(&self, task_a: &TaskNamespace, task_b: &TaskNamespace) -> bool {
        // Tasks can run in parallel if neither depends on the other
        !self.has_path(task_a, task_b) && !self.has_path(task_b, task_a)
    }

    fn has_path(&self, from: &TaskNamespace, to: &TaskNamespace) -> bool {
        if from == to {
            return true;
        }

        let mut visited = HashSet::new();
        let mut stack = vec![from];

        while let Some(current) = stack.pop() {
            if visited.contains(current) {
                continue;
            }
            visited.insert(current);

            if let Some(task) = self.tasks.get(current) {
                for dep in task.dependencies() {
                    if dep == to {
                        return true;
                    }
                    stack.push(dep);
                }
            }
        }

        false
    }

    /// Calculate content-based version hash from Workflow structure and tasks.
    ///
    /// CLOACINA-T-1260: SHA-256, not `DefaultHasher`, whose algorithm can
    /// change between Rust releases. The input has the encoding of the task
    /// fingerprint (CLOACINA-T-1211): the line `cloacina-workflow-version-v1`,
    /// then each part as `<tag> <byte length>\n<bytes>\n`, in this order:
    ///
    /// 1. `name`, `tenant`, `package`; `description` when set
    /// 2. for each tag, sorted by key: `tag-key`, `tag-value`
    /// 3. `priority` (decimal) when set
    /// 4. for each task, in the order of its namespace text: `task` (the
    ///    namespace). Then each dependency, in the order of its text
    ///    (`dependency`). Then the code fingerprint when set (`fingerprint`),
    ///    and the trigger rules as compact JSON (`rules`)
    ///
    /// # Returns
    ///
    /// The first 8 bytes of the SHA-256 digest, as 16 hexadecimal characters.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let mut workflow = Workflow::new("my-workflow");
    /// let version = workflow.calculate_version();
    /// assert_eq!(version.len(), 16); // 16-character hex string
    /// ```
    pub fn calculate_version(&self) -> String {
        use sha2::{Digest, Sha256};

        fn part(hasher: &mut Sha256, tag: &str, text: &str) {
            hasher.update(format!("{tag} {}\n", text.len()).as_bytes());
            hasher.update(text.as_bytes());
            hasher.update(b"\n");
        }

        let mut hasher = Sha256::new();
        hasher.update(b"cloacina-workflow-version-v1\n");

        // Workflow configuration (no version, no timestamps)
        part(&mut hasher, "name", &self.name);
        part(&mut hasher, "tenant", &self.tenant);
        part(&mut hasher, "package", &self.package);
        if let Some(description) = &self.metadata.description {
            part(&mut hasher, "description", description);
        }
        let mut tags: Vec<_> = self.metadata.tags.iter().collect();
        tags.sort();
        for (key, value) in tags {
            part(&mut hasher, "tag-key", key);
            part(&mut hasher, "tag-value", value);
        }
        // CLOACINA-T-1045: a declared priority is part of the version.
        if let Some(priority) = self.metadata.priority {
            part(&mut hasher, "priority", &priority.to_string());
        }

        // Tasks: topology, code fingerprints and trigger rules
        let mut tasks: Vec<(String, &Arc<dyn Task>)> = self
            .tasks
            .iter()
            .map(|(namespace, task)| (namespace.to_string(), task))
            .collect();
        tasks.sort_by(|a, b| a.0.cmp(&b.0));
        for (namespace, task) in tasks {
            part(&mut hasher, "task", &namespace);
            let mut deps: Vec<String> = task.dependencies().iter().map(|d| d.to_string()).collect();
            deps.sort();
            for dep in deps {
                part(&mut hasher, "dependency", &dep);
            }
            if let Some(fingerprint) = task.code_fingerprint() {
                part(&mut hasher, "fingerprint", &fingerprint);
            }
            part(&mut hasher, "rules", &task.trigger_rules().to_string());
        }

        let digest = hasher.finalize();
        digest[..8].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Get all task namespaces in the workflow
    ///
    /// # Returns
    ///
    /// Vector of all task namespaces currently in the workflow
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let workflow = Workflow::new("test");
    /// let task_namespaces = workflow.get_task_ids();
    /// println!("Tasks in workflow: {:?}", task_namespaces);
    /// ```
    pub fn get_task_ids(&self) -> Vec<TaskNamespace> {
        self.tasks.keys().cloned().collect()
    }

    /// Finalize Workflow and calculate version.
    ///
    /// This method calculates the content-based version hash and sets it
    /// in the Workflow metadata. Call it after you add all tasks, and before
    /// you use the Workflow for execution.
    ///
    /// # Returns
    ///
    /// The Workflow with the calculated version set.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use cloacina::*;
    /// # let mut workflow = Workflow::new("my-workflow");
    /// // Version is empty before finalization
    /// assert!(workflow.metadata().version.is_empty());
    ///
    /// let finalized_workflow = workflow.finalize();
    /// // Version is calculated after finalization
    /// assert!(!finalized_workflow.metadata().version.is_empty());
    /// ```
    pub fn finalize(mut self) -> Self {
        // Calculate content-based version
        let version = self.calculate_version();
        self.metadata.version = version;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Context;
    use crate::error::TaskError;
    use crate::init_test_logging;
    use async_trait::async_trait;

    // Test task implementation
    struct TestTask {
        id: String,
        dependencies: Vec<TaskNamespace>,
        fingerprint: Option<String>,
        rules: Option<serde_json::Value>,
    }

    impl TestTask {
        fn new(id: &str, dependencies: Vec<TaskNamespace>) -> Self {
            Self {
                id: id.to_string(),
                dependencies,
                fingerprint: None,
                rules: None,
            }
        }

        fn with_rules(mut self, rules: serde_json::Value) -> Self {
            self.rules = Some(rules);
            self
        }

        fn with_fingerprint(mut self, fingerprint: &str) -> Self {
            self.fingerprint = Some(fingerprint.to_string());
            self
        }
    }

    #[async_trait]
    impl Task for TestTask {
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
            &self.dependencies
        }

        fn code_fingerprint(&self) -> Option<String> {
            self.fingerprint.clone()
        }

        fn trigger_rules(&self) -> serde_json::Value {
            self.rules
                .clone()
                .unwrap_or_else(|| serde_json::json!({"type": "Always"}))
        }
    }

    #[test]
    fn test_workflow_creation() {
        init_test_logging();

        let workflow = Workflow::new("test-workflow");
        assert_eq!(workflow.name(), "test-workflow");
        // Version starts empty until finalized
        assert_eq!(workflow.metadata().version, "");
    }

    #[test]
    fn test_workflow_add_task() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let task = TestTask::new("task1", vec![]);
        let task_namespace = TaskNamespace::new("public", "embedded", "test-workflow", "task1");

        assert!(workflow.add_task(Arc::new(task)).is_ok());
        assert!(workflow.get_task(&task_namespace).is_ok());
    }

    #[test]
    fn test_workflow_validation() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = TestTask::new("task1", vec![]);
        let task2 = TestTask::new("task2", vec![ns1]);

        workflow.add_task(Arc::new(task1)).unwrap();
        workflow.add_task(Arc::new(task2)).unwrap();

        assert!(workflow.validate().is_ok());
    }

    #[test]
    fn test_workflow_cycle_detection() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let task1 = TestTask::new("task1", vec![ns2]);
        let task2 = TestTask::new("task2", vec![ns1]);

        workflow.add_task(Arc::new(task1)).unwrap();
        workflow.add_task(Arc::new(task2)).unwrap();

        assert!(matches!(
            workflow.validate(),
            Err(ValidationError::CyclicDependency { .. })
        ));
    }

    #[test]
    fn test_workflow_topological_sort() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let _ns3 = TaskNamespace::new("public", "embedded", "test-workflow", "task3");

        let task1 = TestTask::new("task1", vec![]);
        let task2 = TestTask::new("task2", vec![ns1.clone()]);
        let task3 = TestTask::new("task3", vec![ns1.clone(), ns2.clone()]);

        workflow.add_task(Arc::new(task1)).unwrap();
        workflow.add_task(Arc::new(task2)).unwrap();
        workflow.add_task(Arc::new(task3)).unwrap();

        let sorted = workflow.topological_sort().unwrap();

        let pos1 = sorted.iter().position(|x| x.task_id == "task1").unwrap();
        let pos2 = sorted.iter().position(|x| x.task_id == "task2").unwrap();
        let pos3 = sorted.iter().position(|x| x.task_id == "task3").unwrap();

        assert!(pos1 < pos2);
        assert!(pos1 < pos3);
        assert!(pos2 < pos3);
    }

    #[test]
    fn test_workflow_builder_auto_versioning() {
        init_test_logging();

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = TestTask::new("task1", vec![]);
        let task2 = TestTask::new("task2", vec![ns1]);

        let workflow = Workflow::builder("test-workflow")
            .description("Test Workflow with auto-versioning")
            .tag("env", "test")
            .add_task(Arc::new(task1))
            .unwrap()
            .add_task(Arc::new(task2))
            .unwrap()
            .validate()
            .unwrap()
            .build()
            .unwrap();

        assert_eq!(workflow.name(), "test-workflow");
        // Version should be auto-calculated
        assert!(!workflow.metadata().version.is_empty());
        assert_ne!(workflow.metadata().version, "1.0"); // Not the old default
        assert_eq!(
            workflow.metadata().description,
            Some("Test Workflow with auto-versioning".to_string())
        );
        assert_eq!(
            workflow.metadata().tags.get("env"),
            Some(&"test".to_string())
        );
    }

    #[test]
    fn test_execution_levels() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let ns3 = TaskNamespace::new("public", "embedded", "test-workflow", "task3");
        let task1 = TestTask::new("task1", vec![]);
        let task2 = TestTask::new("task2", vec![]);
        let task3 = TestTask::new("task3", vec![ns1.clone(), ns2.clone()]);
        let task4 = TestTask::new("task4", vec![ns3]);

        workflow.add_task(Arc::new(task1)).unwrap();
        workflow.add_task(Arc::new(task2)).unwrap();
        workflow.add_task(Arc::new(task3)).unwrap();
        workflow.add_task(Arc::new(task4)).unwrap();

        let levels = workflow.get_execution_levels().unwrap();

        // Level 0: task1, task2 (no dependencies)
        assert_eq!(levels[0].len(), 2);
        assert!(levels[0].contains(&ns1));
        assert!(levels[0].contains(&ns2));

        // Level 1: task3 (depends on task1, task2)
        assert_eq!(levels[1].len(), 1);
        let expected_ns3 = TaskNamespace::new("public", "embedded", "test-workflow", "task3");
        assert!(levels[1].contains(&expected_ns3));

        // Level 2: task4 (depends on task3)
        assert_eq!(levels[2].len(), 1);
        let expected_ns4 = TaskNamespace::new("public", "embedded", "test-workflow", "task4");
        assert!(levels[2].contains(&expected_ns4));
    }

    // CLOACINA-T-1260: the version is the first 8 bytes of SHA-256 of a
    // defined input, so a new toolchain gives the same value. The pinned
    // value is `shasum -a 256` of this input:
    //   "cloacina-workflow-version-v1\nname 6\npinned\ntenant 6\npublic\n\
    //    package 8\nembedded\ndescription 6\nPinned\n\
    //    task 27\npublic::embedded::pinned::a\nfingerprint 2\nfa\n\
    //    rules 17\n{\"type\":\"Always\"}\n\
    //    task 27\npublic::embedded::pinned::b\n\
    //    dependency 27\npublic::embedded::pinned::a\nfingerprint 2\nfb\n\
    //    rules 17\n{\"type\":\"Always\"}\n"
    #[test]
    fn the_version_of_a_fixed_workflow_is_pinned() {
        let a = TaskNamespace::new("public", "embedded", "pinned", "a");
        let workflow = Workflow::builder("pinned")
            .description("Pinned")
            .add_task(Arc::new(TestTask::new("a", vec![]).with_fingerprint("fa")))
            .unwrap()
            .add_task(Arc::new(TestTask::new("b", vec![a]).with_fingerprint("fb")))
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(workflow.metadata().version, "7d9da0b6c6cd89a1");
    }

    #[test]
    fn the_version_changes_with_the_trigger_rules() {
        let build = |task: TestTask| {
            Workflow::builder("ruled")
                .add_task(Arc::new(task))
                .unwrap()
                .build()
                .unwrap()
                .metadata()
                .version
                .clone()
        };
        assert_ne!(
            build(TestTask::new("a", vec![])),
            build(TestTask::new("a", vec![]).with_rules(serde_json::json!({"type": "None"})))
        );
    }

    #[test]
    fn test_workflow_version_consistency() {
        init_test_logging();

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = TestTask::new("task1", vec![]);
        let task2 = TestTask::new("task2", vec![ns1]);

        // Build same Workflow twice
        let workflow1 = Workflow::builder("test-workflow")
            .description("Test Workflow")
            .add_task(Arc::new(task1))
            .unwrap()
            .add_task(Arc::new(task2))
            .unwrap()
            .build()
            .unwrap();

        let ns1_copy = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1_copy = TestTask::new("task1", vec![]);
        let task2_copy = TestTask::new("task2", vec![ns1_copy]);

        let workflow2 = Workflow::builder("test-workflow")
            .description("Test Workflow")
            .add_task(Arc::new(task1_copy))
            .unwrap()
            .add_task(Arc::new(task2_copy))
            .unwrap()
            .build()
            .unwrap();

        // Same content should produce same version
        assert_eq!(workflow1.metadata().version, workflow2.metadata().version);
    }

    #[test]
    fn test_workflow_version_changes() {
        init_test_logging();

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = TestTask::new("task1", vec![]);
        let task2 = TestTask::new("task2", vec![ns1]);

        let workflow1 = Workflow::builder("test-workflow")
            .description("Original description")
            .add_task(Arc::new(task1))
            .unwrap()
            .add_task(Arc::new(task2))
            .unwrap()
            .build()
            .unwrap();

        let ns1_copy = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1_copy = TestTask::new("task1", vec![]);
        let task2_copy = TestTask::new("task2", vec![ns1_copy]);

        let workflow2 = Workflow::builder("test-workflow")
            .description("Changed description") // Different description
            .add_task(Arc::new(task1_copy))
            .unwrap()
            .add_task(Arc::new(task2_copy))
            .unwrap()
            .build()
            .unwrap();

        // Different content should produce different versions
        assert_ne!(workflow1.metadata().version, workflow2.metadata().version);
    }

    #[test]
    fn test_workflow_finalize() {
        init_test_logging();

        let mut workflow = Workflow::new("my-workflow");
        let task1 = TestTask::new("task1", vec![]);
        workflow.add_task(Arc::new(task1)).unwrap();

        // Version is empty before finalization
        assert!(workflow.metadata().version.is_empty());

        let finalized_workflow = workflow.finalize();
        // Version is calculated after finalization
        assert!(!finalized_workflow.metadata().version.is_empty());
        assert_eq!(finalized_workflow.metadata().version.len(), 16); // 16-character hex string
    }

    #[test]
    fn test_workflow_version_with_code_fingerprints() {
        init_test_logging();

        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = TestTask::new("task1", vec![]).with_fingerprint("fingerprint1");
        let task2 = TestTask::new("task2", vec![ns1]).with_fingerprint("fingerprint2");

        let workflow1 = Workflow::builder("test-workflow")
            .description("Test workflow")
            .add_task(Arc::new(task1))
            .unwrap()
            .add_task(Arc::new(task2))
            .unwrap()
            .build()
            .unwrap();

        // Different fingerprint should produce different version
        let ns1_diff = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1_diff = TestTask::new("task1", vec![]).with_fingerprint("different_fingerprint");
        let task2_same = TestTask::new("task2", vec![ns1_diff]).with_fingerprint("fingerprint2");

        let workflow2 = Workflow::builder("test-workflow")
            .description("Test workflow")
            .add_task(Arc::new(task1_diff))
            .unwrap()
            .add_task(Arc::new(task2_same))
            .unwrap()
            .build()
            .unwrap();

        // Versions should be different due to different fingerprints
        assert_ne!(workflow1.metadata().version, workflow2.metadata().version);
    }

    #[test]
    fn test_workflow_removal_methods() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");

        // Add tasks
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();

        // Add tags
        workflow.add_tag("env", "test");
        workflow.add_tag("team", "eng");

        // Test task removal
        assert!(workflow.get_task(&ns1).is_ok());
        let removed_task = workflow.remove_task(&ns1);
        assert!(removed_task.is_some());
        assert!(workflow.get_task(&ns1).is_err());

        // Test tag removal
        assert_eq!(
            workflow.metadata().tags.get("env"),
            Some(&"test".to_string())
        );
        let removed_tag = workflow.remove_tag("env");
        assert_eq!(removed_tag, Some("test".to_string()));
        assert!(!workflow.metadata().tags.contains_key("env"));

        // Test dependency removal (task2 should still exist but with no deps)
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        workflow.remove_dependency(&ns2, &ns1);
        // We can't easily test this without exposing dependency graph methods
        // but it should not panic
    }

    #[test]
    fn test_get_task_found() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task = Arc::new(TestTask::new("task1", vec![]));
        workflow.add_task(task).unwrap();

        let result = workflow.get_task(&ns1);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().id(), "task1");
    }

    #[test]
    fn test_get_task_not_found() {
        init_test_logging();

        let workflow = Workflow::new("test-workflow");
        let ns_missing = TaskNamespace::new("public", "embedded", "test-workflow", "nonexistent");

        let result = workflow.get_task(&ns_missing);
        assert!(matches!(result, Err(WorkflowError::TaskNotFound(_))));
    }

    #[test]
    fn test_get_dependencies_with_deps() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();

        let deps = workflow.get_dependencies(&ns2).unwrap();
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0], ns1);
    }

    #[test]
    fn test_get_dependencies_no_deps() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        workflow.add_task(task1).unwrap();

        let deps = workflow.get_dependencies(&ns1).unwrap();
        assert!(deps.is_empty());
    }

    #[test]
    fn test_get_dependencies_task_not_found() {
        init_test_logging();

        let workflow = Workflow::new("test-workflow");
        let ns_missing = TaskNamespace::new("public", "embedded", "test-workflow", "nonexistent");

        let result = workflow.get_dependencies(&ns_missing);
        assert!(result.is_err());
    }

    #[test]
    fn test_remove_task_returns_task() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        workflow.add_task(task1).unwrap();

        let removed = workflow.remove_task(&ns1);
        assert!(removed.is_some());
        assert_eq!(removed.unwrap().id(), "task1");

        // Task should no longer be accessible
        assert!(workflow.get_task(&ns1).is_err());
    }

    #[test]
    fn test_remove_task_nonexistent_returns_none() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns_missing = TaskNamespace::new("public", "embedded", "test-workflow", "nonexistent");

        let removed = workflow.remove_task(&ns_missing);
        assert!(removed.is_none());
    }

    #[test]
    fn test_remove_task_cleans_up_edges() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();

        // Remove task1 -- task2 still exists
        workflow.remove_task(&ns1);
        assert!(workflow.get_task(&ns2).is_ok());
        assert!(workflow.get_task(&ns1).is_err());
    }

    #[test]
    fn test_remove_dependency() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();

        workflow.remove_dependency(&ns2, &ns1);

        // Both tasks should still exist
        assert!(workflow.get_task(&ns1).is_ok());
        assert!(workflow.get_task(&ns2).is_ok());
    }

    #[test]
    fn test_get_roots() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![]));
        let task3 = Arc::new(TestTask::new("task3", vec![ns1.clone(), ns2.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();
        workflow.add_task(task3).unwrap();

        let roots = workflow.get_roots();
        assert_eq!(roots.len(), 2);
        assert!(roots.contains(&ns1));
        assert!(roots.contains(&ns2));
    }

    #[test]
    fn test_get_leaves() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let ns3 = TaskNamespace::new("public", "embedded", "test-workflow", "task3");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1.clone()]));
        let task3 = Arc::new(TestTask::new("task3", vec![ns1.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();
        workflow.add_task(task3).unwrap();

        let leaves = workflow.get_leaves();
        assert_eq!(leaves.len(), 2);
        assert!(leaves.contains(&ns2));
        assert!(leaves.contains(&ns3));
    }

    #[test]
    fn test_get_roots_single_task() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "only");
        let task = Arc::new(TestTask::new("only", vec![]));
        workflow.add_task(task).unwrap();

        let roots = workflow.get_roots();
        assert_eq!(roots.len(), 1);
        assert!(roots.contains(&ns1));
    }

    #[test]
    fn test_get_leaves_single_task() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "only");
        let task = Arc::new(TestTask::new("only", vec![]));
        workflow.add_task(task).unwrap();

        let leaves = workflow.get_leaves();
        assert_eq!(leaves.len(), 1);
        assert!(leaves.contains(&ns1));
    }

    #[test]
    fn test_validate_success() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();

        assert!(workflow.validate().is_ok());
    }

    #[test]
    fn test_validate_empty_workflow() {
        init_test_logging();

        let workflow = Workflow::new("test-workflow");
        let result = workflow.validate();
        assert!(matches!(result, Err(ValidationError::EmptyWorkflow)));
    }

    #[test]
    fn test_validate_missing_dependency() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns_missing = TaskNamespace::new("public", "embedded", "test-workflow", "missing");
        let task1 = Arc::new(TestTask::new("task1", vec![ns_missing]));
        workflow.add_task(task1).unwrap();

        let result = workflow.validate();
        assert!(matches!(
            result,
            Err(ValidationError::MissingDependency { .. })
        ));
    }

    #[test]
    fn test_get_dependents() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let ns3 = TaskNamespace::new("public", "embedded", "test-workflow", "task3");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1.clone()]));
        let task3 = Arc::new(TestTask::new("task3", vec![ns1.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();
        workflow.add_task(task3).unwrap();

        let dependents = workflow.get_dependents(&ns1).unwrap();
        assert_eq!(dependents.len(), 2);
        assert!(dependents.contains(&ns2));
        assert!(dependents.contains(&ns3));
    }

    #[test]
    fn test_get_dependents_task_not_found() {
        init_test_logging();

        let workflow = Workflow::new("test-workflow");
        let ns_missing = TaskNamespace::new("public", "embedded", "test-workflow", "nonexistent");

        let result = workflow.get_dependents(&ns_missing);
        assert!(result.is_err());
    }

    #[test]
    fn test_can_run_parallel() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let ns3 = TaskNamespace::new("public", "embedded", "test-workflow", "task3");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![]));
        let task3 = Arc::new(TestTask::new("task3", vec![ns1.clone()]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();
        workflow.add_task(task3).unwrap();

        // task1 and task2 are independent
        assert!(workflow.can_run_parallel(&ns1, &ns2));
        // task3 depends on task1 -- cannot run in parallel
        assert!(!workflow.can_run_parallel(&ns1, &ns3));
        // task2 and task3 are independent
        assert!(workflow.can_run_parallel(&ns2, &ns3));
    }

    #[test]
    fn test_duplicate_task_rejected() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let task1a = Arc::new(TestTask::new("task1", vec![]));
        let task1b = Arc::new(TestTask::new("task1", vec![]));
        workflow.add_task(task1a).unwrap();

        let result = workflow.add_task(task1b);
        assert!(matches!(result, Err(WorkflowError::DuplicateTask(_))));
    }

    #[test]
    fn test_subgraph() {
        init_test_logging();

        let mut workflow = Workflow::new("test-workflow");
        let ns1 = TaskNamespace::new("public", "embedded", "test-workflow", "task1");
        let ns2 = TaskNamespace::new("public", "embedded", "test-workflow", "task2");
        let ns3 = TaskNamespace::new("public", "embedded", "test-workflow", "task3");
        let task1 = Arc::new(TestTask::new("task1", vec![]));
        let task2 = Arc::new(TestTask::new("task2", vec![ns1.clone()]));
        let task3 = Arc::new(TestTask::new("task3", vec![]));
        workflow.add_task(task1).unwrap();
        workflow.add_task(task2).unwrap();
        workflow.add_task(task3).unwrap();

        // Subgraph of task2 should include task2 and its dependency task1, but not task3
        let sub = workflow.subgraph(&[&ns2]).unwrap();
        let ids = sub.get_task_ids();
        assert_eq!(ids.len(), 2);
        // task3 should not be in the subgraph
        assert!(!ids.contains(&ns3));
    }

    #[test]
    fn test_subgraph_task_not_found() {
        init_test_logging();

        let workflow = Workflow::new("test-workflow");
        let ns_missing = TaskNamespace::new("public", "embedded", "test-workflow", "nonexistent");

        let result = workflow.subgraph(&[&ns_missing]);
        assert!(matches!(result, Err(SubgraphError::TaskNotFound(_))));
    }

    /// CLOACINA-T-1246: a task with the trigger rule `rule`.
    struct RuleTask {
        id: String,
        rule: serde_json::Value,
    }

    #[async_trait]
    impl Task for RuleTask {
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
            &[]
        }
        fn trigger_rules(&self) -> serde_json::Value {
            self.rule.clone()
        }
    }

    /// A packaged workflow of tenant `team_a`: `plan`, and `act` with a rule
    /// of `condition` naming `named`.
    fn rule_workflow(condition: &str, named: &str) -> Workflow {
        let mut workflow = Workflow::new("driver_wf");
        workflow.set_tenant("team_a");
        workflow.set_package("driver-pkg");
        workflow
            .add_task(Arc::new(RuleTask {
                id: "plan".into(),
                rule: serde_json::json!({"type": "Always"}),
            }))
            .unwrap();
        workflow
            .add_task(Arc::new(RuleTask {
                id: "act".into(),
                rule: serde_json::json!({
                    "type": "Any",
                    "conditions": [
                        {"type": "ContextValue", "key": "go", "operator": "Exists", "value": true},
                        {"type": condition, "task_name": named},
                    ],
                }),
            }))
            .unwrap();
        workflow
    }

    #[test]
    fn a_rule_that_names_a_task_of_the_workflow_is_valid() {
        for condition in ["TaskSuccess", "TaskFailed", "TaskSkipped"] {
            for named in [
                "plan",
                "team_a::driver-pkg::driver_wf::plan",
                "public::driver-pkg::driver_wf::plan",
            ] {
                let result = rule_workflow(condition, named).validate();
                assert!(result.is_ok(), "{condition}({named}): {result:?}");
            }
        }
    }

    #[test]
    fn a_rule_that_names_a_task_the_workflow_does_not_have_is_refused() {
        for condition in ["TaskSuccess", "TaskFailed", "TaskSkipped"] {
            for named in [
                "plna",
                "team_a::driver-pkg::other_wf::plan",
                "driver_wf::plan",
            ] {
                let result = rule_workflow(condition, named).validate();
                match result {
                    Err(ValidationError::UnknownTriggerRuleTask { task, named: got }) => {
                        assert_eq!(task, "team_a::driver-pkg::driver_wf::act");
                        assert_eq!(got, named);
                    }
                    other => panic!("{condition}({named}): {other:?}"),
                }
            }
        }
    }
}
