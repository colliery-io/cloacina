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

//! In-process test runner for Cloacina tasks.

use crate::result::{TaskOutcome, TestResult};
use cloacina_workflow::{Context, TASK_ATTEMPT_KEY, Task, TaskError};
use cloacina_workflow_plugin::{ConstructorEntry, TaskEntry, inventory};
use indexmap::IndexMap;
use petgraph::algo::{is_cyclic_directed, toposort};
use petgraph::{Directed, Graph};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// A task executor for unit tests. It runs in the test process, with no database.
///
/// It runs tasks one at a time in dependency order, with no scheduler,
/// dispatcher or database. Use it to test task logic with a repeatable result.
///
/// # Behavior
///
/// - The runner runs the tasks one at a time, in topological order.
/// - Each task gets the context of the last task that completed. If a task
///   fails, the runner keeps the context from before that task.
/// - If a task fails, the runner marks each transitive dependent `Skipped`
///   and does not run it.
/// - The dependencies of a task come from its workflow. A task that a test
///   registers alone has the dependencies of its `#[task]` attribute.
/// - The runner ignores a dependency that has no registered task. Thus a test
///   can run a subset of a workflow. If such a task fails, its error names the
///   dependency.
/// - The runner runs each task one time. [`with_retries`](Self::with_retries)
///   applies the retry policy of each task.
/// - The runner does not read trigger rules.
/// - If the dependencies make a cycle, `run` returns
///   [`TestRunnerError::CyclicDependency`].
/// - The task ID is the key. A second task with the same ID replaces the
///   first.
/// - With no tasks, `run` returns the initial context and no outcomes.
///
/// # Example
///
/// ```rust,ignore
/// use cloacina_testing::TestRunner;
/// use cloacina_workflow::Context;
///
/// #[tokio::test]
/// async fn test_pipeline() {
///     let result = TestRunner::new()
///         .register_workflow("orders")
///         .run(Context::new())
///         .await
///         .unwrap();
///
///     result.assert_all_completed();
/// }
/// ```
pub struct TestRunner {
    tasks: IndexMap<String, Arc<dyn Task>>,
    retries: bool,
}

impl TestRunner {
    /// Create a new empty test runner.
    pub fn new() -> Self {
        Self {
            tasks: IndexMap::new(),
            retries: false,
        }
    }

    /// Register each task of the `#[workflow]` with the name `name`, with the
    /// dependencies that the workflow declares. Returns `self` for chaining.
    ///
    /// The test must link the crate that declares the workflow. An import of an
    /// item of that crate does this.
    ///
    /// A later [`register`](Self::register) with a task of the same ID replaces
    /// the task of the workflow.
    ///
    /// # Panics
    ///
    /// Panics when no linked crate declares a workflow with this name, or when
    /// more than one does. In a build with the `packaged` feature, it panics
    /// when the workflow has a `constructor!` node. The server loads the provider
    /// of such a node, and the test process cannot.
    pub fn register_workflow(mut self, name: &str) -> Self {
        let nodes: Vec<&str> = inventory::iter::<ConstructorEntry>
            .into_iter()
            .filter(|entry| entry.workflow == name)
            .map(|entry| entry.id)
            .collect();
        assert!(
            nodes.is_empty(),
            "TestRunner cannot run the provider nodes {nodes:?} of the workflow '{name}'. \
             Register the other tasks of the workflow with `register`"
        );

        // The tasks of the workflow, for each package that declares the name.
        let mut packages: BTreeMap<String, Vec<Arc<dyn Task>>> = BTreeMap::new();
        let mut names: BTreeSet<String> = BTreeSet::new();
        for entry in inventory::iter::<TaskEntry> {
            let namespace = (entry.namespace)();
            if namespace.workflow_id == name {
                packages
                    .entry(namespace.package_name)
                    .or_default()
                    .push((entry.constructor)());
            }
            names.insert(namespace.workflow_id);
        }
        assert!(
            packages.len() < 2,
            "more than one crate declares the workflow '{name}': {:?}",
            packages.keys().collect::<Vec<_>>()
        );
        let Some((_, tasks)) = packages.pop_first() else {
            panic!(
                "no linked crate declares a workflow with the name '{name}'. The workflows are \
                 {names:?}. Import an item of the crate that declares the workflow"
            );
        };
        for task in tasks {
            self = self.register(task);
        }
        self
    }

