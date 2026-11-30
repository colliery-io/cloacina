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

//! CLOACINA-T-1222: a terminal output of an invoked graph that is not a JSON
//! value fails the task with an error that names the terminal node.

use cloacina::cloacina_workflow_plugin::{TriggerlessGraphEntry, TriggerlessGraphRegistration};
use cloacina::computation_graph::GraphResult;

// A trigger-less graph whose terminal `count` gives a `u32`, not a JSON
// value. The `#[computation_graph]` macro gives JSON values; another
// registration can give any value.
cloacina::cloacina_workflow_plugin::inventory::submit! {
    TriggerlessGraphEntry {
        name: "t1222_raw_graph",
        constructor: || TriggerlessGraphRegistration {
            name: "t1222_raw_graph".to_string(),
            graph_fn: std::sync::Arc::new(|_context: ::cloacina::cloacina_workflow::Context<serde_json::Value>| {
                Box::pin(async move {
                    GraphResult::completed(vec![
                        Box::new(7u32) as Box<dyn std::any::Any + Send>
                    ])
                })
            }),
            terminal_node_names: vec!["count".to_string()],
        },
    }
}

#[cloacina_macros::task(
    id = "t1222_invoker",
    invokes = computation_graph("t1222_raw_graph"),
)]
async fn t1222_invoker(
    _context: &mut ::cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), ::cloacina_workflow::TaskError> {
    Ok(())
}

#[tokio::test]
async fn a_terminal_output_that_is_not_json_fails_the_task() {
    use ::cloacina_workflow::{Context, Task, TaskError};

    let err = t1222_invoker_task()
        .execute(Context::new())
        .await
        .expect_err("an output the task cannot put in its context fails the task");
    match err {
        TaskError::ExecutionFailed { message, .. } => {
            assert!(message.contains("t1222_raw_graph"), "{message}");
            assert!(message.contains("'count'"), "{message}");
        }
        other => panic!("another error: {other:?}"),
    }
}
