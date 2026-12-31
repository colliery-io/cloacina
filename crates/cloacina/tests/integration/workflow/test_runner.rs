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

//! CLOACINA-T-1607: `TestRunner` of `cloacina-testing` with the workflows and
//! the tasks that the macros make.

use cloacina::{Context, TaskError, task, workflow};
use cloacina_testing::TestRunner;
use serde_json::{Value, json};
use std::sync::Arc;

/// The tasks are in an order that does not follow their dependencies.
#[workflow(name = "test_runner_diamond", description = "A diamond")]
mod diamond {
    use super::*;

    #[task(dependencies = ["left", "right"])]
    pub async fn last(context: &mut Context<Value>) -> Result<(), TaskError> {
        let left: i64 = context.get_required("left")?;
        let right: i64 = context.get_required("right")?;
        context.insert("last", json!(left + right))?;
        Ok(())
    }

    #[task(dependencies = ["first"])]
    pub async fn right(context: &mut Context<Value>) -> Result<(), TaskError> {
        let first: i64 = context.get_required("first")?;
        context.insert("right", json!(first + 2))?;
        Ok(())
    }

    #[task(dependencies = ["first"])]
    pub async fn left(context: &mut Context<Value>) -> Result<(), TaskError> {
        let first: i64 = context.get_required("first")?;
        context.insert("left", json!(first + 1))?;
        Ok(())
    }

    #[task(retry_attempts = 2)]
    pub async fn first(context: &mut Context<Value>) -> Result<(), TaskError> {
        if context.attempt() == Some(1) {
            return Err(TaskError::ValidationFailed {
                message: "not ready".to_string(),
            });
        }
        context.insert("first", json!(1))?;
        Ok(())
    }
}

#[tokio::test]
async fn a_workflow_runs_in_dependency_order_and_with_its_retries() {
    for runner in [TestRunner::new(), TestRunner::new().with_retries()] {
        let result = runner
            .register_workflow("test_runner_diamond")
            .run(Context::new())
            .await
            .unwrap();
        result.assert_all_completed();
        assert_eq!(result.context.get("last"), Some(&json!(5)));
    }
}

#[tokio::test]
async fn single_tasks_have_the_dependencies_of_their_attribute() {
    let result = TestRunner::new()
        .register(Arc::new(diamond::LeftTask::new()))
        .register(Arc::new(diamond::FirstTask::new()))
        .run(Context::new())
        .await
        .unwrap();
    result.assert_all_completed();
    assert_eq!(result.context.get("left"), Some(&json!(2)));

    let result = TestRunner::new()
        .register(Arc::new(diamond::LeftTask::new()))
        .run(Context::new())
        .await
        .unwrap();
    let error = result["left"].unwrap_error().to_string();
    assert!(error.contains("depends on [\"first\"]"), "{error}");
}
