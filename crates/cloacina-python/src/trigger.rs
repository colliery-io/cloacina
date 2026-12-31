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

//! The Python trigger bindings, through PyO3.
//!
//! The module gives:
//! - The `@cloaca.trigger` decorator, which declares a custom Python trigger.
//! - The `TriggerResult` Python class, which a poll function gives back.
//! - `PythonTriggerWrapper`, which implements the Rust `Trigger` trait.

use async_trait::async_trait;
use parking_lot::Mutex;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use std::fmt;
use std::time::Duration;

use cloacina::packaging::parse_duration_str;
// CLOACINA-T-0552: Trigger trait + TriggerError relocated to cloacina-workflow.
use cloacina::Trigger;
use cloacina_workflow::{TriggerError, TriggerResult as RustTriggerResult};

/// The process-wide registry of the Python trigger definitions that a module
/// import collects.
///
/// The package loader drains it when it loads a Python package. In an
/// embedded application, the `DefaultRunner` drains it.
static PYTHON_TRIGGER_REGISTRY: Mutex<Vec<PythonTriggerDef>> = Mutex::new(Vec::new());

/// A collected Python trigger definition.
pub struct PythonTriggerDef {
    /// The trigger name: the `name` of the decorator, or the `__name__` of the function.
    pub name: String,
    /// The time between two polls of the trigger. The default is 30 seconds.
    pub poll_interval: Duration,
    /// True when a new execution can start while an earlier one still runs.
    pub allow_concurrent: bool,
    /// The decorated Python function. A poll calls it, unless the definition has a provider member.
    pub python_function: Py<PyAny>,
    /// The workflow that this trigger fires, from `@cloaca.trigger(on=…)`.
    /// It is the Python form of the Rust `#[trigger(on = "…")]`
    /// (CLOACINA-T-0688). It is empty for an old poll trigger that a
    /// `#[workflow(triggers=[…])]` subscription binds.
    pub workflow_name: String,
    /// The cron expression from `@cloaca.trigger(cron=…)`. With a value, the
    /// reconciler sends the trigger to the cron scheduler, not to the poll
    /// registry.
    pub cron_expression: Option<String>,
    /// The timezone of the cron schedule (`@cloaca.trigger(timezone=…)`).
    pub timezone: Option<String>,
    /// The catch-up policy of the cron schedule (`@cloaca.trigger(catchup=…)`):
    /// `"skip"` or `"run_all"` (CLOACINA-T-1020).
    pub catchup_policy: Option<String>,
    /// The limit of active executions of the cron schedule
    /// (`@cloaca.trigger(max_active_runs=…)`), 1 or more (CLOACINA-T-1020).
    pub max_active_runs: Option<u32>,
    /// The loaded provider member, when the decorator names one
    /// (`from_=…`, `constructor=…`; CLOACINA-T-1292). It runs the trigger,
    /// not the decorated function. For a function with a `poll_timeout`, it
    /// is the wrapper of the function with that limit (CLOACINA-T-1495).
    pub member: Option<std::sync::Arc<dyn Trigger>>,
}

impl PythonTriggerDef {
    /// Gives the trigger to register. This is the provider member when the
    /// decorator names one, else a wrapper that calls the decorated function.
    pub fn to_trigger(&self) -> std::sync::Arc<dyn Trigger> {
        match &self.member {
            Some(member) => member.clone(),
            None => std::sync::Arc::new(PythonTriggerWrapper::new(self)),
        }
    }
}

/// The provider member of a `@cloaca.trigger(from_=…)` declaration
/// (CLOACINA-T-1292).
#[derive(Clone)]
struct MemberDecl {
    from: String,
    constructor: String,
    config: Vec<(String, serde_json::Value)>,
    grants: Vec<(String, Vec<String>)>,
    runtime: Option<cloacina::registry::loader::ProviderRuntime>,
}

/// Gives all registered Python triggers and clears the registry.
pub fn drain_python_triggers() -> Vec<PythonTriggerDef> {
    let mut registry = PYTHON_TRIGGER_REGISTRY.lock();
    std::mem::take(&mut *registry)
}

/// The decorator that declares a Python trigger.
///
/// ```python
/// @cloaca.trigger(name="check_inbox", poll_interval="30s")
/// def check_inbox():
///     # Return TriggerResult.fire(context) to fire, .skip() otherwise
///     return TriggerResult.skip()
/// ```
#[pyclass(name = "TriggerDecorator")]
pub struct TriggerDecorator {
    name: Option<String>,
    poll_interval: Duration,
    allow_concurrent: bool,
    workflow_name: String,
    cron_expression: Option<String>,
    timezone: Option<String>,
    catchup_policy: Option<String>,
    max_active_runs: Option<u32>,
    member: Option<MemberDecl>,
    /// The `poll_timeout` of the declaration (CLOACINA-T-1306). `None`: 60 s
    /// for a member, and the limit of the host for a function.
    poll_timeout: Option<Duration>,
}

