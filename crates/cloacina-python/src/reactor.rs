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

//! The `@cloaca.reactor` class decorator: the Python form of the Rust
//! `#[reactor]`.
//!
//! As with the Rust attribute macro, the decorated class becomes a handle. The
//! class gets the `NAME`, `ACCUMULATORS` and `REACTION_MODE` class attributes.
//! The decorator registers a `ReactorRegistration` in the active scoped
//! `Runtime`.
//!
//! ```python
//! @cloaca.reactor(
//!     name="risk_signals",
//!     accumulators=["alpha", "beta"],
//!     mode="when_any",
//! )
//! class RiskSignals:
//!     pass
//! ```
//!
//! Then give the class to `ComputationGraphBuilder` with the
//! `reactor=ReactorClass` keyword argument.
//!
//! With the reactor name as its one positional argument,
//! `cloaca.reactor("risk_signals", when="...")` is a different thing. It is a
//! subscription of the workflow of a package to the reactor, for
//! `cloaca.workflow(triggers=[...])` (CLOACINA-T-1224).

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyString, PyTuple, PyType};

use cloacina_computation_graph::{ReactionMode, ReactorRegistration};

use crate::runtime_scope::current_runtime;

// Re-export the dispatch helper that lives in cloacina (no pyo3 deps) so
// existing CLOACINA-T-0545 M2 tests keep their import path. CLOACINA-T-0545 M3a moved the
// implementation to `cloacina::computation_graph::packaging_bridge` so the
// reconciler can call it directly without crossing the FFI boundary.
pub use cloacina::computation_graph::packaging_bridge::dispatch_runtime_reactors_into_scheduler;

/// A subscription of the workflow of a package to a reactor
/// (CLOACINA-T-1224).
///
/// An example is `cloaca.reactor("pricing", when="payload.price > 100")`, in
/// the list of `cloaca.workflow(triggers=[...])`. Each fire of the reactor
/// starts the workflow when the CEL condition `when` is true. With no
/// condition, each fire starts the workflow.
#[pyclass(name = "ReactorSubscription", frozen, from_py_object)]
#[derive(Clone)]
pub struct PyReactorSubscription {
    pub(crate) decl: cloacina_workflow_plugin::ReactorSubscriptionDecl,
}

#[pymethods]
impl PyReactorSubscription {
    /// The name of the reactor.
    #[getter]
    fn reactor(&self) -> String {
        self.decl.reactor.clone()
    }

    /// The CEL condition, or `None`.
    #[getter]
    fn when(&self) -> Option<String> {
        self.decl.when.clone()
    }

    fn __repr__(&self) -> String {
        match &self.decl.when {
            Some(when) => format!("reactor({:?}, when={:?})", self.decl.reactor, when),
            None => format!("reactor({:?})", self.decl.reactor),
        }
    }
}

