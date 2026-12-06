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

//! The Python `TriggerResult` class: what a trigger's poll function returns.
//!
//! The `@trigger` decorator and the wrapper that runs the poll function are
//! in `crate::trigger`.

use crate::context::PyContext;
use cloacina::Context;
use cloacina_workflow::TriggerResult;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use serde_json::Value;

/// Python TriggerResult class - represents the result of a trigger poll.
///
/// Use `TriggerResult.skip()` when the condition is not met.
/// Use `TriggerResult.fire(context=None)` when the condition is met.
/// Both take an optional keyword `cursor`: the cursor for the next poll
/// (CLOACINA-T-1308). Not given: the trigger keeps the cursor it has;
/// `cursor=None`: the cursor is cleared.
#[pyclass(name = "TriggerResult")]
pub struct PyTriggerResult {
    is_fire: bool,
    data: Option<std::collections::HashMap<String, Value>>,
    /// `None`: no `cursor` keyword (keep). `Some(None)`: `cursor=None`
    /// (clear). `Some(Some(v))`: the new cursor.
    cursor: Option<Option<Value>>,
}

/// The `cursor` keyword of `TriggerResult.skip` / `.fire` (CLOACINA-T-1308).
fn cursor_keyword(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Option<Option<Value>>> {
    let Some(kwargs) = kwargs else {
        return Ok(None);
    };
    let mut cursor = None;
    for (key, value) in kwargs.iter() {
        let key: String = key.extract()?;
        if key != "cursor" {
            return Err(PyTypeError::new_err(format!(
                "TriggerResult got an unexpected keyword argument '{key}'"
            )));
        }
        cursor = Some(if value.is_none() {
            None
        } else {
            Some(pythonize::depythonize::<Value>(&value).map_err(|e| {
                PyValueError::new_err(format!("the trigger cursor must be JSON data: {e}"))
            })?)
        });
    }
    Ok(cursor)
}

#[pymethods]
impl PyTriggerResult {
    /// Create a Skip result - condition not met, continue polling.
    #[staticmethod]
    #[pyo3(signature = (**kwargs))]
    fn skip(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        Ok(PyTriggerResult {
            is_fire: false,
            data: None,
            cursor: cursor_keyword(kwargs)?,
        })
    }

    /// Create a Fire result - condition met, trigger the workflow.
    ///
    /// # Arguments
    /// * `context` - Optional context to pass to the workflow
    /// * `cursor` - Optional keyword: the cursor for the next poll
    #[staticmethod]
    #[pyo3(signature = (context=None, **kwargs))]
    fn fire(context: Option<&PyContext>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let data = context.map(|c| c.get_data_clone());
        Ok(PyTriggerResult {
            is_fire: true,
            data,
            cursor: cursor_keyword(kwargs)?,
        })
    }

    fn __repr__(&self) -> String {
        if !self.is_fire {
            "TriggerResult.Skip".to_string()
        } else if self.data.is_none() {
            "TriggerResult.Fire(None)".to_string()
        } else {
            "TriggerResult.Fire(<context>)".to_string()
        }
    }

    /// Check if this is a Fire result
    fn is_fire_result(&self) -> bool {
        self.is_fire
    }

    /// Check if this is a Skip result
    fn is_skip_result(&self) -> bool {
        !self.is_fire
    }
}

impl PyTriggerResult {
    /// The `cursor` keyword the result was made with: `None` when not given
    /// (keep the cursor), `Some(None)` to clear it (CLOACINA-T-1308).
    pub fn cursor(&self) -> Option<Option<Value>> {
        self.cursor.clone()
    }

    /// Convert to Rust TriggerResult by cloning self (for &self callers
    /// such as the cross-API loader-side `PythonTriggerWrapper.poll`).
    pub fn clone_into_rust(&self) -> TriggerResult {
        if !self.is_fire {
            TriggerResult::Skip
        } else {
            let ctx = self.data.clone().map(|d| {
                let mut context = Context::new();
                for (key, value) in d {
                    context.insert(key, value).ok();
                }
                context
            });
            TriggerResult::Fire(ctx)
        }
    }
}
