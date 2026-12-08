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

//! Value objects of the Python API: the retry policy classes, and
//! re-exports of `TaskNamespace` and `WorkflowContext` for the bindings.

// Re-exported from the crate root for the bindings.
pub use crate::namespace::PyTaskNamespace;
pub use crate::workflow_context::PyWorkflowContext;

// Retry value objects remain local
pub mod retry;
pub use retry::{PyBackoffStrategy, PyRetryCondition, PyRetryPolicy, PyRetryPolicyBuilder};
