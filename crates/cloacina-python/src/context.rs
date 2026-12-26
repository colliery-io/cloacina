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

//! `Context` for Python: a wrapper of `cloacina::Context<serde_json::Value>`
//! that acts like a dict. A Python task reads and writes it, and reads the
//! secrets of the execution through it.

use pyo3::prelude::*;
use pyo3::types::PyDict;
use pythonize::{depythonize, pythonize};
use serde_json;

/// `PyContext`: the Python wrapper of the Rust `Context<serde_json::Value>`.
#[pyclass(name = "Context", from_py_object)]
#[derive(Debug)]
pub struct PyContext {
    /// The wrapped Rust context. Its values are JSON values.
    pub inner: cloacina::Context<serde_json::Value>,
}

#[pymethods]
impl PyContext {
    /// Creates a context. It is empty, or it holds the keys of the optional
    /// `data` dict.
    ///
    /// # Errors
    ///
    /// Returns an error when a key of `data` is not a string, or when a value cannot become JSON.
    /// Returns a `ValueError` when the context refuses a key.
    #[new]
    #[pyo3(signature = (data = None))]
    pub fn new(data: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let mut context = cloacina::Context::new();

        if let Some(dict) = data {
            for (key, value) in dict.iter() {
                let key_str: String = key.extract()?;
                let json_value: serde_json::Value = depythonize(&value)?;
                context.insert(key_str, json_value).map_err(|e| {
                    PyErr::new::<pyo3::exceptions::PyValueError, _>(format!(
                        "Failed to insert key: {}",
                        e
                    ))
                })?;
            }
        }

        Ok(PyContext { inner: context })
    }

    /// Gives the value of `key`, or `default` when the key is not there.
    ///
    /// # Errors
    ///
    /// Returns an error when the value cannot become a Python object.
    #[pyo3(signature = (key, default = None))]
    pub fn get(&self, key: &str, default: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        match self.inner.get(key) {
            Some(value) => Python::attach(|py| Ok(pythonize(py, value)?.into())),
            None => match default {
                Some(default_value) => Ok(default_value.clone().into()),
                None => Python::attach(|py| Ok(py.None())),
            },
        }
    }

    /// The attempt number of the running task (CLOACINA-T-1174): 1 for the
    /// first run, 2 for the first retry. It is `None` in a context that no
    /// executor made. The value is the same as `context.get("task_attempt")`.
    #[getter]
    pub fn attempt(&self) -> Option<u32> {
        self.inner.attempt()
    }

