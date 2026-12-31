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

//! Stale claim sweeper — background service for expired claim recovery.
//!
//! At an interval, the sweeper looks for tasks with stale heartbeats (crashed runners).
//! It releases their claims and sets them back to Ready, so they execute again.
//!
//! It also ends each task that is `Running` with no claim for
//! [`UNCLAIMED_RUNNING_LIMIT`] (CLOACINA-T-1770). An earlier version could
//! leave such a row when a database write failed. The sweeper does not run
//! the task again, because no heartbeat tells if the first run has stopped.
//!
//! ## Startup Grace Period
//!
//! In a distributed system, the scheduler can restart while runners
//! still execute tasks. The sweeper records when it became ready. It
//! ignores all claims during the first `stale_threshold` after startup.
//! Without this, a task can look stale only because the sweeper did not
//! run to see its heartbeats.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::dal::DAL;

/// How long a task can be `Running` with no claim, with no write to its row,
/// before the sweeper ends it (CLOACINA-T-1770). It is twice the longest time
/// limit that the server gives a task on an agent by default (24 hours).
/// A body that still runs after this time cannot write its result with no claim.
const UNCLAIMED_RUNNING_LIMIT: Duration = Duration::from_secs(48 * 60 * 60);

/// Configuration for the stale claim sweeper.
#[derive(Debug, Clone)]
pub struct StaleClaimSweeperConfig {
    /// How often to run the sweep (default 30s).
    pub sweep_interval: Duration,
    /// How old a heartbeat must be to consider the claim stale (default 60s).
    /// Must be greater than the heartbeat interval.
    pub stale_threshold: Duration,
    /// How many stale-claim recoveries one task gets (default 3, the same as
    /// `cron_max_recovery_attempts`). After that, the sweeper abandons the task:
    /// it marks it `Failed` with an `ABANDONED:` error, and does not set it Ready again.
    /// Without a limit, a task that always kills its runner comes back
    /// forever (CLOACINA-T-0914).
    pub max_recovery_attempts: i32,
    /// Leave the rows in a fleet dispatch to the fleet executor
    /// (CLOACINA-T-1084, default `false`). The replica of their executor stopped,
    /// but the agent can still run the task. The fleet executor of another
    /// replica takes over the wait. When the dispatch has gone, it gives the row back.
    /// This flag is on when the default executor of the runner is the fleet.
    pub leave_fleet_dispatches: bool,
}

impl Default for StaleClaimSweeperConfig {
    fn default() -> Self {
        Self {
            sweep_interval: Duration::from_secs(30),
            stale_threshold: Duration::from_secs(60),
            max_recovery_attempts: 3,
            leave_fleet_dispatches: false,
        }
    }
}

/// Background service that sweeps for stale task claims.
pub struct StaleClaimSweeper {
    dal: Arc<DAL>,
    config: StaleClaimSweeperConfig,
    shutdown_rx: watch::Receiver<bool>,
    /// When the sweeper became ready. The startup grace period uses it.
    ready_at: Instant,
}

