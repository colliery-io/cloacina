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

//! What the build pass knows of the builds that do not run yet
//! (CLOACINA-T-1623).
//!
//! The rows in the database do not tell why a build waits. The build pass
//! knows it: a cap holds the build back, or the actuator could not start it.
//! It keeps this in [`BuildWaits`], in memory, and the workflow routes read it.
//! Only the replica that holds the fleet lock writes it. A route on a different
//! replica finds nothing.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::builds::{BuildCaps, Cap};

/// How long the pass vouches for an entry. The leader writes it again on each
/// tick. A replica that is no longer the leader stops to give its old entries.
const KNOWN_FOR: Duration = Duration::from_secs(300);

/// Why a build does not run yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildWait {
    /// The most builds run at this time. `max` is the limit of the cap.
    Cap {
        /// The cap that the build waits on.
        cap: Cap,
        /// The most live builds that the cap permits.
        max: u32,
    },
    /// The actuator could not start the build. `tries` counts the starts that
    /// failed, one after the other.
    StartFailed {
        /// How many starts failed.
        tries: u32,
    },
}

/// The rows of a tenant that wait on a cap.
#[derive(Debug)]
struct Capped {
    wait: BuildWait,
    /// How many rows wait.
    rows: u64,
    /// When the pass read the queue of the tenant.
    at: Instant,
}

/// The builds that wait, as the last ticks of the build pass saw them.
#[derive(Debug, Default)]
pub struct BuildWaits {
    /// For each tenant with rows that wait on a cap: that cap and its limit.
    capped: Mutex<HashMap<String, Capped>>,
    /// For each package whose build did not start: how many tries, and when
    /// the last one was.
    failed_starts: Mutex<HashMap<Uuid, (u32, Instant)>>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl BuildWaits {
    /// Why the build of the package `id` of `tenant` does not run. `None`:
    /// this replica does not know a reason.
    pub fn of(&self, tenant: &str, id: Uuid) -> Option<BuildWait> {
        if let Some((tries, at)) = locked(&self.failed_starts).get(&id)
            && at.elapsed() < KNOWN_FOR
        {
            return Some(BuildWait::StartFailed { tries: *tries });
        }
        locked(&self.capped)
            .get(tenant)
            .filter(|c| c.at.elapsed() < KNOWN_FOR)
            .map(|c| c.wait)
    }

    /// Records the plan of a tick: the tenants whose rows wait on a cap. A
    /// tenant in `unread`, whose queue the tick could not read, keeps its last
    /// entry (CLOACINA-T-1791). Returns how many rows wait, over all tenants.
    pub(super) fn record_plan(
        &self,
        waiting: &[(String, u64, Cap)],
        unread: &[String],
        caps: &BuildCaps,
    ) -> u64 {
        locked(&self.failed_starts).retain(|_, (_, at)| at.elapsed() < KNOWN_FOR);
        let at = Instant::now();
        let mut capped = locked(&self.capped);
        capped.retain(|tenant, c| unread.contains(tenant) && c.at.elapsed() < KNOWN_FOR);
        capped.extend(waiting.iter().map(|(tenant, rows, cap)| {
            let max = match cap {
                Cap::Tenant => caps.per_tenant,
                Cap::Cluster => caps.cluster,
            };
            let wait = BuildWait::Cap { cap: *cap, max };
            (
                tenant.clone(),
                Capped {
                    wait,
                    rows: *rows,
                    at,
                },
            )
        }));
        capped.values().map(|c| c.rows).sum()
    }

    /// Records a start of the build of the package `id` that failed.
    pub(super) fn record_failed_start(&self, id: Uuid) {
        let mut failed = locked(&self.failed_starts);
        let entry = failed.entry(id).or_insert((0, Instant::now()));
        *entry = (entry.0 + 1, Instant::now());
    }

    /// Forgets the failed starts of the package `id`: its build started, or
    /// its row failed.
    pub(super) fn forget_failed_starts(&self, id: Uuid) {
        locked(&self.failed_starts).remove(&id);
    }
}
