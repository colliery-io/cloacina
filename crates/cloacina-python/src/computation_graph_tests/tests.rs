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

//! The unit tests of `computation_graph_tests`.

use pyo3::ffi::c_str;
use pyo3::prelude::*;
use serial_test::serial;

use std::sync::Arc;

use crate::computation_graph;
use crate::reactor;
use crate::runtime_scope::ScopedRuntime;

/// Installs a new `ScopedRuntime` and puts the reactor decorator in the
/// locals dict. Tests that use `@reactor(...)` need both.
fn install_runtime_and_reactor(py: Python<'_>) -> (Arc<cloacina::Runtime>, ScopedRuntime) {
    let rt = Arc::new(cloacina::Runtime::empty());
    let scope = ScopedRuntime::new(rt.clone()).unwrap();
    let _ = py;
    (rt, scope)
}

/// Runs a Python script that defines a computation graph with
/// `ComputationGraphBuilder` and `@node`. Then gives the registered
/// executor.
fn define_graph_and_get_executor(py: Python<'_>, graph_name: &str, python_code: &std::ffi::CStr) {
    let _ = graph_name;
    let globals = py.import("builtins").unwrap().dict();
    let locals = build_test_locals(py);
    py.run(python_code, Some(&globals), Some(&locals)).unwrap();
}

/// Gives the `node`, `ComputationGraphBuilder` and `reactor` names to the
/// Python test code.
fn build_test_locals(py: Python<'_>) -> Bound<'_, pyo3::types::PyDict> {
    let locals = pyo3::types::PyDict::new(py);
    locals
        .set_item(
            "node",
            pyo3::wrap_pyfunction!(computation_graph::node, py).unwrap(),
        )
        .unwrap();
    locals
        .set_item(
            "ComputationGraphBuilder",
            py.get_type::<computation_graph::PyComputationGraphBuilder>(),
        )
        .unwrap();
    locals
        .set_item(
            "reactor",
            pyo3::wrap_pyfunction!(reactor::reactor, py).unwrap(),
        )
        .unwrap();
    locals
}

#[test]
#[serial]
fn test_linear_graph_via_builder() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(
            py,
            "linear_test",
            c_str!(
                r#"
@reactor(name="linear_test_rx", accumulators=["alpha"], mode="when_any")
class LinearRx: pass

with ComputationGraphBuilder("linear_test",
    reactor=LinearRx,
    graph={
        "entry": {"inputs": ["alpha"], "next": "output"},
        "output": {},
    }
) as builder:

    @node
    def entry(alpha):
        if alpha is None:
            return {"value": 0.0}
        return {"value": alpha["value"] * 2.0}

    @node
    def output(data):
        return {"result": data["value"] + 10.0, "done": True}
"#
            ),
        );

        // Verify executor was registered
        let executor = computation_graph::get_graph_executor("linear_test");
        assert!(executor.is_some(), "executor should be registered");
    });
}

#[test]
#[serial]
fn test_routing_graph_via_builder() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(
            py,
            "routing_test",
            c_str!(
                r#"
@reactor(name="routing_test_rx", accumulators=["alpha", "beta"], mode="when_any")
class RoutingRx: pass

with ComputationGraphBuilder("routing_test",
    reactor=RoutingRx,
    graph={
        "decision": {"inputs": ["alpha", "beta"], "routes": {
            "Signal": "signal_handler",
            "NoAction": "audit_logger",
        }},
        "signal_handler": {},
        "audit_logger": {},
    }
) as builder:

    @node
    def decision(alpha, beta):
        a = alpha["value"] if alpha else 0.0
        b = beta["estimate"] if beta else 0.0
        if a + b > 10.0:
            return ("Signal", {"output": a + b})
        return ("NoAction", {"reason": "below threshold"})

    @node
    def signal_handler(signal):
        return {"published": True, "value": signal["output"]}

    @node
    def audit_logger(reason):
        return {"logged": True}
"#
            ),
        );

        let executor = computation_graph::get_graph_executor("routing_test");
        assert!(executor.is_some(), "routing executor should be registered");
    });
}