    /// Apply the retry policy of each task. Returns `self` for chaining.
    ///
    /// The runner runs a task again while its policy allows it: the number of
    /// attempts and the retry conditions. It does not wait for the delay of the
    /// policy. Each attempt gets the context from before the task, and reads its
    /// number from [`Context::attempt`]. The outcome of the task is the one of
    /// the last attempt.
    ///
    /// Without this call, the runner runs each task one time and writes no
    /// attempt number.
    pub fn with_retries(mut self) -> Self {
        self.retries = true;
        self
    }

    /// Register a task with the runner. Returns `self` for chaining.
    pub fn register(mut self, task: Arc<dyn Task>) -> Self {
        let id = task.id().to_string();
        self.tasks.insert(id, task);
        self
    }

    /// Execute all registered tasks in topological order.
    ///
    /// The runner runs the tasks one at a time. The context goes from each task
    /// to the next. If a task fails, the runner skips all its transitive dependents.
    ///
    /// Returns a [`TestResult`] containing the final context and per-task outcomes.
    ///
    /// # Errors
    ///
    /// Returns an error if the dependency graph contains cycles.
    pub async fn run(
        &self,
        initial_context: Context<serde_json::Value>,
    ) -> Result<TestResult, TestRunnerError> {
        if self.tasks.is_empty() {
            return Ok(TestResult {
                context: initial_context,
                task_outcomes: IndexMap::new(),
            });
        }

        // Build the dependency graph and get topological order
        let execution_order = self.topological_sort()?;

        // Track which tasks have failed (to skip their dependents)
        let mut failed_tasks: HashSet<String> = HashSet::new();
        let mut task_outcomes: IndexMap<String, TaskOutcome> = IndexMap::new();
        let mut context = initial_context;

        for task_id in &execution_order {
            let task = self.tasks.get(task_id).unwrap();

            let dependencies = dependency_ids(task.as_ref());

            // Check if any dependency has failed
            let should_skip = dependencies.iter().any(|dep| failed_tasks.contains(*dep));

            if should_skip {
                failed_tasks.insert(task_id.clone());
                task_outcomes.insert(task_id.clone(), TaskOutcome::Skipped);
                continue;
            }

            // Execute the task
            match self.execute_task(task.as_ref(), &context).await {
                Ok(new_context) => {
                    context = new_context;
                    task_outcomes.insert(task_id.clone(), TaskOutcome::Completed);
                }
                Err(e) => {
                    failed_tasks.insert(task_id.clone());
                    let absent: Vec<&str> = dependencies
                        .into_iter()
                        .filter(|dep| !self.tasks.contains_key(*dep))
                        .collect();
                    // CLOACINA-T-1261: a context error from `?` names the task.
                    let error = name_absent_dependencies(e.with_task_id(task_id), &absent);
                    task_outcomes.insert(task_id.clone(), TaskOutcome::Failed(error));
                }
            }
        }

        Ok(TestResult {
            context,
            task_outcomes,
        })
    }

