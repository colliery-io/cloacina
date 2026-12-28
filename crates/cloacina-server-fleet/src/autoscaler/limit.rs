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

//! The time limit of each step of the fleet control loop (CLOACINA-T-1701).
//!
//! A tick runs while it holds the fleet lock. A call with no answer would stop
//! the loop, and no replica could take over. Thus each step has a limit. A
//! step is the work for one tenant, or one read for the whole fleet. The tick
//! has no limit of its own, because its time grows with the number of tenants.
//!
//! A step that the limit ends is safe to start again. The next tick reads the
//! state and does what is missing, as after a restart of the server.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tracing::warn;

/// The longest time of one step. A step takes some seconds at most. The
/// margin is large, because the end of a step that works costs a tick.
pub const STEP_LIMIT: Duration = Duration::from_secs(300);

/// After this time, a step that still runs writes a warning.
const SLOW_STEP: Duration = Duration::from_secs(30);

/// The limit of the steps of one phase of the tick. It keeps the tenants whose
/// last step got no answer, so that the next tick takes them last.
#[derive(Debug)]
pub struct StepLimit {
    limit: Duration,
    stalled: Mutex<HashSet<String>>,
}

impl Default for StepLimit {
    fn default() -> Self {
        Self::new(STEP_LIMIT)
    }
}

impl StepLimit {
    /// Makes a limit of `limit` for each step.
    pub fn new(limit: Duration) -> Self {
        Self {
            limit,
            stalled: Mutex::default(),
        }
    }

    /// Runs a step that is not for one tenant. `None`: the step got no answer
    /// in the limit. The function then ended it and wrote a warning with
    /// `step`.
    pub async fn run<T>(&self, step: &'static str, work: impl Future<Output = T>) -> Option<T> {
        self.limited(step, None, work).await
    }

    /// Runs the step of one tenant, as [`Self::run`]. A tenant whose step ends
    /// at the limit goes last in [`Self::stalled_last`] until a step of the
    /// tenant ends in time.
    pub async fn run_tenant<T>(
        &self,
        step: &'static str,
        tenant: &str,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let out = self.limited(step, Some(tenant), work).await;
        let mut stalled = self.stalled.lock().unwrap_or_else(|e| e.into_inner());
        if out.is_some() {
            stalled.remove(tenant);
        } else {
            stalled.insert(tenant.to_string());
        }
        out
    }

    /// Moves the tenants whose last step got no answer to the end. The other
    /// items keep their order.
    pub fn stalled_last<T>(&self, items: &mut [T], tenant: impl Fn(&T) -> &str) {
        let stalled = self.stalled.lock().unwrap_or_else(|e| e.into_inner());
        items.sort_by_key(|item| stalled.contains(tenant(item)));
    }

    async fn limited<T>(
        &self,
        step: &'static str,
        tenant: Option<&str>,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let started = tokio::time::Instant::now();
        let mut work = std::pin::pin!(work);
        if let Ok(out) = tokio::time::timeout(SLOW_STEP.min(self.limit), &mut work).await {
            return Some(out);
        }
        let left = self.limit.saturating_sub(started.elapsed());
        if !left.is_zero() {
            warn!(
                step,
                tenant,
                limit_s = self.limit.as_secs(),
                "fleet control loop: a step takes long; no other replica can run the loop now"
            );
            if let Ok(out) = tokio::time::timeout(left, &mut work).await {
                return Some(out);
            }
        }
        warn!(
            step,
            tenant,
            limit_s = self.limit.as_secs(),
            "fleet control loop: a step got no answer in its limit; the step ends, and the next \
             tick starts it again"
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_step_with_no_answer_ends_at_the_limit() {
        let limit = StepLimit::default();
        let started = tokio::time::Instant::now();
        let out = limit.run("list", std::future::pending::<()>()).await;
        assert_eq!(out, None);
        assert_eq!(started.elapsed(), STEP_LIMIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_step_that_answers_keeps_its_result() {
        let limit = StepLimit::default();
        let work = async {
            tokio::time::sleep(STEP_LIMIT - Duration::from_secs(1)).await;
            7
        };
        assert_eq!(limit.run("list", work).await, Some(7));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_tenant_goes_last_until_it_answers() {
        let limit = StepLimit::default();
        let order = |limit: &StepLimit| {
            let mut tenants = vec!["a", "b", "c"];
            limit.stalled_last(&mut tenants, |t| t);
            tenants
        };
        limit
            .run_tenant("reconcile", "a", std::future::pending::<()>())
            .await;
        assert_eq!(order(&limit), ["b", "c", "a"]);
        limit.run_tenant("reconcile", "a", async {}).await;
        assert_eq!(order(&limit), ["a", "b", "c"]);
    }
}
