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

//! Trigger rules in Python (CLOACINA-T-0763): the Python form of the Rust
//! `#[task(trigger_rules = ...)]`.
//!
//! These pyfunctions give plain dicts with the JSON shape of the serde form of
//! `TriggerRule` and `TriggerCondition` (`execution_planner::trigger_rules`).
//! Thus `@cloaca.task(trigger_rules=...)` can stop a task, and the task gets
//! the real `Skipped` state. The evaluator is the same as for the Rust DSL.
//!
//! Conditions: `context_value`, `task_success`, `task_failed`, `task_skipped`.
//! Rules: `all_of`, `any_of`, `none_of`, `always`. A bare condition in
//! `trigger_rules=` acts as `all_of(that_condition)`.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pythonize::{depythonize, pythonize};

/// The `type` tags of conditions, not of rules. The parser uses them to
/// wrap a bare condition.
const CONDITION_TYPES: [&str; 4] = ["TaskSuccess", "TaskFailed", "TaskSkipped", "ContextValue"];

/// Converts an operator from the user to the serde name of `ValueOperator`.
/// It accepts the canonical PascalCase name and short aliases, in any case.
fn normalize_operator(op: &str) -> PyResult<&'static str> {
    Ok(match op.to_lowercase().replace('_', "").as_str() {
        "equals" | "==" | "eq" => "Equals",
        "notequals" | "!=" | "ne" => "NotEquals",
        "greaterthan" | ">" | "gt" => "GreaterThan",
        "lessthan" | "<" | "lt" => "LessThan",
        "contains" => "Contains",
        "notcontains" => "NotContains",
        "exists" => "Exists",
        "notexists" => "NotExists",
        other => {
            return Err(PyValueError::new_err(format!(
                "trigger rule: unknown operator '{other}'. Use one of: Equals, NotEquals, \
                 GreaterThan, LessThan, Contains, NotContains, Exists, NotExists.",
            )));
        }
    })
}

fn to_py(py: Python, value: serde_json::Value) -> PyResult<Py<PyAny>> {
    Ok(pythonize(py, &value)
        .map_err(|e| PyValueError::new_err(e.to_string()))?
        .into())
}

/// Reads and validates a `trigger_rules=` argument, and gives the canonical
/// `TriggerRule` JSON.
///
/// The function wraps a bare condition (e.g. a `context_value(...)`) in
/// `All`. A value that is not a valid trigger rule gives a clear error.
///
/// # Errors
///
/// Returns a `ValueError` when `obj` cannot become JSON, or when the JSON is not a valid
/// `TriggerRule`.
pub fn parse_trigger_rules(py: Python, obj: &Py<PyAny>) -> PyResult<serde_json::Value> {
    let mut value: serde_json::Value = depythonize(obj.bind(py)).map_err(|e| {
        PyValueError::new_err(format!(
            "@cloaca.task(trigger_rules=...): not JSON-serializable: {e}"
        ))
    })?;

    // Allow a bare condition for the common single-condition case → wrap as All.
    if let Some(t) = value.get("type").and_then(|v| v.as_str())
        && CONDITION_TYPES.contains(&t)
    {
        value = serde_json::json!({ "type": "All", "conditions": [value] });
    }

    // Validate against the real core type so bad shapes fail at decoration time.
    serde_json::from_value::<cloacina::execution_planner::TriggerRule>(value.clone()).map_err(
        |e| {
            PyValueError::new_err(format!(
                "@cloaca.task(trigger_rules=...): invalid trigger rule: {e}. Build rules with \
                 cloaca.context_value / task_success / task_failed / task_skipped, optionally \
                 inside cloaca.all_of / any_of / none_of.",
            ))
        },
    )?;
    Ok(value)
}

// ---- condition builders ----

/// A context-value condition: `context_value("key", "Equals", value)`.
///
/// # Errors
///
/// Returns a `ValueError` when `value` cannot become JSON, or when `operator` is not a known
/// operator.
#[pyfunction]
pub fn context_value(
    py: Python,
    key: String,
    operator: String,
    value: Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    let v: serde_json::Value = depythonize(value.bind(py)).map_err(|e| {
        PyValueError::new_err(format!("context_value: value not JSON-serializable: {e}"))
    })?;
    let op = normalize_operator(&operator)?;
    to_py(
        py,
        serde_json::json!({ "type": "ContextValue", "key": key, "operator": op, "value": v }),
    )
}

/// A condition that is true when the task `task_name` succeeded: `task_success("name")`.
///
/// # Errors
///
/// Returns a `ValueError` when the dict cannot become a Python object.
#[pyfunction]
pub fn task_success(py: Python, task_name: String) -> PyResult<Py<PyAny>> {
    to_py(
        py,
        serde_json::json!({ "type": "TaskSuccess", "task_name": task_name }),
    )
}

/// A condition that is true when the task `task_name` failed: `task_failed("name")`.
///
/// # Errors
///
/// Returns a `ValueError` when the dict cannot become a Python object.
#[pyfunction]
pub fn task_failed(py: Python, task_name: String) -> PyResult<Py<PyAny>> {
    to_py(
        py,
        serde_json::json!({ "type": "TaskFailed", "task_name": task_name }),
    )
}

/// A condition that is true when the task `task_name` has the `Skipped` state:
/// `task_skipped("name")`.
///
/// # Errors
///
/// Returns a `ValueError` when the dict cannot become a Python object.
#[pyfunction]
pub fn task_skipped(py: Python, task_name: String) -> PyResult<Py<PyAny>> {
    to_py(
        py,
        serde_json::json!({ "type": "TaskSkipped", "task_name": task_name }),
    )
}

// ---- rule combinators ----

fn combine(py: Python, kind: &str, conditions: Vec<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    let conds: Vec<serde_json::Value> = conditions
        .iter()
        .map(|c| {
            depythonize(c.bind(py))
                .map_err(|e| PyValueError::new_err(format!("trigger rule condition: {e}")))
        })
        .collect::<PyResult<_>>()?;
    to_py(py, serde_json::json!({ "type": kind, "conditions": conds }))
}

/// Run only if ALL conditions are true.
///
/// # Errors
///
/// Returns a `ValueError` when a condition cannot become JSON, or when the dict cannot become a
/// Python object.
#[pyfunction]
#[pyo3(signature = (*conditions))]
pub fn all_of(py: Python, conditions: Vec<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    combine(py, "All", conditions)
}

/// Run if ANY condition is true.
///
/// # Errors
///
/// Returns a `ValueError` when a condition cannot become JSON, or when the dict cannot become a
/// Python object.
#[pyfunction]
#[pyo3(signature = (*conditions))]
pub fn any_of(py: Python, conditions: Vec<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    combine(py, "Any", conditions)
}

/// Run only if NO condition is true.
///
/// # Errors
///
/// Returns a `ValueError` when a condition cannot become JSON, or when the dict cannot become a
/// Python object.
#[pyfunction]
#[pyo3(signature = (*conditions))]
pub fn none_of(py: Python, conditions: Vec<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    combine(py, "None", conditions)
}

/// The default rule: always run.
///
/// # Errors
///
/// Returns a `ValueError` when the dict cannot become a Python object.
#[pyfunction]
pub fn always(py: Python) -> PyResult<Py<PyAny>> {
    to_py(py, serde_json::json!({ "type": "Always" }))
}