    /// Run one task: one time, or as often as its retry policy allows.
    async fn execute_task(
        &self,
        task: &dyn Task,
        context: &Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, TaskError> {
        if !self.retries {
            return task.execute(context.clone_data()).await;
        }
        let policy = task.retry_policy();
        let mut attempt = 1;
        loop {
            let mut input = context.clone_data();
            input.remove(TASK_ATTEMPT_KEY);
            input.insert(TASK_ATTEMPT_KEY, serde_json::json!(attempt))?;
            match task.execute(input).await {
                Ok(mut output) => {
                    // As the runner of the application: the number is for this
                    // task only.
                    output.remove(TASK_ATTEMPT_KEY);
                    return Ok(output);
                }
                Err(e) if policy.should_retry(&e, attempt) => attempt += 1,
                Err(e) => return Err(e),
            }
        }
    }

    /// Build a petgraph from registered tasks and return topological order.
    fn topological_sort(&self) -> Result<Vec<String>, TestRunnerError> {
        let mut graph = Graph::<String, (), Directed>::new();
        let mut node_indices = HashMap::new();

        // Add all registered tasks as nodes
        for task_id in self.tasks.keys() {
            let idx = graph.add_node(task_id.clone());
            node_indices.insert(task_id.clone(), idx);
        }

        // Add edges from dependencies
        for (task_id, task) in &self.tasks {
            for dep_id in dependency_ids(task.as_ref()) {
                if let Some(&dep_idx) = node_indices.get(dep_id) {
                    let task_idx = node_indices[task_id];
                    // Edge from dependency to dependent (dep must run first)
                    graph.add_edge(dep_idx, task_idx, ());
                }
                // If dependency is not registered, silently skip it.
                // This allows testing subsets of a workflow.
            }
        }

        // Check for cycles
        if is_cyclic_directed(&graph) {
            let cycle = self.find_cycle();
            return Err(TestRunnerError::CyclicDependency { cycle });
        }

        // Topological sort
        match toposort(&graph, None) {
            Ok(sorted) => Ok(sorted.into_iter().map(|idx| graph[idx].clone()).collect()),
            Err(_) => {
                let cycle = self.find_cycle();
                Err(TestRunnerError::CyclicDependency { cycle })
            }
        }
    }

    /// Find a cycle in the dependency graph (for error reporting).
    fn find_cycle(&self) -> Vec<String> {
        let mut visited = HashSet::new();
        let mut rec_stack = HashSet::new();
        let mut path = Vec::new();

        for task_id in self.tasks.keys() {
            if !visited.contains(task_id)
                && let Some(cycle) =
                    self.dfs_cycle(task_id, &mut visited, &mut rec_stack, &mut path)
            {
                return cycle;
            }
        }
        vec![]
    }

    fn dfs_cycle(
        &self,
        node: &str,
        visited: &mut HashSet<String>,
        rec_stack: &mut HashSet<String>,
        path: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        visited.insert(node.to_string());
        rec_stack.insert(node.to_string());
        path.push(node.to_string());

        if let Some(task) = self.tasks.get(node) {
            for dep_id in dependency_ids(task.as_ref()) {
                if !visited.contains(dep_id) {
                    if let Some(cycle) = self.dfs_cycle(dep_id, visited, rec_stack, path) {
                        return Some(cycle);
                    }
                } else if rec_stack.contains(dep_id) {
                    let cycle_start = path.iter().position(|x| x == dep_id).unwrap_or(0);
                    let mut cycle = path[cycle_start..].to_vec();
                    cycle.push(dep_id.to_string());
                    return Some(cycle);
                }
            }
        }

        rec_stack.remove(node);
        path.pop();
        None
    }
}

/// The IDs of the dependencies of `task`. Its workflow gives them. A task with
/// no workflow has the ones of its `#[task]` attribute.
fn dependency_ids(task: &dyn Task) -> Vec<&str> {
    let dependencies = task.dependencies();
    if dependencies.is_empty() {
        task.declared_dependencies().to_vec()
    } else {
        dependencies
            .iter()
            .map(|dep| dep.task_id.as_str())
            .collect()
    }
}

/// Add the dependencies that the runner does not have to the message of
/// `error` (CLOACINA-T-1607). The usual cause of such a failure is a context
/// key that one of them writes. An error with no message does not change.
fn name_absent_dependencies(mut error: TaskError, absent: &[&str]) -> TaskError {
    if absent.is_empty() {
        return error;
    }
    if let TaskError::ExecutionFailed { message, .. }
    | TaskError::ExecutionFailedWithHint { message, .. }
    | TaskError::ValidationFailed { message }
    | TaskError::Unknown { message, .. } = &mut error
    {
        message.push_str(&format!(
            " (the task depends on {absent:?}, and the TestRunner does not have it: \
             register the workflow, or put the values of the dependency in the context)"
        ));
    }
    error
}

impl Default for TestRunner {
    fn default() -> Self {
        Self::new()
    }
}

/// Errors that can occur when running the test runner.
#[derive(Debug, thiserror::Error)]
pub enum TestRunnerError {
    /// The dependency graph contains a cycle.
    #[error("dependency cycle detected: {cycle:?}")]
    CyclicDependency {
        /// The ids of the tasks in the cycle.
        cycle: Vec<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use cloacina_workflow::{RetryCondition, RetryPolicy, TaskNamespace};
    use serde_json::json;

    // --- Test task implementations ---

    /// A task that inserts a key into the context.
    struct PassTask {
        id: String,
        deps: Vec<TaskNamespace>,
        key: String,
        value: serde_json::Value,
    }

    impl PassTask {
        fn new(id: &str, key: &str, value: serde_json::Value) -> Self {
            Self {
                id: id.to_string(),
                deps: vec![],
                key: key.to_string(),
                value,
            }
        }

        fn with_dep(mut self, dep_id: &str) -> Self {
            self.deps
                .push(TaskNamespace::new("public", "embedded", "test", dep_id));
            self
        }
    }

    #[async_trait]
    impl Task for PassTask {
        async fn execute(
            &self,
            mut context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            let _ = context.insert(&self.key, self.value.clone());
            Ok(context)
        }
        fn id(&self) -> &str {
            &self.id
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &self.deps
        }
    }

    /// A task that always fails.
    struct FailTask {
        id: String,
        deps: Vec<TaskNamespace>,
        message: String,
    }

    impl FailTask {
        fn new(id: &str, message: &str) -> Self {
            Self {
                id: id.to_string(),
                deps: vec![],
                message: message.to_string(),
            }
        }
    }

    #[async_trait]
    impl Task for FailTask {
        async fn execute(
            &self,
            _context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            Err(TaskError::ExecutionFailed {
                message: self.message.clone(),
                task_id: self.id.clone(),
                timestamp: chrono::Utc::now(),
            })
        }
        fn id(&self) -> &str {
            &self.id
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &self.deps
        }
    }

    /// A task that checks a key exists in context.
    struct ContextCheckTask {
        id: String,
        deps: Vec<TaskNamespace>,
        expected_key: String,
    }

    impl ContextCheckTask {
        fn new(id: &str, expected_key: &str) -> Self {
            Self {
                id: id.to_string(),
                deps: vec![],
                expected_key: expected_key.to_string(),
            }
        }

        fn with_dep(mut self, dep_id: &str) -> Self {
            self.deps
                .push(TaskNamespace::new("public", "embedded", "test", dep_id));
            self
        }
    }

    #[async_trait]
    impl Task for ContextCheckTask {
        async fn execute(
            &self,
            mut context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            if context.get(&self.expected_key).is_none() {
                return Err(TaskError::ExecutionFailed {
                    message: format!("expected key '{}' not found in context", self.expected_key),
                    task_id: self.id.clone(),
                    timestamp: chrono::Utc::now(),
                });
            }
            let _ = context.insert(format!("{}_checked", self.expected_key), json!(true));
            Ok(context)
        }
        fn id(&self) -> &str {
            &self.id
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &self.deps
        }
    }

    /// A task as `#[task]` makes it: it has the declared dependencies and no
    /// workflow. It fails until the attempt `succeeds_at`.
    struct DeclaredTask {
        id: &'static str,
        declared: &'static [&'static str],
        succeeds_at: u32,
        policy: RetryPolicy,
    }

