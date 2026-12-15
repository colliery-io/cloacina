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

//! The packaged counterpart of the engine's `TaskHandle` (CLOACINA-T-0897).
//!
//! A task that takes a handle parameter gets *this* type inside a packaged
//! cdylib. In an embedded build, it gets the engine's own
//! `cloacina::TaskHandle`. The surface is the same (`defer_until`,
//! `task_execution_id`), so the source of a workflow compiles in both builds.
//! Only the plumbing underneath is different.
//!
//! Embedded, `defer_until` uses the semaphore and the DAL of the executor
//! directly. Packaged, it cannot: they are in the host, on the other side of
//! an FFI boundary, and the library does not link the engine crate. So each
//! host operation goes over the [`CloacinaHost`] callback
//! channel, and the condition of the user runs here in the plugin. The
//! behavior is the same: the task gives back its concurrency slot for the wait.
//!
//! The host supplies the task-execution id in the execution request. The
//! plugin shell keeps it for one invocation, so the handle can name the task
//! that calls.

use std::cell::RefCell;
use std::time::Duration;

use cloacina_workflow::TaskError;

use crate::CloacinaHostClient;

thread_local! {
    /// The task-execution id for the invocation running on this thread.
    ///
    /// A thread-local and not a parameter, because macro-generated code makes
    /// the handle, and that code has no other way to see the id.
    /// The task can move between threads at each await, so the shell sets it
    /// for each poll ([`with_task_execution_id`]).
    static CURRENT_TASK_EXECUTION_ID: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Install the task-execution id of the current invocation, and return a
/// guard that clears it. The plugin shell calls it around `Task::execute`.
pub struct TaskExecutionIdGuard;

impl TaskExecutionIdGuard {
    /// Set the id for this thread for the lifetime of the guard.
    pub fn set(task_execution_id: impl Into<String>) -> Self {
        CURRENT_TASK_EXECUTION_ID.with(|c| *c.borrow_mut() = Some(task_execution_id.into()));
        Self
    }
}

impl Drop for TaskExecutionIdGuard {
    fn drop(&mut self) {
        CURRENT_TASK_EXECUTION_ID.with(|c| *c.borrow_mut() = None);
    }
}

/// The current invocation's task-execution id, if the shell installed one.
fn current_task_execution_id() -> Option<String> {
    CURRENT_TASK_EXECUTION_ID.with(|c| c.borrow().clone())
}

/// A future that runs with a task-execution id (CLOACINA-T-1310). See
/// [`with_task_execution_id`].
pub struct WithTaskExecutionId<F> {
    id: Option<String>,
    inner: std::pin::Pin<Box<F>>,
}

/// Run `inner` with `task_execution_id` as the current invocation's id.
///
/// The task runs on the async runtime of the library, and can move between
/// its threads at each await. So the future sets the id on the thread for
/// each poll, not once for the call.
pub fn with_task_execution_id<F: std::future::Future>(
    task_execution_id: impl Into<String>,
    inner: F,
) -> WithTaskExecutionId<F> {
    WithTaskExecutionId {
        id: Some(task_execution_id.into()),
        inner: Box::pin(inner),
    }
}

impl<F: std::future::Future> std::future::Future for WithTaskExecutionId<F> {
    type Output = F::Output;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<F::Output> {
        let id = self.id.clone();
        let before = CURRENT_TASK_EXECUTION_ID.with(|c| c.replace(id));
        let polled = self.inner.as_mut().poll(cx);
        CURRENT_TASK_EXECUTION_ID.with(|c| *c.borrow_mut() = before);
        polled
    }
}

/// Call the host on a blocking thread of the library's runtime
/// (CLOACINA-T-1310). A host call blocks until the host returns, and
/// `reclaim_slot` waits for a free slot. On a runtime thread, the call would
/// stop each other task of the library, also the task that frees the slot.
/// With no runtime, it calls the host on the current thread.
async fn call_host<T, F>(call: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(CloacinaHostClient) -> Result<T, String> + Send + 'static,
{
    let run = move || {
        let host = CloacinaHostClient::bound().map_err(|e| format!("host unavailable: {e}"))?;
        call(host)
    };
    match cloacina_workflow::__private::tokio::runtime::Handle::try_current() {
        Ok(runtime) => runtime
            .spawn_blocking(run)
            .await
            .map_err(|e| format!("host call thread: {e}"))?,
        // No runtime around (a direct call): call here.
        Err(_) => run(),
    }
}

/// Execution-control handle for a task inside a packaged workflow.
///
/// It has the same surface as the `TaskHandle` of the engine. Macro-generated
/// code gets it; user code does not make it directly.
#[derive(Debug)]
pub struct TaskHandle {
    task_execution_id: String,
}

impl TaskHandle {
    /// Build a handle for the invocation running on this thread.
    ///
    /// Fails when the shell did not install an id. That means that a host
    /// too old to send an id runs this package. A clear error at the first
    /// `defer_until` is better than a wait that silently does nothing.
    ///
    /// # Errors
    ///
    /// Returns
    /// [`TaskError::ExecutionFailed`](cloacina_workflow::TaskError::ExecutionFailed)
    /// when the host did not send a task execution id for this invocation.
    pub fn for_current_invocation() -> Result<Self, TaskError> {
        current_task_execution_id()
            .map(|task_execution_id| Self { task_execution_id })
            .ok_or_else(|| TaskError::ExecutionFailed {
                message: "task handle unavailable: the host did not supply a \
                          task-execution id for this invocation (host too old \
                          for CLOACI-T-0897?)"
                    .to_string(),
                task_id: String::new(),
                timestamp: cloacina_workflow::__private::chrono::Utc::now(),
            })
    }

    /// The task-execution id this handle acts on.
    pub fn task_execution_id(&self) -> &str {
        &self.task_execution_id
    }

    /// Release the concurrency slot while it polls an external condition,
    /// then reclaim the slot. This is the packaged form of the engine's
    /// `defer_until`.
    ///
    /// The task gives back the slot for the whole wait, so another task can
    /// run in it. The condition runs here, in the plugin, so it can be any
    /// code of the task author.
    ///
    /// # Errors
    ///
    /// Returns a failure of the host as a task error. An example: the
    /// executor shuts down and the task cannot reclaim the slot. Then the task
    /// fails and does not wait forever.
    pub async fn defer_until<F, Fut>(
        &mut self,
        condition: F,
        poll_interval: Duration,
    ) -> Result<(), TaskError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let id = self.task_execution_id.clone();

        // Mark deferred BEFORE releasing, so an operator watching the row never
        // sees a task holding no slot while still reported Active.
        call_host({
            let id = id.clone();
            move |host| {
                host.set_sub_status(&id, &"Deferred".to_string())
                    .map_err(|e| format!("set sub_status Deferred failed: {e}"))?;
                host.release_slot(&id)
                    .map_err(|e| format!("release slot failed: {e}"))
            }
        })
        .await
        .map_err(|e| self.err(&e))?;

        // Poll here in the plugin — this is the part that cannot cross the
        // boundary, and the reason a callback channel was needed at all.
        loop {
            cloacina_workflow::__private::tokio::time::sleep(poll_interval).await;
            if condition().await {
                break;
            }
        }

        // Reclaim before resuming real work. Best-effort restore of Active
        // afterwards: if the status write fails the task is still correctly
        // running with a slot, so failing it here would be worse than a stale
        // sub_status.
        call_host(move |host| {
            host.reclaim_slot(&id)
                .map_err(|e| format!("reclaim slot failed: {e}"))?;
            let _ = host.set_sub_status(&id, &"Active".to_string());
            Ok(())
        })
        .await
        .map_err(|e| self.err(&e))?;

        Ok(())
    }

    fn err(&self, what: &str) -> TaskError {
        TaskError::ExecutionFailed {
            message: format!("defer_until: {what}"),
            task_id: self.task_execution_id.clone(),
            timestamp: cloacina_workflow::__private::chrono::Utc::now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_installs_and_clears_the_id() {
        assert!(current_task_execution_id().is_none());
        {
            let _g = TaskExecutionIdGuard::set("abc");
            assert_eq!(current_task_execution_id().as_deref(), Some("abc"));
            assert_eq!(
                TaskHandle::for_current_invocation()
                    .unwrap()
                    .task_execution_id(),
                "abc"
            );
        }
        assert!(
            current_task_execution_id().is_none(),
            "guard must clear on drop so one invocation cannot leak into the next"
        );
    }

    /// Without an installed id, the handle does not exist. It does not defer
    /// against an empty task id and silently do nothing.
    #[test]
    fn no_id_is_a_clear_error() {
        assert!(current_task_execution_id().is_none());
        let err = TaskHandle::for_current_invocation().expect_err("must fail");
        assert!(
            format!("{err}").contains("task handle unavailable"),
            "unexpected error: {err}"
        );
    }
}
