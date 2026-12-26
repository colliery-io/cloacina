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

//! `TaskNamespace` for Python: the four-part name of a task (tenant,
//! package, workflow, task), with parsing and parent and sibling checks.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

/// The Python wrapper of `TaskNamespace`.
#[pyclass(name = "TaskNamespace", from_py_object)]
#[derive(Clone, Debug)]
pub struct PyTaskNamespace {
    inner: cloacina::TaskNamespace,
}

#[pymethods]
impl PyTaskNamespace {
    /// Creates a `TaskNamespace`.
    #[new]
    pub fn new(tenant_id: &str, package_name: &str, workflow_id: &str, task_id: &str) -> Self {
        Self {
            inner: cloacina::TaskNamespace::new(tenant_id, package_name, workflow_id, task_id),
        }
    }

    /// Reads a `TaskNamespace` from the string form
    /// `"tenant::package::workflow::task"`.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when `namespace_str` is not in this form.
    #[staticmethod]
    pub fn from_string(namespace_str: &str) -> PyResult<Self> {
        cloacina::TaskNamespace::from_string(namespace_str)
            .map(|inner| Self { inner })
            .map_err(|e| PyValueError::new_err(format!("Invalid namespace format: {}", e)))
    }

    /// The tenant ID.
    #[getter]
    pub fn tenant_id(&self) -> &str {
        &self.inner.tenant_id
    }

    /// The package name.
    #[getter]
    pub fn package_name(&self) -> &str {
        &self.inner.package_name
    }

    /// The workflow ID.
    #[getter]
    pub fn workflow_id(&self) -> &str {
        &self.inner.workflow_id
    }

    /// The task ID.
    #[getter]
    pub fn task_id(&self) -> &str {
        &self.inner.task_id
    }

    /// Gives the parent namespace, with an empty `task_id`.
    pub fn parent(&self) -> Self {
        Self {
            inner: cloacina::TaskNamespace::new(
                &self.inner.tenant_id,
                &self.inner.package_name,
                &self.inner.workflow_id,
                "",
            ),
        }
    }

    /// Gives True when this namespace is a task of the workflow namespace
    /// `parent`.
    pub fn is_child_of(&self, parent: &PyTaskNamespace) -> bool {
        self.inner.tenant_id == parent.inner.tenant_id
            && self.inner.package_name == parent.inner.package_name
            && self.inner.workflow_id == parent.inner.workflow_id
            && !self.inner.task_id.is_empty()
            && parent.inner.task_id.is_empty()
    }

    /// Gives True when the two namespaces are different tasks of the same
    /// workflow.
    pub fn is_sibling_of(&self, other: &PyTaskNamespace) -> bool {
        self.inner.tenant_id == other.inner.tenant_id
            && self.inner.package_name == other.inner.package_name
            && self.inner.workflow_id == other.inner.workflow_id
            && !self.inner.task_id.is_empty()
            && !other.inner.task_id.is_empty()
            && self.inner.task_id != other.inner.task_id
    }

    /// Gives the string form `tenant::package::workflow::task`.
    pub fn __str__(&self) -> String {
        self.inner.to_string()
    }

    /// Gives the string form for `repr()`.
    pub fn __repr__(&self) -> String {
        format!(
            "TaskNamespace('{}', '{}', '{}', '{}')",
            self.inner.tenant_id,
            self.inner.package_name,
            self.inner.workflow_id,
            self.inner.task_id
        )
    }

    /// Gives True when the two namespaces are equal.
    pub fn __eq__(&self, other: &PyTaskNamespace) -> bool {
        self.inner == other.inner
    }

    /// Gives the hash, for sets and dicts.
    pub fn __hash__(&self) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        self.inner.hash(&mut hasher);
        hasher.finish()
    }
}

impl PyTaskNamespace {
    /// Converts from the Rust `TaskNamespace`. For internal use.
    pub fn from_rust(namespace: cloacina::TaskNamespace) -> Self {
        Self { inner: namespace }
    }