    impl DeclaredTask {
        fn new(id: &'static str, declared: &'static [&'static str]) -> Self {
            Self {
                id,
                declared,
                succeeds_at: 0,
                policy: RetryPolicy::default(),
            }
        }

        fn succeeds_at(mut self, attempt: u32, policy: RetryPolicy) -> Self {
            self.succeeds_at = attempt;
            self.policy = policy;
            self
        }
    }

    #[async_trait]
    impl Task for DeclaredTask {
        async fn execute(
            &self,
            mut context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            let attempt = context.attempt();
            if attempt.unwrap_or(0) < self.succeeds_at {
                return Err(TaskError::ExecutionFailed {
                    message: format!("attempt {attempt:?}"),
                    task_id: self.id.to_string(),
                    timestamp: chrono::Utc::now(),
                });
            }
            context.insert(self.id, json!(attempt))?;
            Ok(context)
        }
        fn id(&self) -> &str {
            self.id
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &[]
        }
        fn declared_dependencies(&self) -> &[&str] {
            self.declared
        }
        fn retry_policy(&self) -> RetryPolicy {
            self.policy.clone()
        }
    }

    macro_rules! declare_task {
        ($package:literal, $workflow:literal, $id:literal, $task:expr) => {
            inventory::submit! {
                TaskEntry {
                    namespace: || TaskNamespace::new("public", $package, $workflow, $id),
                    constructor: || Arc::new($task),
                }
            }
        };
    }

