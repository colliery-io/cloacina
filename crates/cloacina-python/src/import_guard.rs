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

//! Supervision of the module imports of Python packages (CLOACINA-T-0919).
//!
//! During a package import, user code runs any statement at module scope.
//! If the code never returns, the import thread never returns. Cloacina
//! embeds ONE CPython interpreter in each process. Thus an import thread that
//! keeps the GIL stops all Python work in the process.
//!
//! Before this module, the only protection was a timeout on the join. The
//! timeout *returned* to the caller, but the thread continued to run. The
//! package load reported a failure. Then the process could not load a Python
//! package until a restart, and nothing told the operator.
//!
//! # The two steps
//!
//! 1. **Interrupt.** A *pure-Python* infinite loop does NOT keep the GIL:
//!    the eval breaker of CPython switches threads every few milliseconds.
//!    Thus a different thread can take the GIL. It then puts an asynchronous
//!    exception into the hung thread with `PyThreadState_SetAsyncExc`.
//!
//!    Python raises the exception at the next bytecode boundary of the hung
//!    thread. The import unwinds, the thread joins, and the interpreter stays
//!    healthy. This step stops the most frequent cases: `while True: pass`,
//!    a comprehension with no end, or a spin-wait.
//!
//! 2. **Surface.** An interrupt cannot stop all hangs. A hang inside a C
//!    extension never gets back to the eval loop, so it never gets to a
//!    bytecode boundary. Code that catches `BaseException` inside its own loop
//!    can discard the exception. The supervisor cannot tell these cases apart.
//!
//!    When the join fails after the grace time, the supervisor sets the
//!    process-wide wedged flag
//!    (`cloacina::python_runtime::mark_python_runtime_wedged`). The flag sets
//!    the `cloacina_python_runtime_wedged` gauge, logs an `error!`, and makes
//!    `/ready` fail. Thus the operator sees a broken replica. Python support
//!    does not stop with no sign.
//!
//! A note on `time.sleep`: it releases the GIL, so a sleeping thread does not
//! block the interrupter. But the async exception arrives only when the sleep
//! returns. Thus a long sleep looks like a wedge until it ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use pyo3::prelude::*;
use pyo3::type_object::PyTypeInfo;

use crate::loader::PythonLoaderError;

/// The default timeout of a Python module import, in seconds.
pub const DEFAULT_IMPORT_TIMEOUT_SECS: u64 = 60;

/// The environment variable that overrides the import timeout.
///
/// With it, tests and operators with very slow packages can change the 60 s
/// default. A test with a hostile fixture cannot wait one minute.
pub const IMPORT_TIMEOUT_ENV: &str = "CLOACINA_PYTHON_IMPORT_TIMEOUT_SECS";

/// The time that the interrupter thread has to take the GIL.
///
/// A pure-Python loop releases the GIL every few milliseconds. Thus, when the
/// interrupter cannot take the GIL in this time, a C call holds it and does
/// not return to the eval loop.
const GIL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// The time that the hung thread has to unwind after the async exception
/// arrives.
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);

/// The number of attempts to put in the async exception, before the
/// supervisor marks the runtime as wedged.
///
/// The value is two, not one. When the target is inside a C call, Python
/// discards the exception. A second attempt after the grace time stops a
/// thread that got back to the eval loop in that time.
const INTERRUPT_ATTEMPTS: u32 = 2;

/// The poll interval of the join loops.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pyo3::create_exception!(
    cloaca,
    ImportTimeout,
    pyo3::exceptions::PyBaseException,
    "Raised inside a packaged-workflow import thread that exceeded the \
     import deadline. Inherits BaseException so a module-scope `except \
     Exception` cannot swallow the deadline."
);

/// Gives the import timeout: [`IMPORT_TIMEOUT_ENV`] when it is a positive
/// integer, else [`DEFAULT_IMPORT_TIMEOUT_SECS`].
pub fn import_timeout() -> Duration {
    match std::env::var(IMPORT_TIMEOUT_ENV) {
        Ok(raw) => match raw.trim().parse::<u64>() {
            Ok(secs) if secs > 0 => Duration::from_secs(secs),
            _ => {
                tracing::warn!(
                    value = %raw,
                    "{IMPORT_TIMEOUT_ENV} is not a positive integer — using the {DEFAULT_IMPORT_TIMEOUT_SECS}s default"
                );
                Duration::from_secs(DEFAULT_IMPORT_TIMEOUT_SECS)
            }
        },
        Err(_) => Duration::from_secs(DEFAULT_IMPORT_TIMEOUT_SECS),
    }
}

