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

//! Context management for task execution.
//!
//! This module loads the contexts of the dependencies of a task and merges them
//! into the context of the task.

use tracing::debug;

use std::sync::Arc;

use crate::Context;
use crate::Runtime;
use crate::dal::DAL;
use crate::error::ValidationError;
use crate::executor::TaskContextBuilder;
use crate::models::task_execution::TaskExecution;

use super::trigger_rules::ValueOperator;

/// Context management operations for the scheduler.
pub(super) struct ContextManager<'a> {
    dal: &'a DAL,
    runtime: Arc<Runtime>,
}

impl<'a> ContextManager<'a> {
    /// Creates a new `ContextManager`.
    pub(super) fn new(dal: &'a DAL, runtime: Arc<Runtime>) -> Self {
        Self { dal, runtime }
    }

    /// Loads the context for a specific task based on its dependencies.
    // Cognitive complexity 27 (limit 25), 6 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn load_context_for_task(
        &self,
        task_execution: &TaskExecution,
    ) -> Result<Context<serde_json::Value>, ValidationError> {
        // Get the workflow to find task dependencies
        let workflow_execution = self
            .dal
            .workflow_execution()
            .get_by_id(task_execution.workflow_execution_id)
            .await?;
        let workflow = match self.runtime.get_workflow(&workflow_execution.workflow_name) {
            Some(wf) => wf,
            None => {
                return Err(ValidationError::WorkflowNotFound(
                    workflow_execution.workflow_name.clone(),
                ));
            }
        };

        // Parse the task name string to TaskNamespace
        let task_namespace = crate::task::TaskNamespace::from_string(&task_execution.task_name)
            .map_err(ValidationError::InvalidTaskName)?;

        let dependencies = workflow
            .get_dependencies(&task_namespace)
            .map_err(|e| ValidationError::InvalidTaskName(e.to_string()))?;

        if dependencies.is_empty() {
            // No dependencies: read initial workflow execution context
            if let Some(context_id) = workflow_execution.context_id {
                let context = self.dal.context().read(context_id).await.map_err(|_e| {
                    ValidationError::ContextEvaluationFailed {
                        key: format!("context_id:{}", context_id),
                    }
                })?;
                debug!(
                    "Context loaded: initial workflow execution context ({} keys)",
                    context.data().len()
                );
                Ok(context)
            } else {
                debug!("Context loaded: empty initial context");
                Ok(Context::new())
            }
        } else {
            // CLOACINA-T-1197: the merge the task gets, in the declared order
            // of the dependencies (CLOACINA-T-1196).
            let context = TaskContextBuilder::merge_dependency_contexts(
                self.dal,
                task_execution.workflow_execution_id,
                &task_execution.task_name,
                dependencies,
            )
            .await
            .map_err(|e| ValidationError::ContextEvaluationFailed {
                key: format!("dependency_context:{}", e),
            })?;
            debug!(
                "Context loaded: merged from {} dependencies ({} total keys)",
                dependencies.len(),
                context.data().len()
            );
            Ok(context)
        }
    }

    /// Evaluates a context-based condition using the provided operator.
    pub(super) fn evaluate_context_condition(
        context: &Context<serde_json::Value>,
        key: &str,
        operator: &ValueOperator,
        expected: &serde_json::Value,
    ) -> Result<bool, ValidationError> {
        let actual = context.get(key);

        match operator {
            ValueOperator::Exists => Ok(actual.is_some()),
            ValueOperator::NotExists => Ok(actual.is_none()),
            ValueOperator::Equals => Ok(actual == Some(expected)),
            ValueOperator::NotEquals => Ok(actual != Some(expected)),
            ValueOperator::GreaterThan => match (actual, expected) {
                (Some(a), b) if a.is_number() && b.is_number() => {
                    Ok(a.as_f64().unwrap_or(0.0) > b.as_f64().unwrap_or(0.0))
                }
                _ => Ok(false),
            },
            ValueOperator::LessThan => match (actual, expected) {
                (Some(a), b) if a.is_number() && b.is_number() => {
                    Ok(a.as_f64().unwrap_or(0.0) < b.as_f64().unwrap_or(0.0))
                }
                _ => Ok(false),
            },
            ValueOperator::Contains => match (actual, expected) {
                (Some(a), b) if a.is_string() && b.is_string() => {
                    Ok(a.as_str().unwrap_or("").contains(b.as_str().unwrap_or("")))
                }
                (Some(a), b) if a.is_array() => Ok(a.as_array().unwrap_or(&vec![]).contains(b)),
                _ => Ok(false),
            },
            ValueOperator::NotContains => Ok(!Self::evaluate_context_condition(
                context,
                key,
                &ValueOperator::Contains,
                expected,
            )?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx_with(pairs: Vec<(&str, serde_json::Value)>) -> Context<serde_json::Value> {
        let mut ctx = Context::new();
        for (k, v) in pairs {
            ctx.insert(k.to_string(), v).unwrap();
        }
        ctx
    }

    // ── Exists / NotExists ──────────────────────────────────────────

    #[test]
    fn exists_returns_true_when_key_present() {
        let ctx = ctx_with(vec![("name", json!("alice"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "name",
            &ValueOperator::Exists,
            &json!(true),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn exists_returns_false_when_key_missing() {
        let ctx = Context::new();
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "name",
            &ValueOperator::Exists,
            &json!(true),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn not_exists_returns_true_when_key_missing() {
        let ctx = Context::new();
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "name",
            &ValueOperator::NotExists,
            &json!(true),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn not_exists_returns_false_when_key_present() {
        let ctx = ctx_with(vec![("name", json!("alice"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "name",
            &ValueOperator::NotExists,
            &json!(true),
        )
        .unwrap();
        assert!(!result);
    }

    // ── Equals / NotEquals ──────────────────────────────────────────

    #[test]
    fn equals_string_match() {
        let ctx = ctx_with(vec![("status", json!("ready"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "status",
            &ValueOperator::Equals,
            &json!("ready"),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn equals_string_mismatch() {
        let ctx = ctx_with(vec![("status", json!("pending"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "status",
            &ValueOperator::Equals,
            &json!("ready"),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn equals_number_match() {
        let ctx = ctx_with(vec![("count", json!(42))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "count",
            &ValueOperator::Equals,
            &json!(42),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn equals_boolean_match() {
        let ctx = ctx_with(vec![("flag", json!(true))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "flag",
            &ValueOperator::Equals,
            &json!(true),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn equals_missing_key_returns_false() {
        let ctx = Context::new();
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "missing",
            &ValueOperator::Equals,
            &json!("anything"),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn not_equals_different_values() {
        let ctx = ctx_with(vec![("status", json!("error"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "status",
            &ValueOperator::NotEquals,
            &json!("ok"),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn not_equals_same_values() {
        let ctx = ctx_with(vec![("status", json!("ok"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "status",
            &ValueOperator::NotEquals,
            &json!("ok"),
        )
        .unwrap();
        assert!(!result);
    }

    // ── GreaterThan / LessThan ──────────────────────────────────────

    #[test]
    fn greater_than_true() {
        let ctx = ctx_with(vec![("score", json!(100))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "score",
            &ValueOperator::GreaterThan,
            &json!(50),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn greater_than_false_when_equal() {
        let ctx = ctx_with(vec![("score", json!(50))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "score",
            &ValueOperator::GreaterThan,
            &json!(50),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn greater_than_non_number_returns_false() {
        let ctx = ctx_with(vec![("name", json!("alice"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "name",
            &ValueOperator::GreaterThan,
            &json!(10),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn greater_than_missing_key_returns_false() {
        let ctx = Context::new();
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "missing",
            &ValueOperator::GreaterThan,
            &json!(0),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn less_than_true() {
        let ctx = ctx_with(vec![("score", json!(10))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "score",
            &ValueOperator::LessThan,
            &json!(50),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn less_than_float() {
        let ctx = ctx_with(vec![("ratio", json!(0.5))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "ratio",
            &ValueOperator::LessThan,
            &json!(1.0),
        )
        .unwrap();
        assert!(result);
    }

    // ── Contains / NotContains ──────────────────────────────────────

    #[test]
    fn contains_string_substring() {
        let ctx = ctx_with(vec![("message", json!("hello world"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "message",
            &ValueOperator::Contains,
            &json!("world"),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn contains_string_not_found() {
        let ctx = ctx_with(vec![("message", json!("hello"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "message",
            &ValueOperator::Contains,
            &json!("world"),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn contains_array_element() {
        let ctx = ctx_with(vec![("tags", json!(["a", "b", "c"]))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "tags",
            &ValueOperator::Contains,
            &json!("b"),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn contains_array_element_missing() {
        let ctx = ctx_with(vec![("tags", json!(["a", "b"]))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "tags",
            &ValueOperator::Contains,
            &json!("z"),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn contains_non_string_non_array_returns_false() {
        let ctx = ctx_with(vec![("count", json!(42))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "count",
            &ValueOperator::Contains,
            &json!(4),
        )
        .unwrap();
        assert!(!result);
    }

    #[test]
    fn not_contains_string() {
        let ctx = ctx_with(vec![("message", json!("hello"))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "message",
            &ValueOperator::NotContains,
            &json!("world"),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn not_contains_array() {
        let ctx = ctx_with(vec![("tags", json!(["a", "b"]))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "tags",
            &ValueOperator::NotContains,
            &json!("z"),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn not_contains_when_present() {
        let ctx = ctx_with(vec![("tags", json!(["a", "b"]))]);
        let result = ContextManager::evaluate_context_condition(
            &ctx,
            "tags",
            &ValueOperator::NotContains,
            &json!("a"),
        )
        .unwrap();
        assert!(!result);
    }
}

/// CLOACINA-T-1197: a `context_value` trigger rule reads the context the
/// task it gates gets. On SQLite in memory.
#[cfg(all(test, feature = "sqlite"))]
mod same_merge_tests {
    use super::*;
    use crate::database::Database;
    use crate::database::universal_types::UniversalUuid;
    use crate::executor::{ClaimedTask, TaskContextBuilder};
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::task_execution_metadata::NewTaskExecutionMetadata;
    use crate::models::workflow_execution::NewWorkflowExecution;
    use crate::task::TaskNamespace;
    use crate::{Task, TaskError};
    use async_trait::async_trait;
    use serde_json::json;

    const PACKAGE: &str = "merge_pkg";
    const WORKFLOW: &str = "merge_wf";

    fn ns(task: &str) -> TaskNamespace {
        TaskNamespace::new("public", PACKAGE, WORKFLOW, task)
    }

    struct StubTask {
        id: String,
        deps: Vec<TaskNamespace>,
    }

    #[async_trait]
    impl Task for StubTask {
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

    fn runtime(tasks: &[(&str, &[&str])]) -> Arc<Runtime> {
        let runtime = Arc::new(Runtime::empty());
        let mut workflow = crate::workflow::Workflow::new(WORKFLOW);
        workflow.set_package(PACKAGE);
        for (id, deps) in tasks {
            workflow
                .add_task(Arc::new(StubTask {
                    id: id.to_string(),
                    deps: deps.iter().map(|d| ns(d)).collect(),
                }))
                .unwrap();
        }
        runtime.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
        runtime
    }

    async fn dal() -> DAL {
        let url = format!(
            "file:same_merge_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        DAL::new(db)
    }

    async fn task_row(dal: &DAL, run: UniversalUuid, task: &str, status: &str) -> TaskExecution {
        dal.task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: run,
                task_name: ns(task).to_string(),
                status: status.into(),
                attempt: 1,
                max_attempts: 1,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
    }

    /// A completed dependency with its saved context.
    async fn completed(dal: &DAL, run: UniversalUuid, task: &str, value: serde_json::Value) {
        let row = task_row(dal, run, task, "Completed").await;
        let mut ctx = Context::<serde_json::Value>::new();
        ctx.insert("settings", value).unwrap();
        let context_id = dal.context().create(&ctx).await.unwrap();
        dal.task_execution_metadata()
            .create(NewTaskExecutionMetadata {
                task_execution_id: row.id,
                workflow_execution_id: run,
                task_name: ns(task).to_string(),
                context_id,
                context_size_bytes: None,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_rule_and_the_task_see_the_same_nested_value() {
        let dal = dal().await;
        let runtime = runtime(&[("left", &[]), ("right", &[]), ("join", &["left", "right"])]);
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: WORKFLOW.into(),
                workflow_version: "1.0.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        completed(&dal, run, "left", json!({"mode": "full", "region": "eu"})).await;
        completed(&dal, run, "right", json!({"mode": "fast"})).await;
        let join = task_row(&dal, run, "join", "NotStarted").await;

        let rule_context = ContextManager::new(&dal, runtime)
            .load_context_for_task(&join)
            .await
            .unwrap();
        let claimed = ClaimedTask {
            task_execution_id: join.id,
            workflow_execution_id: run,
            task_name: join.task_name.clone(),
            attempt: 1,
        };
        let task_context = TaskContextBuilder::new(dal.clone())
            .build(&claimed, &[ns("left"), ns("right")])
            .await
            .unwrap();

        let expected = json!({"mode": "fast", "region": "eu"});
        assert_eq!(task_context.get("settings"), Some(&expected));
        assert_eq!(rule_context.get("settings"), Some(&expected));
    }
}