    /// Converts to the Rust `TaskNamespace`. For internal use.
    pub fn to_rust(&self) -> cloacina::TaskNamespace {
        self.inner.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_and_getters() {
        Python::initialize();
        let ns = PyTaskNamespace::new("tenant1", "pkg1", "wf1", "task1");
        assert_eq!(ns.tenant_id(), "tenant1");
        assert_eq!(ns.package_name(), "pkg1");
        assert_eq!(ns.workflow_id(), "wf1");
        assert_eq!(ns.task_id(), "task1");
    }

    #[test]
    fn test_from_string_valid() {
        Python::initialize();
        let ns = PyTaskNamespace::from_string("tenant1::pkg1::wf1::task1").unwrap();
        assert_eq!(ns.tenant_id(), "tenant1");
        assert_eq!(ns.package_name(), "pkg1");
        assert_eq!(ns.workflow_id(), "wf1");
        assert_eq!(ns.task_id(), "task1");
    }

    #[test]
    fn test_from_string_invalid() {
        Python::initialize();
        assert!(PyTaskNamespace::from_string("invalid").is_err());
        assert!(PyTaskNamespace::from_string("a::b").is_err());
        assert!(PyTaskNamespace::from_string("a::b::c").is_err());
    }

    #[test]
    fn test_parent() {
        Python::initialize();
        let ns = PyTaskNamespace::new("t", "p", "w", "task1");
        let parent = ns.parent();
        assert_eq!(parent.tenant_id(), "t");
        assert_eq!(parent.package_name(), "p");
        assert_eq!(parent.workflow_id(), "w");
        assert_eq!(parent.task_id(), "");
    }

    #[test]
    fn test_is_child_of() {
        Python::initialize();
        let child = PyTaskNamespace::new("t", "p", "w", "task1");
        let parent = PyTaskNamespace::new("t", "p", "w", "");
        let non_parent = PyTaskNamespace::new("t", "p", "other_wf", "");

        assert!(child.is_child_of(&parent));
        assert!(!child.is_child_of(&non_parent));
        // A parent is not a child of itself
        assert!(!parent.is_child_of(&parent));
    }

    #[test]
    fn test_is_sibling_of() {
        Python::initialize();
        let task1 = PyTaskNamespace::new("t", "p", "w", "task1");
        let task2 = PyTaskNamespace::new("t", "p", "w", "task2");
        let other = PyTaskNamespace::new("t", "p", "other_wf", "task3");

        assert!(task1.is_sibling_of(&task2));
        assert!(!task1.is_sibling_of(&other));
        // A task is not a sibling of itself
        assert!(!task1.is_sibling_of(&task1));
    }

    #[test]
    fn test_str_and_repr() {
        Python::initialize();
        let ns = PyTaskNamespace::new("t", "p", "w", "task1");
        assert_eq!(ns.__str__(), "t::p::w::task1");
        assert_eq!(ns.__repr__(), "TaskNamespace('t', 'p', 'w', 'task1')");
    }

    #[test]
    fn test_eq() {
        Python::initialize();
        let a = PyTaskNamespace::new("t", "p", "w", "task1");
        let b = PyTaskNamespace::new("t", "p", "w", "task1");
        let c = PyTaskNamespace::new("t", "p", "w", "task2");
        assert!(a.__eq__(&b));
        assert!(!a.__eq__(&c));
    }

    #[test]
    fn test_hash_consistency() {
        Python::initialize();
        let a = PyTaskNamespace::new("t", "p", "w", "task1");
        let b = PyTaskNamespace::new("t", "p", "w", "task1");
        assert_eq!(a.__hash__(), b.__hash__());
    }

    #[test]
    fn test_from_rust_to_rust_roundtrip() {
        Python::initialize();
        let rust_ns = cloacina::TaskNamespace::new("t", "p", "w", "task1");
        let py_ns = PyTaskNamespace::from_rust(rust_ns.clone());
        let roundtripped = py_ns.to_rust();
        assert_eq!(rust_ns, roundtripped);
    }
}
