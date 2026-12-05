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

//! T-0545 M2 — Python "reactor library" package routing.
//!
//! A Python module declares only `@cloaca.reactor` classes (no `@task`, no
//! `ComputationGraphBuilder`). The decorator side-effect populates the scoped
//! Runtime's reactor registry. The new
//! [`dispatch_runtime_reactors_into_scheduler`] helper walks that registry
//! and dispatches each entry into a `ComputationGraphScheduler` via
//! `load_reactor` — making the reactor instance actually live without
//! requiring a co-located CG subscriber. This is the runtime-side proof
//! that "a reactor declared anywhere just works."
//!
//! Loader integration (calling this helper from inside
//! `import_and_register_python_workflow_named` / the reconciler) lands in
//! T-0545 M3 alongside the Rust packaged path.

use std::sync::Arc;

use pyo3::ffi::c_str;
use pyo3::prelude::*;

use cloacina::computation_graph::registry::{EndpointRegistry, EndpointScope};
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::tenant_scope::TenantScope;

use cloacina_python::reactor as py_reactor;
use cloacina_python::runtime_scope::ScopedRuntime;

#[tokio::test(flavor = "multi_thread")]
async fn test_python_reactor_library_dispatches_into_scheduler() {
    pyo3::Python::initialize();

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let rt = Arc::new(cloacina::Runtime::empty());
    let _scope = ScopedRuntime::new(rt.clone()).unwrap();

    // ---- Drive a "reactor library" Python module: decorator only ----
    Python::attach(|py| {
        let locals = pyo3::types::PyDict::new(py);
        locals
            .set_item(
                "reactor",
                pyo3::wrap_pyfunction!(py_reactor::reactor, py).unwrap(),
            )
            .unwrap();

        py.run(
            c_str!(
                r#"
@reactor(name="lib_rx_a", accumulators=["alpha"], mode="when_any")
class LibRxA: pass

@reactor(name="lib_rx_b", accumulators=["beta", "gamma"], mode="when_all")
class LibRxB: pass
"#
            ),
            None,
            Some(&locals),
        )
        .unwrap();
    });

    // Both reactors registered in the runtime; nothing in the scheduler yet.
    let mut runtime_names = rt.reactor_names();
    runtime_names.sort();
    assert_eq!(
        runtime_names,
        vec!["lib_rx_a".to_string(), "lib_rx_b".to_string()]
    );
    assert!(scheduler.list_graphs().await.is_empty());
    assert!(
        registry
            .get_reactor_handle("lib_rx_a", EndpointScope::untenanted())
            .await
            .is_none()
    );

    // ---- Dispatch into the scheduler ----
    let dispatched =
        py_reactor::dispatch_runtime_reactors_into_scheduler(&rt, &scheduler, &[], None)
            .await
            .expect("dispatch should succeed");
    let mut dispatched_sorted = dispatched.clone();
    dispatched_sorted.sort();
    assert_eq!(
        dispatched_sorted,
        vec!["lib_rx_a".to_string(), "lib_rx_b".to_string()]
    );

    // Both reactors are now addressable in the endpoint registry under their
    // own names (no aliasing — `register_aliases: vec![]`).
    assert!(
        registry
            .get_reactor_handle("lib_rx_a", EndpointScope::untenanted())
            .await
            .is_some(),
        "lib_rx_a should be registered in the endpoint registry"
    );
    assert!(
        registry
            .get_reactor_handle("lib_rx_b", EndpointScope::untenanted())
            .await
            .is_some(),
        "lib_rx_b should be registered in the endpoint registry"
    );

    // No graphs bound yet.
    assert!(scheduler.list_graphs().await.is_empty());

    // ---- Idempotent re-dispatch ----
    py_reactor::dispatch_runtime_reactors_into_scheduler(&rt, &scheduler, &[], None)
        .await
        .expect("idempotent re-dispatch should succeed");

    // ---- Cleanup ----
    scheduler
        .unload_reactor("lib_rx_a", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_reactor("lib_rx_b", TenantScope::untenanted())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn test_python_reactor_library_then_bind_graph() {
    use std::sync::atomic::{AtomicU32, Ordering};

    use cloacina::computation_graph::types::InputCache;
    use cloacina_computation_graph::CompiledGraphFn;

    pyo3::Python::initialize();
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let rt = Arc::new(cloacina::Runtime::empty());
    let _scope = ScopedRuntime::new(rt.clone()).unwrap();

    // ---- Step 1: a Python "reactor library" module brings up a reactor
    // ----  that has no co-located CG subscriber.
    Python::attach(|py| {
        let locals = pyo3::types::PyDict::new(py);
        locals
            .set_item(
                "reactor",
                pyo3::wrap_pyfunction!(py_reactor::reactor, py).unwrap(),
            )
            .unwrap();
        py.run(
            c_str!(
                r#"
@reactor(name="cross_pkg_rx", accumulators=["alpha"], mode="when_any")
class CrossPkgRx: pass
"#
            ),
            None,
            Some(&locals),
        )
        .unwrap();
    });
    py_reactor::dispatch_runtime_reactors_into_scheduler(&rt, &scheduler, &[], None)
        .await
        .unwrap();

    // ---- Step 2: a separate caller binds a graph to the reactor by name
    // ----  via the M1 explicit API. Mimics what the reconciler does when a
    // ----  later CG package references a reactor that's already loaded.
    let fires = Arc::new(AtomicU32::new(0));
    let fires_inner = fires.clone();
    let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
        let fc = fires_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            cloacina::computation_graph::GraphResult::completed(vec![])
        })
    });
    scheduler
        .bind_graph_to_reactor(
            "late_g".to_string(),
            "cross_pkg_rx".to_string(),
            TenantScope::untenanted(),
            graph_fn,
        )
        .await
        .expect("bind should succeed against the Python-declared reactor");

    // ---- Step 3: pushing an event fires the late-bound graph.
    registry
        .send_to_accumulator(
            "alpha",
            EndpointScope::untenanted(),
            serde_json::to_vec(&serde_json::json!({ "value": 7.0 })).unwrap(),
        )
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && fires.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        fires.load(Ordering::SeqCst),
        1,
        "late-bound graph should fire"
    );

    scheduler
        .unbind_graph_from_reactor("late_g", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_reactor("cross_pkg_rx", TenantScope::untenanted())
        .await
        .unwrap();
}

