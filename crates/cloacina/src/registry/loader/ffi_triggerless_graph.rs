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

//! Host-side adapter that sends a trigger-less computation graph through
//! fidius FFI into a packaged cdylib.
//!
//! This is the pattern of `ffi_trigger.rs`, for graphs. A cdylib that
//! compiles on its own does not reach the `inventory::iter` of the host. So
//! the reconciler cannot put the `TriggerlessGraphFn` of the cdylib into the
//! runtime. It builds a host-side `TriggerlessGraphRegistration` instead. Its
//! `graph_fn` sends each call back across the FFI boundary through method
//! index 8 (`invoke_triggerless_graph`).

use cloacina_computation_graph::{GraphError, GraphResult};
use cloacina_workflow::Context;
use cloacina_workflow_plugin::{
    METHOD_INVOKE_TRIGGERLESS_GRAPH, TriggerlessGraphInvokeRequest, TriggerlessGraphInvokeResult,
};
use std::sync::Arc;

/// Build a `TriggerlessGraphFn` that runs the named graph through the cdylib
/// at each call. The closure holds an `Arc<PluginHandle>`, so the library
/// stays open. It also holds the graph name and the count of terminal
/// outputs. Each call does these steps:
///
/// 1. It serializes the workflow context to JSON.
/// 2. It goes through `tokio::task::spawn_blocking`, because fidius is sync.
/// 3. It calls `handle.call_method(8, ...)` with a
///    `TriggerlessGraphInvokeRequest`.
/// 4. It makes a `GraphResult` from the wire result. Each terminal output
///    is a boxed `serde_json::Value`. So the code that `cloacina-macros`
///    generates after the call can `downcast_ref::<serde_json::Value>` them,
///    as on the in-process path.
pub(crate) fn build_ffi_triggerless_graph_fn(
    handle: Arc<fidius_host::PluginHandle>,
    graph_name: String,
    terminal_count: usize,
) -> cloacina_workflow_plugin::TriggerlessGraphFn {
    Arc::new(move |ctx: Context<serde_json::Value>| {
        let handle = handle.clone();
        let graph_name = graph_name.clone();
        let terminal_count = terminal_count;
        Box::pin(async move {
            let context_json = match ctx.to_json() {
                Ok(s) => s,
                Err(e) => {
                    return GraphResult::error(GraphError::Serialization(format!(
                        "context serialize failed: {}",
                        e
                    )));
                }
            };
            let request = TriggerlessGraphInvokeRequest {
                graph_name: graph_name.clone(),
                context_json,
            };
            let call_result: Result<TriggerlessGraphInvokeResult, fidius_host::CallError> =
                tokio::task::spawn_blocking(move || {
                    handle.call_method(METHOD_INVOKE_TRIGGERLESS_GRAPH, &request)
                })
                .await
                .unwrap_or_else(|e| {
                    Err(fidius_host::CallError::Serialization(format!(
                        "spawn_blocking join failed: {}",
                        e
                    )))
                });

            let r = match call_result {
                Ok(r) => r,
                Err(e) => {
                    return GraphResult::error(GraphError::Execution(format!(
                        "FFI invoke_triggerless_graph for '{}' failed: {:?}",
                        graph_name, e
                    )));
                }
            };

            if let Some(err) = r.error {
                return GraphResult::error(GraphError::Execution(err));
            }

            if !r.success {
                return GraphResult::error(GraphError::Execution(format!(
                    "Graph '{}' returned !success without an error message",
                    graph_name
                )));
            }

            decode_terminal_outputs(r.terminal_outputs_json.as_deref(), terminal_count)
        })
    })
}

/// Decode the terminal outputs of a traversal in a cdylib into boxed
/// `serde_json::Value`s. So the downcast in the `cloacina-macros` code sees
/// the same shape as on the in-process path.
///
/// A JSON object has the name of the terminal of each output as its key
/// (CLOACINA-T-1263). The result keeps those names. A terminal that did not
/// run has no entry. A JSON array comes from a package of a build before
/// CLOACINA-T-1263, in terminal order. The function adds `null` values up to
/// `terminal_count`, and the outputs match by position.
fn decode_terminal_outputs(json: Option<&str>, terminal_count: usize) -> GraphResult {
    let parsed: serde_json::Value = match json {
        Some(json) => match serde_json::from_str::<serde_json::Value>(json) {
            Ok(v) => v,
            Err(e) => {
                return GraphResult::error(GraphError::Serialization(format!(
                    "Failed to parse terminal outputs: {}",
                    e
                )));
            }
        },
        None => serde_json::Value::Array(Vec::new()),
    };
    match parsed {
        serde_json::Value::Object(named) => {
            let mut names = Vec::with_capacity(named.len());
            let mut outputs: Vec<Box<dyn std::any::Any + Send>> = Vec::with_capacity(named.len());
            for (name, value) in named {
                names.push(name);
                outputs.push(Box::new(value) as Box<dyn std::any::Any + Send>);
            }
            GraphResult::completed_with_names(outputs, Vec::new(), names)
        }
        serde_json::Value::Array(values) => {
            let mut outputs: Vec<Box<dyn std::any::Any + Send>> =
                Vec::with_capacity(terminal_count.max(values.len()));
            for v in values {
                outputs.push(Box::new(v) as Box<dyn std::any::Any + Send>);
            }
            while outputs.len() < terminal_count {
                outputs.push(Box::new(serde_json::Value::Null) as Box<dyn std::any::Any + Send>);
            }
            GraphResult::completed(outputs)
        }
        other => GraphResult::error(GraphError::Serialization(format!(
            "terminal outputs must be a JSON object or array, got: {}",
            other
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(result: GraphResult) -> Vec<(String, serde_json::Value)> {
        match result {
            GraphResult::Completed {
                outputs,
                terminal_names,
                ..
            } => terminal_names
                .into_iter()
                .zip(outputs.iter())
                .map(|(n, o)| (n, o.downcast_ref::<serde_json::Value>().unwrap().clone()))
                .collect(),
            GraphResult::Error(e) => panic!("an error: {e}"),
        }
    }

    #[test]
    fn an_object_gives_each_output_under_its_terminal_name() {
        let result = decode_terminal_outputs(Some(r#"{"right_out":"right 3"}"#), 2);
        assert_eq!(
            named(result),
            vec![("right_out".to_string(), serde_json::json!("right 3"))]
        );
    }

    #[test]
    fn an_array_is_padded_by_position() {
        match decode_terminal_outputs(Some(r#"[1]"#), 2) {
            GraphResult::Completed {
                outputs,
                terminal_names,
                ..
            } => {
                assert!(terminal_names.is_empty());
                assert_eq!(outputs.len(), 2);
            }
            GraphResult::Error(e) => panic!("an error: {e}"),
        }
    }
}
