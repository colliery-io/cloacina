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

//! Slot access for packaged tasks that defer (CLOACINA-T-0897).
//!
//! An embedded task reaches its concurrency slot through the [`TaskHandle`]
//! that the executor installs in a task-local. A PACKAGED task cannot.
//! Its `defer_until` runs inside a cdylib and comes back through the
//! `CloacinaHost` callback channel. The callback lands on a blocking thread of the
//! async runtime of the package (CLOACINA-T-1310), where that task-local is invisible.
//!
//! So the executor also registers the slot of the handle here, by the
//! task-execution UUID that the callback carries. It is the SAME `Arc`, not a copy.
//! There is exactly one `SlotToken` for each task that runs, through either path.
//!
//! The executor removes the entry when the task finishes. A packaged task that never
//! defers never looks up its entry.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::Mutex as AsyncMutex;

use super::slot_token::SlotToken;
use crate::dal::DAL;
use crate::database::universal_types::UniversalUuid;

/// What a host callback needs to serve a deferral for one task that runs.
#[derive(Clone)]
pub(crate) struct DeferralEntry {
    /// The one slot of the task, which it shares with its `TaskHandle`.
    pub(crate) slot: Arc<AsyncMutex<SlotToken>>,
    /// For `sub_status` writes, so that an operator can tell a task that defers
    /// from a stuck task.
    pub(crate) dal: DAL,
    /// The runtime of the executor of the task. A callback arrives on a
    /// thread of the package (CLOACINA-T-1310), where no runtime of this
    /// process is current. The host does its async work on this runtime.
    pub(crate) runtime: tokio::runtime::Handle,
}

/// One registry for the whole process. The binding that fidius installs is per
/// loaded library, and the callback carries only a task ID. So there is no executor
/// in scope to ask. The key is the task-execution UUID, which is unique across tenants.
fn registry() -> &'static Mutex<HashMap<UniversalUuid, DeferralEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<UniversalUuid, DeferralEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Publishes the slot of a task that runs, so that host callbacks can find it.
///
/// Call it on the runtime of the executor. The entry keeps that runtime for the
/// callbacks.
pub(crate) fn register(
    task_execution_id: UniversalUuid,
    slot: Arc<AsyncMutex<SlotToken>>,
    dal: DAL,
) {
    let runtime = tokio::runtime::Handle::current();
    registry()
        .lock()
        .expect("deferral registry poisoned")
        .insert(task_execution_id, DeferralEntry { slot, dal, runtime });
}

/// Removes the entry of a finished task. A second call does nothing. A task that
/// never deferred loses its entry the same way.
pub(crate) fn deregister(task_execution_id: &UniversalUuid) {
    registry()
        .lock()
        .expect("deferral registry poisoned")
        .remove(task_execution_id);
}

/// Looks up the slot of a task that runs. `None` after the task has finished.
/// This turns a late callback into a typed error, not a panic.
pub(crate) fn lookup(task_execution_id: &UniversalUuid) -> Option<DeferralEntry> {
    registry()
        .lock()
        .expect("deferral registry poisoned")
        .get(task_execution_id)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::slot_token::SlotToken;
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    async fn a_slot() -> Arc<AsyncMutex<SlotToken>> {
        let sem = Arc::new(Semaphore::new(1));
        let permit = sem.clone().acquire_owned().await.unwrap();
        Arc::new(AsyncMutex::new(SlotToken::new(permit, sem)))
    }

    /// The registry gives back the SAME slot that the caller registered. A copy
    /// would mean two owners of one permit and a double release.
    ///
    /// Only with sqlite: the test needs a real `DAL` to build a `DeferralEntry`, and the
    /// cheapest one is an in-memory sqlite `Database`. A postgres-only build has
    /// no sqlite backend and panics on that URL, so the test does not run there.
    /// The property that the test checks does not depend on the backend.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn lookup_returns_the_same_slot_arc() {
        let id = UniversalUuid::new_v4();
        let slot = a_slot().await;
        register(
            id,
            Arc::clone(&slot),
            DAL::new(crate::database::Database::new(
                &format!(
                    "file:defreg_{}?mode=memory&cache=shared",
                    uuid::Uuid::new_v4()
                ),
                "",
                2,
            )),
        );

        let found = lookup(&id).expect("registered");
        assert!(
            Arc::ptr_eq(&found.slot, &slot),
            "registry must share the slot, not clone the token"
        );

        deregister(&id);
        assert!(lookup(&id).is_none(), "deregister must remove the entry");
    }

    /// A callback that arrives after the task finished must find nothing.
    /// Then the host can answer with a typed error, and does not touch a dead slot.
    #[tokio::test]
    async fn lookup_after_deregister_is_none() {
        let id = UniversalUuid::new_v4();
        assert!(lookup(&id).is_none());
    }
}
