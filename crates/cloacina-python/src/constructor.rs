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

//! `cloaca.constructor(...)`: the Python API for the WASM constructor
//! providers of packages (CLOACINA-T-0831). It is the Python form of the Rust
//! `constructor!(...)`.
//!
//! Call it inside a `WorkflowBuilder` block, where the `@cloaca.task`
//! functions are. It finds the named member of a provider suite through the
//! SAME host loader as the Rust API (`load_constructor_node`). The loader
//! does these steps:
//!
//! - It finds the provider on the provider search path.
//! - It binds the configuration by name.
//! - It selects the member by the name in `configure`.
//! - It gives capability grants, closed by default.
//!
//! The function registers the node in the current scoped
//! [`cloacina::Runtime`], under `TaskNamespace(tenant, package, workflow, id)`. The DAG of the workflow
//! then includes it, as it does for a `@cloaca.task`.
//!
//! ```python
//! with cloaca.WorkflowBuilder("granted") as _:
//!     cloaca.constructor(
//!         id="reader",
//!         from_="cloacina-provider-fs@0.1.1",
//!         constructor="read_file",
//!         config={"path": "/data/secret.txt"},
//!         grants={"fs": ["ro:/data"]},
//!         runtime="wasm",  # optional trust-tier pin (CLOACINA-T-0920)
//!     )
//!
//!     @cloaca.task(id="echo", dependencies=["reader"])
//!     def echo(context): ...
//! ```
//!
//! The execution does not depend on the language. The node runs in the WASM
//! sandbox of the Rust runtime. Python only declares the connections.
//! Providers resolve on the same provider search path as in Rust
//! (`CLOACINA_PROVIDER_PATH`, `./providers`, `set_provider_search_path`).

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::task::current_workflow_context;

/// `true` when `cloaca.constructor(...)` records its declarations
/// (CLOACINA-T-1078).
///
/// Only the describe child process of the compiler sets it. That process
/// imports one package and puts the declarations into the metadata document
/// of the package. A server or an agent never sets it, so the list does not
/// grow there.
static RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static RECORDED: std::sync::Mutex<Vec<cloacina_workflow_plugin::ConstructorPackageMetadata>> =
    std::sync::Mutex::new(Vec::new());

