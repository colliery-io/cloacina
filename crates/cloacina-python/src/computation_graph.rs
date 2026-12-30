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

//! Python bindings for the computation graph.
//!
//! The bindings follow the pattern of `WorkflowBuilder` and `@task`. A graph
//! has one of two forms:
//!
//! 1. **Reactor form**: the graph binds to a `@cloaca.reactor` class.
//!    The entry nodes get the payloads of the accumulators of the reactor.
//!
//!    ```python
//!    @cloaca.reactor(name="market_maker",
//!                    accumulators=["alpha", "beta"],
//!                    mode="when_any")
//!    class MarketMaker: pass
//!
//!    with cloaca.ComputationGraphBuilder("market_maker",
//!        reactor=MarketMaker,
//!        graph={...}) as builder: ...
//!    ```
//!
//! 2. **Trigger-less form**: a workflow task calls the graph through
//!    `@cloaca.task(invokes=...)`. The entry nodes get only the task context.
//!    A node cannot declare accumulator or cache inputs.
//!
//!    ```python
//!    with cloaca.ComputationGraphBuilder("score_transactions",
//!        graph={"score": {}}) as score_graph: ...
//!    ```
//!
//! The old combined form gave `react={...}` to `ComputationGraphBuilder`.
//! Now `ComputationGraphBuilder` refuses `react=` with a `ValueError`: use
//! `reactor=` or no reactor. The example shows the old form, and the `graph`
//! syntax for routes:
//! ```python
//! with cloaca.ComputationGraphBuilder("market_maker",
//!     react={"mode": "when_any", "accumulators": ["alpha", "beta"]},
//!     graph={
//!         "decision": {"inputs": ["alpha", "beta"], "routes": {
//!             "Signal": "signal_handler",
//!             "NoAction": "audit_logger",
//!         }},
//!         "signal_handler": {},
//!         "audit_logger": {},
//!     }
//! ) as builder:
//!
//!     @cloaca.node
//!     def decision(alpha, beta):
//!         if alpha["value"] + beta["estimate"] > 10:
//!             return ("Signal", {"output": alpha["value"] + beta["estimate"]})
//!         return ("NoAction", {"reason": "below threshold"})
//!
//!     @cloaca.node
//!     def signal_handler(signal):
//!         return {"published": True}
//!
//!     @cloaca.node
//!     def audit_logger(reason):
//!         return {"logged": True}
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use once_cell::sync::Lazy;
use pyo3::exceptions::{PyAttributeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyList, PyString, PyTuple};

use cloacina::computation_graph::packaging_bridge::AccumulatorOwner;
use cloacina::computation_graph::types::{GraphError, GraphResult};

use crate::package_files::{PackageFiles, imported_files};
use crate::registration_scope::{
    ImportedPackage, RegistrationScope, current_registration_scope, imported_package,
};

// ---------------------------------------------------------------------------
// Lock order of the registries in this file (CLOACINA-T-1397, CLOACINA-T-1403)
// ---------------------------------------------------------------------------
//
// `NODE_REGISTRY`, `ACTIVE_GRAPH_CONTEXT`, `ACCUMULATOR_REGISTRY` and
// `GRAPH_EXECUTORS` are each the last lock a thread takes:
//
// - A thread that needs the interpreter lock and a registry takes the
//   interpreter lock first. The decorators and `ComputationGraphBuilder` do:
//   Python calls them with the interpreter lock held.
// - A thread that holds a registry lock does not take the interpreter lock
//   and does not call Python. It copies what it needs (an `Arc`, a
//   registration), releases the registry, and then attaches.
// - A thread holds one registry lock at a time.
//
// A value copied out of a registry can be one registration old when it is
// used. That is the same result as a lookup that ran just before the
// registration.

// ---------------------------------------------------------------------------
// Global node registry (scoped by active builder context)
// ---------------------------------------------------------------------------

/// Lock order: see the comment above.
static NODE_REGISTRY: Lazy<Mutex<HashMap<String, Py<PyAny>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static ACTIVE_GRAPH_CONTEXT: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

fn push_graph_context(name: String) {
    let mut ctx = ACTIVE_GRAPH_CONTEXT.lock().unwrap();
    *ctx = Some(name);
}

fn pop_graph_context() {
    let mut ctx = ACTIVE_GRAPH_CONTEXT.lock().unwrap();
    *ctx = None;
}

fn current_graph_context() -> Option<String> {
    ACTIVE_GRAPH_CONTEXT.lock().unwrap().clone()
}

fn register_node(name: String, func: Py<PyAny>) {
    NODE_REGISTRY.lock().unwrap().insert(name, func);
}

fn drain_nodes() -> HashMap<String, Py<PyAny>> {
    let mut registry = NODE_REGISTRY.lock().unwrap();
    std::mem::take(&mut *registry)
}

// ---------------------------------------------------------------------------
// Global accumulator registry
// ---------------------------------------------------------------------------

/// Metadata for a registered Python accumulator.
#[derive(Debug, Clone)]
pub struct PyAccumulatorRegistration {
    /// The name of the accumulator: the `__name__` of the decorated function.
    pub name: String,
    /// The kind of the accumulator: `passthrough`, `stream`, `polling`, `batch` or `state`.
    pub accumulator_type: String, // "passthrough", "stream", "polling", "batch", "state"
    /// The configuration of the accumulator, as string keys and string values from the decorator.
    pub config: HashMap<String, String>,
    /// The capacity of a `state` accumulator. `> 0` sets a bounded buffer,
    /// `< 0` an unbounded buffer, and `0` a write-only sink. The other
    /// accumulator types ignore it and keep the default `0`.
    pub capacity: i32,
}

/// The key of the process-wide Python registries: `(tenant, package, name)`,
/// not the name alone (CLOACINA-T-0921).
///
/// `ComputationGraphBuilder` and the `@cloaca.*_accumulator` decorators run
/// at import time. The loader sets a [`RegistrationScope`] around each
/// package import ([`crate::registration_scope`]). Thus each registration
/// records its tenant and package. Before this key, two tenants with a graph
/// of the same name shared one executor slot, and the last import won.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GraphKey {
    /// The tenant of the registration. `None` when the scope has no tenant.
    pub tenant_id: Option<String>,
    /// The package of the registration. `None` when the scope has no package.
    pub package: Option<String>,
    /// The name of the graph or the accumulator.
    pub name: String,
}

impl GraphKey {
    /// Makes the key of `name` with the tenant and the package of `scope`.
    pub fn new(scope: &RegistrationScope, name: &str) -> Self {
        Self {
            tenant_id: scope.tenant_id.clone(),
            package: scope.package.clone(),
            name: name.to_string(),
        }
    }

    /// Gives the key of this name in the current scope of the thread.
    pub fn current(name: &str) -> Self {
        Self::new(&current_registration_scope(), name)
    }

    fn matches_scope(&self, scope: &RegistrationScope) -> bool {
        self.tenant_id == scope.tenant_id && self.package == scope.package
    }

    fn same_tenant(&self, scope: &RegistrationScope) -> bool {
        self.tenant_id == scope.tenant_id
    }

    /// Gives the key as `tenant::package::name`, for logs.
    /// Without a tenant or a package, the text shows `<untenanted>` or `<unpackaged>`.
    pub fn describe(&self) -> String {
        format!(
            "{}::{}::{}",
            self.tenant_id.as_deref().unwrap_or("<untenanted>"),
            self.package.as_deref().unwrap_or("<unpackaged>"),
            self.name
        )
    }
}

/// Finds the full key of `name` in the current scope of the thread.
///
/// The order is the same as `EndpointRegistry::resolve_key` on the Rust side:
/// 1. The exact `(tenant, package, name)`: the usual path for a package.
/// 2. The same tenant and any package: a tenant that calls its own graph
///    from a thread with a different scope.
/// 3. The unscoped entry: embedded registrations, direct imports and tests.
/// 4. One match by name in any scope, when the thread has no tenant. The
///    agent path uses this: it finds a graph by name, with no scope.
///
/// Two or more matches give `None`. A thread with a tenant never gets the
/// entry of a different tenant.
fn resolve_graph_key<V>(map: &HashMap<GraphKey, V>, name: &str) -> Option<GraphKey> {
    let scope = current_registration_scope();

    let exact = GraphKey::new(&scope, name);
    if map.contains_key(&exact) {
        return Some(exact);
    }

    if scope.tenant_id.is_some() {
        let same_tenant: Vec<&GraphKey> = map
            .keys()
            .filter(|k| k.name == name && k.same_tenant(&scope))
            .collect();
        if same_tenant.len() == 1 {
            return Some(same_tenant[0].clone());
        }
        if same_tenant.len() > 1 {
            return None;
        }
    }

    let unscoped = GraphKey::new(&RegistrationScope::unscoped(), name);
    if map.contains_key(&unscoped) {
        return Some(unscoped);
    }

    // A scoped caller must never fall through to another tenant's entry.
    if scope.tenant_id.is_some() {
        return None;
    }

    let any: Vec<&GraphKey> = map.keys().filter(|k| k.name == name).collect();
    match any.len() {
        1 => Some(any[0].clone()),
        0 => None,
        _ => {
            tracing::warn!(
                graph = %name,
                candidates = ?any.iter().map(|k| k.describe()).collect::<Vec<_>>(),
                "ambiguous graph name across tenants/packages — refusing to guess"
            );
            None
        }
    }
}

