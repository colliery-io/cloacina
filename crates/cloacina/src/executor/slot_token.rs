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

//! Concurrency slot type `SlotToken`, for the resources of the executor.
//!
//! `SlotToken` wraps a semaphore permit. It gives a simple interface to
//! release a concurrency slot and to acquire it again. With this layer,
//! the TaskHandle does not depend on the permit types of tokio. A later change
//! can add weighted slots, or slots that more than one executor shares.

use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::ExecutorError;

/// A `SlotToken` stands for a concurrency slot that the executor holds.
///
/// While a task runs, it holds a `SlotToken` that reserves one of the
/// concurrency slots of the executor. The task can release the slot for a time
/// (e.g., while it waits in `defer_until`) and acquire it again later.
///
/// # Lifecycle
///
/// 1. The executor creates the `SlotToken` when a task starts (it acquires a permit).
/// 2. The task holds the `SlotToken` while it runs normally.
/// 3. The task can release the slot in `defer_until`, so other tasks can use it.
/// 4. The task acquires the slot again when the deferred condition becomes true.
/// 5. The `SlotToken` drops when the task completes, and the permit goes back to the semaphore.
pub struct SlotToken {
    permit: Option<OwnedSemaphorePermit>,
    semaphore: Arc<Semaphore>,
}

impl SlotToken {
    /// Creates a new SlotToken from a permit that the caller already acquired.
    pub(crate) fn new(permit: OwnedSemaphorePermit, semaphore: Arc<Semaphore>) -> Self {
        Self {
            permit: Some(permit),
            semaphore,
        }
    }

    /// Releases the concurrency slot, so that other tasks can use it.
    ///
    /// This drops the semaphore permit, and the slot becomes free immediately.
    /// After `release()`, the `SlotToken` holds no slot.
    /// Call `reclaim()` before the task starts real work again.
    ///
    /// Returns `true` if the `SlotToken` held a permit, and `false` if it held none.
    pub fn release(&mut self) -> bool {
        self.permit.take().is_some()
    }

    /// Acquires a concurrency slot again after a release.
    ///
    /// This acquires a new semaphore permit. If all slots are in use,
    /// it waits until one becomes free. If the `SlotToken` already holds a permit, it does nothing.
    ///
    /// # Errors
    ///
    /// Returns an error if the semaphore has closed (the executor shuts down).
    pub async fn reclaim(&mut self) -> Result<(), ExecutorError> {
        if self.permit.is_some() {
            // Already holding a permit, nothing to do
            return Ok(());
        }

        let permit = self.semaphore.clone().acquire_owned().await.map_err(|_| {
            ExecutorError::TaskExecution(crate::TaskError::ExecutionFailed {
                message: "semaphore closed during slot reclaim".into(),
                task_id: String::new(),
                timestamp: chrono::Utc::now(),
            })
        })?;

        self.permit = Some(permit);
        Ok(())
    }

    /// Returns whether the `SlotToken` currently holds a concurrency slot.
    pub fn is_held(&self) -> bool {
        self.permit.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_slot_token_release_frees_permit() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let mut token = SlotToken::new(permit, semaphore.clone());

        assert!(token.is_held());
        assert_eq!(semaphore.available_permits(), 0);

        // Release should free the slot
        assert!(token.release());
        assert!(!token.is_held());
        assert_eq!(semaphore.available_permits(), 1);

        // Double release returns false
        assert!(!token.release());
    }

    #[tokio::test]
    async fn test_slot_token_reclaim_reacquires_permit() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let mut token = SlotToken::new(permit, semaphore.clone());

        token.release();
        assert_eq!(semaphore.available_permits(), 1);

        token.reclaim().await.unwrap();
        assert!(token.is_held());
        assert_eq!(semaphore.available_permits(), 0);
    }

    #[tokio::test]
    async fn test_slot_token_reclaim_when_already_held_is_noop() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let mut token = SlotToken::new(permit, semaphore.clone());

        // Reclaim when already held should be a no-op
        token.reclaim().await.unwrap();
        assert!(token.is_held());
        assert_eq!(semaphore.available_permits(), 0);
    }

    #[tokio::test]
    async fn test_slot_token_drop_releases_permit() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().acquire_owned().await.unwrap();

        {
            let _token = SlotToken::new(permit, semaphore.clone());
            assert_eq!(semaphore.available_permits(), 0);
        }
        // Token dropped — permit returned
        assert_eq!(semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn test_slot_token_reclaim_waits_for_availability() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let mut token = SlotToken::new(permit, semaphore.clone());

        // Release our slot
        token.release();

        // Another task grabs the slot
        let _other_permit = semaphore.clone().acquire_owned().await.unwrap();
        assert_eq!(semaphore.available_permits(), 0);

        // Reclaim should wait — spawn it and drop the other permit
        let sem_clone = semaphore.clone();
        let handle = tokio::spawn(async move {
            token.reclaim().await.unwrap();
            assert!(token.is_held());
            token
        });

        // Give the reclaim task a moment to start waiting
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        assert_eq!(sem_clone.available_permits(), 0);

        // Release the other permit — reclaim should complete
        drop(_other_permit);

        let token = handle.await.unwrap();
        assert!(token.is_held());
        assert_eq!(sem_clone.available_permits(), 0);
    }
}