#[test]
#[serial]
fn test_missing_node_errors() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        // Define graph topology referencing "output" but don't define the function
        let result = py.run(
            c_str!(
                r#"
@reactor(name="missing_test_rx", accumulators=["alpha"], mode="when_any")
class MissingRx: pass

with ComputationGraphBuilder("missing_test",
    reactor=MissingRx,
    graph={
        "entry": {"inputs": ["alpha"], "next": "output"},
        "output": {},
    }
) as builder:

    @node
    def entry(alpha):
        return {"value": 1.0}
    # Missing: @node def output(data): ...
"#
            ),
            Some(&globals),
            Some(&locals),
        );

        assert!(result.is_err(), "should error on missing 'output' node");
    });
}

#[test]
#[serial]
fn test_orphan_node_errors() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        // Define a node function not referenced in topology
        let result = py.run(
            c_str!(
                r#"
@reactor(name="orphan_test_rx", accumulators=["alpha"], mode="when_any")
class OrphanRx: pass

with ComputationGraphBuilder("orphan_test",
    reactor=OrphanRx,
    graph={
        "entry": {"inputs": ["alpha"]},
    }
) as builder:

    @node
    def entry(alpha):
        return {"value": 1.0}

    @node
    def orphan_func(data):
        return {"should": "error"}
"#
            ),
            Some(&globals),
            Some(&locals),
        );

        assert!(result.is_err(), "should error on orphan node function");
    });
}

#[tokio::test]
#[serial]
async fn test_linear_graph_executes() {
    Python::initialize();

    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        py.run(
            c_str!(
                r#"
@reactor(name="exec_linear_rx", accumulators=["alpha"], mode="when_any")
class ExecLinearRx: pass

with ComputationGraphBuilder("exec_linear",
    reactor=ExecLinearRx,
    graph={
        "entry": {"inputs": ["alpha"], "next": "output"},
        "output": {},
    }
) as builder:

    @node
    def entry(alpha):
        if alpha is None:
            return {"value": 0.0}
        return {"value": alpha["value"] * 2.0}

    @node
    def output(data):
        return {"result": data["value"] + 10.0, "done": True}
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();
    });

    let executor = computation_graph::get_graph_executor("exec_linear").unwrap();

    let mut cache = cloacina::computation_graph::types::InputCache::new();
    cache.update(
        cloacina::computation_graph::types::SourceName::new("alpha"),
        cloacina::computation_graph::types::serialize(&serde_json::json!({"value": 5.0})).unwrap(),
    );

    let result = executor.execute(&cache).await;
    if let cloacina::computation_graph::GraphResult::Error(e) = &result {
        panic!("execution failed: {:?}", e);
    }
    assert!(result.is_completed(), "linear graph should complete");
    // The terminal output is in the result as JSON, for the fire record.
    let cloacina::computation_graph::GraphResult::Completed { outputs_json, .. } = &result else {
        unreachable!("completed");
    };
    assert_eq!(outputs_json.len(), 1, "{outputs_json:?}");
    assert!(outputs_json[0].is_object(), "{outputs_json:?}");
}

#[tokio::test]
#[serial]
async fn test_routing_graph_executes_signal_path() {
    Python::initialize();

    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        py.run(
            c_str!(
                r#"
@reactor(name="exec_routing_rx", accumulators=["alpha", "beta"], mode="when_any")
class ExecRoutingRx: pass

with ComputationGraphBuilder("exec_routing",
    reactor=ExecRoutingRx,
    graph={
        "decision": {"inputs": ["alpha", "beta"], "routes": {
            "Signal": "signal_handler",
            "NoAction": "audit_logger",
        }},
        "signal_handler": {},
        "audit_logger": {},
    }
) as builder:

    @node
    def decision(alpha, beta):
        a = alpha["value"] if alpha else 0.0
        b = beta["estimate"] if beta else 0.0
        if a + b > 10.0:
            return ("Signal", {"output": a + b})
        return ("NoAction", {"reason": "below threshold"})

    @node
    def signal_handler(signal):
        return {"published": True, "value": signal["output"]}

    @node
    def audit_logger(reason):
        return {"logged": True}
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();
    });

    let executor = computation_graph::get_graph_executor("exec_routing").unwrap();

    // Signal path: 8 + 5 = 13 > 10
    let mut cache = cloacina::computation_graph::types::InputCache::new();
    cache.update(
        cloacina::computation_graph::types::SourceName::new("alpha"),
        cloacina::computation_graph::types::serialize(&serde_json::json!({"value": 8.0})).unwrap(),
    );
    cache.update(
        cloacina::computation_graph::types::SourceName::new("beta"),
        cloacina::computation_graph::types::serialize(&serde_json::json!({"estimate": 5.0}))
            .unwrap(),
    );

    let result = executor.execute(&cache).await;
    if let cloacina::computation_graph::GraphResult::Error(e) = &result {
        panic!("routing execution failed: {:?}", e);
    }
    assert!(result.is_completed(), "routing graph should complete");
}