/// A registered accumulator.
struct AccumulatorEntry {
    function: Py<PyAny>,
    registration: PyAccumulatorRegistration,
    /// The package whose import registered it (CLOACINA-T-1741). `None` in
    /// embedded use.
    owner: Option<ImportedPackage>,
    /// The files of the package, as in [`PythonGraphExecutor`].
    files: Option<Weak<PackageFiles>>,
}

/// Each accumulator by graph key.
type AccumulatorEntries = HashMap<GraphKey, AccumulatorEntry>;

/// Lock order: see the top of this file.
static ACCUMULATOR_REGISTRY: Lazy<Mutex<AccumulatorEntries>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn register_accumulator(name: String, func: Py<PyAny>, reg: PyAccumulatorRegistration) {
    let key = GraphKey::current(&name);
    let entry = AccumulatorEntry {
        function: func,
        registration: reg,
        owner: imported_package(),
        files: imported_files().as_ref().map(Arc::downgrade),
    };
    let mut registry = ACCUMULATOR_REGISTRY.lock().unwrap();
    // An earlier version of a graph package with another module name has
    // another key. Its accumulator is not that of the package now.
    let earlier = registry
        .iter()
        .find(|(k, e)| {
            k.name == name
                && **k != key
                && e.owner
                    .as_ref()
                    .is_some_and(|o| entry.owner.as_ref().is_some_and(|n| o.same_package(n)))
        })
        .map(|(k, _)| k.clone());
    let replaced = (
        earlier.and_then(|k| registry.remove(&k)),
        registry.insert(key, entry),
    );
    drop(registry);
    // They hold Python functions: dropped after the registry is released.
    drop(replaced);
}

/// Gives the accumulators of the current scope of the thread, and the
/// unscoped accumulators for embedded use and tests. A thread with no scope
/// gets all accumulators. A caller with a tenant scope does not see the
/// accumulators of a different tenant (CLOACINA-T-0921).
pub fn get_registered_accumulators() -> Vec<PyAccumulatorRegistration> {
    let scope = current_registration_scope();
    ACCUMULATOR_REGISTRY
        .lock()
        .unwrap()
        .iter()
        .filter(|(key, _)| {
            if scope.is_unscoped() {
                true
            } else {
                key.matches_scope(&scope) || (key.tenant_id.is_none() && key.package.is_none())
            }
        })
        .map(|(_, entry)| entry.registration.clone())
        .collect()
}

/// Gives the accumulator `name` of `scope`, else the unscoped one of that name.
/// With no scope, it gives the one that the name finds in any scope.
pub(crate) fn accumulator_of(
    scope: &RegistrationScope,
    name: &str,
) -> Option<PyAccumulatorRegistration> {
    let registry = ACCUMULATOR_REGISTRY.lock().unwrap();
    let entry = if scope.is_unscoped() {
        registry.get(&resolve_graph_key(&registry, name)?)
    } else {
        registry
            .get(&GraphKey::new(scope, name))
            .or_else(|| registry.get(&GraphKey::new(&RegistrationScope::unscoped(), name)))
    };
    entry.map(|entry| entry.registration.clone())
}

/// Gives each registered accumulator, in all scopes. Use it for diagnostics
/// only.
pub fn get_all_registered_accumulators() -> Vec<(GraphKey, PyAccumulatorRegistration)> {
    ACCUMULATOR_REGISTRY
        .lock()
        .unwrap()
        .iter()
        .map(|(key, entry)| (key.clone(), entry.registration.clone()))
        .collect()
}

/// Removes and gives all registered accumulators. Tests use it to reset the
/// registry.
pub fn drain_accumulators() -> HashMap<GraphKey, (Py<PyAny>, PyAccumulatorRegistration)> {
    let mut registry = ACCUMULATOR_REGISTRY.lock().unwrap();
    std::mem::take(&mut *registry)
        .into_iter()
        .map(|(key, entry)| (key, (entry.function, entry.registration)))
        .collect()
}

/// Finds the accumulator `name` that `owner` loads (CLOACINA-T-1741).
///
/// For a package, it is the one that the import of that package registered,
/// else one that no package registered. The accumulator of another package or
/// another tenant never matches. With no package, the name decides.
fn owned_accumulator<'a>(
    registry: &'a AccumulatorEntries,
    owner: AccumulatorOwner<'_>,
    name: &str,
) -> Option<&'a AccumulatorEntry> {
    let Some(package) = owner.package else {
        return registry.get(&resolve_graph_key(registry, name)?);
    };
    // The load of a package gives the public tenant this name.
    let tenant = owner.tenant_id.unwrap_or("public");
    let of_name = || registry.iter().filter(|(key, _)| key.name == name);
    of_name()
        .find(|(_, entry)| {
            entry
                .owner
                .as_ref()
                .is_some_and(|o| o.tenant_id == tenant && o.package == package)
        })
        .or_else(|| of_name().find(|(_, entry)| entry.owner.is_none()))
        .map(|(_, entry)| entry)
}

/// Gives the poll closure of a polling accumulator in a package
/// (CLOACINA-T-0896).
///
/// The function finds the registered Python poll function by its owner and its
/// name. It wraps the function, and the polling runtime of the package calls
/// the closure at each interval. The poll function is in the same process, because the
/// reconciler imports the module in the server. Thus no FFI is necessary.
/// The closure takes the interpreter lock itself. Cloacina runs it under
/// `spawn_blocking`, as `PythonTriggerWrapper` does for Python poll triggers.
fn resolve_poll_closure(
    owner: AccumulatorOwner<'_>,
    name: &str,
) -> Option<cloacina::computation_graph::packaging_bridge::PollClosure> {
    // The interpreter lock first, then the registry: a decorator registers
    // an accumulator in that order, so the other order can stop both threads
    // (CLOACINA-T-1397).
    let (function, files) = Python::attach(|py| {
        let registry = ACCUMULATOR_REGISTRY.lock().unwrap();
        let entry = owned_accumulator(&registry, owner, name)?;
        (entry.registration.accumulator_type == "polling").then(|| {
            let files = entry.files.as_ref().and_then(Weak::upgrade);
            (entry.function.clone_ref(py), files)
        })
    })?;
    let name = name.to_string();
    Some(std::sync::Arc::new(move || -> Option<Vec<u8>> {
        // CLOACINA-T-1740: the closure holds the files of the package.
        let _ = &files;
        Python::attach(|py| {
            let result = match function.call0(py) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("polling accumulator '{}' poll raised: {}", name, e);
                    return None;
                }
            };
            // `None` from the poll fn means "no change this tick" — skip.
            if result.is_none(py) {
                return None;
            }
            match pythonize::depythonize::<serde_json::Value>(result.bind(py)) {
                Ok(val) => serde_json::to_vec(&val).ok(),
                Err(e) => {
                    tracing::warn!(
                        "polling accumulator '{}' returned a non-JSON value: {}",
                        name,
                        e
                    );
                    None
                }
            }
        })
    }))
}

/// Installs the resolver of poll closures in the packaging bridge of the
/// computation graph (CLOACINA-T-0896).
///
/// A second call has no effect: the `OnceLock` of the bridge keeps the first
/// resolver. `register_authoring` calls it once. Thus the pip wheel and the `cloaca`
/// module of the server both connect the polling accumulators of packages.
pub(crate) fn install_polling_accumulator_builder() {
    cloacina::computation_graph::packaging_bridge::register_polling_accumulator_builder_in(
        Box::new(resolve_poll_closure),
    );
}

// ---------------------------------------------------------------------------
// @cloaca.passthrough_accumulator decorator
// ---------------------------------------------------------------------------

/// The `@cloaca.passthrough_accumulator` decorator.
///
/// It registers a function as a passthrough accumulator. Each event goes to
/// the output, with no buffer.
///
/// # Errors
///
/// Returns an error when the function has no `__name__`, or when its `__name__` is not a string.
#[pyfunction]
#[pyo3(name = "passthrough_accumulator")]
pub fn passthrough_accumulator_decorator(py: Python<'_>, func: Py<PyAny>) -> PyResult<Py<PyAny>> {
    let func_name: String = func.getattr(py, "__name__")?.extract(py)?;
    let reg = PyAccumulatorRegistration {
        name: func_name.clone(),
        accumulator_type: "passthrough".to_string(),
        config: HashMap::new(),
        capacity: 0,
    };
    register_accumulator(func_name, func.clone_ref(py), reg);
    Ok(func)
}

// ---------------------------------------------------------------------------
// @cloaca.stream_accumulator(type=..., topic=...) decorator
// ---------------------------------------------------------------------------

/// Makes the `@cloaca.stream_accumulator(type=..., topic=...)` decorator.
///
/// The decorator registers the function with the stream configuration.
/// `provider` (`name[@version]`) and `constructor` name the constructor
/// provider in the package that gives the stream source of the graph
/// (CLOACINA-T-1218). They go into the accumulator configuration, under the
/// keys that the packaging bridge reads.
///
/// # Errors
///
/// Returns an error when Python cannot make the decorator function. The decorator raises an error
/// when the function has no `__name__`.
#[pyfunction]
#[pyo3(
    name = "stream_accumulator",
    signature = (*, r#type, topic, group=None, provider=None, constructor=None)
)]
pub fn stream_accumulator_decorator(
    py: Python<'_>,
    r#type: String,
    topic: String,
    group: Option<String>,
    provider: Option<String>,
    constructor: Option<String>,
) -> PyResult<Py<PyAny>> {
    let config_type = r#type;
    let config_topic = topic;
    let config_group = group;

    // Return a decorator function
    let decorator = PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let _py = args.py();
            let func = args.get_item(0)?;
            let func_name: String = func.getattr("__name__")?.extract()?;

            let mut config = HashMap::new();
            config.insert("type".to_string(), config_type.clone());
            config.insert("topic".to_string(), config_topic.clone());
            if let Some(ref g) = config_group {
                config.insert("group".to_string(), g.clone());
            }
            if let Some(ref p) = provider {
                config.insert("provider".to_string(), p.clone());
            }
            if let Some(ref c) = constructor {
                config.insert("constructor".to_string(), c.clone());
            }

            let reg = PyAccumulatorRegistration {
                name: func_name.clone(),
                accumulator_type: "stream".to_string(),
                config,
                capacity: 0,
            };
            register_accumulator(func_name, func.clone().unbind(), reg);
            Ok(func.clone().unbind())
        },
    )?;

    Ok(decorator.into())
}

