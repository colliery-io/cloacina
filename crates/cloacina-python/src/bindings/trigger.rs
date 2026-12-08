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

/// The Python `TriggerResult` class: the result of a trigger poll.
///
/// Use `TriggerResult.skip()` when the condition is false. Use
/// `TriggerResult.fire(context=None)` when the condition is true. Both take
/// an optional keyword `cursor`: the cursor for the next poll
/// (CLOACINA-T-1308). Without it, the trigger keeps its cursor. With
/// `cursor=None`, the trigger clears its cursor.
#[pyclass(name = "TriggerResult")]
pub struct PyTriggerResult {
    is_fire: bool,
    data: Option<std::collections::HashMap<String, Value>>,
    /// `None`: no `cursor` keyword (keep). `Some(None)`: `cursor=None`
    /// (clear). `Some(Some(v))`: the new cursor.
    cursor: Option<Option<Value>>,
}

/// Reads the `cursor` keyword of `TriggerResult.skip` and `.fire`
/// (CLOACINA-T-1308).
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
    /// Creates a Skip result: the condition is false, and the poll continues.
    #[staticmethod]
    #[pyo3(signature = (**kwargs))]
    fn skip(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        Ok(PyTriggerResult {
            is_fire: false,
            data: None,
            cursor: cursor_keyword(kwargs)?,
        })
    }

    /// Creates a Fire result: the condition is true, and the trigger fires the
    /// workflow.
    ///
    /// # Arguments
    /// * `context` - An optional context for the workflow.
    /// * `cursor` - An optional keyword: the cursor for the next poll.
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

    /// Gives True for a Fire result.
    fn is_fire_result(&self) -> bool {
        self.is_fire
    }

    /// Gives True for a Skip result.
    fn is_skip_result(&self) -> bool {
        !self.is_fire
    }
}

impl PyTriggerResult {
    /// The `cursor` keyword of the result (CLOACINA-T-1308): `None` when the
    /// call did not give it (keep the cursor), `Some(None)` to clear it.
    pub fn cursor(&self) -> Option<Option<Value>> {
        self.cursor.clone()
    }

    /// Converts to the Rust `TriggerResult` with a clone of `self`. It is for
    /// callers with `&self`, such as `PythonTriggerWrapper.poll` of the loader.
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