// =========================================================================
// M2 — split form, trigger-less form, bundled-form rejection
// =========================================================================

#[test]
#[serial]
fn test_trigger_less_graph_builds() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(
            py,
            "tless",
            c_str!(
                r#"
with ComputationGraphBuilder("tless",
    graph={
        "entry": {"next": "tail"},
        "tail": {},
    }
) as builder:

    @node
    def entry(ctx):
        return {"v": 1}

    @node
    def tail(prev):
        return {"done": True}
"#
            ),
        );

        let executor = computation_graph::get_graph_executor("tless")
            .expect("trigger-less executor should be registered");
        assert!(!executor.has_reactor, "trigger-less graph has no reactor");

        // The builder's NAME getter exposes the graph name as a handle.
        let locals = build_test_locals(py);
        let globals = py.import("builtins").unwrap().dict();
        py.run(
            c_str!(
                r#"
b = ComputationGraphBuilder("name_check", graph={"x": {}})
assert b.NAME == "name_check", b.NAME
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();
    });
}

#[test]
#[serial]
fn test_trigger_less_rejects_cache_inputs() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        let result = py.run(
            c_str!(
                r#"
with ComputationGraphBuilder("bad_tless",
    graph={
        "entry": {"inputs": ["alpha"]},
    }
) as builder:

    @node
    def entry(alpha):
        return {}
"#
            ),
            Some(&globals),
            Some(&locals),
        );

        assert!(result.is_err(), "trigger-less + cache inputs must error");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("trigger-less"),
            "error should call out trigger-less mismatch, got: {msg}"
        );
    });
}

#[test]
#[serial]
fn test_bundled_react_kwarg_rejected() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        let result = py.run(
            c_str!(
                r#"
ComputationGraphBuilder("bundled",
    react={"mode": "when_any", "accumulators": ["a"]},
    graph={"entry": {"inputs": ["a"]}})
"#
            ),
            Some(&globals),
            Some(&locals),
        );

        assert!(result.is_err(), "bundled react=... must error");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("CLOACI-I-0101"),
            "error should reference the migration initiative, got: {msg}"
        );
    });
}

#[test]
#[serial]
fn test_split_form_unknown_accumulator_rejected() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        let result = py.run(
            c_str!(
                r#"
@reactor(name="rx_known", accumulators=["alpha"], mode="when_any")
class RxKnown: pass

with ComputationGraphBuilder("typo_graph",
    reactor=RxKnown,
    graph={"entry": {"inputs": ["alphaa"]}}
) as builder:

    @node
    def entry(alphaa):
        return {}
"#
            ),
            Some(&globals),
            Some(&locals),
        );

        assert!(result.is_err(), "unknown accumulator must error");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("alphaa") && msg.contains("rx_known"),
            "error should pinpoint the typo + reactor, got: {msg}"
        );
    });
}

#[test]
#[serial]
fn test_reactor_kwarg_must_be_decorated_class() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);

        let result = py.run(
            c_str!(
                r#"
class NotAReactor: pass

ComputationGraphBuilder("g", reactor=NotAReactor, graph={"x": {}})
"#
            ),
            Some(&globals),
            Some(&locals),
        );

        assert!(result.is_err(), "non-decorated class must error");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("@cloaca.reactor"),
            "error should mention @cloaca.reactor, got: {msg}"
        );
    });
}

/// CLOACINA-T-1213: at build time, a `next` or `routes` target that is not
/// a node of the topology raises a `ValueError` that names it.
#[test]
#[serial]
fn test_unknown_next_or_route_target_is_refused() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(
            py,
            "bad_targets",
            c_str!(
                r#"
try:
    ComputationGraphBuilder("bad_next", graph={
        "start": {"next": "finsh"},
        "finish": {},
    })
    raise AssertionError("an unknown next target was accepted")
except ValueError as e:
    assert "finsh" in str(e), str(e)

try:
    ComputationGraphBuilder("bad_route", graph={
        "decide": {"routes": {"Yes": "accept", "No": "rejct"}},
        "accept": {},
        "reject": {},
    })
    raise AssertionError("an unknown route target was accepted")
except ValueError as e:
    assert "rejct" in str(e), str(e)
"#
            ),
        );
    });
}