    // The diamond, in an order that does not follow the dependencies.
    declare_task!(
        "shop",
        "diamond",
        "last",
        DeclaredTask::new("last", &["left", "right"])
    );
    declare_task!(
        "shop",
        "diamond",
        "right",
        DeclaredTask::new("right", &["first"])
    );
    declare_task!(
        "shop",
        "diamond",
        "left",
        DeclaredTask::new("left", &["first"])
    );
    declare_task!("shop", "diamond", "first", DeclaredTask::new("first", &[]));
    declare_task!("shop", "twice", "a", DeclaredTask::new("a", &[]));
    declare_task!("store", "twice", "a", DeclaredTask::new("a", &[]));
    inventory::submit! {
        ConstructorEntry {
            workflow: "with_node",
            id: "fetch",
            from: "http@0.1",
            constructor: "get",
            config: Vec::new,
            grants: Vec::new,
            dependencies: Vec::new,
        }
    }

    // --- Tests ---

    /// CLOACINA-T-1607: one call takes the whole workflow, and the tasks run
    /// in dependency order.
    #[tokio::test]
    async fn a_whole_workflow_runs_in_dependency_order() {
        let result = TestRunner::new()
            .register_workflow("diamond")
            .run(Context::new())
            .await
            .unwrap();
        result.assert_all_completed();
        let order: Vec<&str> = result.task_outcomes.keys().map(String::as_str).collect();
        assert_eq!(order.len(), 4);
        assert_eq!((order[0], order[3]), ("first", "last"));
    }

    /// A task of the test takes the place of the one of the workflow. The
    /// runner skips the dependents of a failed task.
    #[tokio::test]
    async fn a_failed_task_of_a_workflow_skips_its_dependents() {
        let result = TestRunner::new()
            .register_workflow("diamond")
            .register(Arc::new(FailTask::new("left", "boom")))
            .run(Context::new())
            .await
            .unwrap();
        result.assert_task_completed("first");
        result.assert_task_completed("right");
        result.assert_task_failed("left");
        result.assert_task_skipped("last");
    }

    #[test]
    #[should_panic(expected = "no linked crate declares a workflow with the name 'dimond'")]
    fn an_unknown_workflow_panics() {
        let _ = TestRunner::new().register_workflow("dimond");
    }