    /// Sets a value in the context. It inserts a new key or updates a key.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` cannot become JSON.
    /// Returns a `ValueError` when the insert or the update of the key fails.
    pub fn set(&mut self, key: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let json_value: serde_json::Value = depythonize(value)?;

        if self.inner.get(key).is_some() {
            self.inner.update(key, json_value)
        } else {
            self.inner.insert(key, json_value)
        }
        .map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyValueError, _>(format!(
                "Failed to set key '{}': {}",
                key, e
            ))
        })
    }

    /// Updates the value of a key. A key that is not there raises `KeyError`.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` cannot become JSON. Returns a `KeyError` when the key is not
    /// there.
    pub fn update(&mut self, key: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let json_value: serde_json::Value = depythonize(value)?;
        self.inner.update(key, json_value).map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyKeyError, _>(format!("Key not found: {}", e))
        })
    }

    /// Inserts a new key. A key that is there raises `ValueError`.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` cannot become JSON. Returns a `ValueError` when the key is
    /// there.
    pub fn insert(&mut self, key: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let json_value: serde_json::Value = depythonize(value)?;
        self.inner.insert(key, json_value).map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyValueError, _>(format!("Key already exists: {}", e))
        })
    }

    /// Removes a key and gives its value, or `None` when the key is not there.
    ///
    /// # Errors
    ///
    /// Returns an error when the value cannot become a Python object.
    pub fn remove(&mut self, key: &str) -> PyResult<Option<Py<PyAny>>> {
        match self.inner.remove(key) {
            Some(value) => Python::attach(|py| Ok(Some(pythonize(py, &value)?.into()))),
            None => Ok(None),
        }
    }

    /// Gives the context as a Python dict.
    ///
    /// # Errors
    ///
    /// Returns an error when the data cannot become a Python object.
    pub fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(pythonize(py, self.inner.data())?.into())
    }

    /// Sets each key of a Python dict in the context.
    ///
    /// # Errors
    ///
    /// Returns an error when a key of `data` is not a string, or when a value cannot become JSON.
    /// Returns a `ValueError` when the insert or the update of a key fails.
    pub fn update_from_dict(&mut self, data: &Bound<'_, PyDict>) -> PyResult<()> {
        for (key, value) in data.iter() {
            let key_str: String = key.extract()?;
            let json_value: serde_json::Value = depythonize(&value)?;

            if self.inner.get(&key_str).is_some() {
                self.inner.update(key_str, json_value)
            } else {
                self.inner.insert(key_str, json_value)
            }
            .map_err(|e| {
                PyErr::new::<pyo3::exceptions::PyValueError, _>(format!(
                    "Failed to update from dict: {}",
                    e
                ))
            })?;
        }
        Ok(())
    }

    /// Writes the context as a JSON string.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the context cannot become JSON.
    pub fn to_json(&self) -> PyResult<String> {
        self.inner.to_json().map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyValueError, _>(format!(
                "Failed to serialize to JSON: {}",
                e
            ))
        })
    }

    /// Creates a context from a JSON string.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when `json_str` is not a valid JSON form of a context.
    #[staticmethod]
    pub fn from_json(json_str: &str) -> PyResult<Self> {
        let context = cloacina::Context::from_json(json_str.to_string()).map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyValueError, _>(format!(
                "Failed to deserialize from JSON: {}",
                e
            ))
        })?;
        Ok(PyContext { inner: context })
    }

    /// Gives the number of keys in the context.
    pub fn __len__(&self) -> usize {
        self.inner.data().len()
    }

    /// Gives True when the context has the key.
    pub fn __contains__(&self, key: &str) -> bool {
        self.inner.get(key).is_some()
    }

    /// Gives the string form of the context.
    pub fn __repr__(&self) -> String {
        match self.inner.to_json() {
            Ok(json) => format!("Context({})", json),
            Err(_) => "Context(<serialization error>)".to_string(),
        }
    }

    /// Gives the value of a key, as a dict does. A key with the value `None`
    /// gives `None`. Only a key that is not there raises `KeyError`.
    ///
    /// # Errors
    ///
    /// Returns a `KeyError` when the key is not there.
    /// Returns an error when the value cannot become a Python object.
    pub fn __getitem__(&self, key: &str) -> PyResult<Py<PyAny>> {
        match self.inner.get(key) {
            Some(value) => Python::attach(|py| Ok(pythonize(py, value)?.into())),
            None => Err(PyErr::new::<pyo3::exceptions::PyKeyError, _>(format!(
                "Key not found: '{}'",
                key
            ))),
        }
    }

    /// Sets the value of a key, as a dict does.
    ///
    /// # Errors
    ///
    /// Returns the errors of `set`.
    pub fn __setitem__(&mut self, key: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.set(key, value)
    }

    /// Deletes a key, as a dict does. A key that is not there raises `KeyError`.
    ///
    /// # Errors
    ///
    /// Returns a `KeyError` when the key is not there.
    /// Returns an error when the removed value cannot become a Python object.
    pub fn __delitem__(&mut self, key: &str) -> PyResult<()> {
        match self.remove(key)? {
            Some(_) => Ok(()),
            None => Err(PyErr::new::<pyo3::exceptions::PyKeyError, _>(format!(
                "Key not found: '{}'",
                key
            ))),
        }
    }

    /// Reads a resolved secret by name, and gives a dict of its
    /// `{field: value}` pairs (COLLIERY-I-0132, CLOACINA-T-0864).
    ///
    /// The method calls the SAME Rust [`cloacina::Context::secret`] accessor.
    /// It uses the SAME `SecretResolver` that the runtime put on this context
    /// for the execution. Thus it knows the aliases of the `{"$secret"}` map of
    /// the instance (CLOACINA-T-0859). `name` can be the declared local name or the
    /// name of the secret.
    ///
    /// No leak: only the caller gets the resolved value. The method never
    /// writes it into the serialized `data` of the context. Thus the value
    /// cannot get to `schedules.params`, the fires log or the execution
    /// history.
    ///
    /// Errors:
    /// - `RuntimeError`: this execution has no resolver (no
    ///   `CLOACINA_SECRET_KEK`), or the backend fails.
    /// - `KeyError`: the secret does not exist.
    /// - `PermissionError`: the execution has no grant for the name.
    ///
    /// # Errors
    ///
    /// Returns the errors of the list above.
    /// Returns an error when Python cannot set an item of the dict.
    pub fn secret(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let fields = crate::gil::py_block_on(py, self.inner.secret(name))
            .map_err(secret_access_error_to_pyerr)?;
        let dict = PyDict::new(py);
        for (field, value) in fields {
            dict.set_item(field, value)?;
        }
        Ok(dict.into())
    }

    /// Reads one field of a named secret. It is a short form of
    /// [`Self::secret`].
    ///
    /// The resolver, the aliases, the no-leak rule and the errors are the same
    /// as for [`Self::secret`]. Also, a secret with no field of that name
    /// raises `KeyError`.
    ///
    /// # Errors
    ///
    /// Returns the errors of `secret`. Returns a `KeyError` when the secret has no field of that
    /// name.
    pub fn secret_field(&self, py: Python<'_>, name: &str, field: &str) -> PyResult<String> {
        crate::gil::py_block_on(py, self.inner.secret_field(name, field))
            .map_err(secret_access_error_to_pyerr)
    }
}