#[pymethods]
impl TriggerDecorator {
    /// Registers `func` as a trigger, and gives back `func`.
    ///
    /// With a provider member, the method loads the member now. It does not call `func`.
    ///
    /// # Errors
    ///
    /// Returns an error when the decorator has no `name` and Python cannot read `__name__` of
    /// `func`.
    /// Returns a `ValueError` when the loader cannot resolve the provider member.
    pub fn __call__(&self, py: Python, func: Py<PyAny>) -> PyResult<Py<PyAny>> {
        let trigger_name = if let Some(name) = &self.name {
            name.clone()
        } else {
            func.getattr(py, "__name__")?.extract::<String>(py)?
        };

        let def = PythonTriggerDef {
            name: trigger_name.clone(),
            poll_interval: self.poll_interval,
            allow_concurrent: self.allow_concurrent,
            python_function: func.clone_ref(py),
            workflow_name: self.workflow_name.clone(),
            cron_expression: self.cron_expression.clone(),
            timezone: self.timezone.clone(),
            catchup_policy: self.catchup_policy.clone(),
            max_active_runs: self.max_active_runs,
            member: None,
        };
        let mut def = def;
        if let Some(m) = self.member.clone() {
            // CLOACINA-T-1292: load the member now, against the provider search
            // path of this import (the package's staged providers), as
            // `cloaca.constructor` does. The decorated function is not called.
            let binding = cloacina::registry::loader::TriggerBinding {
                poll_interval: self.poll_interval,
                allow_concurrent: self.allow_concurrent,
                workflow_name: self.workflow_name.clone(),
                cron_expression: None,
                poll_timeout: self
                    .poll_timeout
                    .unwrap_or(cloacina::trigger::DEFAULT_MEMBER_POLL_TIMEOUT),
            };
            let name = trigger_name.clone();
            let loaded = py
                .detach(|| {
                    cloacina::registry::loader::load_trigger_constructor_node_pinned_in(
                        &cloacina::registry::loader::provider_search_path(),
                        &name,
                        &m.from,
                        &m.constructor,
                        m.config.clone(),
                        cloacina::registry::loader::grants::GrantSpec::from_pairs(m.grants.clone()),
                        m.runtime,
                        binding,
                    )
                })
                .map_err(|e| {
                    PyValueError::new_err(format!(
                        "cloaca.trigger '{}': resolve '{}' from provider '{}': {e}",
                        trigger_name, m.constructor, m.from
                    ))
                })?;
            def.member = Some(loaded);
        } else if let Some(limit) = self.poll_timeout {
            // CLOACINA-T-1495: the fields of `PythonTriggerDef` are public, so
            // the limit goes in the wrapper and not in a new field.
            let mut wrapper = PythonTriggerWrapper::new(&def);
            wrapper.poll_timeout = Some(limit);
            def.member = Some(std::sync::Arc::new(wrapper));
        }

        PYTHON_TRIGGER_REGISTRY.lock().push(def);

        tracing::debug!("Registered Python trigger: {}", trigger_name);

        // Return the original function (decorator is transparent)
        Ok(func)
    }
}