    #[test]
    #[should_panic(expected = "more than one crate declares the workflow 'twice'")]
    fn a_workflow_of_two_crates_panics() {
        let _ = TestRunner::new().register_workflow("twice");
    }

    #[test]
    #[should_panic(expected = "cannot run the provider nodes [\"fetch\"]")]
    fn a_workflow_with_a_provider_node_of_a_package_panics() {
        let _ = TestRunner::new().register_workflow("with_node");
    }

    /// Tasks that a test registers one by one, in the wrong order, run in the
    /// order of their `#[task]` attributes.
    #[tokio::test]
    async fn single_tasks_have_their_declared_dependencies() {
        let result = TestRunner::new()
            .register(Arc::new(DeclaredTask::new("last", &["first"])))
            .register(Arc::new(DeclaredTask::new("first", &[])))
            .run(Context::new())
            .await
            .unwrap();
        let order: Vec<&str> = result.task_outcomes.keys().map(String::as_str).collect();
        assert_eq!(order, ["first", "last"]);
    }

    /// The error of a task whose dependency is not there names it. A task that
    /// does not need the dependency still runs alone.
    #[tokio::test]
    async fn a_single_task_that_fails_names_its_absent_dependency() {
        let fails = DeclaredTask::new("last", &["first"]).succeeds_at(1, RetryPolicy::default());
        let result = TestRunner::new()
            .register(Arc::new(fails))
            .run(Context::new())
            .await
            .unwrap();
        let error = result["last"].unwrap_error().to_string();
        assert!(error.contains("attempt None"), "{error}");
        assert!(error.contains("depends on [\"first\"]"), "{error}");

        let result = TestRunner::new()
            .register(Arc::new(DeclaredTask::new("last", &["first"])))
            .run(Context::new())
            .await
            .unwrap();
        result.assert_all_completed();
    }

    /// `with_retries` applies the attempts and the conditions of the policy.
    /// The attempt number does not go to the next task.
    #[tokio::test]
    async fn with_retries_applies_the_retry_policy() {
        let policy = |max_attempts, condition| {
            RetryPolicy::builder()
                .max_attempts(max_attempts)
                .retry_condition(condition)
                .build()
        };
        let run = |runner: TestRunner, policy: RetryPolicy| async move {
            runner
                .register(Arc::new(
                    DeclaredTask::new("flaky", &[]).succeeds_at(3, policy),
                ))
                .run(Context::new())
                .await
                .unwrap()
        };

        let all = || policy(3, RetryCondition::AllErrors);
        let result = run(TestRunner::new().with_retries(), all()).await;
        result.assert_all_completed();
        assert_eq!(result.context.get("flaky"), Some(&json!(3)));
        assert_eq!(result.context.attempt(), None);

        run(TestRunner::new(), all())
            .await
            .assert_task_failed("flaky");
        for refused in [
            policy(2, RetryCondition::AllErrors),
            policy(3, RetryCondition::Never),
        ] {
            run(TestRunner::new().with_retries(), refused)
                .await
                .assert_task_failed("flaky");
        }
    }

    #[tokio::test]
    async fn test_single_task_completes() {
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("task_a", "result", json!("hello"))))
            .run(Context::new())
            .await
            .unwrap();

        result.assert_all_completed();
        assert_eq!(result.context.get("result"), Some(&json!("hello")));
    }