/// T-0545 M3a end-to-end: a Python *workflow* package that registers only
/// `@cloaca.reactor` declarations (no `@cloaca.task`) loads successfully
/// through `import_and_register_python_workflow_named`, and the reactors
/// dispatch into the scheduler via the reconciler-side helper. Proves the
/// "empty workflow ok if reactors registered" loosening + the reconciler's
/// dispatch path together.
#[test]
fn test_python_reactor_only_workflow_package_loads_and_dispatches() {
    use cloacina::computation_graph::registry::EndpointRegistry;
    use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
    use cloacina_python::loader::import_and_register_python_workflow_named;
    use tempfile::TempDir;

    pyo3::Python::initialize();

    // Lay out a workflow_dir + vendor_dir on disk like the reconciler does
    // post-extract.
    // Layout matches what `extract_python_package` produces: workflow_dir
    // contains the package's source files directly; the loader appends it
    // to sys.path. We use a no-prefix entry_module to keep the test self-
    // contained (no need to mimic the `workflow/` package hierarchy that
    // the .cloacina extract path produces).
    let dir = TempDir::new().unwrap();
    let workflow_dir = dir.path().join("workflow_src");
    let vendor_dir = dir.path().join("vendor");
    std::fs::create_dir_all(&workflow_dir).unwrap();
    std::fs::create_dir_all(&vendor_dir).unwrap();
    std::fs::write(
        workflow_dir.join("m3a_reactors_only.py"),
        r#"
import cloaca

@cloaca.reactor(name="m3a_only_rx", accumulators=["alpha"], mode="when_any")
class OnlyRx:
    pass
"#,
    )
    .unwrap();

    let rt = std::sync::Arc::new(cloacina::Runtime::empty());

    // Run the import. Empty-tasks-but-reactors-registered should NOT error.
    let namespaces = import_and_register_python_workflow_named(
        &workflow_dir,
        &vendor_dir,
        "m3a_reactors_only",
        "m3a_only_pkg",
        "m3a_only_wf",
        "tenant_alpha",
        rt.clone(),
    )
    .expect("reactor-only workflow package should load");
    assert!(
        namespaces.is_empty(),
        "no tasks were declared, namespaces should be empty"
    );
    assert_eq!(rt.reactor_names(), vec!["m3a_only_rx".to_string()]);

    // The reconciler would now call the dispatch helper. Mimic that.
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    // Driving an async helper from a sync test — block on a small runtime.
    let dispatched = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            cloacina::computation_graph::packaging_bridge::dispatch_runtime_reactors_into_scheduler(
                rt.as_ref(),
                &scheduler,
                &[],
                Some("tenant_alpha".to_string()),
            )
            .await
            .expect("dispatch should succeed")
        });
    assert_eq!(dispatched, vec!["m3a_only_rx".to_string()]);
}