// ---------------------------------------------------------------------------
// @cloaca.polling_accumulator(interval=...) decorator
// ---------------------------------------------------------------------------

/// Makes the `@cloaca.polling_accumulator(interval=...)` decorator.
///
/// # Errors
///
/// Returns an error when Python cannot make the decorator function. The decorator raises an error
/// when the function has no `__name__`.
#[pyfunction]
#[pyo3(name = "polling_accumulator", signature = (*, interval))]
pub fn polling_accumulator_decorator(py: Python<'_>, interval: String) -> PyResult<Py<PyAny>> {
    let config_interval = interval;

    let decorator = PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let _py = args.py();
            let func = args.get_item(0)?;
            let func_name: String = func.getattr("__name__")?.extract()?;

            let mut config = HashMap::new();
            config.insert("interval".to_string(), config_interval.clone());

            let reg = PyAccumulatorRegistration {
                name: func_name.clone(),
                accumulator_type: "polling".to_string(),
                config,
                capacity: 0,
            };
            register_accumulator(func_name, func.clone().unbind(), reg);
            Ok(func.clone().unbind())
        },
    )?;

    Ok(decorator.into())
}

// ---------------------------------------------------------------------------
// @cloaca.batch_accumulator(flush_interval=..., max_buffer_size=...) decorator
// ---------------------------------------------------------------------------

/// Makes the `@cloaca.batch_accumulator(flush_interval=..., max_buffer_size=...)`
/// decorator.
///
/// # Errors
///
/// Returns an error when Python cannot make the decorator function. The decorator raises an error
/// when the function has no `__name__`.
#[pyfunction]
#[pyo3(name = "batch_accumulator", signature = (*, flush_interval, max_buffer_size=None))]
pub fn batch_accumulator_decorator(
    py: Python<'_>,
    flush_interval: String,
    max_buffer_size: Option<usize>,
) -> PyResult<Py<PyAny>> {
    let config_interval = flush_interval;
    let config_max = max_buffer_size;

    let decorator = PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let _py = args.py();
            let func = args.get_item(0)?;
            let func_name: String = func.getattr("__name__")?.extract()?;

            let mut config = HashMap::new();
            config.insert("flush_interval".to_string(), config_interval.clone());
            if let Some(max) = config_max {
                config.insert("max_buffer_size".to_string(), max.to_string());
            }

            let reg = PyAccumulatorRegistration {
                name: func_name.clone(),
                accumulator_type: "batch".to_string(),
                config,
                capacity: 0,
            };
            register_accumulator(func_name, func.clone().unbind(), reg);
            Ok(func.clone().unbind())
        },
    )?;

    Ok(decorator.into())
}

// ---------------------------------------------------------------------------
// @cloaca.state_accumulator(capacity=N) decorator
// ---------------------------------------------------------------------------

/// Makes the `@cloaca.state_accumulator(capacity=N)` decorator.
///
/// The decorator registers a function as a *state* accumulator. A state
/// accumulator keeps its values in a `VecDeque` and writes them to the DAL
/// at each write. It sends the full list back as the boundary, so a graph
/// can feed its output back to its input. It is the Python form of the Rust
/// `#[state_accumulator(capacity=…)]`.
///
/// The values of `capacity` (see `StateAccumulator` in the `cloacina` crate):
/// - `> 0`: bounded. At capacity, the accumulator removes the oldest value.
/// - `< 0`: unbounded. The buffer has no limit.
/// - `0`: a write-only sink. The accumulator sends no history back.
///
/// # Errors
///
/// Returns an error when Python cannot make the decorator function. The decorator raises an error
/// when the function has no `__name__`.
#[pyfunction]
#[pyo3(name = "state_accumulator", signature = (*, capacity))]
pub fn state_accumulator_decorator(py: Python<'_>, capacity: i32) -> PyResult<Py<PyAny>> {
    let config_capacity = capacity;

    let decorator = PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let _py = args.py();
            let func = args.get_item(0)?;
            let func_name: String = func.getattr("__name__")?.extract()?;

            // Mirror capacity into config too, so it survives the
            // String-keyed config map used at the FFI/override boundary.
            let mut config = HashMap::new();
            config.insert("capacity".to_string(), config_capacity.to_string());

            let reg = PyAccumulatorRegistration {
                name: func_name.clone(),
                accumulator_type: "state".to_string(),
                config,
                capacity: config_capacity,
            };
            register_accumulator(func_name, func.clone().unbind(), reg);
            Ok(func.clone().unbind())
        },
    )?;

    Ok(decorator.into())
}

// ---------------------------------------------------------------------------
// Topology types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PyNodeDecl {
    name: String,
    /// The position of the node in the `graph` dict. A node gets the outputs
    /// of its upstream nodes in this order (CLOACINA-T-1217).
    position: usize,
    cache_inputs: Vec<String>,
    edge: PyEdgeDecl,
}

#[derive(Debug, Clone)]
enum PyEdgeDecl {
    Linear { target: String },
    Routing { variants: Vec<(String, String)> },
    Terminal,
}

// ---------------------------------------------------------------------------
// @cloaca.node decorator
// ---------------------------------------------------------------------------

/// The `@cloaca.node` decorator.
///
/// It registers a function as a node of the current `ComputationGraphBuilder`
/// block. It gives back the function with no change.
///
/// # Errors
///
/// Returns a `ValueError` when no `ComputationGraphBuilder` block is open.
/// Returns an error when the function has no `__name__`.
#[pyfunction]
pub fn node(py: Python<'_>, func: Py<PyAny>) -> PyResult<Py<PyAny>> {
    let _ctx = current_graph_context().ok_or_else(|| {
        PyValueError::new_err(
            "@cloaca.node must be used inside a ComputationGraphBuilder context manager",
        )
    })?;

    let func_name: String = func.getattr(py, "__name__")?.extract(py)?;
    register_node(func_name, func.clone_ref(py));

    // Return the function unchanged (transparent decorator)
    Ok(func)
}

// ---------------------------------------------------------------------------
// ComputationGraphBuilder context manager
// ---------------------------------------------------------------------------

/// The `ComputationGraphBuilder` context manager of Python.
/// It holds the name, the reactor and the node declarations of one computation graph.
#[pyclass(name = "ComputationGraphBuilder")]
pub struct PyComputationGraphBuilder {
    name: String,
    /// The reactor of the graph. `None` means a trigger-less graph.
    reactor_binding: Option<ReactorBinding>,
    nodes_decl: Vec<PyNodeDecl>,
}

#[derive(Debug, Clone)]
struct ReactorBinding {
    name: String,
    accumulators: Vec<String>,
    /// `"when_any"` | `"when_all"`.
    mode: String,
}

#[pymethods]
impl PyComputationGraphBuilder {
    /// Creates a `ComputationGraphBuilder` for the graph `name`, with the topology `graph` and an
    /// optional `reactor`
    /// class.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the call gives `react`. The method refuses that old form.
    /// Returns an error when `reactor` is not a `@cloaca.reactor` class, or when `graph` is not a
    /// valid topology.
    /// Returns an error when a `next` or `routes` target is not a node of the topology.
    #[new]
    #[pyo3(signature = (name, *, graph, reactor = None, react = None))]
    pub fn new(
        _py: Python<'_>,
        name: &str,
        graph: &Bound<'_, PyDict>,
        reactor: Option<&Bound<'_, PyAny>>,
        react: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        // Hard-break migration: bundled `react={...}` form is gone — point users
        // at COLLIERY-I-0100 with a clear error.
        if react.is_some() {
            return Err(PyValueError::new_err(
                "ComputationGraphBuilder no longer accepts the bundled `react={...}` kwarg. \
                 Declare a `@cloaca.reactor` class and pass `reactor=YourReactor`, \
                 or omit `reactor` entirely for a trigger-less graph invoked by \
                 `@cloaca.task(invokes=...)`. See initiative CLOACI-I-0101.",
            ));
        }

        let reactor_binding = match reactor {
            None => None,
            Some(r) => Some(extract_reactor_binding(r)?),
        };

        let nodes_decl = parse_graph_dict(graph)?;
        check_edge_targets(name, &nodes_decl)?;

        Ok(PyComputationGraphBuilder {
            name: name.to_string(),
            reactor_binding,
            nodes_decl,
        })
    }

    /// The declared name of the graph.
    ///
    /// It is the Python form of the Rust `Graph::NAME`. Thus
    /// `@cloaca.task(invokes=...)` can take this object as the graph.
    #[getter]
    #[allow(non_snake_case)]
    pub fn NAME(&self) -> String {
        self.name.clone()
    }

    /// Starts the `with` block. The `@cloaca.node` decorators in the block
    /// register their nodes for this graph.
    pub fn __enter__(slf: PyRef<Self>) -> PyRef<Self> {
        push_graph_context(slf.name.clone());
        slf
    }

