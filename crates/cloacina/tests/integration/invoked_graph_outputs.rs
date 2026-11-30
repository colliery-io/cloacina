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

// CLOACINA-T-1263: a trigger-less routing graph runs the terminal of one
// branch only. The task puts that output under the name of the terminal that
// ran, and gives no key to the terminal that did not run.
#[cloacina_macros::computation_graph(graph = {
    decide => {
        Left -> left_out,
        Right -> right_out,
    },
})]
pub mod t1263_routing_graph {
    use cloacina::Context;
    use serde_json::Value;

    pub enum Side {
        Left(i64),
        Right(i64),
    }

    pub async fn decide(ctx: &Context<Value>) -> Side {
        let n = ctx.get("n").and_then(|v| v.as_i64()).unwrap_or(0);
        match ctx.get("side").and_then(|v| v.as_str()) {
            Some("right") => Side::Right(n),
            _ => Side::Left(n),
        }
    }

    pub async fn left_out(n: &i64) -> String {
        format!("left {n}")
    }

    pub async fn right_out(n: &i64) -> String {
        format!("right {n}")
    }
}

#[cloacina_macros::task(
    id = "t1263_invoker",
    invokes = computation_graph("t1263_routing_graph"),
)]
async fn t1263_invoker(
    _context: &mut ::cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), ::cloacina_workflow::TaskError> {
    Ok(())
}

async fn run_t1263_invoker(side: &str) -> ::cloacina_workflow::Context<serde_json::Value> {
    use ::cloacina_workflow::{Context, Task};

    let mut context = Context::new();
    context.insert("side", serde_json::json!(side)).unwrap();
    context.insert("n", serde_json::json!(3)).unwrap();
    t1263_invoker_task()
        .execute(context)
        .await
        .expect("the task runs the graph")
}

#[tokio::test]
async fn a_routing_graph_output_lands_under_the_name_of_the_terminal_that_ran() {
    // Both branches: a match by position puts one of them under the other
    // terminal's name, whatever the order of the terminals.
    let right = run_t1263_invoker("right").await;
    assert_eq!(right.get("right_out"), Some(&serde_json::json!("right 3")));
    assert!(
        right.get("left_out").is_none(),
        "a terminal that did not run has no key"
    );

    let left = run_t1263_invoker("left").await;
    assert_eq!(left.get("left_out"), Some(&serde_json::json!("left 3")));
    assert!(
        left.get("right_out").is_none(),
        "a terminal that did not run has no key"
    );
}
