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

//! `WorkflowContext` for Python: the tenant, package and workflow of a set
//! of tasks. The bindings use it to make and resolve the `TaskNamespace` of
//! each task.

use super::namespace::PyTaskNamespace;
use pyo3::prelude::*;

/// `WorkflowContext` manages the namespaces of Python workflows.
#[pyclass(name = "WorkflowContext", from_py_object)]
#[derive(Clone, Debug)]
pub struct PyWorkflowContext {
    tenant_id: String,
    package_name: String,
    workflow_id: String,
}

#[pymethods]
impl PyWorkflowContext {
    /// Creates a `WorkflowContext`.
    #[new]
    pub fn new(tenant_id: &str, package_name: &str, workflow_id: &str) -> Self {
        Self {
            tenant_id: tenant_id.to_string(),
            package_name: package_name.to_string(),
            workflow_id: workflow_id.to_string(),
        }
    }

    /// The tenant ID.
    #[getter]
    pub fn tenant_id(&self) -> &str {
        &self.tenant_id
    }

    /// The package name.
    #[getter]
    pub fn package_name(&self) -> &str {
        &self.package_name
    }

    /// The workflow ID.
    #[getter]
    pub fn workflow_id(&self) -> &str {
        &self.workflow_id
    }

    /// Gives the `TaskNamespace` of a task in this workflow context.
    pub fn task_namespace(&self, task_id: &str) -> PyTaskNamespace {
        PyTaskNamespace::from_rust(cloacina::TaskNamespace::new(
            &self.tenant_id,
            &self.package_name,
            &self.workflow_id,
            task_id,
        ))
    }

    /// Gives the full `TaskNamespace` of a dependency task name in this
    /// context.
    pub fn resolve_dependency(&self, task_name: &str) -> PyTaskNamespace {
        self.task_namespace(task_name)
    }

    /// Gives the workflow namespace, with an empty `task_id`.
    pub fn workflow_namespace(&self) -> PyTaskNamespace {
        PyTaskNamespace::from_rust(cloacina::TaskNamespace::new(
            &self.tenant_id,
            &self.package_name,
            &self.workflow_id,
            "",
        ))
    }

    /// Gives True when the namespace is in this workflow context.
    pub fn contains_namespace(&self, namespace: &PyTaskNamespace) -> bool {
        namespace.tenant_id() == self.tenant_id
            && namespace.package_name() == self.package_name
            && namespace.workflow_id() == self.workflow_id
    }

    /// Gives the string form `tenant::package::workflow`.
    pub fn __str__(&self) -> String {
        format!(
            "{}::{}::{}",
            self.tenant_id, self.package_name, self.workflow_id
        )
    }

    /// Gives the string form for `repr()`.
    pub fn __repr__(&self) -> String {
        format!(
            "WorkflowContext('{}', '{}', '{}')",
            self.tenant_id, self.package_name, self.workflow_id
        )
    }

    /// Gives True when the two contexts are equal.
    pub fn __eq__(&self, other: &PyWorkflowContext) -> bool {
        self.tenant_id == other.tenant_id
            && self.package_name == other.package_name
            && self.workflow_id == other.workflow_id
    }
}

impl PyWorkflowContext {
    /// Gives the default workflow context: `public`, `embedded`, `default`.
    /// It is for backward compatibility.
    #[allow(clippy::should_implement_trait)]
    pub fn default() -> Self {
        Self {
            tenant_id: "public".to_string(),
            package_name: "embedded".to_string(),
            workflow_id: "default".to_string(),
        }
    }

    /// Gives the namespace parts: tenant, package and workflow.
    pub fn as_components(&self) -> (&str, &str, &str) {
        (&self.tenant_id, &self.package_name, &self.workflow_id)
    }
}