    /// Ends the `with` block.
    ///
    /// It checks the nodes against the topology, then builds and registers
    /// the executor of the graph.
    ///
    /// # Errors
    ///
    /// Returns an `AttributeError` when a node of the topology has no `@cloaca.node` function.
    /// Returns a `ValueError` when a `@cloaca.node` function is not in the topology.
    /// Returns a `ValueError` when a cache input does not match the reactor, or when a graph with
    /// no reactor has cache inputs.
    pub fn __exit__(
        &self,
        py: Python,
        _exc_type: Option<&Bound<PyAny>>,
        _exc_value: Option<&Bound<PyAny>>,
        _traceback: Option<&Bound<PyAny>>,
    ) -> PyResult<bool> {
        pop_graph_context();

        let registered_nodes = drain_nodes();

        // Validate: every node in topology must have a registered function
        for decl in &self.nodes_decl {
            if !registered_nodes.contains_key(&decl.name) {
                return Err(PyAttributeError::new_err(format!(
                    "computation graph '{}' topology references node '{}' but no @cloaca.node function with that name was defined",
                    self.name, decl.name
                )));
            }
        }

        // Validate: every registered function must appear in topology
        for fn_name in registered_nodes.keys() {
            if !self.nodes_decl.iter().any(|d| d.name == *fn_name) {
                return Err(PyValueError::new_err(format!(
                    "function '{}' was decorated with @cloaca.node but does not appear in the graph topology",
                    fn_name
                )));
            }
        }

        // Trigger-less entry contract: in trigger-less form, no node may
        // declare cache `inputs=[...]` — those inputs only exist when a
        // reactor is feeding the graph. Trigger-less graphs receive their
        // input via the task `Context` passed by `@cloaca.task(invokes=...)`.
        if self.reactor_binding.is_none() {
            for decl in &self.nodes_decl {
                if !decl.cache_inputs.is_empty() {
                    return Err(PyValueError::new_err(format!(
                        "trigger-less computation graph '{}': node '{}' declares cache \
                         inputs={:?}, but trigger-less graphs have no accumulator inputs. \
                         Either remove the inputs (graph receives data through the task \
                         context) or bind a reactor with `reactor=YourReactor`.",
                        self.name, decl.name, decl.cache_inputs
                    )));
                }
            }
        } else if let Some(ref binding) = self.reactor_binding {
            // Split-form sanity: every cache input declared by a node must be
            // one of the reactor's accumulators. Catches typos at registration
            // time rather than producing silent `None`s at execution time.
            for decl in &self.nodes_decl {
                for input in &decl.cache_inputs {
                    if !binding.accumulators.contains(input) {
                        return Err(PyValueError::new_err(format!(
                            "computation graph '{}': node '{}' references cache input \
                             '{}' which is not in reactor '{}' accumulators {:?}",
                            self.name, decl.name, input, binding.name, binding.accumulators
                        )));
                    }
                }
            }
        }

        // Build the executor
        let node_map: HashMap<String, PyNodeDecl> = self
            .nodes_decl
            .iter()
            .cloned()
            .map(|n| (n.name.clone(), n))
            .collect();
        let execution_order = compute_execution_order(&self.nodes_decl);

        let (react_mode, accumulators, reactor_name) = match &self.reactor_binding {
            Some(b) => (b.mode.clone(), b.accumulators.clone(), Some(b.name.clone())),
            None => (String::new(), Vec::new(), None),
        };

        let executor = PythonGraphExecutor {
            name: self.name.clone(),
            node_functions: registered_nodes,
            node_map,
            execution_order,
            react_mode,
            accumulators,
            has_reactor: self.reactor_binding.is_some(),
            reactor_name,
            files: imported_files().as_ref().map(Arc::downgrade),
        };

        // Register the executor globally (similar to workflow registration)
        register_graph_executor(self.name.clone(), executor, py)?;
        crate::dropped_graphs::declared(&self.name, self.reactor_binding.is_some());

        Ok(false)
    }

    /// Gives the string form of the `ComputationGraphBuilder`, with its name and its count of
    /// nodes.
    pub fn __repr__(&self) -> String {
        format!(
            "ComputationGraphBuilder(name='{}', nodes={})",
            self.name,
            self.nodes_decl.len()
        )
    }