/// CLOACINA-T-1217: a node with two upstream nodes gets their outputs in
/// the order of the upstream nodes in the topology. The order is the same
/// on each build and each run.
#[test]
#[serial]
fn test_upstream_arguments_follow_the_declared_order() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(
            py,
            "arg_order",
            c_str!(
                r#"
@reactor(name="arg_order_rx", accumulators=["src"], mode="when_any")
class ArgOrderRx: pass

for i in range(24):
    with ComputationGraphBuilder(f"arg_order_{i}",
        reactor=ArgOrderRx,
        graph={
            "second": {"inputs": ["src"], "next": "join"},
            "first": {"inputs": ["src"], "next": "join"},
            "join": {},
        }
    ) as builder:

        @node
        def second(src):
            return "second"

        @node
        def first(src):
            return "first"

        @node
        def join(x, y):
            return {"args": [x, y]}

    for _ in range(5):
        result = builder.execute({"src": {"v": 1}})
        assert result == {"args": ["second", "first"]}, f"graph {i}: {result}"
"#
            ),
        );
    });
}

/// `ComputationGraphBuilder.execute()` follows the selected route and
/// gives the output of the last terminal that fired. It raises
/// `ValueError` for a routing node that returns a bad value, and for a
/// node that raises.
#[test]
#[serial]
fn test_builder_execute_routes_and_reports_node_errors() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(
            py,
            "t1447_sync",
            c_str!(
                r#"
@reactor(name="t1447_sync_rx", accumulators=["src"], mode="when_any")
class SyncRx: pass

with ComputationGraphBuilder("t1447_sync",
    reactor=SyncRx,
    graph={
        "decide": {"inputs": ["src"], "routes": {"Yes": "accept", "No": "reject"}},
        "accept": {},
        "reject": {},
    }
) as routed:

    @node
    def decide(src):
        if src["v"] > 3:
            return ("Yes", {"v": src["v"]})
        if src["v"] == 0:
            return "not a tuple"
        if src["v"] == 1:
            return ("Yes", 1, 2)
        if src["v"] == 2:
            return (7, {})
        raise RuntimeError("v is 3")

    @node
    def accept(value):
        return {"accepted": value["v"]}

    @node
    def reject(value):
        return {"rejected": True}

assert routed.execute({"src": {"v": 5}}) == {"accepted": 5}

for v, needle in [
    (0, "must return a (variant_name, value) tuple"),
    (1, "returned tuple of length 3, expected 2"),
    (2, "first element must be a string"),
    (3, "node 'decide' failed"),
]:
    try:
        routed.execute({"src": {"v": v}})
        raise AssertionError(f"v={v} did not raise")
    except ValueError as e:
        assert "graph execution failed" in str(e), str(e)
        assert needle in str(e), str(e)
"#
            ),
        );
    });
}

/// A trigger-less graph gives the context to its root node and one
/// `(terminal, value)` pair for each terminal that fired. A route that
/// the graph does not select gives no pair.
#[tokio::test]
#[serial]
async fn test_trigger_less_graph_skips_the_route_not_taken() {
    Python::initialize();
    let ctx = Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(
            py,
            "t1447_tless_route",
            c_str!(
                r#"
with ComputationGraphBuilder("t1447_tless_route",
    graph={
        "decide": {"routes": {"Yes": "accept", "No": "reject"}},
        "accept": {},
        "reject": {},
    }
) as builder:

    @node
    def decide(ctx):
        return ("No", {"why": ctx.get("why")})

    @node
    def accept(value):
        return {"accepted": True}

    @node
    def reject(value):
        return {"rejected": value["why"]}
"#
            ),
        );
        let mut data = cloacina::Context::new();
        data.insert("why", serde_json::json!("late")).unwrap();
        Py::new(py, crate::context::PyContext::from_rust_context(data))
            .unwrap()
            .into_any()
    });

    let executor = computation_graph::get_graph_executor("t1447_tless_route").unwrap();
    let pairs = executor.execute_trigger_less(ctx).await.unwrap();
    assert_eq!(
        pairs,
        vec![(
            "reject".to_string(),
            serde_json::json!({"rejected": "late"})
        )]
    );
}