/// `cloaca.reactor` has two forms (CLOACINA-T-1224):
///
/// - `cloaca.reactor("pricing", when="...")`, with the name as the one
///   positional argument, gives a [`PyReactorSubscription`] for
///   `cloaca.workflow(triggers=[...])`. `when` is optional.
/// - `@cloaca.reactor(name=..., accumulators=[...], mode="when_any"|"when_all")`,
///   keywords only, gives the class decorator of `reactor_decorator`. The
///   default `mode` is `"when_any"`. This form also takes `from_`,
///   `constructor`, `config`, `grants` and `runtime`, to name the provider
///   member that decides when the reactor fires (CLOACINA-T-1292).
///
/// A form with the wrong keywords raises `TypeError`.
///
/// # Errors
///
/// Returns a `TypeError` when the keywords do not match the form, or when the call has more than
/// one positional argument.
/// Returns a `TypeError` when the positional reactor name is not a string.
/// Returns a `ValueError` when the reactor name is empty, or when `when` is empty.
/// Returns an error when the provider member keywords are not valid, or when `reactor_decorator`
/// fails.
#[pyfunction]
#[pyo3(name = "reactor", signature = (*args, name = None, accumulators = None, mode = None, when = None, from_ = None, constructor = None, config = None, grants = None, runtime = None))]
#[allow(clippy::too_many_arguments)]
pub fn reactor(
    py: Python<'_>,
    args: &Bound<'_, PyTuple>,
    name: Option<String>,
    accumulators: Option<Vec<String>>,
    mode: Option<String>,
    when: Option<String>,
    from_: Option<String>,
    constructor: Option<String>,
    config: Option<Bound<'_, pyo3::types::PyDict>>,
    grants: Option<Bound<'_, pyo3::types::PyDict>>,
    runtime: Option<String>,
) -> PyResult<Py<PyAny>> {
    // CLOACINA-T-1292: the provider member that decides when the reactor
    // fires, as `#[reactor(from = .., constructor = ..)]` in Rust.
    let has_member_keys = from_.is_some()
        || constructor.is_some()
        || config.is_some()
        || grants.is_some()
        || runtime.is_some();
    if args.len() == 1 && has_member_keys {
        return Err(PyTypeError::new_err(
            "cloaca.reactor(\"name\") is a subscription; 'from_', 'constructor', 'config', \
             'grants' and 'runtime' belong to @cloaca.reactor(name=..., accumulators=[...])",
        ));
    }
    let member = reactor_member(from_, constructor, config, grants, runtime)?;
    match args.len() {
        0 => {
            if when.is_some() {
                return Err(PyTypeError::new_err(
                    "cloaca.reactor: 'when' belongs to a subscription: cloaca.reactor(\"name\", when=\"...\")",
                ));
            }
            let name = name.ok_or_else(|| {
                PyTypeError::new_err(
                    "cloaca.reactor needs a reactor name: cloaca.reactor(\"name\") for a \
                     subscription, or @cloaca.reactor(name=..., accumulators=[...]) for a reactor",
                )
            })?;
            let accumulators = accumulators.ok_or_else(|| {
                PyTypeError::new_err("@cloaca.reactor: 'accumulators' is required")
            })?;
            reactor_decorator(
                py,
                name,
                accumulators,
                mode.unwrap_or_else(|| "when_any".to_string()),
                member,
            )
        }
        1 => {
            if name.is_some() || accumulators.is_some() || mode.is_some() {
                return Err(PyTypeError::new_err(
                    "cloaca.reactor(\"name\") is a subscription and takes only 'when'; \
                     declare a reactor with @cloaca.reactor(name=..., accumulators=[...])",
                ));
            }
            let reactor = args.get_item(0)?.extract::<String>().map_err(|_| {
                PyTypeError::new_err("cloaca.reactor: the reactor name must be a string")
            })?;
            if reactor.trim().is_empty() {
                return Err(PyValueError::new_err(
                    "cloaca.reactor: the reactor name cannot be empty",
                ));
            }
            if when.as_deref().is_some_and(|w| w.trim().is_empty()) {
                return Err(PyValueError::new_err(format!(
                    "cloaca.reactor(\"{reactor}\"): 'when' cannot be empty; leave it out to start \
                     the workflow on every fire"
                )));
            }
            let subscription = PyReactorSubscription {
                decl: cloacina_workflow_plugin::ReactorSubscriptionDecl { reactor, when },
            };
            Ok(Py::new(py, subscription)?.into_any())
        }
        _ => Err(PyTypeError::new_err(
            "cloaca.reactor takes one positional argument, the reactor name",
        )),
    }
}

