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

//! CLOACINA-T-1261: a context error that task code turns into a task error
//! with `?` names the task, not "unknown".

use cloacina_workflow::{Context, Task, TaskError, task};

#[task(id = "double_insert")]
async fn double_insert(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
    context.insert("key", serde_json::json!(1))?;
    // The key exists: a `ContextError::KeyExists`, turned into a task error by `?`.
    context.insert("key", serde_json::json!(2))?;
    Ok(())
}

#[tokio::test]
async fn a_context_error_from_question_mark_names_the_task() {
    let err = double_insert_task()
        .execute(Context::new())
        .await
        .expect_err("the second insert fails");
    let TaskError::ExecutionFailed {
        message, task_id, ..
    } = err
    else {
        panic!("unexpected error: {err:?}");
    };
    assert_eq!(task_id, "double_insert");
    assert!(
        message.contains("task_id: \"double_insert\""),
        "the wrapped context error names the task: {message}"
    );
    assert!(
        !message.contains("\"unknown\""),
        "no task \"unknown\": {message}"
    );
}

/// A task body with an error type of its own: the macro wraps the error as before.
#[task(id = "own_error")]
async fn own_error(_context: &mut Context<serde_json::Value>) -> Result<(), String> {
    Err("boom".to_string())
}

#[tokio::test]
async fn a_body_error_of_another_type_is_wrapped_as_before() {
    let err = own_error_task()
        .execute(Context::new())
        .await
        .expect_err("the body fails");
    let TaskError::ExecutionFailed {
        message, task_id, ..
    } = err
    else {
        panic!("unexpected error: {err:?}");
    };
    assert_eq!(task_id, "own_error");
    assert_eq!(message, "\"boom\"");
}
