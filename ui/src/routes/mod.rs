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

//! Route views (CLOACI-I-0117 IA). `connect` is fully ported (Wave 1); the
//! feature views land per wave — T-0933 (core), T-0934 (graph/operate),
//! T-0935 (admin + charts) — replacing the [`stubs`] placeholders.

pub mod access;
pub mod accounts;
pub mod connect;
pub mod execution_detail;
pub mod executions;
pub mod fleet;
pub mod graph_detail;
pub mod graphs;
pub mod keys;
#[cfg(feature = "e2e-fixtures")]
pub mod markdown_fixture;
pub mod operations;
pub mod overview;
pub mod secrets;
pub mod settings;
pub mod stubs;
pub mod trigger_detail;
pub mod triggers;
pub mod workflow_detail;
pub mod workflow_upload;
pub mod workflows;