/// Gives the provider member of `@cloaca.reactor(from_=..., constructor=...)`
/// (CLOACINA-T-1292). The rules are those of the Rust `#[reactor]`.
fn reactor_member(
    from_: Option<String>,
    constructor: Option<String>,
    config: Option<Bound<'_, pyo3::types::PyDict>>,
    grants: Option<Bound<'_, pyo3::types::PyDict>>,
    runtime: Option<String>,
) -> PyResult<Option<cloacina_computation_graph::ReactorConstructorRef>> {
    let (from, constructor) = match (from_, constructor) {
        (Some(f), Some(c)) => (f, c),
        (None, None) => {
            if config.is_some() || grants.is_some() || runtime.is_some() {
                return Err(PyValueError::new_err(
                    "@cloaca.reactor 'config', 'grants' and 'runtime' are only valid with 'from_' and 'constructor'",
                ));
            }
            return Ok(None);
        }
        _ => {
            return Err(PyValueError::new_err(
                "@cloaca.reactor needs both 'from_' and 'constructor' to use a provider member",
            ));
        }
    };
    if let Some(r) = runtime
        .as_deref()
        .filter(|r| !matches!(*r, "wasm" | "native"))
    {
        return Err(PyValueError::new_err(format!(
            "@cloaca.reactor: unknown runtime '{r}'; valid values are \"wasm\" and \"native\""
        )));
    }
    let mut config_pairs = Vec::new();
    if let Some(cfg) = &config {
        for (k, v) in cfg.iter() {
            let key: String = k.extract().map_err(|_| {
                PyValueError::new_err("@cloaca.reactor: config keys must be strings")
            })?;
            let value: serde_json::Value = pythonize::depythonize(&v).map_err(|e| {
                PyValueError::new_err(format!(
                    "@cloaca.reactor: config value for '{key}' is not JSON-convertible: {e}"
                ))
            })?;
            config_pairs.push((key, value));
        }
    }
    let mut grant_pairs = Vec::new();
    if let Some(g) = &grants {
        for (k, v) in g.iter() {
            let kind: String = k.extract().map_err(|_| {
                PyValueError::new_err(
                    "@cloaca.reactor: grant keys must be strings (http/tcp/fs/env)",
                )
            })?;
            let patterns: Vec<String> = v.extract().map_err(|_| {
                PyValueError::new_err(format!(
                    "@cloaca.reactor: grants['{kind}'] must be a list of strings"
                ))
            })?;
            grant_pairs.push((kind, patterns));
        }
    }
    Ok(Some(cloacina_computation_graph::ReactorConstructorRef {
        from,
        constructor,
        config: config_pairs,
        grants: grant_pairs,
        runtime,
    }))
}