/// Defines the trigger-less graph `name` from `code`, and runs it with an
/// empty context. Gives the `(terminal, value)` pairs.
async fn run_trigger_less(name: &str, code: &std::ffi::CStr) -> Vec<(String, serde_json::Value)> {
    Python::initialize();
    let ctx = Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        define_graph_and_get_executor(py, name, code);
        Py::new(
            py,
            crate::context::PyContext::from_rust_context(cloacina::Context::new()),
        )
        .unwrap()
        .into_any()
    });
    let executor = computation_graph::get_graph_executor(name).unwrap();
    executor.execute_trigger_less(ctx).await.unwrap()
}

/// CLOACINA-T-1527: a node after a route that the graph does not select
/// does not run. This is true for a plain next node of the route target, and
/// for the routes of a routing node that did not run.
#[tokio::test]
#[serial]
async fn test_node_after_a_route_not_taken_does_not_run() {
    let pairs = run_trigger_less(
        "t1527_chain",
        c_str!(
            r#"
with ComputationGraphBuilder("t1527_chain",
    graph={
        "decide": {"routes": {"A": "x", "B": "z", "C": "inner"}},
        "x": {"next": "y"},
        "y": {},
        "inner": {"routes": {"P": "p", "Q": "q"}},
        "p": {},
        "q": {},
        "z": {},
    }
) as builder:

    @node
    def decide(ctx):
        return ("B", {"n": 1})

    @node
    def x(value):
        return value

    @node
    def y(*args):
        return {"y_args": len(args)}

    @node
    def inner(value):
        return ("P", value)

    @node
    def p(*args):
        return {"p_args": len(args)}

    @node
    def q(*args):
        return {"q_args": len(args)}

    @node
    def z(value):
        return {"z": value["n"]}
"#
        ),
    )
    .await;
    assert_eq!(pairs, vec![("z".to_string(), serde_json::json!({"z": 1}))]);
}

/// CLOACINA-T-1527: a node with two or more upstream edges runs when one or
/// more of them gives a value. It gets one argument for each upstream edge
/// that gave a value, as the Python reference says.
#[tokio::test]
#[serial]
async fn test_join_of_a_taken_and_a_not_taken_route_runs_with_the_taken_value() {
    let pairs = run_trigger_less(
        "t1527_join",
        c_str!(
            r#"
with ComputationGraphBuilder("t1527_join",
    graph={
        "decide": {"routes": {"A": "a", "B": "b", "C": "direct_join"}},
        "a": {"next": "join"},
        "b": {"next": "join"},
        "join": {},
        "pre": {"next": "direct_join"},
        "direct_join": {},
    }
) as builder:

    @node
    def decide(ctx):
        return ("B", {"from": "decide"})

    @node
    def a(value):
        return {"from": "a"}

    @node
    def b(value):
        return {"from": "b"}

    @node
    def join(*args):
        return {"join": [arg["from"] for arg in args]}

    @node
    def pre(ctx):
        return {"from": "pre"}

    @node
    def direct_join(*args):
        return {"direct_join": [arg["from"] for arg in args]}
"#
        ),
    )
    .await;
    let mut pairs = pairs;
    pairs.sort_by(|l, r| l.0.cmp(&r.0));
    assert_eq!(
        pairs,
        vec![
            (
                "direct_join".to_string(),
                serde_json::json!({"direct_join": ["pre"]})
            ),
            ("join".to_string(), serde_json::json!({"join": ["b"]})),
        ]
    );
}

/// CLOACINA-T-1527: a node that two routes of one routing node reach runs
/// on each of the two routes.
#[tokio::test]
#[serial]
async fn test_node_on_two_routes_runs_on_each_route() {
    let pairs = run_trigger_less(
        "t1527_shared_target",
        c_str!(
            r#"
with ComputationGraphBuilder("t1527_shared_target",
    graph={
        "decide": {"routes": {"A": "out", "B": "out"}},
        "out": {},
    }
) as builder:

    @node
    def decide(ctx):
        return ("B", {"route": "B"})

    @node
    def out(*args):
        return {"routes": [arg["route"] for arg in args]}
"#
        ),
    )
    .await;
    assert_eq!(
        pairs,
        vec![("out".to_string(), serde_json::json!({"routes": ["B"]}))]
    );
}

// =========================================================================
// Accumulator decorator tests
// =========================================================================