impl StaleClaimSweeper {
    /// Create a new stale claim sweeper.
    pub fn new(
        dal: Arc<DAL>,
        config: StaleClaimSweeperConfig,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            dal,
            config,
            shutdown_rx,
            ready_at: Instant::now(),
        }
    }

    /// Run the sweep loop.
    pub async fn run(&mut self) {
        info!(
            "Starting stale claim sweeper (interval: {}s, threshold: {}s, grace period: {}s)",
            self.config.sweep_interval.as_secs(),
            self.config.stale_threshold.as_secs(),
            self.config.stale_threshold.as_secs(),
        );

        let mut interval = tokio::time::interval(self.config.sweep_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    self.sweep().await;
                }
                _ = self.shutdown_rx.changed() => {
                    if *self.shutdown_rx.borrow() {
                        info!("Stale claim sweeper shutting down");
                        break;
                    }
                }
            }
        }
    }

    /// Ends the tasks that are `Running` with no claim (CLOACINA-T-1770).
    /// Dispatch takes only `Ready` tasks, and the search for stale claims finds
    /// only claimed ones, so their runs do not end without this step.
    // Cognitive complexity 34 (limit 25), 6 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn end_unclaimed_tasks(&self) {
        let tasks = self.dal.task_execution();
        let unclaimed = match tasks.find_unclaimed_running(UNCLAIMED_RUNNING_LIMIT).await {
            Ok(unclaimed) => unclaimed,
            Err(e) => {
                warn!("Search for running tasks with no claim failed: {}", e);
                return;
            }
        };
        let reason = format!(
            "running with no claim for more than {} hours; its runner was lost",
            UNCLAIMED_RUNNING_LIMIT.as_secs() / 3600
        );
        for task_id in unclaimed {
            match tasks
                .abandon_unclaimed(task_id, &reason, UNCLAIMED_RUNNING_LIMIT)
                .await
            {
                Ok(true) => {
                    metrics::counter!("cloacina_scheduler_tasks_abandoned_total").increment(1);
                    warn!("Abandoned task {}: {}", task_id, reason);
                }
                Ok(false) => debug!("Task {} changed since the read — not abandoned", task_id),
                Err(e) => warn!("Failed to abandon task {}: {}", task_id, e),
            }
        }
    }

    /// Do one sweep pass.
    // Cognitive complexity 91 (limit 25), 14 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn sweep(&self) {
        // Startup grace period: don't sweep until we've been running for
        // at least one full stale_threshold duration. This prevents false
        // positives when the scheduler restarts — tasks that were being
        // executed by healthy runners look "stale" simply because the
        // sweeper wasn't running to see their heartbeats.
        let uptime = self.ready_at.elapsed();
        if uptime < self.config.stale_threshold {
            debug!(
                "Stale claim sweeper in grace period ({:.1}s / {}s) — skipping sweep",
                uptime.as_secs_f64(),
                self.config.stale_threshold.as_secs()
            );
            return;
        }

        self.end_unclaimed_tasks().await;

        // Find tasks with stale heartbeats. CLOACINA-T-1084: with
        // `leave_fleet_dispatches`, not the rows in a fleet dispatch.
        let tasks = self.dal.task_execution();
        let found = if self.config.leave_fleet_dispatches {
            tasks
                .find_stale_claims_outside_fleet_dispatches(self.config.stale_threshold)
                .await
        } else {
            tasks.find_stale_claims(self.config.stale_threshold).await
        };
        let stale_claims = match found {
            Ok(claims) => claims,
            Err(e) => {
                warn!("Stale claim sweep failed: {}", e);
                return;
            }
        };

        if stale_claims.is_empty() {
            debug!("Stale claim sweep: no stale claims found");
            return;
        }

        info!(
            "Stale claim sweep found {} stale claims",
            stale_claims.len()
        );

        for claim in &stale_claims {
            let age = chrono::Utc::now() - claim.heartbeat_at;

            // Each of the two writes below releases the claim in its own
            // transaction (CLOACINA-T-1710), and only the claim that this
            // sweep read. When another runner has it since the read (a fleet
            // takeover, CLOACINA-T-1349), or its runner sent a heartbeat, the
            // write changes nothing. When a write fails, the claim stays and
            // the next sweep finds it again.

            // Recovery cap (CLOACINA-T-0914): a task that has already burned
            // its recovery budget is abandoned — `abandon_stale_claim` writes the
            // terminal `Failed` status with an `ABANDONED:` error prefix and
            // a TaskAbandoned audit event in one transaction — instead of
            // being re-Readied forever.
            if claim.recovery_attempts >= self.config.max_recovery_attempts {
                let reason = format!(
                    "{} stale-claim recoveries exhausted (cap {}); last runner {}, heartbeat {}s stale",
                    claim.recovery_attempts,
                    self.config.max_recovery_attempts,
                    claim.claimed_by,
                    age.num_seconds()
                );
                match self
                    .dal
                    .task_execution()
                    .abandon_stale_claim(claim, &reason)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        debug!(
                            "Task {} ended, or its claim is not stale now — not abandoned",
                            claim.task_id
                        );
                        continue;
                    }
                    Err(e) => {
                        warn!("Failed to abandon task {}: {}", claim.task_id, e);
                        continue;
                    }
                }
                metrics::counter!("cloacina_scheduler_tasks_abandoned_total").increment(1);
                warn!("Abandoned task {}: {}", claim.task_id, reason);
                continue;
            }

            // Reset to Ready for re-execution. `reset_stale_claim`
            // (not `mark_ready`) so the attempt is counted against the cap:
            // it re-Readies, clears started_at, increments recovery_attempts,
            // and stamps last_recovery_at.
            match self.dal.task_execution().reset_stale_claim(claim).await {
                Ok(true) => {}
                Ok(false) => {
                    debug!(
                        "Task {} ended, or its claim is not stale now — not recovered",
                        claim.task_id
                    );
                    continue;
                }
                Err(e) => {
                    warn!(
                        "Failed to reset task {} with a stale claim to Ready: {}",
                        claim.task_id, e
                    );
                    continue;
                }
            }

            metrics::counter!("cloacina_scheduler_stale_claims_swept_total").increment(1);

            info!(
                "Released stale claim: task {} (runner {}, last heartbeat {}s ago, recovery {}/{})",
                claim.task_id,
                claim.claimed_by,
                age.num_seconds(),
                claim.recovery_attempts + 1,
                self.config.max_recovery_attempts
            );
        }

        info!(
            "Stale claim sweep complete: {} claims released",
            stale_claims.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults() {
        let config = StaleClaimSweeperConfig::default();
        assert_eq!(config.sweep_interval, Duration::from_secs(30));
        assert_eq!(config.stale_threshold, Duration::from_secs(60));
        assert_eq!(config.max_recovery_attempts, 3);
        assert!(!config.leave_fleet_dispatches);
    }

    #[test]
    fn config_custom_values() {
        let config = StaleClaimSweeperConfig {
            sweep_interval: Duration::from_secs(10),
            stale_threshold: Duration::from_secs(120),
            max_recovery_attempts: 5,
            leave_fleet_dispatches: true,
        };
        assert_eq!(config.sweep_interval, Duration::from_secs(10));
        assert_eq!(config.stale_threshold, Duration::from_secs(120));
        assert_eq!(config.max_recovery_attempts, 5);
    }

    #[test]
    fn config_clone() {
        let config = StaleClaimSweeperConfig::default();
        let cloned = config.clone();
        assert_eq!(config.sweep_interval, cloned.sweep_interval);
        assert_eq!(config.stale_threshold, cloned.stale_threshold);
    }
}
