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

//! The helpers that the nouns share: the HTTP client and its context, the
//! errors, the PID files, the renderers and a test helper for flags.

pub(crate) mod client;
pub(crate) mod client_ctx;
pub(crate) mod error;
#[cfg(test)]
pub(crate) mod flag_list;
pub(crate) mod pid;
pub(crate) mod render;