    #[tokio::test]
    async fn test_multiple_independent_tasks() {
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("a", "key_a", json!(1))))
            .register(Arc::new(PassTask::new("b", "key_b", json!(2))))
            .register(Arc::new(PassTask::new("c", "key_c", json!(3))))
            .run(Context::new())
            .await
            .unwrap();

        result.assert_all_completed();
        assert_eq!(result.task_outcomes.len(), 3);
    }

    #[tokio::test]
    async fn test_linear_dependency_chain() {
        // A -> B -> C
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("a", "step_a", json!("done"))))
            .register(Arc::new(
                PassTask::new("b", "step_b", json!("done")).with_dep("a"),
            ))
            .register(Arc::new(
                PassTask::new("c", "step_c", json!("done")).with_dep("b"),
            ))
            .run(Context::new())
            .await
            .unwrap();

        result.assert_all_completed();
        assert!(result.context.get("step_a").is_some());
        assert!(result.context.get("step_b").is_some());
        assert!(result.context.get("step_c").is_some());
    }

    #[tokio::test]
    async fn test_diamond_dependency() {
        // A -> B, A -> C, B+C -> D
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("a", "val_a", json!(1))))
            .register(Arc::new(
                PassTask::new("b", "val_b", json!(2)).with_dep("a"),
            ))
            .register(Arc::new(
                PassTask::new("c", "val_c", json!(3)).with_dep("a"),
            ))
            .register(Arc::new(
                PassTask::new("d", "val_d", json!(4))
                    .with_dep("b")
                    .with_dep("c"),
            ))
            .run(Context::new())
            .await
            .unwrap();

        result.assert_all_completed();
        assert_eq!(result.task_outcomes.len(), 4);
    }

    #[tokio::test]
    async fn test_task_failure_skips_dependents() {
        // A (fails) -> B -> C
        let result = TestRunner::new()
            .register(Arc::new(FailTask::new("a", "boom")))
            .register(Arc::new(
                PassTask::new("b", "val_b", json!(1)).with_dep("a"),
            ))
            .register(Arc::new(
                PassTask::new("c", "val_c", json!(2)).with_dep("b"),
            ))
            .run(Context::new())
            .await
            .unwrap();

        result.assert_task_failed("a");
        result.assert_task_skipped("b");
        result.assert_task_skipped("c");
    }

    #[tokio::test]
    async fn test_partial_failure_independent_branches_continue() {
        // A (fails) -> B (skipped)
        // C (independent, succeeds)
        let result = TestRunner::new()
            .register(Arc::new(FailTask::new("a", "error")))
            .register(Arc::new(
                PassTask::new("b", "val_b", json!(1)).with_dep("a"),
            ))
            .register(Arc::new(PassTask::new("c", "val_c", json!(2))))
            .run(Context::new())
            .await
            .unwrap();

        result.assert_task_failed("a");
        result.assert_task_skipped("b");
        result.assert_task_completed("c");
    }

    #[tokio::test]
    async fn test_cycle_detection() {
        // A depends on B, B depends on A
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("a", "v", json!(1)).with_dep("b")))
            .register(Arc::new(PassTask::new("b", "v", json!(2)).with_dep("a")))
            .run(Context::new())
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, TestRunnerError::CyclicDependency { .. }),
            "expected CyclicDependency error"
        );
    }

    #[tokio::test]
    async fn test_empty_runner() {
        let result = TestRunner::new().run(Context::new()).await.unwrap();

        assert!(result.task_outcomes.is_empty());
    }

    #[tokio::test]
    async fn test_context_propagation() {
        // A inserts "data", B checks "data" exists
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("producer", "data", json!(42))))
            .register(Arc::new(
                ContextCheckTask::new("consumer", "data").with_dep("producer"),
            ))
            .run(Context::new())
            .await
            .unwrap();

        result.assert_all_completed();
        assert_eq!(result.context.get("data"), Some(&json!(42)));
        assert_eq!(result.context.get("data_checked"), Some(&json!(true)));
    }

    #[tokio::test]
    async fn test_index_access() {
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("my_task", "k", json!(1))))
            .run(Context::new())
            .await
            .unwrap();

        assert!(result["my_task"].is_completed());
    }

    #[tokio::test]
    #[should_panic(expected = "task 'nonexistent' not found")]
    async fn test_index_missing_task_panics() {
        let result = TestRunner::new()
            .register(Arc::new(PassTask::new("a", "k", json!(1))))
            .run(Context::new())
            .await
            .unwrap();

        let _ = &result["nonexistent"];
    }
}