/// Refuses to start an import after a wedge of the interpreter.
///
/// Without this check, each later load starts a thread. The thread waits
/// forever for a GIL that no thread releases. Each attempt then loses a
/// thread, and a clear failure becomes a hang. This function fails at once,
/// with the first cause. Only a restart removes the wedge.
///
/// # Errors
///
/// Returns `PythonLoaderError::RuntimeError` when the interpreter has a wedge, with its first
/// cause.
pub fn ensure_python_runtime_usable(label: &str) -> Result<(), PythonLoaderError> {
    match cloacina::python_runtime::python_runtime_wedged_reason() {
        Some(reason) => Err(PythonLoaderError::RuntimeError(format!(
            "refusing to import '{label}': {reason}. The embedded Python interpreter \
             is unrecoverable in this process — restart it."
        ))),
        None => Ok(()),
    }
}

/// A shared slot with the Python thread ID (`threading.get_ident()`) of an
/// import thread. With it, the supervisor can send
/// `PyThreadState_SetAsyncExc` to that thread. `-1` means "no ID yet".
#[derive(Debug, Default)]
pub struct ImportThreadIdent(AtomicI64);

impl ImportThreadIdent {
    /// Creates an empty slot. Its value is `-1` until the import thread records its ID.
    pub fn new() -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(-1)))
    }

    /// Records the Python ID of the CURRENT thread. The import thread calls it
    /// when it holds the GIL, before user code runs.
    pub fn record(&self, py: Python<'_>) {
        match py
            .import("threading")
            .and_then(|t| t.call_method0("get_ident"))
            .and_then(|id| id.extract::<i64>())
        {
            Ok(ident) => self.0.store(ident, Ordering::SeqCst),
            Err(e) => tracing::warn!(
                error = %e,
                "could not record Python thread ident — an import hang on this \
                 thread will not be interruptible"
            ),
        }
    }

    fn get(&self) -> Option<i64> {
        match self.0.load(Ordering::SeqCst) {
            -1 => None,
            id => Some(id),
        }
    }
}

/// The result of an attempt to interrupt a hung import thread.
#[derive(Debug, PartialEq, Eq)]
enum InterruptOutcome {
    /// The supervisor put the async exception on the state of the target
    /// thread.
    Injected,
    /// The supervisor could not take the GIL in [`GIL_ACQUIRE_TIMEOUT`]. A C
    /// call almost certainly holds it and does not release it.
    GilUnavailable,
    /// `PyThreadState_SetAsyncExc` found no thread with that ID (the thread
    /// stopped), or the thread did not record its ID.
    NoSuchThread,
}