/// CLOACI-T-0839: the `@cloaca.reactor` registration carries the module's
/// AUTHORED accumulator kinds (`@cloaca.state_accumulator(capacity=N)`), so
/// runtime-walking load paths (packaged Python via the reconciler) spawn the
/// right accumulator runtime instead of silently degrading to passthrough.
#[tokio::test(flavor = "multi_thread")]
async fn test_reactor_registration_carries_authored_accumulator_specs() {
    pyo3::Python::initialize();

    let rt = Arc::new(cloacina::Runtime::empty());
    let _scope = ScopedRuntime::new(rt.clone()).unwrap();

    Python::attach(|py| {
        let locals = pyo3::types::PyDict::new(py);
        locals
            .set_item(
                "reactor",
                pyo3::wrap_pyfunction!(py_reactor::reactor, py).unwrap(),
            )
            .unwrap();
        locals
            .set_item(
                "state_accumulator",
                pyo3::wrap_pyfunction!(
                    cloacina_python::computation_graph::state_accumulator_decorator,
                    py
                )
                .unwrap(),
            )
            .unwrap();

        py.run(
            c_str!(
                r#"
@state_accumulator(capacity=5)
def spec_window(event):
    return event

@reactor(name="spec_rx", accumulators=["spec_window"], mode="when_any")
class SpecRx: pass
"#
            ),
            None,
            Some(&locals),
        )
        .unwrap();
    });

    let reg = rt.get_reactor("spec_rx").expect("reactor registered");
    let spec = reg
        .accumulator_specs
        .iter()
        .find(|s| s.name == "spec_window")
        .expect("authored accumulator spec carried on the registration");
    assert_eq!(spec.accumulator_type, "state");
    assert_eq!(spec.config.get("capacity").map(|s| s.as_str()), Some("5"));
}

/// A graph function that counts its firings.
fn counting_graph(
    fires: Arc<std::sync::atomic::AtomicU32>,
) -> cloacina_computation_graph::CompiledGraphFn {
    Arc::new(
        move |_cache: cloacina::computation_graph::types::InputCache| {
            let fires = fires.clone();
            Box::pin(async move {
                fires.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                cloacina::computation_graph::GraphResult::completed(vec![])
            })
        },
    )
}

