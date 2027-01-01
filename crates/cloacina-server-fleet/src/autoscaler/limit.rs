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

//! The time limit of each step of a loop that runs under an advisory lock.
//! These are the fleet control loop (CLOACINA-T-1701), the retention loop and
//! the watch of the tenants file (CLOACINA-T-1726).
//!
//! A tick runs while it holds the lock. A call with no answer would stop the
//! loop, and no replica could take over. Thus each step has a limit. A step is
//! the work for one tenant, or one read for the whole fleet. The tick has no
//! limit of its own, because its time grows with the number of tenants.
//!
//! A pass over the tenants ends when [`MAX_NO_ANSWERS`] tenants in a row give no
//! answer. This occurs while the database or the Kubernetes API is down.
//!
//! A step that the limit ends is safe to start again. The next tick reads the
//! state and does what is missing, as after a restart of the server.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tracing::warn;

/// The longest time of one step. A step takes some seconds at most. The
/// margin is large, because the end of a step that works costs a tick.
pub const STEP_LIMIT: Duration = Duration::from_secs(300);

/// After this time, a step that still runs writes a warning. A step that fails
/// after this time counts as a step with no answer.
const SLOW_STEP: Duration = Duration::from_secs(30);

/// The number of tenants in a row with no answer that ends a pass.
pub const MAX_NO_ANSWERS: u32 = 3;

/// The error text of a step that got no answer in its limit.
pub const NO_ANSWER: &str = "no answer in the time limit of the step";

/// The limit of the steps of one phase of the tick. It keeps the tenants whose
/// last step got no answer, so that the next tick takes them last.
#[derive(Debug)]
pub struct StepLimit {
    /// The name of the loop, for the log.
    work_loop: &'static str,
    limit: Duration,
    tenants: Mutex<Tenants>,
}

/// What the steps of the tenants gave.
#[derive(Debug, Default)]
struct Tenants {
    /// The tenants whose last step got no answer. The number is the order: the
    /// last one that got no answer has the highest number.
    stalled: HashMap<String, u64>,
    steps: u64,
    /// How many tenants in a row got no answer in this pass.
    in_a_row: u32,
}

impl Default for StepLimit {
    fn default() -> Self {
        Self::new(STEP_LIMIT)
    }
}

impl StepLimit {
    /// Makes a limit of `limit` for each step of the fleet control loop.
    pub fn new(limit: Duration) -> Self {
        Self::of_loop("fleet control loop", limit)
    }

    /// Makes a limit of `limit` for each step of the loop with the name
    /// `work_loop`.
    pub fn of_loop(work_loop: &'static str, limit: Duration) -> Self {
        Self {
            work_loop,
            limit,
            tenants: Mutex::default(),
        }
    }

    /// Runs a step that is not for one tenant. `None`: the step got no answer
    /// in the limit. The function then ended it and wrote a warning with
    /// `step`.
    pub async fn run<T>(&self, step: &'static str, work: impl Future<Output = T>) -> Option<T> {
        self.limited(step, None, work).await
    }

    /// Runs the step of one tenant, as [`Self::run`]. A tenant whose step ends
    /// at the limit goes last in [`Self::start_pass`] until a step of the
    /// tenant ends in time.
    pub async fn run_tenant<T>(
        &self,
        step: &'static str,
        tenant: &str,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let out = self.limited(step, Some(tenant), work).await;
        self.note(tenant, out.is_some());
        out
    }

    /// Runs the step of one tenant, as [`Self::run_tenant`]. An error after a
    /// long wait counts as no answer too. The client of the Kubernetes API, for
    /// example, has a time limit of its own.
    pub async fn run_tenant_call<T, E>(
        &self,
        step: &'static str,
        tenant: &str,
        work: impl Future<Output = Result<T, E>>,
    ) -> Option<Result<T, E>> {
        let started = tokio::time::Instant::now();
        let out = self.limited(step, Some(tenant), work).await;
        let answered = match &out {
            None => false,
            Some(Err(_)) => started.elapsed() < SLOW_STEP,
            Some(Ok(_)) => true,
        };
        self.note(tenant, answered);
        out
    }