/// Makes the `@cloaca.trigger(...)` decorator.
///
/// It is the Python form of the Rust `#[trigger]` macro (CLOACINA-T-0688). It
/// has two modes:
/// - **Custom poll**: `poll_interval` (default `"30s"`) and a function that
///   gives a `TriggerResult`.
/// - **Cron**: `cron`, with an optional `timezone`. The scheduler runs the
///   `on` workflow on that cron expression, and does not use the function.
///   The reconciler sends a trigger with a `cron_expression` to the cron
///   scheduler.
///
/// `on` names the workflow that the trigger fires. A cron trigger **must**
/// have `on`. A trigger cannot have both `cron` and `poll_interval`.
///
/// `catchup` is only for cron triggers (CLOACINA-T-1020). With `"skip"` (the
/// default), the trigger fires once for the fire times that it missed while
/// no scheduler ran. With `"run_all"`, it fires for each of them, oldest
/// first.
///
/// `max_active_runs` is also only for cron triggers. It is the maximum number
/// of active executions of the schedule, 1 or more. At the limit, the
/// scheduler takes no fire, and the schedule stays due. With no value, a
/// `"run_all"` schedule runs one fire at a time, and a `"skip"` schedule has
/// no limit.
///
/// `poll_timeout` is the time limit of one poll, for example `"90s"`. It is not
/// for cron triggers. The default is 60 s with a provider member (`from_` and
/// `constructor`), and the limit of the host with a function. A wrong value
/// raises `ValueError`.
///
/// # Errors
///
/// Returns a `ValueError` when `poll_timeout` comes with `cron`, or when it is not a valid time.
/// Returns a `ValueError` when the call gives both `cron` and `poll_interval`, or `cron` with no
/// `on`.
/// Returns a `ValueError` when `catchup` or `max_active_runs` comes with no `cron`, or has a value
/// that is not valid.
/// Returns a `ValueError` when `poll_interval` is not a valid time.
/// Returns a `ValueError` when the provider member keywords are not valid.
#[pyfunction]
#[pyo3(signature = (*, name = None, on = None, poll_interval = None, cron = None, timezone = None, allow_concurrent = false, catchup = None, max_active_runs = None, from_ = None, constructor = None, config = None, grants = None, runtime = None, poll_timeout = None))]
#[allow(clippy::too_many_arguments)]
pub fn trigger(
    name: Option<String>,
    on: Option<String>,
    poll_interval: Option<String>,
    cron: Option<String>,
    timezone: Option<String>,
    allow_concurrent: bool,
    catchup: Option<String>,
    max_active_runs: Option<u32>,
    from_: Option<String>,
    constructor: Option<String>,
    config: Option<Bound<'_, pyo3::types::PyDict>>,
    grants: Option<Bound<'_, pyo3::types::PyDict>>,
    runtime: Option<String>,
    poll_timeout: Option<String>,
) -> PyResult<TriggerDecorator> {
    // CLOACINA-T-1306: the time limit of one poll.
    if poll_timeout.is_some() && cron.is_some() {
        return Err(PyValueError::new_err(
            "@cloaca.trigger 'poll_timeout' needs 'poll_interval', not 'cron': a cron schedule has no poll",
        ));
    }
    let poll_timeout = match poll_timeout {
        None => None,
        Some(s) => match parse_duration_str(&s) {
            Ok(d) if !d.is_zero() => Some(d),
            Ok(_) => {
                return Err(PyValueError::new_err(
                    "Invalid poll_timeout: use a time longer than 0, e.g. \"90s\"",
                ));
            }
            Err(e) => {
                return Err(PyValueError::new_err(format!(
                    "Invalid poll_timeout '{}': {}",
                    s, e
                )));
            }
        },
    };
    let member = member_decl(from_, constructor, config, grants, runtime, cron.is_some())?;
    // Mirror the Rust macro's validation.
    if cron.is_some() && poll_interval.is_some() {
        return Err(PyValueError::new_err(
            "@cloaca.trigger cannot set both 'cron' and 'poll_interval' — pick one",
        ));
    }
    if cron.is_some() && on.is_none() {
        return Err(PyValueError::new_err(
            "@cloaca.trigger(cron=…) requires 'on' (the workflow the cron schedule fires)",
        ));
    }

    if cron.is_none() && catchup.is_some() {
        return Err(PyValueError::new_err(
            "@cloaca.trigger(catchup=…) needs 'cron': only a cron schedule has missed fire times",
        ));
    }
    if let Some(policy) = catchup
        .as_deref()
        .filter(|policy| !matches!(*policy, "skip" | "run_all"))
    {
        return Err(PyValueError::new_err(format!(
            "Invalid catchup '{}': use \"skip\" or \"run_all\"",
            policy
        )));
    }

    if cron.is_none() && max_active_runs.is_some() {
        return Err(PyValueError::new_err(
            "@cloaca.trigger(max_active_runs=…) needs 'cron': it limits the runs of a cron schedule (a poll trigger has 'allow_concurrent')",
        ));
    }
    if max_active_runs.is_some_and(|limit| limit == 0 || limit > i32::MAX as u32) {
        return Err(PyValueError::new_err(
            "Invalid max_active_runs: use a whole number, 1 or more",
        ));
    }

    // Poll interval still defaults to 30s for the poll path; ignored for cron.
    let interval_str = poll_interval.unwrap_or_else(|| "30s".to_string());
    let interval = parse_duration_str(&interval_str).map_err(|e| {
        PyValueError::new_err(format!("Invalid poll_interval '{}': {}", interval_str, e))
    })?;

    Ok(TriggerDecorator {
        name,
        poll_interval: interval,
        allow_concurrent,
        workflow_name: on.unwrap_or_default(),
        cron_expression: cron,
        timezone,
        catchup_policy: catchup,
        max_active_runs,
        member,
        poll_timeout,
    })
}