/// `@cloaca.reactor(name=..., accumulators=[...], mode="when_any"|"when_all")`.
///
/// Gives a decorator for a class. The decorator validates the inputs, and
/// sets `NAME`, `ACCUMULATORS` and `REACTION_MODE` on the class. Then it
/// registers a `ReactorRegistration` in the active scoped `Runtime`.
fn reactor_decorator(
    py: Python<'_>,
    name: String,
    accumulators: Vec<String>,
    mode: String,
    member: Option<cloacina_computation_graph::ReactorConstructorRef>,
) -> PyResult<Py<PyAny>> {
    if name.is_empty() {
        return Err(PyValueError::new_err(
            "@cloaca.reactor: 'name' cannot be empty",
        ));
    }
    if accumulators.is_empty() {
        return Err(PyValueError::new_err(
            "@cloaca.reactor: 'accumulators' list cannot be empty",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for acc in &accumulators {
        if !seen.insert(acc.clone()) {
            return Err(PyValueError::new_err(format!(
                "@cloaca.reactor: accumulator '{}' listed more than once",
                acc
            )));
        }
    }
    let reaction_mode = match mode.as_str() {
        "when_any" => ReactionMode::WhenAny,
        "when_all" => ReactionMode::WhenAll,
        other => {
            return Err(PyValueError::new_err(format!(
                "@cloaca.reactor: unknown mode '{}', expected 'when_any' or 'when_all'",
                other
            )));
        }
    };

    // Capture state for the decorator closure.
    let name_clone = name.clone();
    let accumulators_clone = accumulators.clone();

    let decorator = pyo3::types::PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, pyo3::types::PyDict>>|
              -> PyResult<Py<PyAny>> {
            let py = args.py();
            let cls_obj = args.get_item(0)?;

            // Require a class (type). Reject instances / functions to give a clear error.
            let cls = cls_obj.cast::<PyType>().map_err(|_| {
                PyTypeError::new_err(
                    "@cloaca.reactor must be applied to a class (e.g. `class Rx: pass`)",
                )
            })?;

            // Set class attributes — these mirror Rust's `Reactor` trait associated consts.
            cls.setattr("NAME", PyString::new(py, &name_clone))?;
            cls.setattr("ACCUMULATORS", PyList::new(py, &accumulators_clone)?)?;
            cls.setattr("REACTION_MODE", PyString::new(py, reaction_mode.as_str()))?;

            // Register into the active scoped Runtime.
            let rt = current_runtime().ok_or_else(|| {
                PyValueError::new_err(
                    "@cloaca.reactor: no scoped Runtime installed — \
                     decorator must run inside a process or loader thread \
                     that has installed a ScopedRuntime",
                )
            })?;

            let reg_name = name_clone.clone();
            let reg_accs = accumulators_clone.clone();
            let reg_mode = reaction_mode;
            let member = member.clone();
            // CLOACINA-T-1740: a package with a reactor and no task. The load
            // gets the poll functions of its accumulators after the import.
            let files = crate::package_files::imported_files();
            // CLOACINA-T-1741: the accumulators of this package, not those of
            // the same names in another one.
            let scope = crate::registration_scope::current_registration_scope();
            rt.register_reactor(reg_name.clone(), move || {
                let _ = &files;
                // CLOACINA-T-0839: carry the module's authored accumulator kinds
                // (`@cloaca.state_accumulator(capacity=N)` etc.) on the
                // registration, so runtime-walking load paths (packaged Python
                // via the reconciler) spawn the right accumulator runtime
                // instead of defaulting to passthrough. Resolved lazily — by
                // the time anyone calls `get_reactor`, all module decorators
                // have run regardless of declaration order.
                let accumulator_specs = reg_accs
                    .iter()
                    .filter_map(|name| crate::computation_graph::accumulator_of(&scope, name))
                    .map(|areg| {
                        let mut config = areg.config.clone();
                        // state capacity rides the config map (the same key
                        // `state_capacity_from_config` reads host-side).
                        if areg.accumulator_type == "state" {
                            config
                                .entry("capacity".to_string())
                                .or_insert_with(|| areg.capacity.to_string());
                        }
                        cloacina_computation_graph::AccumulatorSpec {
                            name: areg.name,
                            accumulator_type: areg.accumulator_type,
                            config,
                        }
                    })
                    .collect();
                ReactorRegistration {
                    name: reg_name.clone(),
                    accumulator_names: reg_accs.clone(),
                    accumulator_specs,
                    reaction_mode: reg_mode,
                    // `@cloaca.reactor` names no criteria list: every
                    // accumulator (CLOACINA-T-1189).
                    criteria_accumulators: Vec::new(),
                    // CLOACINA-T-1292: the provider member, if the decorator
                    // names one; the scheduler resolves it at load.
                    constructor: member.clone(),
                }
            });

            tracing::debug!(
                "Registered Python reactor: name={} accumulators={:?} mode={}",
                name_clone,
                accumulators_clone,
                reaction_mode.as_str()
            );

            Ok(cls.clone().unbind().into())
        },
    )?;

    Ok(decorator.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_scope::ScopedRuntime;
    use pyo3::ffi::c_str;
    use std::sync::Arc;

    #[test]
    fn reactor_decorator_sets_class_attrs_and_registers() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt.clone()).unwrap();

            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("name", "risk_signals").unwrap();
            kwargs
                .set_item("accumulators", vec!["alpha", "beta"])
                .unwrap();
            kwargs.set_item("mode", "when_any").unwrap();
            let decorator = cloaca_reactor.call((), Some(&kwargs)).unwrap();

            // Build a Python class and apply the decorator.
            py.run(c_str!("class Rx: pass"), None, None).unwrap();
            let cls = py.eval(c_str!("Rx"), None, None).unwrap();
            let decorated = decorator.call1((cls,)).unwrap();

            let name: String = decorated.getattr("NAME").unwrap().extract().unwrap();
            assert_eq!(name, "risk_signals");
            let accs: Vec<String> = decorated
                .getattr("ACCUMULATORS")
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(accs, vec!["alpha", "beta"]);
            let mode: String = decorated
                .getattr("REACTION_MODE")
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(mode, "when_any");

            // Registered in the runtime.
            let reg = rt.get_reactor("risk_signals").expect("reactor registered");
            assert_eq!(reg.name, "risk_signals");
            assert_eq!(reg.accumulator_names, vec!["alpha", "beta"]);
            assert_eq!(reg.reaction_mode, ReactionMode::WhenAny);
        });
    }

    #[test]
    fn reactor_decorator_rejects_empty_name() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt).unwrap();
            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("name", "").unwrap();
            kwargs.set_item("accumulators", vec!["a"]).unwrap();
            let err = cloaca_reactor.call((), Some(&kwargs)).unwrap_err();
            assert!(err.to_string().contains("'name' cannot be empty"));
        });
    }

    #[test]
    fn reactor_decorator_rejects_empty_accumulators() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt).unwrap();
            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("name", "rx").unwrap();
            kwargs
                .set_item("accumulators", Vec::<String>::new())
                .unwrap();
            let err = cloaca_reactor.call((), Some(&kwargs)).unwrap_err();
            assert!(err.to_string().contains("cannot be empty"));
        });
    }

    #[test]
    fn reactor_decorator_rejects_duplicate_accumulators() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt).unwrap();
            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("name", "rx").unwrap();
            kwargs.set_item("accumulators", vec!["a", "a"]).unwrap();
            let err = cloaca_reactor.call((), Some(&kwargs)).unwrap_err();
            assert!(err.to_string().contains("listed more than once"));
        });
    }

    #[test]
    fn reactor_decorator_rejects_unknown_mode() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt).unwrap();
            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("name", "rx").unwrap();
            kwargs.set_item("accumulators", vec!["a"]).unwrap();
            kwargs.set_item("mode", "when_sometimes").unwrap();
            let err = cloaca_reactor.call((), Some(&kwargs)).unwrap_err();
            assert!(err.to_string().contains("unknown mode"));
        });
    }

    /// CLOACINA-T-1224: a positional name gives a subscription; it
    /// registers no reactor.
    #[test]
    fn reactor_with_a_positional_name_gives_a_subscription() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt.clone()).unwrap();
            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();

            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("when", "payload.price > 100").unwrap();
            let sub = cloaca_reactor
                .call(("pricing",), Some(&kwargs))
                .unwrap()
                .cast_into::<PyReactorSubscription>()
                .unwrap();
            assert_eq!(sub.get().decl.reactor, "pricing");
            assert_eq!(sub.get().decl.when.as_deref(), Some("payload.price > 100"));
            assert_eq!(
                sub.repr().unwrap().to_string(),
                "reactor(\"pricing\", when=\"payload.price > 100\")"
            );

            let plain = cloaca_reactor
                .call1(("pricing",))
                .unwrap()
                .cast_into::<PyReactorSubscription>()
                .unwrap();
            assert!(plain.get().decl.when.is_none());
            assert!(rt.reactor_names().is_empty());
        });
    }

    /// CLOACINA-T-1224: the two forms do not mix.
    #[test]
    fn reactor_forms_do_not_mix() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt).unwrap();
            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();

            let with_accs = pyo3::types::PyDict::new(py);
            with_accs.set_item("accumulators", vec!["a"]).unwrap();
            let err = cloaca_reactor
                .call(("pricing",), Some(&with_accs))
                .unwrap_err();
            assert!(err.is_instance_of::<PyTypeError>(py), "{err}");

            let keyword_when = pyo3::types::PyDict::new(py);
            keyword_when.set_item("name", "rx").unwrap();
            keyword_when.set_item("accumulators", vec!["a"]).unwrap();
            keyword_when.set_item("when", "true").unwrap();
            let err = cloaca_reactor.call((), Some(&keyword_when)).unwrap_err();
            assert!(err.is_instance_of::<PyTypeError>(py), "{err}");

            assert!(cloaca_reactor.call0().is_err());
            assert!(cloaca_reactor.call1(("a", "b")).is_err());
            assert!(cloaca_reactor.call1(("",)).is_err());
            let empty_when = pyo3::types::PyDict::new(py);
            empty_when.set_item("when", " ").unwrap();
            assert!(cloaca_reactor.call(("rx",), Some(&empty_when)).is_err());
        });
    }

    #[test]
    fn reactor_decorator_rejects_non_class_target() {
        Python::initialize();
        Python::attach(|py| {
            let rt = Arc::new(cloacina::Runtime::empty());
            let _scope = ScopedRuntime::new(rt).unwrap();
            let cloaca_reactor = wrap_pyfunction!(reactor, py).unwrap();
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item("name", "rx").unwrap();
            kwargs.set_item("accumulators", vec!["a"]).unwrap();
            let decorator = cloaca_reactor.call((), Some(&kwargs)).unwrap();

            let func = py.eval(c_str!("lambda: None"), None, None).unwrap();
            let err = decorator.call1((func,)).unwrap_err();
            assert!(err.to_string().contains("must be applied to a class"));
        });
    }
}
