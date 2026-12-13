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

//! The packages of the jobs: fetch, cache and load.
//!
//! - [`fetch`]: the requests to the server for the files of a package.
//! - [`cache`]: what the agent fetched for each digest, and the runtimes that
//!   this process loaded.
//! - [`providers`]: the constructor providers that a package carries.
//! - [`rust`]: the load of a Rust package (a library).
//! - [`python`]: the load of a Python package (a source archive).
//!
//! The agent process fetches the files one time for each digest. A worker
//! process reads the files and loads the package (CLOACINA-T-1028).

pub(crate) mod cache;
pub(crate) mod fetch;
pub(crate) mod providers;
pub(crate) mod python;
pub(crate) mod rust;
