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

//! The thread-local slot of the current `Runtime`, for the Python decorators
//! and the loader.
//!
//! The Python registration paths do not write to the process-wide registries
//! of tasks, workflows and triggers (CLOACINA-T-0509, step 2). They get a
//! scoped [`cloacina::Runtime`] through [`current_runtime`]. The caller,
//! usually [`crate::runtime_impl::CloacinaPythonRuntime`], installs a
//! [`ScopedRuntime`] around the Python import, so that the decorators see it.

use std::cell::RefCell;
use std::sync::Arc;

use cloacina::runtime::Runtime;

thread_local! {
    static CURRENT_RUNTIME: RefCell<Option<Arc<Runtime>>> = const { RefCell::new(None) };
}

/// Gives the `Runtime` of this thread, if the thread has one.
pub fn current_runtime() -> Option<Arc<Runtime>> {
    CURRENT_RUNTIME.with(|slot| slot.borrow().clone())
}

/// An RAII guard that installs a `Runtime` in the thread-local slot while the
/// guard lives.
///
/// `new` gives an error when this thread already has a runtime. A nested
/// guard would change the registration target of the caller, with no error.
pub struct ScopedRuntime {
    _private: (),
}

impl ScopedRuntime {
    /// Installs `runtime` in the thread-local slot. It gives an error when
    /// this thread already has a different runtime.
    ///
    /// # Errors
    ///
    /// Returns an error message when this thread already has a runtime.
    pub fn new(runtime: Arc<Runtime>) -> Result<Self, String> {
        CURRENT_RUNTIME.with(|slot| {
            let mut borrow = slot.borrow_mut();
            if borrow.is_some() {
                return Err(
                    "ScopedRuntime::new called while a Runtime is already installed on this thread"
                        .to_string(),
                );
            }
            *borrow = Some(runtime);
            Ok(())
        })?;
        Ok(Self { _private: () })
    }
}

impl Drop for ScopedRuntime {
    fn drop(&mut self) {
        CURRENT_RUNTIME.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}