/// Converts a Rust [`cloacina::SecretAccessError`] to a clear Python
/// exception.
///
/// - `NotConfigured` and `Backend` give `RuntimeError` (a fault of the
///   environment or the backend).
/// - `NotFound` and `FieldNotFound` give `KeyError` (no such name or field).
/// - `NotGranted` gives `PermissionError` (the grant check refused it).
///
/// The `Display` message never holds plaintext. It names the secret or the
/// field, never a value.
fn secret_access_error_to_pyerr(err: cloacina::SecretAccessError) -> PyErr {
    use cloacina::SecretAccessError as E;
    let msg = err.to_string();
    match err {
        E::NotConfigured | E::Backend(_) => pyo3::exceptions::PyRuntimeError::new_err(msg),
        E::NotFound(_) | E::FieldNotFound { .. } => pyo3::exceptions::PyKeyError::new_err(msg),
        E::NotGranted(_) => pyo3::exceptions::PyPermissionError::new_err(msg),
    }
}

impl PyContext {
    /// Creates a `PyContext` from a Rust `Context`. For internal use.
    pub fn from_rust_context(context: cloacina::Context<serde_json::Value>) -> Self {
        PyContext { inner: context }
    }

    /// Gives the inner Rust `Context`. For internal use.
    pub fn into_inner(self) -> cloacina::Context<serde_json::Value> {
        self.inner
    }

    /// Gives a clone of the inner Rust `Context`. For internal use.
    pub fn clone_inner(&self) -> cloacina::Context<serde_json::Value> {
        self.inner.clone_data()
    }

    /// Gives a clone of the context data as a `HashMap`. For internal use.
    pub fn get_data_clone(&self) -> std::collections::HashMap<String, serde_json::Value> {
        self.inner.data().clone()
    }
}

/// A manual `Clone`, because `Context<T>` does not implement `Clone`.
///
/// It calls `Context::clone_data`. That method clones the data map AND keeps
/// the `Arc` handle of the secret resolver. This is necessary (CLOACINA-T-0864).
///
/// The executor puts the resolver on the Rust `Context` before it runs a
/// Python body. The body gets `py_context.clone()` (see
/// `PythonTaskWrapper::execute`). A new `Context::new()` here drops the
/// resolver. Then `context.secret(...)` in the task body fails with
/// `NotConfigured`, although the runtime has a resolver.
impl Clone for PyContext {
    fn clone(&self) -> Self {
        PyContext {
            inner: self.inner.clone_data(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::PyDict;

    #[test]
    fn test_new_empty() {
        Python::initialize();
        let ctx = PyContext::new(None).unwrap();
        assert_eq!(ctx.__len__(), 0);
    }

    #[test]
    fn test_new_from_dict() {
        Python::initialize();
        Python::attach(|py| {
            let dict = PyDict::new(py);
            dict.set_item("key", "value").unwrap();
            let ctx = PyContext::new(Some(&dict.as_borrowed())).unwrap();
            assert_eq!(ctx.__len__(), 1);
            assert!(ctx.__contains__("key"));
        });
    }

    #[test]
    fn test_set_and_get() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = 42i64.into_pyobject(py).unwrap();
            ctx.set("answer", &val.as_borrowed()).unwrap();

            let result = ctx.get("answer", None).unwrap();
            let extracted: i64 = result.extract(py).unwrap();
            assert_eq!(extracted, 42);
        });
    }