    /// Runs the computation graph on the given input cache.
    ///
    /// `inputs` is a dict from each source name to its data. The method
    /// gives the output of the last terminal node, or `None`. Call it after
    /// the `with` block ends.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the graph has no executor yet. Returns an error when a key of
    /// `inputs` is not a string.
    /// Returns an error when the execution fails, as for `PythonGraphExecutor::execute_sync`.
    pub fn execute(&self, py: Python<'_>, inputs: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
        let executor = get_graph_executor(&self.name).ok_or_else(|| {
            PyValueError::new_err(format!(
                "graph '{}' not built yet — call execute after the 'with' block exits",
                self.name
            ))
        })?;

        // Convert Python dict inputs → HashMap<String, PyObject>
        let mut cache: HashMap<String, Py<PyAny>> = HashMap::new();
        for (key, value) in inputs.iter() {
            let key_str: String = key.extract()?;
            cache.insert(key_str, value.unbind());
        }

        // Execute synchronously (this is a simplified path for tutorials)
        let result = executor.execute_sync(py, &cache)?;
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// Graph executor
// ---------------------------------------------------------------------------

/// The process-wide registry of graph executors, by `(tenant, package, name)`
/// (CLOACINA-T-0921). With a key of the name alone, two graphs of the same name
/// in two tenants shared one slot, and the last import won.
///
/// Lock order: see the top of this file. The registry keeps each executor in
/// an `Arc`, so a lookup copies it with no interpreter lock. The `Clone` of
/// [`PythonGraphExecutor`] takes the interpreter lock. Thus it must not run
/// while a thread holds this registry (CLOACINA-T-1403).
static GRAPH_EXECUTORS: Lazy<Mutex<HashMap<GraphKey, Arc<PythonGraphExecutor>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn register_graph_executor(
    name: String,
    executor: PythonGraphExecutor,
    _py: Python<'_>,
) -> PyResult<()> {
    let key = GraphKey::current(&name);
    tracing::debug!(graph = %key.describe(), "registering Python graph executor");
    let replaced = GRAPH_EXECUTORS
        .lock()
        .unwrap()
        .insert(key, Arc::new(executor));
    // The executor this one replaces holds Python functions: it is dropped
    // here, after the registry is released.
    drop(replaced);
    Ok(())
}

/// Removes the executor that an earlier import of this package registered for
/// `name`. Then an import that declares no such graph finds none, and not the
/// graph of the earlier version (CLOACINA-T-1645). A loaded graph keeps its
/// own executor.
pub(crate) fn forget_graph_executor(name: &str) {
    let forgotten = GRAPH_EXECUTORS
        .lock()
        .unwrap()
        .remove(&GraphKey::current(name));
    // Dropped after the registry is released, as in `register_graph_executor`.
    drop(forgotten);
}

/// Gives a registered graph executor by name, in the current
/// [`RegistrationScope`] of the thread. Tests, reactors and agents use it.
pub fn get_graph_executor(name: &str) -> Option<Arc<PythonGraphExecutor>> {
    let registry = GRAPH_EXECUTORS.lock().unwrap();
    let key = resolve_graph_key(&registry, name)?;
    registry.get(&key).cloned()
}

/// Gives a registered graph executor by its full `(tenant, package, name)`
/// key. The scope of the thread has no effect.
pub fn get_graph_executor_by_key(key: &GraphKey) -> Option<Arc<PythonGraphExecutor>> {
    GRAPH_EXECUTORS.lock().unwrap().get(key).cloned()
}

/// Gives the key of each registered graph executor, for diagnostics and
/// tests.
pub fn registered_graph_keys() -> Vec<GraphKey> {
    GRAPH_EXECUTORS.lock().unwrap().keys().cloned().collect()
}

/// The executor of one Python computation graph.
/// It holds the node functions, the topology and the reactor data of the graph.
#[pyclass(from_py_object)]
pub struct PythonGraphExecutor {
    /// The name of the graph.
    pub name: String,
    node_functions: HashMap<String, Py<PyAny>>,
    node_map: HashMap<String, PyNodeDecl>,
    execution_order: Vec<String>,
    react_mode: String,
    accumulators: Vec<String>,
    /// `true` when the graph has a reactor. A trigger-less graph (`false`)
    /// gives no `ComputationGraphDeclaration`.
    pub has_reactor: bool,
    /// The reactor name from the `@cloaca.reactor` class. It goes into
    /// `ComputationGraphDeclaration.reactor_name`. Thus two packages that
    /// declare the same reactor share one runtime instance (CLOACINA-T-0544 M5, fan-out
    /// across packages).
    pub reactor_name: Option<String>,
    /// The files of the package, for the imports of the nodes
    /// (CLOACINA-T-1740). The registry of executors keeps a graph after its
    /// unload, so an executor does not hold them. The task or the reactor that
    /// runs the graph does.
    files: Option<Weak<PackageFiles>>,
}

// SAFETY: All PyObject access goes through Python::with_gil() inside spawn_blocking.
unsafe impl Send for PythonGraphExecutor {}
unsafe impl Sync for PythonGraphExecutor {}

impl Clone for PythonGraphExecutor {
    fn clone(&self) -> Self {
        Python::attach(|py| Self {
            name: self.name.clone(),
            node_functions: self
                .node_functions
                .iter()
                .map(|(k, v)| (k.clone(), v.clone_ref(py)))
                .collect(),
            node_map: self.node_map.clone(),
            execution_order: self.execution_order.clone(),
            react_mode: self.react_mode.clone(),
            accumulators: self.accumulators.clone(),
            has_reactor: self.has_reactor,
            reactor_name: self.reactor_name.clone(),
            files: self.files.clone(),
        })
    }
}

impl PythonGraphExecutor {
    /// The files of the package. `None` when they do not exist now, or are not ours.
    fn files(&self) -> Option<Arc<PackageFiles>> {
        self.files.as_ref()?.upgrade()
    }

    /// Runs the graph on the calling thread, with dict inputs from Python.
    ///
    /// `ComputationGraphBuilder.execute()` calls it, for tutorials. It gives
    /// the output of the last terminal node, or `None`.
    ///
    /// # Errors
    ///
    /// Returns an error when an input cannot become JSON.
    /// Returns a `ValueError` when a node fails, or when the result cannot become a Python object.
    pub fn execute_sync(
        &self,
        py: Python<'_>,
        inputs: &HashMap<String, Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        // Convert PyObject inputs to serde_json::Value for the executor
        let mut cache_values: HashMap<String, serde_json::Value> = HashMap::new();
        for (name, obj) in inputs {
            let val = pythonize::depythonize::<serde_json::Value>(obj.bind(py))?;
            cache_values.insert(name.clone(), val);
        }

        let terminals = self
            .run_nodes(py, &cache_values, None)
            .map_err(|e| PyValueError::new_err(format!("graph execution failed: {}", e)))?;
        match terminals.last() {
            Some((_, json_val)) => {
                let py_obj = pythonize::pythonize(py, json_val).map_err(|e| {
                    PyValueError::new_err(format!("result conversion failed: {}", e))
                })?;
                Ok(py_obj.unbind())
            }
            None => Ok(py.None()),
        }
    }

    /// Runs the graph on the given input cache. This is the reactor path.
    pub async fn execute(
        &self,
        cache: &cloacina::computation_graph::types::InputCache,
    ) -> GraphResult {
        let executor = self.clone();

        // Deserialize cache inputs. Boundary frames are bincode(Vec<u8>) of
        // raw JSON (passthrough events AND — since CLOACINA-T-0842 — state
        // windows). The old `cache.get::<serde_json::Value>` could NEVER
        // decode either shape (`Value` can't deserialize from bincode —
        // deserialize_any), so node inputs were silently empty; decode the
        // real wire shape.
        let mut cache_values: HashMap<String, serde_json::Value> = HashMap::new();
        for acc_name in &executor.accumulators {
            if let Some(Ok(json_bytes)) = cache.get::<Vec<u8>>(acc_name)
                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&json_bytes)
            {
                cache_values.insert(acc_name.clone(), val);
            }
        }

        let files = self.files();
        let result = tokio::task::spawn_blocking(move || {
            let _files = files;
            Python::attach(|py| executor.run_nodes(py, &cache_values, None))
        })
        .await;

        match result {
            Ok(Ok(terminals)) => {
                // Each terminal output is JSON: the fire record of the
                // reactor keeps it, as for a Rust graph.
                let outputs_json: Vec<serde_json::Value> =
                    terminals.into_iter().map(|(_, value)| value).collect();
                let outputs = outputs_json
                    .iter()
                    .map(|value| Box::new(value.clone()) as Box<dyn std::any::Any + Send>)
                    .collect();
                GraphResult::completed_with_json(outputs, outputs_json)
            }
            Ok(Err(e)) => GraphResult::error(e),
            Err(join_err) => GraphResult::error(GraphError::NodeExecution(format!(
                "graph execution panicked: {}",
                join_err
            ))),
        }
    }

    /// Runs a trigger-less graph with a Python `Context` object.
    ///
    /// A root node has no upstream edges and no cache inputs. Each root node
    /// gets the context as its only argument. Each downstream node gets the
    /// output of its upstream node. The method gives `(terminal_name, value)`
    /// pairs, in the order in which the terminals fired. Thus a skipped
    /// routing branch gives no pair. The task wrapper puts each pair into the
    /// task context under the name of its terminal node.
    ///
    /// # Errors
    ///
    /// Returns a `GraphError` when a node fails, or when the blocking task panics.
    pub async fn execute_trigger_less(
        &self,
        ctx: Py<PyAny>,
    ) -> Result<Vec<(String, serde_json::Value)>, GraphError> {
        let executor = self.clone();
        let files = self.files();
        match tokio::task::spawn_blocking(move || {
            let _files = files;
            Python::attach(|py| executor.run_nodes(py, &HashMap::new(), Some(&ctx)))
        })
        .await
        {
            Ok(Ok(pairs)) => Ok(pairs),
            Ok(Err(e)) => Err(e),
            Err(join_err) => Err(GraphError::NodeExecution(format!(
                "trigger-less graph execution panicked: {}",
                join_err
            ))),
        }
    }
}

/// Gives the kind and the configuration of the accumulator `name` of the
/// Python graph `graph_name`.
///
/// 1. The manifest entry (`[[metadata.accumulators]]`), if there is one.
/// 2. Else the kind and configuration from its decorator, in the scope of
///    the graph or unscoped. Thus a `@cloaca.stream_accumulator` with
///    `provider=` needs no manifest entry (CLOACINA-T-1218).
/// 3. Else a passthrough accumulator.
pub(crate) fn graph_accumulator_kind(
    graph_name: &str,
    name: &str,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
) -> (String, HashMap<String, String>) {
    if let Some(cfg) = accumulator_overrides.iter().find(|a| a.name == name) {
        return (cfg.accumulator_type.clone(), cfg.config.clone());
    }
    let graph_key = resolve_graph_key(&GRAPH_EXECUTORS.lock().unwrap(), graph_name);
    let registry = ACCUMULATOR_REGISTRY.lock().unwrap();
    let scoped = graph_key.and_then(|key| {
        registry.get(&GraphKey {
            tenant_id: key.tenant_id,
            package: key.package,
            name: name.to_string(),
        })
    });
    let decorated = scoped
        .or_else(|| registry.get(&GraphKey::new(&RegistrationScope::unscoped(), name)))
        .map(|entry| entry.registration.clone());
    match decorated {
        Some(reg) => {
            let mut config = reg.config;
            if reg.accumulator_type == "state" {
                config
                    .entry("capacity".to_string())
                    .or_insert_with(|| reg.capacity.to_string());
            }
            (reg.accumulator_type, config)
        }
        None => ("passthrough".to_string(), HashMap::new()),
    }
}

/// Builds a
/// [`ComputationGraphDeclaration`](cloacina::computation_graph::scheduler::ComputationGraphDeclaration)
/// from a registered Python graph executor.
///
/// The declaration connects the Python graph (the decorators and
/// `ComputationGraphBuilder`) to the Rust `ComputationGraphScheduler`. It
/// wraps the Python executor in a `CompiledGraphFn`. A trigger-less graph
/// gives `None`.
pub fn build_python_graph_declaration(
    graph_name: &str,
    tenant_id: Option<String>,
    accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
) -> Option<cloacina::computation_graph::scheduler::ComputationGraphDeclaration> {
    use cloacina::computation_graph::packaging_bridge::{
        PassthroughAccumulatorFactory, ProviderStreamAccumulatorFactory, StateAccumulatorFactory,
    };
    use cloacina::computation_graph::scheduler::{
        AccumulatorDeclaration, ComputationGraphDeclaration, ReactorDeclaration,
    };
    use cloacina::reactor::runtime::{InputStrategy, ReactionMode};
    use cloacina_computation_graph::InputCache;

    let executor = get_graph_executor(graph_name)?;

    // Trigger-less graphs aren't reactor-driven and therefore have no
    // ComputationGraphDeclaration to publish. Callers that need the graph
    // (e.g. a `@cloaca.task(invokes=...)` body) look it up through
    // `get_graph_executor` directly.
    if !executor.has_reactor {
        return None;
    }

    let criteria = match executor.react_mode.as_str() {
        "when_all" => ReactionMode::WhenAll,
        _ => ReactionMode::WhenAny,
    };

    let accumulator_names = executor.accumulators.clone();
    let reactor_name = executor.reactor_name.clone();

    // Capture the node/edge topology before `executor` is moved into the
    // graph_fn closure, so the health API can render this Python CG's DAG
    // the same way Rust CGs do. (CLOACINA-T-0673)
    let topology = Some(python_graph_topology_json(&executor));

    // Build CompiledGraphFn from the Python executor
    // CLOACINA-T-1740: the declaration holds the files of the package.
    let files = executor.files();
    let graph_fn: cloacina_computation_graph::CompiledGraphFn =
        Arc::new(move |cache: InputCache| {
            let _ = &files;
            let exec = executor.clone();
            Box::pin(async move { exec.execute(&cache).await })
        });

    // Build accumulator declarations: the package.toml entry, else the kind
    // the decorator gave (CLOACINA-T-1218), else a passthrough.
    let accumulators = accumulator_names
        .iter()
        .map(|name| {
            let (accumulator_type, config) =
                graph_accumulator_kind(graph_name, name, accumulator_overrides);
            let factory: Arc<dyn cloacina::computation_graph::scheduler::AccumulatorFactory> =
                match accumulator_type.as_str() {
                    // CLOACINA-T-0898: stream sources come from a bundled
                    // constructor provider (`provider`/`constructor` config
                    // keys); a declaration without one fails loudly at spawn.
                    "stream" => Arc::new(ProviderStreamAccumulatorFactory::new(config)),
                    "state" => Arc::new(StateAccumulatorFactory::new(
                        config
                            .get("capacity")
                            .and_then(|c| c.parse::<i32>().ok())
                            .unwrap_or(0),
                    )),
                    _ => Arc::new(PassthroughAccumulatorFactory),
                };
            AccumulatorDeclaration {
                name: name.clone(),
                factory,
            }
        })
        .collect();

    Some(ComputationGraphDeclaration {
        name: graph_name.to_string(),
        accumulators,
        reactor: ReactorDeclaration {
            criteria,
            strategy: InputStrategy::Latest,
            graph_fn,
            // CLOACINA-T-0830: the Python CG path doesn't author WASM reactor
            // constructors — native dirty-flag firing only.
            constructor: None,
        },
        tenant_id,
        // CLOACINA-T-0544 M5: thread the reactor name from the `@cloaca.reactor`
        // class through to the scheduler so Python packages naming the
        // same reactor as a Rust (or Python) package share a runtime
        // instance via M2's idempotent registration path.
        reactor_name,
        topology,
    })
}

/// Writes the nodes and edges of a Python graph executor as JSON.
///
/// The JSON has the same compact shape as the output of the Rust
/// `#[computation_graph]` macro:
/// `{"nodes":[{"id","inputs":[..]}],"edges":[{"from","to","label":null|"Variant"}]}`.
/// Thus the API and the UI show the DAG of a Python graph and of a Rust graph
/// in the same way (CLOACINA-T-0673).
fn python_graph_topology_json(executor: &PythonGraphExecutor) -> String {
    use serde_json::{Value, json};

    let nodes: Vec<Value> = executor
        .execution_order
        .iter()
        .filter_map(|n| executor.node_map.get(n))
        .map(|d| json!({ "id": d.name, "inputs": d.cache_inputs }))
        .collect();

    let mut edges: Vec<Value> = Vec::new();
    for name in &executor.execution_order {
        if let Some(decl) = executor.node_map.get(name) {
            match &decl.edge {
                PyEdgeDecl::Linear { target } => edges.push(json!({
                    "from": decl.name,
                    "to": target,
                    "label": Value::Null,
                })),
                PyEdgeDecl::Routing { variants } => {
                    for (variant_name, target) in variants {
                        edges.push(json!({
                            "from": decl.name,
                            "to": target,
                            "label": variant_name,
                        }));
                    }
                }
                // Terminal nodes have no outgoing edge.
                PyEdgeDecl::Terminal => {}
            }
        }
    }

    serde_json::to_string(&json!({ "nodes": nodes, "edges": edges })).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Graph execution (synchronous, inside GIL)
// ---------------------------------------------------------------------------

/// The upstream edges of each node, as `(from_node, variant)`.
type IncomingEdges = HashMap<String, Vec<(String, Option<String>)>>;

/// The key of the value that the edge from `from_node` gives, in the node
/// results. A linear edge gives the output of `from_node`. A routing edge
/// gives the value of its variant, and only when `from_node` selected that
/// variant.
fn edge_value_key(from_node: &str, variant: Option<&str>) -> String {
    match variant {
        Some(variant) => format!("{}:{}", from_node, variant),
        None => from_node.to_string(),
    }
}

impl PythonGraphExecutor {
    /// Runs the nodes of the graph in order, on the calling thread.
    ///
    /// The caller holds the interpreter lock, because each node is a Python
    /// call. The reactor path and `ComputationGraphBuilder.execute()` give
    /// the cache inputs and no context. The trigger-less path gives an empty
    /// cache and the task context. Each root node (no upstream edge and no
    /// cache input) gets that context as its only argument.
    ///
    /// The function gives a `(terminal_name, value)` pair for each terminal
    /// node that fired, in the order in which they fired. A node with
    /// upstream edges runs only when one or more of these edges gives a
    /// value. Thus a node after a route that its routing node did not select
    /// does not run, and the nodes after it do not run.
    fn run_nodes(
        &self,
        py: Python<'_>,
        cache_values: &HashMap<String, serde_json::Value>,
        trigger_less_ctx: Option<&Py<PyAny>>,
    ) -> Result<Vec<(String, serde_json::Value)>, GraphError> {
        let incoming = incoming_edges(&self.node_map);
        let mut node_results: HashMap<String, Py<PyAny>> = HashMap::new();
        let mut terminals: Vec<(String, serde_json::Value)> = Vec::new();

        for node_name in &self.execution_order {
            let node_decl = self.node_map.get(node_name).ok_or_else(|| {
                GraphError::Execution(format!("node '{}' not found in topology", node_name))
            })?;
            if no_upstream_value(node_name, &incoming, &node_results) {
                continue;
            }

            let args = build_node_args(
                py,
                node_name,
                node_decl,
                cache_values,
                &node_results,
                &incoming,
                trigger_less_ctx,
            )?;
            let func = self.node_functions.get(node_name).ok_or_else(|| {
                GraphError::NodeExecution(format!("function '{}' not registered", node_name))
            })?;
            let result = func.call1(py, args).map_err(|e| {
                GraphError::NodeExecution(format!("node '{}' failed: {}", node_name, e))
            })?;

            match &node_decl.edge {
                PyEdgeDecl::Terminal => {
                    terminals.push((node_name.clone(), terminal_value(py, node_name, &result)?));
                }
                PyEdgeDecl::Linear { .. } => {
                    node_results.insert(node_name.clone(), result);
                }
                PyEdgeDecl::Routing { .. } => {
                    record_route(py, node_name, &result, &mut node_results)?;
                }
            }
        }

        Ok(terminals)
    }
}

/// Tells if `node_name` has upstream edges and none of them gives a value.
///
/// An edge gives no value when its upstream node did not run. A route that
/// its routing node did not select also gives no value (CLOACINA-T-1527).
fn no_upstream_value(
    node_name: &str,
    incoming: &IncomingEdges,
    node_results: &HashMap<String, Py<PyAny>>,
) -> bool {
    incoming.get(node_name).is_some_and(|sources| {
        !sources.is_empty()
            && !sources.iter().any(|(from_node, variant)| {
                node_results.contains_key(&edge_value_key(from_node, variant.as_deref()))
            })
    })
}

/// Converts the result of the terminal node `node_name` to JSON.
fn terminal_value(
    py: Python<'_>,
    node_name: &str,
    result: &Py<PyAny>,
) -> Result<serde_json::Value, GraphError> {
    pythonize::depythonize(result.bind(py)).map_err(|e| {
        GraphError::Serialization(format!(
            "terminal '{}' result conversion failed: {}",
            node_name, e
        ))
    })
}

/// Keeps the value of the selected variant of the routing node `node_name`,
/// under `node:variant`.
///
/// The result must be a `(variant_name, value)` tuple, with a string as
/// `variant_name`.
fn record_route(
    py: Python<'_>,
    node_name: &str,
    result: &Py<PyAny>,
    node_results: &mut HashMap<String, Py<PyAny>>,
) -> Result<(), GraphError> {
    let tuple = result.cast_bound::<PyTuple>(py).map_err(|_| {
        GraphError::NodeExecution(format!(
            "routing node '{}' must return a (variant_name, value) tuple",
            node_name
        ))
    })?;

    if tuple.len() != 2 {
        return Err(GraphError::NodeExecution(format!(
            "routing node '{}' returned tuple of length {}, expected 2",
            node_name,
            tuple.len()
        )));
    }

    let variant_name = tuple
        .get_item(0)
        .map_err(|e| GraphError::NodeExecution(format!("tuple index error: {}", e)))?
        .cast::<PyString>()
        .map_err(|_| {
            GraphError::NodeExecution(format!(
                "routing node '{}': first element must be a string",
                node_name
            ))
        })?
        .to_string();

    let variant_value = tuple
        .get_item(1)
        .map_err(|e| GraphError::NodeExecution(format!("tuple index error: {}", e)))?
        .unbind();

    node_results.insert(
        edge_value_key(node_name, Some(&variant_name)),
        variant_value,
    );
    Ok(())
}

/// Gives the upstream edges of each node, as `(from_node, variant)`.
///
/// The order is the order of the upstream nodes in the `graph` dict. For a
/// routing node, it is the order of its `routes` (CLOACINA-T-1217). A node
/// gets the outputs of its upstream nodes as arguments in this order.
fn incoming_edges(node_map: &HashMap<String, PyNodeDecl>) -> IncomingEdges {
    let mut nodes: Vec<&PyNodeDecl> = node_map.values().collect();
    nodes.sort_by_key(|node| node.position);

    let mut incoming: IncomingEdges = HashMap::new();
    for node in nodes {
        match &node.edge {
            PyEdgeDecl::Linear { target } => {
                incoming
                    .entry(target.clone())
                    .or_default()
                    .push((node.name.clone(), None));
            }
            PyEdgeDecl::Routing { variants } => {
                for (variant_name, target) in variants {
                    incoming
                        .entry(target.clone())
                        .or_default()
                        .push((node.name.clone(), Some(variant_name.clone())));
                }
            }
            PyEdgeDecl::Terminal => {}
        }
    }
    incoming
}

fn build_node_args<'py>(
    py: Python<'py>,
    node_name: &str,
    node_decl: &PyNodeDecl,
    cache_values: &HashMap<String, serde_json::Value>,
    node_results: &HashMap<String, Py<PyAny>>,
    incoming: &IncomingEdges,
    trigger_less_ctx: Option<&Py<PyAny>>,
) -> Result<Bound<'py, PyTuple>, GraphError> {
    let mut args: Vec<Py<PyAny>> = Vec::new();