/// Sets up a Python environment with the accumulator decorators.
fn setup_accumulator_env(py: Python<'_>) -> Bound<'_, pyo3::types::PyDict> {
    let locals = pyo3::types::PyDict::new(py);

    locals
        .set_item(
            "passthrough_accumulator",
            pyo3::wrap_pyfunction!(computation_graph::passthrough_accumulator_decorator, py)
                .unwrap(),
        )
        .unwrap();
    locals
        .set_item(
            "stream_accumulator",
            pyo3::wrap_pyfunction!(computation_graph::stream_accumulator_decorator, py).unwrap(),
        )
        .unwrap();
    locals
        .set_item(
            "polling_accumulator",
            pyo3::wrap_pyfunction!(computation_graph::polling_accumulator_decorator, py).unwrap(),
        )
        .unwrap();
    locals
        .set_item(
            "batch_accumulator",
            pyo3::wrap_pyfunction!(computation_graph::batch_accumulator_decorator, py).unwrap(),
        )
        .unwrap();

    locals
}

#[test]
#[serial]
fn test_passthrough_accumulator_decorator() {
    Python::initialize();
    Python::attach(|py| {
        let globals = py.import("builtins").unwrap().dict();
        let locals = setup_accumulator_env(py);

        py.run(
            c_str!(
                r#"
@passthrough_accumulator
def pricing(event):
    return {"price": event["mid_price"], "change": 0.0}

# Verify the function still works (transparent decorator)
result = pricing({"mid_price": 100.5})
assert result == {"price": 100.5, "change": 0.0}, f"unexpected result: {result}"
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();

        // Verify it was registered
        let accumulators = computation_graph::get_registered_accumulators();
        let pricing_acc = accumulators
            .iter()
            .find(|a| a.name == "pricing")
            .expect("pricing accumulator should be registered");
        assert_eq!(pricing_acc.accumulator_type, "passthrough");
        assert!(pricing_acc.config.is_empty());
    });
}

#[test]
#[serial]
fn test_stream_accumulator_decorator() {
    Python::initialize();
    Python::attach(|py| {
        let globals = py.import("builtins").unwrap().dict();
        let locals = setup_accumulator_env(py);

        py.run(
            c_str!(
                r#"
@stream_accumulator(type="kafka", topic="market.orderbook")
def orderbook(event):
    return {"bid": event["best_bid"], "ask": event["best_ask"]}

result = orderbook({"best_bid": 100.0, "best_ask": 100.1})
assert result["bid"] == 100.0
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();

        let accumulators = computation_graph::get_registered_accumulators();
        let ob_acc = accumulators
            .iter()
            .find(|a| a.name == "orderbook")
            .expect("orderbook accumulator should be registered");
        assert_eq!(ob_acc.accumulator_type, "stream");
        assert_eq!(ob_acc.config.get("type").unwrap(), "kafka");
        assert_eq!(ob_acc.config.get("topic").unwrap(), "market.orderbook");
    });
}

/// CLOACINA-T-1218: the decorator names the provider (and its
/// constructor) of the stream source. The packaging bridge reads them
/// from the accumulator configuration.
#[test]
#[serial]
fn test_stream_accumulator_decorator_takes_provider() {
    Python::initialize();
    Python::attach(|py| {
        let (rt, _scope) = install_runtime_and_reactor(py);
        let globals = py.import("builtins").unwrap().dict();
        let locals = setup_accumulator_env(py);
        locals
            .set_item(
                "reactor",
                pyo3::wrap_pyfunction!(reactor::reactor, py).unwrap(),
            )
            .unwrap();

        py.run(
            c_str!(
                r#"
@stream_accumulator(type="kafka", topic="fills", provider="cloacina-provider-kafka@0.1.0", constructor="kafka_source")
def provided_fills(event):
    return event

@reactor(name="provided_rx", accumulators=["provided_fills"], mode="when_any")
class ProvidedRx: pass
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();

        let accumulators = computation_graph::get_registered_accumulators();
        let acc = accumulators
            .iter()
            .find(|a| a.name == "provided_fills")
            .expect("provided_fills accumulator should be registered");
        assert_eq!(
            acc.config.get("provider").map(String::as_str),
            Some("cloacina-provider-kafka@0.1.0")
        );
        assert_eq!(
            acc.config.get("constructor").map(String::as_str),
            Some("kafka_source")
        );

        // The reactor registration carries it to the packaging path.
        let registration = rt.get_reactor("provided_rx").expect("reactor registered");
        let spec = registration
            .accumulator_specs
            .iter()
            .find(|s| s.name == "provided_fills")
            .expect("spec of provided_fills");
        assert_eq!(spec.accumulator_type, "stream");
        assert_eq!(
            spec.config.get("provider").map(String::as_str),
            Some("cloacina-provider-kafka@0.1.0")
        );
        let _ = computation_graph::drain_accumulators();
    });
}

/// CLOACINA-T-1218: when the manifest has no entry for the accumulator,
/// the package path takes the kind and the provider of the decorator. A
/// manifest entry still wins.
#[test]
#[serial]
fn test_graph_accumulator_kind_takes_the_decorator_provider() {
    Python::initialize();
    Python::attach(|py| {
        let (_rt, _scope) = install_runtime_and_reactor(py);
        let _ = computation_graph::drain_accumulators();
        let globals = py.import("builtins").unwrap().dict();
        let locals = build_test_locals(py);
        locals
            .set_item(
                "stream_accumulator",
                pyo3::wrap_pyfunction!(computation_graph::stream_accumulator_decorator, py)
                    .unwrap(),
            )
            .unwrap();

        py.run(
            c_str!(
                r#"
@stream_accumulator(type="kafka", topic="ticks", provider="cloacina-provider-kafka")
def ticks(event):
    return event

@reactor(name="ticks_rx", accumulators=["ticks"], mode="when_any")
class TicksRx: pass

with ComputationGraphBuilder("ticks_graph", reactor=TicksRx, graph={
    "price": {"inputs": ["ticks"]},
}) as builder:

    @node
    def price(ticks):
        return {"seen": ticks is not None}
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();

        let (kind, config) = computation_graph::graph_accumulator_kind("ticks_graph", "ticks", &[]);
        assert_eq!(kind, "stream");
        assert_eq!(
            config.get("provider").map(String::as_str),
            Some("cloacina-provider-kafka")
        );

        let manifest = vec![cloacina_workflow_plugin::types::AccumulatorConfig {
            name: "ticks".to_string(),
            accumulator_type: "passthrough".to_string(),
            config: Default::default(),
        }];
        let (kind, _) =
            computation_graph::graph_accumulator_kind("ticks_graph", "ticks", &manifest);
        assert_eq!(kind, "passthrough");

        assert!(
            computation_graph::build_python_graph_declaration("ticks_graph", None, &[]).is_some(),
            "the graph declaration builds"
        );
        let _ = computation_graph::drain_accumulators();
    });
}

#[test]
#[serial]
fn test_polling_accumulator_decorator() {
    Python::initialize();
    Python::attach(|py| {
        let globals = py.import("builtins").unwrap().dict();
        let locals = setup_accumulator_env(py);

        py.run(
            c_str!(
                r#"
@polling_accumulator(interval="5s")
def config_source():
    return {"version": 1}
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();

        let accumulators = computation_graph::get_registered_accumulators();
        let cfg_acc = accumulators
            .iter()
            .find(|a| a.name == "config_source")
            .expect("config_source accumulator should be registered");
        assert_eq!(cfg_acc.accumulator_type, "polling");
        assert_eq!(cfg_acc.config.get("interval").unwrap(), "5s");
    });
}

#[test]
#[serial]
fn test_batch_accumulator_decorator() {
    Python::initialize();
    Python::attach(|py| {
        let globals = py.import("builtins").unwrap().dict();
        let locals = setup_accumulator_env(py);

        py.run(
            c_str!(
                r#"
@batch_accumulator(flush_interval="1s", max_buffer_size=100)
def aggregate_fills(events):
    total = sum(e["qty"] for e in events)
    return {"total_qty": total, "count": len(events)}

result = aggregate_fills([{"qty": 10}, {"qty": 20}])
assert result["total_qty"] == 30
assert result["count"] == 2
"#
            ),
            Some(&globals),
            Some(&locals),
        )
        .unwrap();

        let accumulators = computation_graph::get_registered_accumulators();
        let fill_acc = accumulators
            .iter()
            .find(|a| a.name == "aggregate_fills")
            .expect("aggregate_fills accumulator should be registered");
        assert_eq!(fill_acc.accumulator_type, "batch");
        assert_eq!(fill_acc.config.get("flush_interval").unwrap(), "1s");
        assert_eq!(fill_acc.config.get("max_buffer_size").unwrap(), "100");
    });
}