/// Puts [`ImportTimeout`] into the Python thread `ident`.
///
/// A temporary thread does the work. Thus a GIL that never becomes free
/// cannot hang the supervisor.
fn inject_async_exception(ident: i64) -> InterruptOutcome {
    let worker = std::thread::spawn(move || -> i32 {
        Python::attach(|py| {
            // SAFETY: the GIL is held for the duration of this call (required
            // by PyThreadState_SetAsyncExc, which walks the interpreter's
            // thread-state list). `exc` is a borrowed reference to a type
            // object that outlives the call — CPython INCREFs it itself.
            let exc = ImportTimeout::type_object(py);
            let modified =
                unsafe { pyo3::ffi::PyThreadState_SetAsyncExc(ident as _, exc.as_ptr()) };

            // Documented revert protocol: a return value > 1 means the call
            // did something unexpected (more than one thread state matched);
            // the caller must clear the pending exception by calling again
            // with NULL, or those threads carry an exception nobody asked for.
            if modified > 1 {
                unsafe {
                    pyo3::ffi::PyThreadState_SetAsyncExc(ident as _, std::ptr::null_mut());
                }
            }
            modified
        })
    });

    let deadline = Instant::now() + GIL_ACQUIRE_TIMEOUT;
    while Instant::now() < deadline {
        if worker.is_finished() {
            return match worker.join() {
                Ok(1) => InterruptOutcome::Injected,
                Ok(0) => InterruptOutcome::NoSuchThread,
                // >1 was reverted above; treat as "not usefully injected".
                Ok(_) | Err(_) => InterruptOutcome::NoSuchThread,
            };
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    // The scratch thread is abandoned; it is parked in PyGILState_Ensure and
    // will finish harmlessly if the GIL is ever released.
    InterruptOutcome::GilUnavailable
}

/// Polls `handle` until it finishes or `timeout` ends. Gives True when the
/// thread finished.
fn join_within<T>(handle: &std::thread::JoinHandle<T>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if handle.is_finished() {
            return true;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    handle.is_finished()
}

/// Waits for the import thread of a Python package. When the thread passes
/// the deadline, the function interrupts it, then surfaces the wedge.
///
/// `label` names the package (or the graph) in the logs and in the wedge
/// reason. `ident` must be the slot that the import thread filled with
/// [`ImportThreadIdent::record`].
///
/// # Errors
///
/// Returns the error of the import thread, or `PythonLoaderError::RuntimeError` when the thread
/// panics.
/// Returns `PythonLoaderError::RuntimeError` when the import passes the deadline.
/// After an interrupt that fails, the function also marks the interpreter as wedged.
pub fn supervise_import<T>(
    label: &str,
    handle: std::thread::JoinHandle<Result<T, PythonLoaderError>>,
    ident: Arc<ImportThreadIdent>,
    timeout: Duration,
) -> Result<T, PythonLoaderError> {
    // Happy path: the import finishes inside the deadline.
    if join_within(&handle, timeout) {
        return handle.join().map_err(|_| {
            PythonLoaderError::RuntimeError("Python import thread panicked".to_string())
        })?;
    }

    tracing::error!(
        package = %label,
        timeout_secs = timeout.as_secs(),
        "Python import exceeded its deadline — attempting to interrupt the \
         import thread (CLOACI-T-0919)"
    );

    let Some(thread_ident) = ident.get() else {
        return wedge(
            label,
            "import thread ident was never recorded (hang before the GIL was acquired)",
        );
    };

    for attempt in 1..=INTERRUPT_ATTEMPTS {
        match inject_async_exception(thread_ident) {
            InterruptOutcome::Injected => {
                if join_within(&handle, INTERRUPT_GRACE) {
                    // Recovered: the thread unwound, the GIL is back, the
                    // interpreter is healthy. Only THIS package load fails.
                    cloacina::python_runtime::record_python_import_interrupted();
                    tracing::error!(
                        package = %label,
                        attempt,
                        "Python import hang INTERRUPTED — the import thread unwound and \
                         the interpreter stayed healthy. The package failed to load; its \
                         module-scope code must not block."
                    );
                    // Drain the thread's own result (an ImportTimeout PyErr)
                    // and replace it with a message the operator can act on.
                    let _ = handle.join();
                    return Err(PythonLoaderError::RuntimeError(format!(
                        "Python import for '{label}' timed out after {}s and was interrupted — \
                         module-scope code must not block (the import thread was recovered)",
                        timeout.as_secs()
                    )));
                }
                tracing::warn!(
                    package = %label,
                    attempt,
                    "async exception was injected but the import thread did not unwind \
                     within the grace window"
                );
            }
            InterruptOutcome::GilUnavailable => {
                return wedge(
                    label,
                    "the GIL could not be acquired to interrupt the import thread \
                     (C-level hold that never returns to the eval loop)",
                );
            }
            InterruptOutcome::NoSuchThread => {
                // The thread may have exited between the deadline check and
                // the injection; give the join one more chance before wedging.
                if join_within(&handle, INTERRUPT_GRACE) {
                    return handle.join().map_err(|_| {
                        PythonLoaderError::RuntimeError("Python import thread panicked".to_string())
                    })?;
                }
                return wedge(
                    label,
                    "the import thread's Python thread state could not be found",
                );
            }
        }
    }

    wedge(
        label,
        "the import thread ignored the injected timeout exception (C-level hang, \
         or module-scope code swallowing BaseException)",
    )
}

/// Sets the wedged flag and gives the matching load error.
fn wedge<T>(label: &str, detail: &str) -> Result<T, PythonLoaderError> {
    let reason = format!("python runtime wedged by package {label} import hang");
    cloacina::python_runtime::mark_python_runtime_wedged(reason.clone());
    Err(PythonLoaderError::RuntimeError(format!(
        "{reason}: {detail}. The embedded Python interpreter cannot be recovered \
         in-process — restart this process and remove the offending package."
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_timeout_defaults_without_env() {
        // The env var is not set in the default test environment.
        if std::env::var(IMPORT_TIMEOUT_ENV).is_err() {
            assert_eq!(
                import_timeout(),
                Duration::from_secs(DEFAULT_IMPORT_TIMEOUT_SECS)
            );
        }
    }

    #[test]
    fn ident_slot_starts_empty() {
        let slot = ImportThreadIdent::new();
        assert_eq!(slot.get(), None);
    }
}