/// Checks and converts the provider-member keywords of `@cloaca.trigger`
/// (CLOACINA-T-1292). The rules are those of the Rust `#[trigger]`.
fn member_decl(
    from_: Option<String>,
    constructor: Option<String>,
    config: Option<Bound<'_, pyo3::types::PyDict>>,
    grants: Option<Bound<'_, pyo3::types::PyDict>>,
    runtime: Option<String>,
    has_cron: bool,
) -> PyResult<Option<MemberDecl>> {
    let (from, constructor) = match (from_, constructor) {
        (Some(f), Some(c)) => (f, c),
        (None, None) => {
            if config.is_some() || grants.is_some() || runtime.is_some() {
                return Err(PyValueError::new_err(
                    "@cloaca.trigger 'config', 'grants' and 'runtime' are only valid with 'from_' and 'constructor'",
                ));
            }
            return Ok(None);
        }
        _ => {
            return Err(PyValueError::new_err(
                "@cloaca.trigger needs both 'from_' and 'constructor' to use a provider member",
            ));
        }
    };
    if has_cron {
        return Err(PyValueError::new_err(
            "@cloaca.trigger with a provider member needs 'poll_interval', not 'cron': a cron schedule has no poll",
        ));
    }
    let mut config_pairs = Vec::new();
    if let Some(cfg) = &config {
        for (k, v) in cfg.iter() {
            let key: String = k.extract().map_err(|_| {
                PyValueError::new_err("@cloaca.trigger: config keys must be strings")
            })?;
            let value: serde_json::Value = pythonize::depythonize(&v).map_err(|e| {
                PyValueError::new_err(format!(
                    "@cloaca.trigger: config value for '{key}' is not JSON-convertible: {e}"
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
                    "@cloaca.trigger: grant keys must be strings (http/tcp/fs/env)",
                )
            })?;
            let patterns: Vec<String> = v.extract().map_err(|_| {
                PyValueError::new_err(format!(
                    "@cloaca.trigger: grants['{kind}'] must be a list of strings"
                ))
            })?;
            grant_pairs.push((kind, patterns));
        }
    }
    let runtime = match runtime.as_deref() {
        None => None,
        Some("wasm") => Some(cloacina::registry::loader::ProviderRuntime::Wasm),
        Some("native") => Some(cloacina::registry::loader::ProviderRuntime::Native),
        Some(other) => {
            return Err(PyValueError::new_err(format!(
                "@cloaca.trigger: unknown runtime '{other}'; valid values are \"wasm\" and \"native\""
            )));
        }
    };
    Ok(Some(MemberDecl {
        from,
        constructor,
        config: config_pairs,
        grants: grant_pairs,
        runtime,
    }))
}

/// The Rust wrapper that implements the `Trigger` trait. It calls a Python
/// function.
pub struct PythonTriggerWrapper {
    /// The files of the package, for the imports of the function
    /// (CLOACINA-T-1740).
    files: Option<std::sync::Arc<crate::package_files::PackageFiles>>,
    name: String,
    poll_interval: Duration,
    allow_concurrent: bool,
    python_function: Py<PyAny>,
    workflow_name: String,
    cron_expression: Option<String>,
    timezone: Option<String>,
    catchup_policy: Option<String>,
    max_active_runs: Option<u32>,
    poll_timeout: Option<Duration>,
}

// SAFETY: PythonTriggerWrapper holds a PyObject which is not Send/Sync.
// This is safe because ALL access to the PyObject goes through
// tokio::task::spawn_blocking + Python::with_gil(), ensuring the GIL is held.
unsafe impl Send for PythonTriggerWrapper {}
unsafe impl Sync for PythonTriggerWrapper {}

impl PythonTriggerWrapper {
    /// Makes a wrapper from a trigger definition. It copies the fields and a new reference to the
    /// function. The loader calls it on the import thread, so the wrapper holds the files of the
    /// package.
    pub fn new(def: &PythonTriggerDef) -> Self {
        let function = Python::attach(|py| def.python_function.clone_ref(py));
        Self {
            files: crate::package_files::imported_files(),
            name: def.name.clone(),
            poll_interval: def.poll_interval,
            allow_concurrent: def.allow_concurrent,
            python_function: function,
            workflow_name: def.workflow_name.clone(),
            cron_expression: def.cron_expression.clone(),
            timezone: def.timezone.clone(),
            catchup_policy: def.catchup_policy.clone(),
            max_active_runs: def.max_active_runs,
            poll_timeout: None,
        }
    }
}

impl fmt::Debug for PythonTriggerWrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PythonTriggerWrapper")
            .field("name", &self.name)
            .field("poll_interval", &self.poll_interval)
            .finish()
    }
}