    /// Starts a pass over `items`. Moves the tenants whose last step got no
    /// answer to the end, the one that waited last at the very end. The other
    /// items keep their order.
    pub fn start_pass<T>(&self, items: &mut [T], tenant: impl Fn(&T) -> &str) {
        let mut tenants = self.tenants.lock().unwrap_or_else(|e| e.into_inner());
        tenants.in_a_row = 0;
        items.sort_by_key(|item| tenants.stalled.get(tenant(item)).copied());
    }

    /// True when the last [`MAX_NO_ANSWERS`] tenants of the pass got no answer.
    /// The caller then ends the pass, so that the lock is free soon. The next
    /// pass starts with the other tenants.
    pub fn gave_up(&self) -> bool {
        let tenants = self.tenants.lock().unwrap_or_else(|e| e.into_inner());
        tenants.in_a_row >= MAX_NO_ANSWERS
    }

    /// Runs one of the steps of a tenant, as [`Self::run`], with the tenant in
    /// the log. The caller calls [`Self::note`] after the last step.
    pub async fn run_part<T>(
        &self,
        step: &'static str,
        tenant: &str,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        self.limited(step, Some(tenant), work).await
    }

    /// Notes if the work for `tenant` got its answers.
    pub fn note(&self, tenant: &str, answered: bool) {
        let mut tenants = self.tenants.lock().unwrap_or_else(|e| e.into_inner());
        if answered {
            tenants.stalled.remove(tenant);
            tenants.in_a_row = 0;
            return;
        }
        tenants.steps += 1;
        let step = tenants.steps;
        tenants.stalled.insert(tenant.to_string(), step);
        tenants.in_a_row += 1;
        if tenants.in_a_row == MAX_NO_ANSWERS {
            warn!(
                work_loop = self.work_loop,
                tenants = MAX_NO_ANSWERS,
                "these tenants in a row got no answer; the pass ends, and the next pass starts \
                 with the other tenants"
            );
        }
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
                work_loop = self.work_loop,
                step,
                tenant,
                limit_s = self.limit.as_secs(),
                "a step takes long; no other replica can run the loop now"
            );
            if let Ok(out) = tokio::time::timeout(left, &mut work).await {
                return Some(out);
            }
        }
        warn!(
            work_loop = self.work_loop,
            step,
            tenant,
            limit_s = self.limit.as_secs(),
            "a step got no answer in its limit; the step ends, and the next tick starts it again"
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
            limit.start_pass(&mut tenants, |t| t);
            tenants
        };
        limit
            .run_tenant("reconcile", "a", std::future::pending::<()>())
            .await;
        assert_eq!(order(&limit), ["b", "c", "a"]);
        limit.run_tenant("reconcile", "a", async {}).await;
        assert_eq!(order(&limit), ["a", "b", "c"]);
    }

    /// CLOACINA-T-1726: while no tenant answers, each pass ends after some
    /// tenants, and the next pass takes others.
    #[tokio::test(start_paused = true)]
    async fn a_pass_with_no_answers_ends_and_the_next_one_takes_others() {
        let limit = StepLimit::default();
        let mut taken = Vec::new();
        for _ in 0..3 {
            let mut tenants = vec!["a", "b", "c", "d", "e"];
            limit.start_pass(&mut tenants, |t| t);
            for tenant in tenants {
                limit
                    .run_tenant("reconcile", tenant, std::future::pending::<()>())
                    .await;
                taken.push(tenant);
                if limit.gave_up() {
                    break;
                }
            }
        }
        assert_eq!(taken, ["a", "b", "c", "d", "e", "a", "b", "c", "d"]);
    }

    /// A client with a time limit of its own gives an error, not no answer.
    #[tokio::test(start_paused = true)]
    async fn an_error_after_a_long_wait_counts_as_no_answer() {
        let limit = StepLimit::default();
        let fails_after = |wait: u64| async move {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            Err::<(), _>("the request timed out")
        };
        limit.start_pass(&mut ["a"], |t| t);
        for _ in 0..MAX_NO_ANSWERS {
            assert!(!limit.gave_up());
            let out = limit.run_tenant_call("reconcile", "a", fails_after(60));
            assert_eq!(out.await, Some(Err("the request timed out")));
        }
        assert!(limit.gave_up());
        limit
            .run_tenant_call("reconcile", "a", fails_after(1))
            .await;
        assert!(!limit.gave_up(), "a quick error is an answer");
    }
}
