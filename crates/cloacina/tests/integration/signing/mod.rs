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

//! Tests of the keys that sign packages: the trust between owners, and the
//! builder keys of a tenant. The tests of the signature of a package are at the
//! upload (`registry/workflow_registry/upload/tests.rs`) and in
//! `cloacina-server` (`tests/package_signing.rs`).

mod builder_keys;
mod trust_chain;