#[async_trait]
impl Trigger for PythonTriggerWrapper {
    fn name(&self) -> &str {
        &self.name
    }

    fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    fn allow_concurrent(&self) -> bool {
        self.allow_concurrent
    }

    fn workflow_name(&self) -> &str {
        &self.workflow_name
    }

    fn cron_expression(&self) -> Option<String> {
        self.cron_expression.clone()
    }

    fn cron_timezone(&self) -> Option<String> {
        self.timezone.clone()
    }

    fn cron_catchup_policy(&self) -> Option<String> {
        self.catchup_policy.clone()
    }

    fn cron_max_active_runs(&self) -> Option<u32> {
        self.max_active_runs
    }

    fn poll_wait(&self) -> Option<Duration> {
        self.poll_timeout
    }

    async fn poll(&self) -> Result<RustTriggerResult, TriggerError> {
        Ok(self.poll_with_cursor(None).await?.0)
    }

    /// Calls the Python function. A function with a parameter gets the
    /// cursor (CLOACINA-T-1308). The `cursor` keyword of the `TriggerResult`
    /// gives the next cursor. Without it, the cursor does not change.
    async fn poll_with_cursor(
        &self,
        cursor: Option<serde_json::Value>,
    ) -> Result<(RustTriggerResult, Option<serde_json::Value>), TriggerError> {
        let function = Python::attach(|py| self.python_function.clone_ref(py));
        let trigger_name = self.name.clone();
        let files = self.files.clone();

        let result = tokio::task::spawn_blocking(move || {
            let _files = files;
            Python::attach(
                |py| -> Result<(RustTriggerResult, Option<serde_json::Value>), TriggerError> {
                    let raised = |e: PyErr| TriggerError::PollError {
                        message: format!(
                            "Python trigger '{}' raised exception: {}",
                            trigger_name, e
                        ),
                    };
                    let call_result = if takes_cursor(py, &function) {
                        let arg = match &cursor {
                            None => py.None(),
                            Some(value) => pythonize::pythonize(py, value)
                                .map_err(|e| TriggerError::PollError {
                                    message: format!(
                                        "Python trigger '{}': give the cursor: {}",
                                        trigger_name, e
                                    ),
                                })?
                                .unbind(),
                        };
                        function.call1(py, (arg,)).map_err(raised)?
                    } else {
                        function.call0(py).map_err(raised)?
                    };

                    // Accept either a TriggerResult object (skip/fire API) or a plain bool.
                    // CLOACINA-T-0557 Bug 5: the older `should_fire`/`context` attribute shape
                    // was removed in favor of `TriggerResult.skip()` / `.fire(ctx)`.
                    let bound = call_result.bind(py);
                    if let Ok(py_result_bound) =
                        bound.cast::<crate::bindings::trigger::PyTriggerResult>()
                    {
                        let py_result = py_result_bound.borrow();
                        let next = match py_result.cursor() {
                            None => cursor,
                            Some(next) => next,
                        };
                        Ok((py_result.clone_into_rust(), next))
                    } else {
                        match call_result.extract::<bool>(py) {
                            Ok(should_fire) => {
                                // Shorthand: return True/False
                                if should_fire {
                                    Ok((RustTriggerResult::Fire(None), cursor))
                                } else {
                                    Ok((RustTriggerResult::Skip, cursor))
                                }
                            }
                            _ => Err(TriggerError::PollError {
                                message: format!(
                                    "Python trigger must return TriggerResult or bool, got {:?}",
                                    call_result.bind(py).get_type().name()
                                ),
                            }),
                        }
                    }
                },
            )
        })
        .await
        .map_err(|e| TriggerError::PollError {
            message: format!("Python trigger task panicked: {}", e),
        })??;

        Ok(result)
    }
}