    // Trigger-less root: a node with no incoming edges and no cache inputs
    // gets the task Context as its sole arg.
    let has_incoming = incoming
        .get(node_name)
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if let Some(ctx) = trigger_less_ctx
        && !has_incoming
        && node_decl.cache_inputs.is_empty()
    {
        args.push(ctx.clone_ref(py));
        return PyTuple::new(py, &args)
            .map_err(|e| GraphError::NodeExecution(format!("args tuple creation failed: {}", e)));
    }

    // Cache inputs
    for input_name in &node_decl.cache_inputs {
        if let Some(val) = cache_values.get(input_name) {
            let py_val = pythonize::pythonize(py, val).map_err(|e| {
                GraphError::Deserialization(format!(
                    "cache input '{}' conversion failed: {}",
                    input_name, e
                ))
            })?;
            args.push(py_val.unbind());
        } else {
            args.push(py.None());
        }
    }

    // Upstream node outputs
    if let Some(sources) = incoming.get(node_name) {
        for (from_node, variant) in sources {
            let key = edge_value_key(from_node, variant.as_deref());
            if let Some(result) = node_results.get(&key) {
                args.push(result.clone_ref(py));
            }
        }
    }

    PyTuple::new(py, &args)
        .map_err(|e| GraphError::NodeExecution(format!("args tuple creation failed: {}", e)))
}