/// CLOACINA-T-1397: the poll function of a Python polling accumulator is
/// found when its reactor is dispatched, and it polls: the reactor fires
/// with no event sent.
#[tokio::test(flavor = "multi_thread")]
async fn test_python_polling_accumulator_polls_after_the_dispatch() {
    use std::sync::atomic::{AtomicU32, Ordering};

    pyo3::Python::initialize();
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let rt = Arc::new(cloacina::Runtime::empty());
    let _scope = ScopedRuntime::new(rt.clone()).unwrap();

    Python::attach(|py| {
        // The `cloaca` module gives the bridge its poll function resolver.
        cloacina_python::loader::ensure_cloaca_module(py).unwrap();
        let locals = pyo3::types::PyDict::new(py);
        locals
            .set_item(
                "reactor",
                pyo3::wrap_pyfunction!(py_reactor::reactor, py).unwrap(),
            )
            .unwrap();
        locals
            .set_item(
                "polling_accumulator",
                pyo3::wrap_pyfunction!(
                    cloacina_python::computation_graph::polling_accumulator_decorator,
                    py
                )
                .unwrap(),
            )
            .unwrap();
        py.run(
            c_str!(
                r#"
@polling_accumulator(interval="50ms")
def t1397_polled():
    return {"value": 1}

@reactor(name="t1397_polled_rx", accumulators=["t1397_polled"], mode="when_any")
class T1397PolledRx: pass
"#
            ),
            None,
            Some(&locals),
        )
        .unwrap();
    });

    py_reactor::dispatch_runtime_reactors_into_scheduler(&rt, &scheduler, &[], None)
        .await
        .expect("the poll function is registered");
    let fires = Arc::new(AtomicU32::new(0));
    scheduler
        .bind_graph_to_reactor(
            "t1397_polled_g".to_string(),
            "t1397_polled_rx".to_string(),
            TenantScope::untenanted(),
            counting_graph(fires.clone()),
        )
        .await
        .expect("bind the graph");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline && fires.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        fires.load(Ordering::SeqCst) > 0,
        "the poll function ran and fired the reactor"
    );

    scheduler
        .unbind_graph_from_reactor("t1397_polled_g", TenantScope::untenanted())
        .await
        .unwrap();
    scheduler
        .unload_reactor("t1397_polled_rx", TenantScope::untenanted())
        .await
        .unwrap();
}

/// CLOACINA-T-1397: a Python accumulator that a setting makes `polling`, with
/// no `@cloaca.polling_accumulator` function of its name, fails the dispatch
/// of its reactor. The error names the reactor, the accumulator and what is
/// missing. Before, the reactor loaded and the accumulator gave no value.
#[tokio::test(flavor = "multi_thread")]
async fn test_python_polling_accumulator_with_no_poll_function_fails_the_dispatch() {
    pyo3::Python::initialize();
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let rt = Arc::new(cloacina::Runtime::empty());
    let _scope = ScopedRuntime::new(rt.clone()).unwrap();

    Python::attach(|py| {
        cloacina_python::loader::ensure_cloaca_module(py).unwrap();
        let locals = pyo3::types::PyDict::new(py);
        locals
            .set_item(
                "reactor",
                pyo3::wrap_pyfunction!(py_reactor::reactor, py).unwrap(),
            )
            .unwrap();
        py.run(
            c_str!(
                r#"
@reactor(name="t1397_plain_rx", accumulators=["t1397_plain"], mode="when_any")
class T1397PlainRx: pass
"#
            ),
            None,
            Some(&locals),
        )
        .unwrap();
    });

    let setting = cloacina_workflow_plugin::types::AccumulatorConfig {
        name: "t1397_plain".to_string(),
        accumulator_type: "polling".to_string(),
        config: [("interval".to_string(), "50ms".to_string())]
            .into_iter()
            .collect(),
    };
    let error =
        py_reactor::dispatch_runtime_reactors_into_scheduler(&rt, &scheduler, &[setting], None)
            .await
            .expect_err("t1397_plain has no poll function");

    for part in [
        "'t1397_plain_rx'",
        "'t1397_plain'",
        "has no poll function",
        "`@cloaca.polling_accumulator`",
    ] {
        assert!(error.contains(part), "{part} is not in: {error}");
    }
    assert!(
        scheduler.list_reactors().await.is_empty(),
        "the reactor is not loaded"
    );
}