/// Gives True when the trigger function takes a parameter: the cursor
/// (CLOACINA-T-1308). When the function cannot read the signature, it gives
/// False.
fn takes_cursor(py: Python<'_>, function: &Py<PyAny>) -> bool {
    (|| -> PyResult<bool> {
        let signature = py
            .import("inspect")?
            .getattr("signature")?
            .call1((function.bind(py),))?;
        Ok(signature.getattr("parameters")?.len()? > 0)
    })()
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::ffi::c_str;

    #[test]
    #[serial_test::serial]
    fn test_trigger_decorator_registers() {
        Python::initialize();
        Python::attach(|py| {
            // Clear any previous state
            drain_python_triggers();

            let decorator = trigger(
                Some("test_poll".to_string()),
                None,
                Some("5s".to_string()),
                None,
                None,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();

            let func = py.eval(c_str!("lambda: None"), None, None).unwrap();
            decorator.__call__(py, func.into()).unwrap();

            let triggers = drain_python_triggers();
            assert_eq!(triggers.len(), 1);
            assert_eq!(triggers[0].name, "test_poll");
            assert_eq!(triggers[0].poll_interval, Duration::from_secs(5));
            assert!(!triggers[0].allow_concurrent);
        });
    }

    #[test]
    #[serial_test::serial]
    fn test_trigger_decorator_uses_function_name() {
        Python::initialize();
        Python::attach(|py| {
            drain_python_triggers();

            let decorator = trigger(
                None,
                None,
                Some("10s".to_string()),
                None,
                None,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();

            // Create a named function
            py.run(c_str!("def check_status(): pass"), None, None)
                .unwrap();
            let func = py.eval(c_str!("check_status"), None, None).unwrap();
            decorator.__call__(py, func.into()).unwrap();

            let triggers = drain_python_triggers();
            assert_eq!(triggers.len(), 1);
            assert_eq!(triggers[0].name, "check_status");
        });
    }

    // CLOACINA-T-0688: @cloaca.trigger(on=…, cron=…) mirrors the Rust
    // #[trigger(on=…, cron=…)] cron form. The wrapper must expose
    // workflow_name + cron_expression so build_view_python emits them and the
    // reconciler routes the trigger to the cron scheduler.
    #[test]
    #[serial_test::serial]
    fn test_cron_trigger_decorator_carries_cron_and_workflow() {
        Python::initialize();
        Python::attach(|py| {
            drain_python_triggers();

            let decorator = trigger(
                Some("nightly".to_string()),
                Some("reports_workflow".to_string()),
                None,
                Some("0 9 * * *".to_string()),
                Some("UTC".to_string()),
                false,
                Some("run_all".to_string()),
                Some(4),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();

            let func = py.eval(c_str!("lambda: None"), None, None).unwrap();
            decorator.__call__(py, func.into()).unwrap();

            let triggers = drain_python_triggers();
            assert_eq!(triggers.len(), 1);
            let def = &triggers[0];
            assert_eq!(def.name, "nightly");
            assert_eq!(def.workflow_name, "reports_workflow");
            assert_eq!(def.cron_expression.as_deref(), Some("0 9 * * *"));
            assert_eq!(def.timezone.as_deref(), Some("UTC"));

            // The Trigger-trait surface the host reads in build_view_python.
            let wrapper = PythonTriggerWrapper::new(def);
            assert_eq!(wrapper.workflow_name(), "reports_workflow");
            assert_eq!(wrapper.cron_expression().as_deref(), Some("0 9 * * *"));
            assert_eq!(wrapper.cron_timezone().as_deref(), Some("UTC"));
            // CLOACINA-T-1020: the declared catch-up policy reaches the host.
            assert_eq!(def.catchup_policy.as_deref(), Some("run_all"));
            assert_eq!(wrapper.cron_catchup_policy().as_deref(), Some("run_all"));
            assert_eq!(def.max_active_runs, Some(4));
            assert_eq!(wrapper.cron_max_active_runs(), Some(4));
        });
    }

    #[test]
    fn test_cron_trigger_validation_mirrors_rust() {
        // cron requires `on`
        assert!(
            trigger(
                None,
                None,
                None,
                Some("0 9 * * *".to_string()),
                None,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // cron and poll_interval are mutually exclusive
        assert!(
            trigger(
                None,
                Some("wf".to_string()),
                Some("30s".to_string()),
                Some("0 9 * * *".to_string()),
                None,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // CLOACINA-T-1020: catchup is for cron triggers, and has two values.
        let cron = |catchup: &str| {
            trigger(
                None,
                Some("wf".to_string()),
                None,
                Some("0 9 * * *".to_string()),
                None,
                false,
                Some(catchup.to_string()),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
        };
        assert!(cron("skip").is_ok());
        assert!(cron("run_all").is_ok());
        assert!(cron("all").is_err());
        assert!(
            trigger(
                None,
                Some("wf".to_string()),
                Some("30s".to_string()),
                None,
                None,
                false,
                Some("run_all".to_string()),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // CLOACINA-T-1020: max_active_runs is for cron triggers, 1 or more.
        let cron = |max_active_runs: u32| {
            trigger(
                None,
                Some("wf".to_string()),
                None,
                Some("0 9 * * *".to_string()),
                None,
                false,
                None,
                Some(max_active_runs),
                None,
                None,
                None,
                None,
                None,
                None,
            )
        };
        assert!(cron(1).is_ok());
        assert!(cron(0).is_err());
        assert!(
            trigger(
                None,
                Some("wf".to_string()),
                Some("30s".to_string()),
                None,
                None,
                false,
                None,
                Some(2),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn test_python_trigger_wrapper_skip() {
        Python::initialize();

        let def = Python::attach(|py| {
            let func = py.eval(c_str!("lambda: False"), None, None).unwrap();
            PythonTriggerDef {
                name: "skip_trigger".to_string(),
                poll_interval: Duration::from_secs(1),
                allow_concurrent: false,
                python_function: func.into(),
                workflow_name: String::new(),
                cron_expression: None,
                timezone: None,
                catchup_policy: None,
                max_active_runs: None,
                member: None,
            }
        });

        let wrapper = PythonTriggerWrapper::new(&def);
        assert_eq!(wrapper.name(), "skip_trigger");

        let result = wrapper.poll().await.unwrap();
        assert!(!result.should_fire());
    }

    #[tokio::test]
    async fn test_python_trigger_wrapper_fire() {
        Python::initialize();

        let def = Python::attach(|py| {
            let func = py.eval(c_str!("lambda: True"), None, None).unwrap();
            PythonTriggerDef {
                name: "fire_trigger".to_string(),
                poll_interval: Duration::from_secs(1),
                allow_concurrent: false,
                python_function: func.into(),
                workflow_name: String::new(),
                cron_expression: None,
                timezone: None,
                catchup_policy: None,
                max_active_runs: None,
                member: None,
            }
        });

        let wrapper = PythonTriggerWrapper::new(&def);
        let result = wrapper.poll().await.unwrap();
        assert!(result.should_fire());
    }

    #[tokio::test]
    async fn test_python_trigger_wrapper_exception_handled() {
        Python::initialize();

        let def = Python::attach(|py| {
            py.run(
                c_str!("def bad_trigger():\n    raise ValueError('boom')"),
                None,
                None,
            )
            .unwrap();
            let func = py.eval(c_str!("bad_trigger"), None, None).unwrap();
            PythonTriggerDef {
                name: "bad".to_string(),
                poll_interval: Duration::from_secs(1),
                allow_concurrent: false,
                python_function: func.into(),
                workflow_name: String::new(),
                cron_expression: None,
                timezone: None,
                catchup_policy: None,
                max_active_runs: None,
                member: None,
            }
        });

        let wrapper = PythonTriggerWrapper::new(&def);
        let result = wrapper.poll().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("boom"));
    }

    /// Gives a trigger definition from the Python source `code`, which
    /// defines the function `name`. The source sees the class `TriggerResult`.
    fn def_from_source(code: &std::ffi::CStr, name: &str) -> PythonTriggerDef {
        Python::attach(|py| {
            let globals = pyo3::types::PyDict::new(py);
            globals
                .set_item(
                    "TriggerResult",
                    py.get_type::<crate::bindings::trigger::PyTriggerResult>(),
                )
                .unwrap();
            py.run(code, Some(&globals), None).unwrap();
            let func = globals.get_item(name).unwrap().unwrap();
            PythonTriggerDef {
                name: name.to_string(),
                poll_interval: Duration::from_secs(1),
                allow_concurrent: false,
                python_function: func.unbind(),
                workflow_name: String::new(),
                cron_expression: None,
                timezone: None,
                catchup_policy: None,
                max_active_runs: None,
                member: None,
            }
        })
    }

    /// CLOACINA-T-1308: a function with a parameter gets the cursor, and the
    /// `cursor` keyword of its result is the next cursor. The function counts
    /// its polls in the cursor, and sees 1, 2, 3.
    #[tokio::test]
    async fn a_python_trigger_gets_its_cursor_and_returns_a_new_one() {
        Python::initialize();
        let def = def_from_source(
            c_str!(
                "def count(cursor):\n    n = (cursor or {}).get('polls', 0) + 1\n    return TriggerResult.skip(cursor={'polls': n})"
            ),
            "count",
        );
        let wrapper = PythonTriggerWrapper::new(&def);
        let mut cursor = None;
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (result, next) = wrapper.poll_with_cursor(cursor).await.unwrap();
            assert!(!result.should_fire());
            seen.push(next.as_ref().unwrap()["polls"].as_u64().unwrap());
            cursor = next;
        }
        assert_eq!(seen, vec![1, 2, 3]);
    }

    /// CLOACINA-T-1308: without the `cursor` keyword, the cursor does not
    /// change. `cursor=None` clears it. A function with no parameter still
    /// runs.
    #[tokio::test]
    async fn a_python_trigger_keeps_or_clears_its_cursor() {
        Python::initialize();
        let given = Some(serde_json::json!({"polls": 7}));

        let keep = PythonTriggerWrapper::new(&def_from_source(
            c_str!("def keep(cursor):\n    return TriggerResult.fire()"),
            "keep",
        ));
        let (result, next) = keep.poll_with_cursor(given.clone()).await.unwrap();
        assert!(result.should_fire());
        assert_eq!(next, given);

        let clear = PythonTriggerWrapper::new(&def_from_source(
            c_str!("def clear(cursor):\n    return TriggerResult.skip(cursor=None)"),
            "clear",
        ));
        let (_, next) = clear.poll_with_cursor(given.clone()).await.unwrap();
        assert_eq!(next, None);

        let old = PythonTriggerWrapper::new(&def_from_source(
            c_str!("def old():\n    return TriggerResult.skip()"),
            "old",
        ));
        let (_, next) = old.poll_with_cursor(given.clone()).await.unwrap();
        assert_eq!(next, given);

        let wrong = PythonTriggerWrapper::new(&def_from_source(
            c_str!("def wrong(cursor):\n    return TriggerResult.skip(cursr=1)"),
            "wrong",
        ));
        let err = wrong.poll_with_cursor(None).await.unwrap_err();
        assert!(err.to_string().contains("cursr"), "{err}");
    }

    /// CLOACINA-T-1292: the provider-member keywords follow the rules of the
    /// Rust `#[trigger]`.
    #[test]
    fn member_keywords_are_checked() {
        Python::initialize();
        Python::attach(|py| {
            let call = |from_: Option<&str>,
                        constructor: Option<&str>,
                        cron: Option<&str>,
                        runtime: Option<&str>| {
                trigger(
                    Some("t".to_string()),
                    Some("wf".to_string()),
                    cron.is_none().then(|| "5s".to_string()),
                    cron.map(str::to_string),
                    None,
                    false,
                    None,
                    None,
                    from_.map(str::to_string),
                    constructor.map(str::to_string),
                    None,
                    None,
                    runtime.map(str::to_string),
                    None,
                )
                .err()
                .map(|e| e.value(py).to_string())
            };
            let err = call(Some("p@0.1.0"), None, None, None).expect("from_ alone");
            assert!(err.contains("both 'from_' and 'constructor'"), "{err}");
            let err = call(None, None, None, Some("wasm")).expect("runtime alone");
            assert!(err.contains("only valid with 'from_'"), "{err}");
            let err =
                call(Some("p@0.1.0"), Some("c"), Some("0 * * * *"), None).expect("cron member");
            assert!(err.contains("needs 'poll_interval'"), "{err}");
            let err = call(Some("p@0.1.0"), Some("c"), None, Some("jvm")).expect("bad runtime");
            assert!(err.contains("unknown runtime 'jvm'"), "{err}");
            assert!(call(Some("p@0.1.0"), Some("c"), None, None).is_none());
        });
    }

    /// `poll_timeout` must be longer than 0, and it does not go with `cron`
    /// (CLOACINA-T-1306, CLOACINA-T-1495).
    #[test]
    fn poll_timeout_is_checked() {
        Python::initialize();
        Python::attach(|py| {
            let call = |member: bool, cron: Option<&str>, poll_timeout: Option<&str>| {
                trigger(
                    Some("t".to_string()),
                    Some("wf".to_string()),
                    cron.is_none().then(|| "5s".to_string()),
                    cron.map(str::to_string),
                    None,
                    false,
                    None,
                    None,
                    member.then(|| "p@0.1.0".to_string()),
                    member.then(|| "c".to_string()),
                    None,
                    None,
                    None,
                    poll_timeout.map(str::to_string),
                )
            };
            let err = call(false, Some("0 * * * *"), Some("90s"))
                .err()
                .expect("cron");
            assert!(
                err.value(py).to_string().contains("needs 'poll_interval'"),
                "{err}"
            );
            for member in [true, false] {
                let err = call(member, None, Some("0s")).err().expect("zero");
                assert!(err.value(py).to_string().contains("longer than 0"), "{err}");
                let default = call(member, None, None).expect("default");
                assert_eq!(default.poll_timeout, None);
                let set = call(member, None, Some("90s")).expect("90s");
                assert_eq!(set.poll_timeout, Some(Duration::from_secs(90)));
            }
        });
    }
}