    #[test]
    fn test_insert_new_key() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = "hello".into_pyobject(py).unwrap();
            ctx.insert("greeting", &val.as_borrowed()).unwrap();
            assert!(ctx.__contains__("greeting"));
        });
    }

    #[test]
    fn test_insert_duplicate_errors() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = "hello".into_pyobject(py).unwrap();
            ctx.insert("key", &val.as_borrowed()).unwrap();
            let val2 = "world".into_pyobject(py).unwrap();
            assert!(ctx.insert("key", &val2.as_borrowed()).is_err());
        });
    }

    #[test]
    fn test_update_existing_key() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = "hello".into_pyobject(py).unwrap();
            ctx.insert("key", &val.as_borrowed()).unwrap();
            let val2 = "world".into_pyobject(py).unwrap();
            ctx.update("key", &val2.as_borrowed()).unwrap();

            let result = ctx.get("key", None).unwrap();
            let extracted: String = result.extract(py).unwrap();
            assert_eq!(extracted, "world");
        });
    }

    #[test]
    fn test_update_missing_key_errors() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = "hello".into_pyobject(py).unwrap();
            assert!(ctx.update("missing", &val.as_borrowed()).is_err());
        });
    }

    #[test]
    fn test_remove_existing() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = 99i64.into_pyobject(py).unwrap();
            ctx.insert("num", &val.as_borrowed()).unwrap();

            let removed = ctx.remove("num").unwrap();
            assert!(removed.is_some());
            assert_eq!(ctx.__len__(), 0);
        });
    }

    #[test]
    fn test_getitem_null_value_returns_none() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            ctx.__setitem__("k", &py.None().into_bound(py)).unwrap();
            let value = ctx.__getitem__("k").unwrap();
            assert!(value.is_none(py));

            let err = ctx.__getitem__("missing").unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyKeyError>(py));
        });
    }

    #[test]
    fn test_remove_missing_returns_none() {
        Python::initialize();
        let mut ctx = PyContext::new(None).unwrap();
        let removed = ctx.remove("nope").unwrap();
        assert!(removed.is_none());
    }

    #[test]
    fn test_len_and_contains() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            assert_eq!(ctx.__len__(), 0);
            assert!(!ctx.__contains__("a"));

            let val = 1i64.into_pyobject(py).unwrap();
            ctx.insert("a", &val.as_borrowed()).unwrap();
            assert_eq!(ctx.__len__(), 1);
            assert!(ctx.__contains__("a"));
        });
    }

    #[test]
    fn test_to_json_and_from_json() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = "bar".into_pyobject(py).unwrap();
            ctx.insert("foo", &val.as_borrowed()).unwrap();

            let json = ctx.to_json().unwrap();
            let ctx2 = PyContext::from_json(&json).unwrap();
            assert_eq!(ctx2.__len__(), 1);
            assert!(ctx2.__contains__("foo"));

            let result = ctx2.get("foo", None).unwrap();
            let extracted: String = result.extract(py).unwrap();
            assert_eq!(extracted, "bar");
        });
    }

    #[test]
    fn test_to_dict() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = 42i64.into_pyobject(py).unwrap();
            ctx.insert("x", &val.as_borrowed()).unwrap();

            let dict_obj = ctx.to_dict(py).unwrap();
            let dict = dict_obj.cast_bound::<PyDict>(py).unwrap();
            let x_val: i64 = dict.get_item("x").unwrap().unwrap().extract().unwrap();
            assert_eq!(x_val, 42);
        });
    }

    #[test]
    fn test_repr() {
        Python::initialize();
        let ctx = PyContext::new(None).unwrap();
        let repr = ctx.__repr__();
        assert!(repr.starts_with("Context("));
    }

    #[test]
    fn test_from_rust_context_and_clone_inner() {
        Python::initialize();
        let mut rust_ctx = cloacina::Context::new();
        rust_ctx
            .insert("k".to_string(), serde_json::json!("v"))
            .unwrap();
        let py_ctx = PyContext::from_rust_context(rust_ctx);
        assert!(py_ctx.__contains__("k"));

        let cloned = py_ctx.clone_inner();
        assert_eq!(cloned.get("k"), Some(&serde_json::json!("v")));
    }

    /// CLOACINA-T-1174: `context.attempt` reads the number that the executor
    /// wrote.
    #[test]
    fn test_attempt_reads_the_executor_key() {
        Python::initialize();
        let ctx = PyContext::new(None).unwrap();
        assert_eq!(ctx.attempt(), None);

        let mut rust_ctx = cloacina::Context::new();
        rust_ctx
            .insert(cloacina::TASK_ATTEMPT_KEY, serde_json::json!(1))
            .unwrap();
        let ctx = PyContext::from_rust_context(rust_ctx);
        assert_eq!(ctx.attempt(), Some(1));
        assert!(ctx.__contains__("task_attempt"));
    }

    #[test]
    fn test_clone_preserves_data() {
        Python::initialize();
        Python::attach(|py| {
            let mut ctx = PyContext::new(None).unwrap();
            let val = "hello".into_pyobject(py).unwrap();
            ctx.insert("key", &val.as_borrowed()).unwrap();

            let cloned = ctx.clone();
            assert_eq!(cloned.__len__(), 1);
            assert!(cloned.__contains__("key"));
        });
    }

    // ── Secret read accessor (COLLIERY-I-0132 / CLOACINA-T-0864) ───────────────────────
    //
    // These drive the Python `secret`/`secret_field` bindings through the SAME
    // Rust `Context::secret` accessor a task body would, using an in-memory test
    // `SecretResolver` (no DB/KEK), and assert read parity, the no-leak
    // guarantee, alias-awareness, and the Python exception mapping.

    use async_trait::async_trait;
    use cloacina::{SecretResolver, SecretResolverError};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    /// A resolver in memory. It gives the loaded fields, else `NotFound`.
    struct MapResolver {
        secrets: HashMap<String, BTreeMap<String, String>>,
    }

    #[async_trait]
    impl SecretResolver for MapResolver {
        async fn resolve(
            &self,
            name: &str,
        ) -> Result<BTreeMap<String, String>, SecretResolverError> {
            self.secrets
                .get(name)
                .cloned()
                .ok_or_else(|| SecretResolverError::NotFound(name.to_string()))
        }
    }

    fn ctx_with_secret(name: &str, fields: &[(&str, &str)]) -> PyContext {
        let mut field_map = BTreeMap::new();
        for (k, v) in fields {
            field_map.insert(k.to_string(), v.to_string());
        }
        let mut secrets = HashMap::new();
        secrets.insert(name.to_string(), field_map);
        let resolver: Arc<dyn SecretResolver> = Arc::new(MapResolver { secrets });
        let rust_ctx = cloacina::Context::<serde_json::Value>::new().with_secret_resolver(resolver);
        PyContext::from_rust_context(rust_ctx)
    }

    #[test]
    fn test_secret_returns_resolved_fields() {
        Python::initialize();
        Python::attach(|py| {
            let ctx = ctx_with_secret(
                "db_prod",
                &[("password", "hunter2"), ("host", "db.internal")],
            );

            let result = ctx.secret(py, "db_prod").unwrap();
            let dict = result.cast_bound::<PyDict>(py).unwrap();
            let pw: String = dict
                .get_item("password")
                .unwrap()
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(pw, "hunter2");
            let host: String = dict.get_item("host").unwrap().unwrap().extract().unwrap();
            assert_eq!(host, "db.internal");
        });
    }

    #[test]
    fn test_secret_field_returns_single_value() {
        Python::initialize();
        Python::attach(|py| {
            let ctx = ctx_with_secret("db_prod", &[("password", "hunter2")]);
            let pw = ctx.secret_field(py, "db_prod", "password").unwrap();
            assert_eq!(pw, "hunter2");
        });
    }

    #[test]
    fn test_secret_is_alias_aware_through_secret_refs_map() {
        Python::initialize();
        Python::attach(|py| {
            // Build a context whose data carries the CLOACINA-T-0859 `{"$secret"}` alias
            // map (name→name, no values) mapping local binding `creds` → `db_prod`.
            let mut field_map = BTreeMap::new();
            field_map.insert("token".to_string(), "abc123".to_string());
            let mut secrets = HashMap::new();
            secrets.insert("db_prod".to_string(), field_map);
            let resolver: Arc<dyn SecretResolver> = Arc::new(MapResolver { secrets });

            let mut rust_ctx =
                cloacina::Context::<serde_json::Value>::new().with_secret_resolver(resolver);
            // The alias map key is the crate-internal SECRET_REFS_KEY constant.
            rust_ctx
                .insert(
                    "__cloacina_secret_refs__".to_string(),
                    serde_json::json!({"creds": "db_prod"}),
                )
                .unwrap();
            let ctx = PyContext::from_rust_context(rust_ctx);

            // Read by the LOCAL binding name; alias map routes it to `db_prod`.
            let token = ctx.secret_field(py, "creds", "token").unwrap();
            assert_eq!(token, "abc123");
        });
    }

    #[test]
    fn test_secret_value_not_leaked_into_serialized_data() {
        Python::initialize();
        Python::attach(|py| {
            let ctx = ctx_with_secret(
                "db_prod",
                &[("password", "hunter2"), ("host", "db.internal")],
            );

            // Read the secret, then confirm no plaintext entered the context.
            let _ = ctx.secret(py, "db_prod").unwrap();
            let _ = ctx.secret_field(py, "db_prod", "password").unwrap();

            let json = ctx.to_json().unwrap();
            assert!(!json.contains("hunter2"), "secret leaked into json: {json}");
            assert!(
                !json.contains("db.internal"),
                "secret leaked into json: {json}"
            );
            // Nothing was stashed back into the context data at all.
            assert_eq!(ctx.__len__(), 0);
        });
    }

    #[test]
    fn test_secret_not_configured_raises_runtime_error() {
        Python::initialize();
        Python::attach(|py| {
            // A context with NO resolver attached.
            let ctx = PyContext::new(None).unwrap();
            let err = ctx.secret(py, "db_prod").unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyRuntimeError>(py));
        });
    }

    #[test]
    fn test_secret_not_found_raises_key_error() {
        Python::initialize();
        Python::attach(|py| {
            let ctx = ctx_with_secret("db_prod", &[("password", "hunter2")]);
            let err = ctx.secret(py, "does_not_exist").unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyKeyError>(py));
        });
    }

    #[test]
    fn test_secret_field_missing_field_raises_key_error() {
        Python::initialize();
        Python::attach(|py| {
            let ctx = ctx_with_secret("db_prod", &[("password", "hunter2")]);
            let err = ctx
                .secret_field(py, "db_prod", "no_such_field")
                .unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyKeyError>(py));
        });
    }

    /// The Python task body gets `py_context.clone()` (see
    /// `PythonTaskWrapper::execute`). Thus `clone()` MUST keep the resolver.
    /// Without it, `context.secret(...)` fails with `NotConfigured` in a real
    /// execution, although the runtime has a resolver. This test runs that
    /// path.
    #[test]
    fn test_clone_preserves_secret_resolver() {
        Python::initialize();
        Python::attach(|py| {
            let ctx = ctx_with_secret("db_prod", &[("password", "hunter2")]);
            let cloned = ctx.clone();
            assert!(
                cloned.inner.has_secret_resolver(),
                "clone dropped the secret resolver handle"
            );
            let pw = cloned.secret_field(py, "db_prod", "password").unwrap();
            assert_eq!(pw, "hunter2");
        });
    }
}