// ---------------------------------------------------------------------------
// Reactor handle extraction
// ---------------------------------------------------------------------------

/// Reads `NAME`, `ACCUMULATORS` and `REACTION_MODE` from a `@cloaca.reactor`
/// class.
///
/// The function refuses all other values (a string, a dict, an instance).
/// Thus the user gets a precise error, not a later `AttributeError`.
fn extract_reactor_binding(obj: &Bound<'_, PyAny>) -> PyResult<ReactorBinding> {
    if !obj.hasattr("NAME")? || !obj.hasattr("ACCUMULATORS")? || !obj.hasattr("REACTION_MODE")? {
        return Err(PyTypeError::new_err(
            "ComputationGraphBuilder(reactor=...) expects a class decorated with \
             @cloaca.reactor (must expose NAME / ACCUMULATORS / REACTION_MODE)",
        ));
    }
    let name: String = obj.getattr("NAME")?.extract()?;
    let accumulators: Vec<String> = obj.getattr("ACCUMULATORS")?.extract()?;
    let mode: String = obj.getattr("REACTION_MODE")?.extract()?;
    Ok(ReactorBinding {
        name,
        accumulators,
        mode,
    })
}

// ---------------------------------------------------------------------------
// Topology parsing
// ---------------------------------------------------------------------------

fn parse_graph_dict(graph: &Bound<'_, PyDict>) -> PyResult<Vec<PyNodeDecl>> {
    let mut nodes = Vec::new();
    for (position, (key, value)) in graph.iter().enumerate() {
        let name: String = key.extract()?;
        let node_dict = value
            .cast::<PyDict>()
            .map_err(|_| PyTypeError::new_err(format!("graph['{}'] must be a dict", name)))?;

        let cache_inputs: Vec<String> = match node_dict.get_item("inputs")? {
            Some(inputs) => inputs
                .cast::<PyList>()
                .map_err(|_| {
                    PyTypeError::new_err(format!("graph['{}']['inputs'] must be a list", name))
                })?
                .iter()
                .map(|item| item.extract::<String>())
                .collect::<PyResult<_>>()?,
            _ => Vec::new(),
        };

        let edge = match node_dict.get_item("routes")? {
            Some(routes) => {
                let routes_dict = routes.cast::<PyDict>().map_err(|_| {
                    PyTypeError::new_err(format!("graph['{}']['routes'] must be a dict", name))
                })?;
                let mut variants = Vec::new();
                for (v_key, v_val) in routes_dict.iter() {
                    variants.push((v_key.extract::<String>()?, v_val.extract::<String>()?));
                }
                PyEdgeDecl::Routing { variants }
            }
            _ => match node_dict.get_item("next")? {
                Some(next) => PyEdgeDecl::Linear {
                    target: next.extract::<String>()?,
                },
                _ => PyEdgeDecl::Terminal,
            },
        };

        nodes.push(PyNodeDecl {
            name,
            position,
            cache_inputs,
            edge,
        });
    }
    Ok(nodes)
}