/// Starts to record the constructor declarations of the next imports.
pub fn record_declarations() {
    RECORDED.lock().unwrap().clear();
    RECORDING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Stops the recording and gives the records, sorted by workflow and id.
pub fn take_declarations() -> Vec<cloacina_workflow_plugin::ConstructorPackageMetadata> {
    RECORDING.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut recorded = std::mem::take(&mut *RECORDED.lock().unwrap());
    recorded.sort_by(|a, b| (&a.workflow, &a.id).cmp(&(&b.workflow, &b.id)));
    recorded
}

fn record(declaration: cloacina_workflow_plugin::ConstructorPackageMetadata) {
    if RECORDING.load(std::sync::atomic::Ordering::SeqCst) {
        RECORDED.lock().unwrap().push(declaration);
    }
}

/// Adds a member of a constructor provider of a package to the current
/// workflow, as a DAG node.
///
/// The module docs give the full model.
///
/// - `from_` is the provider name (the Cargo package), with an optional
///   `@version` pin.
/// - `constructor` selects the member.
/// - `config` binds by NAME to the declared `#[config]` schema of the member.
/// - `grants` is the capability grant map, closed by default
///   (`{"http": [...], "tcp": [...], "fs": [...], "env": [...]}`).
///
/// `runtime` (CLOACINA-T-0920) optionally PINS the trust tier of the provider:
/// `"wasm"` or `"native"`. With a pin, the load fails when the runtime of the
/// provider is different, and the error names both. The runtime ENFORCES
/// `grants` on wasm, but on native they are only ADVISORY. Thus `grants` for a
/// provider that resolves to NATIVE is an error, unless you also give
/// `runtime="native"`.
///
/// # Errors
///
/// Returns a `ValueError` when no workflow context is open on this thread.
/// Returns a `ValueError` when a `config` key is not a string, or when a
/// `config` value cannot become JSON.
/// Returns a `ValueError` when a `grants` key is not a string, or when a
/// `grants` value is not a list of strings.
/// Returns a `ValueError` when `runtime` is not `"wasm"` or `"native"`.
/// Returns a `ValueError` when a dependency is not a string or a function with
/// a string `__name__`.
/// Returns a `ValueError` when the loader cannot resolve the member from the
/// provider, or when no runtime scope is open.
// The parameters are the keyword arguments of the Python function.
#[allow(clippy::too_many_arguments)]
#[pyfunction]
#[pyo3(signature = (id, from_, constructor, config = None, grants = None, dependencies = None, runtime = None))]
pub fn constructor(
    py: Python,
    id: String,
    from_: String,
    constructor: String,
    config: Option<Bound<'_, PyDict>>,
    grants: Option<Bound<'_, PyDict>>,
    dependencies: Option<Vec<Py<PyAny>>>,
    runtime: Option<String>,
) -> PyResult<()> {
    let context = current_workflow_context()?;
    let (tenant_id, package_name, workflow_id) = context.as_components();
    let namespace = cloacina::TaskNamespace::new(tenant_id, package_name, workflow_id, &id);

    // config: dict → (name, value) pairs in WRITTEN order; the loader reorders
    // them into the member's declaration order and binds by name (kwargs).
    let mut config_pairs: Vec<(String, serde_json::Value)> = Vec::new();
    if let Some(cfg) = &config {
        for (k, v) in cfg.iter() {
            let key: String = k.extract().map_err(|_| {
                PyValueError::new_err("cloaca.constructor: config keys must be strings")
            })?;
            let value: serde_json::Value = pythonize::depythonize(&v).map_err(|e| {
                PyValueError::new_err(format!(
                    "cloaca.constructor: config value for '{key}' is not JSON-convertible: {e}"
                ))
            })?;
            config_pairs.push((key, value));
        }
    }

    // grants: {"kind": ["pattern", ...]} → GrantSpec (default-closed when absent).
    let mut grant_pairs: Vec<(String, Vec<String>)> = Vec::new();
    if let Some(g) = &grants {
        for (k, v) in g.iter() {
            let kind: String = k.extract().map_err(|_| {
                PyValueError::new_err(
                    "cloaca.constructor: grant keys must be strings (http/tcp/fs/env)",
                )
            })?;
            let patterns: Vec<String> = v.extract().map_err(|_| {
                PyValueError::new_err(format!(
                    "cloaca.constructor: grants['{kind}'] must be a list of strings"
                ))
            })?;
            grant_pairs.push((kind, patterns));
        }
    }
    let recorded_grants = grant_pairs.clone();
    let grant_spec = cloacina::registry::loader::grants::GrantSpec::from_pairs(grant_pairs);

    // runtime: the optional trust-tier pin. Validated here so a typo is a clear
    // Python-side error rather than a silent "unpinned" degradation.
    let runtime_pin = match runtime.as_deref() {
        None => None,
        Some("wasm") => Some(cloacina::registry::loader::ProviderRuntime::Wasm),
        Some("native") => Some(cloacina::registry::loader::ProviderRuntime::Native),
        Some(other) => {
            return Err(PyValueError::new_err(format!(
                "cloaca.constructor: unknown runtime '{other}'; valid values are \
                 \"wasm\" and \"native\""
            )));
        }
    };

    // dependencies: strings or function objects (same convention as @task deps).
    let mut dep_namespaces: Vec<cloacina::TaskNamespace> = Vec::new();
    let mut dep_ids: Vec<String> = Vec::new();
    for (i, dep) in dependencies.unwrap_or_default().iter().enumerate() {
        let dep_id = match dep.extract::<String>(py) {
            Ok(s) => s,
            _ => match dep.getattr(py, "__name__") {
                Ok(name) => name.extract::<String>(py).map_err(|e| {
                    PyValueError::new_err(format!(
                        "cloaca.constructor: dependency {i} __name__ is not a string: {e}"
                    ))
                })?,
                _ => {
                    return Err(PyValueError::new_err(format!(
                        "cloaca.constructor: dependency {i} must be a string or a task function"
                    )));
                }
            },
        };
        dep_namespaces.push(cloacina::TaskNamespace::new(
            tenant_id,
            package_name,
            workflow_id,
            &dep_id,
        ));
        dep_ids.push(dep_id);
    }

    // CLOACINA-T-1078: the declaration as the author wrote it, for the
    // package's metadata document; recorded only in the describe child.
    let declaration = cloacina_workflow_plugin::ConstructorPackageMetadata {
        workflow: workflow_id.to_string(),
        id: id.clone(),
        from: from_.clone(),
        constructor: constructor.clone(),
        config: config_pairs
            .iter()
            .map(|(k, v)| (k.clone(), v.to_string()))
            .collect(),
        grants: recorded_grants,
        dependencies: dep_ids,
    };

    // Resolve the member through the host loader (wasmtime compile is blocking
    // work — release the GIL for it). Fails closed on a missing provider/member,
    // a bad config kwarg, or a malformed grant.
    let node = py
        .detach(|| {
            cloacina::registry::loader::load_constructor_node_pinned(
                &id,
                &from_,
                &constructor,
                config_pairs,
                dep_namespaces,
                grant_spec,
                runtime_pin,
            )
        })
        .map_err(|e| {
            PyValueError::new_err(format!(
                "cloaca.constructor: resolve '{constructor}' from provider '{from_}': {e}"
            ))
        })?;

    // Register into the current scoped Runtime — the workflow DAG assembly picks
    // it up exactly like a @cloaca.task registration.
    let rt = crate::runtime_scope::current_runtime().ok_or_else(|| {
        PyValueError::new_err(
            "cloaca.constructor called outside a Runtime scope — install a ScopedRuntime \
             before importing Python workflow modules",
        )
    })?;
    py.detach(|| {
        rt.register_task(namespace, move || node.clone());
    });
    record(declaration);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declaration(
        workflow: &str,
        id: &str,
    ) -> cloacina_workflow_plugin::ConstructorPackageMetadata {
        cloacina_workflow_plugin::ConstructorPackageMetadata {
            workflow: workflow.to_string(),
            id: id.to_string(),
            from: "cloacina-provider-fs".to_string(),
            constructor: "read_file".to_string(),
            config: vec![("path".to_string(), "\"/data/a\"".to_string())],
            grants: vec![("fs".to_string(), vec!["ro:/data".to_string()])],
            dependencies: vec![],
        }
    }

    /// The module records declarations only between `record_declarations` and
    /// `take_declarations`, and gives them back sorted.
    #[test]
    fn declarations_are_recorded_only_while_recording() {
        record(declaration("wf", "ignored"));
        record_declarations();
        record(declaration("wf", "b"));
        record(declaration("wf", "a"));
        let taken = take_declarations();
        assert_eq!(
            taken.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        record(declaration("wf", "after"));
        record_declarations();
        assert!(take_declarations().is_empty());
    }
}
