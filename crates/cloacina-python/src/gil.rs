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

//! The one safe bridge from async to sync code for the Python bindings, with
//! respect to the GIL (COLLIERY-I-0135).
//!
//! Each sync PyO3 method that must run an async Rust future to the end calls
//! [`py_block_on`]. It is the one place to audit the GIL deadlock rule. Do
//! NOT write `Runtime::new().block_on(...)` or
//! `Handle::current().block_on(...)` at a call site. That code can hold the
//! GIL during the await. This mistake caused the PyO3 and tokio deadlocks of
//! scenarios 30, 32 and 33.
//!
//! SCOPE: this function is for a ONE-SHOT future, from a sync method that
//! holds the GIL. `bindings/runner.rs` intentionally does NOT use it. Its
//! `run_event_loop` is a long-running loop on its own OS thread, and that
//! thread does not hold the GIL. Thus "release the GIL, then block" has no
//! meaning there.

use pyo3::Python;
use std::future::Future;

/// Runs `fut` to the end from a synchronous PyO3 method, safely for the GIL.
///
/// The function RELEASES the GIL with [`Python::detach`] BEFORE it blocks.
/// Thus it never holds the GIL while it waits on a tokio runtime. This rule
/// prevents the PyO3 and tokio deadlocks of scenarios 30, 32 and 33. Never
/// hold the GIL during a `block_on`.
///
/// When the thread has a runtime, the function runs the future on it with
/// `Handle::block_on`. Task bodies run on the `spawn_blocking` pool of the
/// executor, which has a `Handle` and allows a block. Outside a runtime
/// (e.g. unit tests of the Rust bindings, or the admin API on a bare thread),
/// the function makes a temporary current-thread runtime.
pub(crate) fn py_block_on<F, T>(py: Python<'_>, fut: F) -> T
where
    F: Future<Output = T> + Send,
    T: Send,
{
    py.detach(|| match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.block_on(fut),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build fallback current-thread runtime for py_block_on")
            .block_on(fut),
    })
}