/// Refuses a `next` or `routes` target that is not a node of the topology
/// (CLOACINA-T-1213). Thus a typo fails at build time, not at run time.
fn check_edge_targets(graph_name: &str, nodes: &[PyNodeDecl]) -> PyResult<()> {
    let known = |target: &str| nodes.iter().any(|n| n.name == target);
    for node in nodes {
        match &node.edge {
            PyEdgeDecl::Linear { target } if !known(target) => {
                return Err(PyValueError::new_err(format!(
                    "computation graph '{}': node '{}' has next '{}', which is not a node of \
                     the topology",
                    graph_name, node.name, target
                )));
            }
            PyEdgeDecl::Routing { variants } => {
                if let Some((variant, target)) = variants.iter().find(|(_, t)| !known(t)) {
                    return Err(PyValueError::new_err(format!(
                        "computation graph '{}': node '{}' routes variant '{}' to '{}', which \
                         is not a node of the topology",
                        graph_name, node.name, variant, target
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn compute_execution_order(nodes: &[PyNodeDecl]) -> Vec<String> {
    let mut incoming: HashMap<String, Vec<String>> = HashMap::new();
    for node in nodes {
        incoming.entry(node.name.clone()).or_default();
        match &node.edge {
            PyEdgeDecl::Linear { target } => {
                incoming
                    .entry(target.clone())
                    .or_default()
                    .push(node.name.clone());
            }
            PyEdgeDecl::Routing { variants } => {
                for (_, target) in variants {
                    incoming
                        .entry(target.clone())
                        .or_default()
                        .push(node.name.clone());
                }
            }
            PyEdgeDecl::Terminal => {}
        }
    }

    let mut in_degree: HashMap<String, usize> = HashMap::new();
    for (name, sources) in &incoming {
        in_degree.insert(name.clone(), sources.len());
    }

    let mut queue: Vec<String> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(name, _)| name.clone())
        .collect();
    queue.sort();

    let mut sorted = Vec::new();
    while let Some(name) = queue.pop() {
        sorted.push(name.clone());
        if let Some(node) = nodes.iter().find(|n| n.name == name) {
            let targets: Vec<String> = match &node.edge {
                PyEdgeDecl::Linear { target } => vec![target.clone()],
                PyEdgeDecl::Routing { variants } => {
                    variants.iter().map(|(_, t)| t.clone()).collect()
                }
                PyEdgeDecl::Terminal => vec![],
            };
            for target in targets {
                if let Some(deg) = in_degree.get_mut(&target) {
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push(target);
                        queue.sort();
                    }
                }
            }
        }
    }

    sorted
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `@cloaca.state_accumulator(capacity=N)` registers the function as a
    /// `state` accumulator with the given capacity. The capacity is in the
    /// struct field and also in the configuration.
    #[test]
    #[serial_test::serial]
    fn test_state_accumulator_decorator_registers_state_with_capacity() {
        Python::initialize();
        Python::attach(|py| {
            // Clear any registry state leaked from other tests in this process.
            let _ = drain_accumulators();

            // Build the decorator with capacity=5.
            let decorator = state_accumulator_decorator(py, 5).unwrap();

            // A trivial Python function to decorate; its __name__ becomes the key.
            let func = py
                .eval(
                    pyo3::ffi::c_str!("type('f', (), {'__name__': 'my_state'})()"),
                    None,
                    None,
                )
                .unwrap();

            // Apply the decorator: decorator(func) -> func (transparent).
            let args = PyTuple::new(py, [func]).unwrap();
            decorator.call1(py, args).unwrap();

            let regs = get_registered_accumulators();
            let reg = regs
                .iter()
                .find(|r| r.name == "my_state")
                .expect("state accumulator should be registered under its __name__");
            assert_eq!(reg.accumulator_type, "state");
            assert_eq!(reg.capacity, 5);
            assert_eq!(reg.config.get("capacity").map(String::as_str), Some("5"));

            let _ = drain_accumulators();
        });
    }

    // -----------------------------------------------------------------
    // CLOACINA-T-0921: process-global Python registries are tenant-scoped
    // -----------------------------------------------------------------

    use crate::registration_scope::ScopedRegistration;

    fn stub_executor(name: &str) -> PythonGraphExecutor {
        PythonGraphExecutor {
            name: name.to_string(),
            node_functions: HashMap::new(),
            node_map: HashMap::new(),
            execution_order: Vec::new(),
            react_mode: String::new(),
            accumulators: Vec::new(),
            has_reactor: false,
            reactor_name: None,
            files: None,
        }
    }

    /// Two packages in two tenants register a graph with the same name. Each
    /// name must find its own executor. Before CLOACINA-T-0921, the second import
    /// replaced the first for the two tenants, with no error.
    #[test]
    fn test_cloaci_t_0921_same_name_graphs_resolve_per_scope() {
        Python::initialize();
        Python::attach(|py| {
            let name = "t0921_pipeline";

            // Tenant A / package alpha registers `pipeline`.
            {
                let _s = ScopedRegistration::for_package(Some("acme"), Some("alpha"));
                register_graph_executor(name.to_string(), stub_executor("acme-alpha"), py).unwrap();
            }
            // Tenant B / package beta registers `pipeline` too.
            {
                let _s = ScopedRegistration::for_package(Some("globex"), Some("beta"));
                register_graph_executor(name.to_string(), stub_executor("globex-beta"), py)
                    .unwrap();
            }

            // Both survive as distinct entries.
            let keys = registered_graph_keys();
            assert_eq!(
                keys.iter().filter(|k| k.name == name).count(),
                2,
                "both tenants' graphs must coexist, got {keys:?}"
            );

            // Each scope resolves to its OWN executor.
            {
                let _s = ScopedRegistration::for_package(Some("acme"), Some("alpha"));
                assert_eq!(get_graph_executor(name).unwrap().name, "acme-alpha");
            }
            {
                let _s = ScopedRegistration::for_package(Some("globex"), Some("beta"));
                assert_eq!(get_graph_executor(name).unwrap().name, "globex-beta");
            }

            // A third tenant sees nothing under that name.
            {
                let _s = ScopedRegistration::for_package(Some("initech"), Some("gamma"));
                assert!(
                    get_graph_executor(name).is_none(),
                    "a tenant must not resolve another tenant's graph"
                );
            }

            // An unscoped caller facing an ambiguous name refuses to guess.
            assert!(
                get_graph_executor(name).is_none(),
                "ambiguous unscoped lookup must not pick a winner"
            );

            // Explicit-key lookup still works regardless of ambient scope.
            let acme_key =
                GraphKey::new(&RegistrationScope::new(Some("acme"), Some("alpha")), name);
            assert_eq!(
                get_graph_executor_by_key(&acme_key).unwrap().name,
                "acme-alpha"
            );
            assert_eq!(acme_key.describe(), "acme::alpha::t0921_pipeline");
        });
    }

    /// A thread in the scope of a *different package* of the same tenant still
    /// finds the graph of the tenant. Unscoped registrations stay available
    /// to all scopes.
    #[test]
    fn test_cloaci_t_0921_same_tenant_and_unscoped_fallbacks() {
        Python::initialize();
        Python::attach(|py| {
            let scoped_name = "t0921_same_tenant_graph";
            let bare_name = "t0921_unscoped_graph";

            {
                let _s = ScopedRegistration::for_package(Some("umbrella"), Some("pkg-one"));
                register_graph_executor(scoped_name.to_string(), stub_executor("owned"), py)
                    .unwrap();
            }
            register_graph_executor(bare_name.to_string(), stub_executor("embedded"), py).unwrap();

            // Same tenant, different package → resolves to the tenant's graph.
            {
                let _s = ScopedRegistration::for_package(Some("umbrella"), Some("pkg-two"));
                assert_eq!(get_graph_executor(scoped_name).unwrap().name, "owned");
                // The unscoped/embedded entry stays reachable from any scope.
                assert_eq!(get_graph_executor(bare_name).unwrap().name, "embedded");
            }

            // A different tenant reaches neither its neighbour's graph…
            {
                let _s = ScopedRegistration::for_package(Some("stranger"), Some("pkg-x"));
                assert!(get_graph_executor(scoped_name).is_none());
                // …but the unscoped one is still shared (pre-tenancy behaviour).
                assert_eq!(get_graph_executor(bare_name).unwrap().name, "embedded");
            }
        });
    }

    /// Accumulator declarations also have a scope. For a tenant,
    /// `get_registered_accumulators()` must not give the accumulators of a
    /// different tenant.
    #[test]
    #[serial_test::serial]
    fn test_cloaci_t_0921_accumulator_registry_scoped_by_tenant() {
        Python::initialize();
        Python::attach(|py| {
            let _ = drain_accumulators();

            let reg = |name: &str| PyAccumulatorRegistration {
                name: name.to_string(),
                accumulator_type: "passthrough".to_string(),
                config: HashMap::new(),
                capacity: 0,
            };

            {
                let _s = ScopedRegistration::for_package(Some("acme"), Some("alpha"));
                register_accumulator("ticks".to_string(), py.None(), reg("ticks"));
                register_accumulator("acme_only".to_string(), py.None(), reg("acme_only"));
            }
            {
                let _s = ScopedRegistration::for_package(Some("globex"), Some("beta"));
                register_accumulator("ticks".to_string(), py.None(), reg("ticks"));
            }

            // Both tenants' `ticks` coexist as separate entries.
            assert_eq!(
                get_all_registered_accumulators()
                    .iter()
                    .filter(|(k, _)| k.name == "ticks")
                    .count(),
                2
            );

            {
                let _s = ScopedRegistration::for_package(Some("globex"), Some("beta"));
                let names: Vec<String> = get_registered_accumulators()
                    .into_iter()
                    .map(|r| r.name)
                    .collect();
                assert!(names.contains(&"ticks".to_string()));
                assert!(
                    !names.contains(&"acme_only".to_string()),
                    "tenant B must not see tenant A's accumulator declarations: {names:?}"
                );
            }

            let _ = drain_accumulators();
        });
    }

    /// One thread holds the interpreter lock and registers the graph `name`;
    /// the other thread has no interpreter lock and runs `lookup`. Both must
    /// return.
    fn lookup_and_registration_return(name: &'static str, lookup: fn(&str) -> bool) {
        use std::sync::mpsc;
        use std::time::Duration;

        Python::initialize();
        Python::attach(|py| {
            register_graph_executor(name.to_string(), stub_executor("first"), py).unwrap();
        });

        let (done_tx, done_rx) = mpsc::channel();
        let (attached_tx, attached_rx) = mpsc::channel();
        let registration_done = done_tx.clone();
        std::thread::spawn(move || {
            Python::attach(|py| {
                attached_tx.send(()).unwrap();
                // Keep the interpreter lock while the lookup starts.
                std::thread::sleep(Duration::from_millis(500));
                register_graph_executor(name.to_string(), stub_executor("second"), py).unwrap();
            });
            let _ = registration_done.send("registration");
        });
        std::thread::spawn(move || {
            attached_rx.recv().unwrap();
            assert!(lookup(name), "the graph is registered");
            let _ = done_tx.send("lookup");
        });

        for _ in 0..2 {
            done_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("a graph lookup and a graph registration stopped each other");
        }
    }

    /// CLOACINA-T-1403: a lookup by name took the registry and then waited
    /// for the interpreter lock. At the same time, a registration held the
    /// interpreter lock and waited for the registry.
    #[test]
    fn test_graph_lookup_by_name_and_registration_do_not_deadlock() {
        lookup_and_registration_return("t1403_by_name", |name| get_graph_executor(name).is_some());
    }

    /// CLOACINA-T-1403: the same pair, for a lookup by key.
    #[test]
    fn test_graph_lookup_by_key_and_registration_do_not_deadlock() {
        lookup_and_registration_return("t1403_by_key", |name| {
            let key = GraphKey::new(&RegistrationScope::unscoped(), name);
            get_graph_executor_by_key(&key).is_some()
        });
    }

    /// CLOACINA-T-1175: `ACCUMULATOR_REGISTRY` is process-wide, and a drain
    /// empties each scope. Each lib test that registers, drains or reads it
    /// must be `#[serial]`. Else a parallel test can empty the registry
    /// between a registration and its read.
    #[test]
    #[serial_test::serial]
    fn test_accumulator_registry_tests_are_serial() {
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        fn touches_registry(line: &str) -> bool {
            let line = line.trim();
            [
                "drain_accumulators(",
                "register_accumulator(",
                "registered_accumulators(",
                "_accumulator_decorator(",
            ]
            .iter()
            .any(|needle| line.contains(needle))
                || (line.starts_with('@') && line.contains("_accumulator"))
        }
        fn is_fn_line(line: &str) -> bool {
            let line = line.trim_start();
            line.starts_with("fn ") || line.starts_with("async fn ")
        }

        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        files.sort();

        let mut offenders = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            let mut i = 0;
            while i < lines.len() {
                let attr = lines[i].trim();
                if attr != "#[test]" && !attr.starts_with("#[tokio::test") {
                    i += 1;
                    continue;
                }
                // The attribute block: the lines before and after `#[test]`
                // up to the `fn` line.
                let mut start = i;
                while start > 0 && lines[start - 1].trim().starts_with("#[") {
                    start -= 1;
                }
                let mut fn_line = i;
                while fn_line < lines.len() && !is_fn_line(lines[fn_line]) {
                    fn_line += 1;
                }
                if fn_line == lines.len() {
                    break;
                }
                let serial = lines[start..fn_line]
                    .iter()
                    .any(|l| l.trim().starts_with("#[") && l.contains("serial"));
                // The body ends at the closing brace on the `fn` line's indent.
                let indent: String = lines[fn_line]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .collect();
                let close = format!("{indent}}}");
                let mut end = fn_line + 1;
                while end < lines.len() && lines[end] != close {
                    end += 1;
                }
                let body = &lines[fn_line..end.min(lines.len())];
                if !serial && body.iter().any(|l| touches_registry(l)) {
                    let name = lines[fn_line]
                        .trim_start()
                        .trim_start_matches("async ")
                        .trim_start_matches("fn ")
                        .split('(')
                        .next()
                        .unwrap_or_default();
                    let rel = file.strip_prefix(&src).unwrap_or(file);
                    offenders.push(format!("{}: {}", rel.display(), name));
                }
                i = end + 1;
            }
        }
        assert!(
            offenders.is_empty(),
            "tests that use the shared accumulator registry without #[serial]: {offenders:?}"
        );
    }
}
