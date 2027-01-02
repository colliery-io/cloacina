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

//! The priority of an execution and the order of the work that waits (CLOACINA-T-1045).
//!
//! The scale and its rules are in [`cloacina_api_types::priority`]. This
//! module has what the planner and the scheduler loop need. It says how an
//! execution gets its priority, who can limit it, and the order of the tasks that wait.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cloacina_api_types::{
    DEFAULT_PRIORITY, HIGHEST_PRIORITY, PriorityGrant, aged_priority, aging_steps, clamp_priority,
};

use crate::models::task_execution::TaskExecution;

/// The priority that an execution asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunPriority {
    /// The workflow priority that the execution asks for. `None`: the execution asks for
    /// nothing, and the priority that the workflow declares applies (5 when it
    /// declares none).
    pub asked: Option<u8>,
    /// The highest priority that the asker can set. `None`: no limit (an execution
    /// that the program itself starts, with no principal).
    pub limit: Option<u8>,
    /// The schedule that fires the execution (CLOACINA-T-1123). A schedule with
    /// a priority gives the execution that priority, kept under the limit of its
    /// creator at the time of the fire. A schedule with none gives the execution
    /// the priority that its workflow declares.
    pub schedule: Option<uuid::Uuid>,
}

impl RunPriority {
    /// An execution that asks for `asked`, by a principal that can set up to
    /// `limit`.
    pub fn asked_by(asked: u8, limit: Option<u8>) -> Self {
        Self {
            asked: Some(asked),
            limit,
            schedule: None,
        }
    }

    /// An execution that the schedule `schedule` fires (CLOACINA-T-1123).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn fired_by(schedule: uuid::Uuid) -> Self {
        Self {
            asked: None,
            limit: None,
            schedule: Some(schedule),
        }
    }
}

/// A change of the priority that the executions of a package or a schedule get,
/// where a principal set the priority (CLOACINA-T-1123). The stored last value changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityChange {
    /// `package` or `schedule`.
    pub kind: String,
    /// The package name or the schedule id.
    pub target: String,
    /// The workflow of the execution.
    pub workflow_name: String,
    /// Who set the priority.
    pub setter: crate::dal::unified::priority_grants::PrioritySetter,
    /// What the execution asked for and what it got.
    pub grant: PriorityGrant,
}

/// Who may limit the priority that the code of a package declares.
///
/// A server sets one on its runners. The limit is that of the principal that
/// published the package, at the time when the execution starts. With none set (the
/// embedded use, where the program is its own author), an execution gets the declared
/// priority as declared.
#[async_trait]
pub trait PriorityAuthority: Send + Sync {
    /// The highest priority that the package of `workflow_name` can set now.
    /// `None` is no limit.
    async fn declared_limit(&self, workflow_name: &str) -> Option<u8>;

    /// An execution of `workflow_name` started with a priority below the one that it asked
    /// for. The planner calls it for each such execution.
    async fn run_held(&self, _workflow_name: &str, _grant: PriorityGrant) {}

    /// The highest priority that `setter` can set now (CLOACINA-T-1123). It is
    /// the limit of the principal that published a package or created a
    /// schedule, at the start of each of its executions. `None` is no limit.
    async fn limit_of(
        &self,
        _setter: &crate::dal::unified::priority_grants::PrioritySetter,
    ) -> Option<u8> {
        None
    }

    /// The best priority that the work of the tenant can have now
    /// (CLOACINA-T-1813). It holds each execution: one that a caller starts, one
    /// of a schedule, and what a package declares. 0 is no limit.
    async fn tenant_limit(&self) -> u8 {
        HIGHEST_PRIORITY
    }

    /// The priority of the executions of a package or a schedule changed
    /// (CLOACINA-T-1123). The start of the execution that changed the stored value
    /// calls it once for each change, on any replica.
    async fn given_changed(&self, _change: &PriorityChange) {}
}

/// `asked` under `limit`, where `None` is no limit.
pub(crate) fn grant_under(asked: u8, limit: Option<u8>) -> PriorityGrant {
    match limit {
        Some(limit) => PriorityGrant::held_to(asked, Some(limit)),
        None => PriorityGrant::unlimited(asked),
    }
}

/// The stricter of the limit of a principal and the limit of the tenant
/// (CLOACINA-T-1813).
pub(crate) fn stricter(limit: Option<u8>, tenant_limit: u8) -> Option<u8> {
    Some(limit.unwrap_or(HIGHEST_PRIORITY).max(tenant_limit))
}

/// The workflow priority of an execution. It is what the execution asks for,
/// under the limit of the asker. Else it is what the workflow declares, under
/// the limit of its package. Else it is the default.
pub(crate) fn workflow_grant(
    run: RunPriority,
    declared: Option<u8>,
    declared_limit: Option<u8>,
) -> PriorityGrant {
    match run.asked {
        Some(asked) => grant_under(asked, run.limit),
        None => grant_under(declared.unwrap_or(DEFAULT_PRIORITY), declared_limit),
    }
}

/// The priority of one task of an execution: what the task declares, under the limit
/// of its package. A task that declares none takes the priority of its workflow.
pub(crate) fn task_priority(
    declared: Option<u8>,
    declared_limit: Option<u8>,
    workflow_given: u8,
) -> u8 {
    match declared {
        Some(declared) => grant_under(declared, declared_limit).given,
        None => workflow_given,
    }
}

/// The place in the order of a task that waits. The key is the aged priority of its
/// workflow, then its own aged priority, then the time from which it waits.
/// A smaller key goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct WaitingOrder {
    /// The aged priority of the workflow of the task.
    pub workflow_priority: u8,
    /// The aged priority of the task itself.
    pub task_priority: u8,
    /// The time from which the task waits.
    pub waiting_since: DateTime<Utc>,
}

impl WaitingOrder {
    /// The order of `task` at `now`. For each ageing interval that the task
    /// waited, both priorities improve by one, never below 0.
    pub fn of(task: &TaskExecution, now: DateTime<Utc>, aging_interval: Duration) -> Self {
        // A row that never became Ready has no waiting time: it waits from
        // its last write.
        let waiting_since = task
            .waiting_since
            .map(|at| at.0)
            .unwrap_or(task.updated_at.0);
        let waited = (now - waiting_since).to_std().unwrap_or(Duration::ZERO);
        let steps = aging_steps(waited, aging_interval);
        Self {
            workflow_priority: aged_priority(clamp_priority(task.workflow_priority), steps),
            task_priority: aged_priority(clamp_priority(task.task_priority), steps),
            waiting_since,
        }
    }

    /// The two priorities, without the waiting time.
    pub fn class(&self) -> (u8, u8) {
        (self.workflow_priority, self.task_priority)
    }
}

/// The pair of priorities of a task as stored on its row, without ageing.
fn stored_class(task: &TaskExecution) -> (u8, u8) {
    (
        clamp_priority(task.workflow_priority),
        clamp_priority(task.task_priority),
    )
}

/// The tasks that wait and that this pass dispatches, in order.
///
/// `waiting` is every task that waits: Ready, unclaimed, and not in the
/// backoff of a retry. The scheduler put off some of them for capacity (their
/// `retry_at` is in the future). This pass does not dispatch them, but they keep
/// their place.
///
/// This pass leaves out a due task in one case. Another task of its pool has a strictly
/// better stored pair of priorities, and the scheduler put that task off. Also, that task
/// is still ahead after ageing. The next free capacity is then for the better task.
///
/// Tasks with the same pair never hold each other back, however long one of
/// them waited. Thus work that sets no priority packs as before priorities.
pub(crate) fn dispatch_order(
    waiting: Vec<TaskExecution>,
    now: DateTime<Utc>,
    aging_interval: Duration,
) -> Vec<TaskExecution> {
    let mut keyed: Vec<(WaitingOrder, bool, TaskExecution)> = waiting
        .into_iter()
        .map(|task| {
            let due = task.retry_at.is_none_or(|at| at.0 <= now);
            (WaitingOrder::of(&task, now, aging_interval), due, task)
        })
        .collect();

    // The tasks put off, for each pool: the pair as stored and the pair as
    // aged.
    type PutOff = HashMap<String, Vec<((u8, u8), (u8, u8))>>;
    let mut put_off: PutOff = HashMap::new();
    for (order, due, task) in &keyed {
        if !*due {
            put_off
                .entry(task.pool.clone().unwrap_or_default())
                .or_default()
                .push((stored_class(task), order.class()));
        }
    }

    keyed.retain(|(order, due, task)| {
        *due && !put_off
            .get(task.pool.as_deref().unwrap_or_default())
            .is_some_and(|better| {
                better
                    .iter()
                    .any(|(stored, aged)| *stored < stored_class(task) && *aged < order.class())
            })
    });
    // Stable: tasks with the same key keep the order the query gave.
    keyed.sort_by_key(|(order, _, _)| *order);
    keyed.into_iter().map(|(_, _, task)| task).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

    const TWO_MINUTES: Duration = Duration::from_secs(120);

    fn task(
        name: &str,
        workflow: i32,
        own: i32,
        waited_secs: i64,
        now: DateTime<Utc>,
    ) -> TaskExecution {
        let since = UniversalTimestamp(now - chrono::Duration::seconds(waited_secs));
        TaskExecution {
            id: UniversalUuid::new_v4(),
            workflow_execution_id: UniversalUuid::new_v4(),
            task_name: name.to_string(),
            status: "Ready".to_string(),
            started_at: None,
            completed_at: None,
            attempt: 1,
            max_attempts: 3,
            error_details: None,
            trigger_rules: "{}".to_string(),
            task_configuration: "{}".to_string(),
            retry_at: None,
            last_error: None,
            recovery_attempts: 0,
            last_recovery_at: None,
            sub_status: None,
            claimed_by: None,
            heartbeat_at: None,
            waiting_since: Some(since),
            artifact_fetch_wait_since: None,
            pool: None,
            cpu_request_millis: None,
            memory_request_bytes: None,
            fleet_agent_id: None,
            fleet_dispatch_id: None,
            fleet_packet_row_id: None,
            created_at: since,
            updated_at: since,
            workflow_priority: workflow,
            task_priority: own,
            fleet_dispatch_claimed_by: None,
            task_priority_asked: None,
            wait_reason: None,
            wait_message: None,
        }
    }

    fn put_off(mut task: TaskExecution, now: DateTime<Utc>) -> TaskExecution {
        task.retry_at = Some(UniversalTimestamp(now + chrono::Duration::seconds(2)));
        task
    }

    fn names(tasks: &[TaskExecution]) -> Vec<&str> {
        tasks.iter().map(|t| t.task_name.as_str()).collect()
    }

    #[test]
    fn a_run_that_asks_for_nothing_gets_what_the_workflow_declares() {
        let run = RunPriority::default();
        assert_eq!(workflow_grant(run, None, None).given, 5);
        assert_eq!(workflow_grant(run, Some(2), None).given, 2);
        // The package's publisher may set 5 at most.
        let held = workflow_grant(run, Some(2), Some(5));
        assert_eq!((held.asked, held.given), (2, 5));
    }

    #[test]
    fn a_run_that_asks_is_held_to_the_limit_of_who_asked_not_of_the_package() {
        let run = RunPriority::asked_by(1, Some(5));
        let grant = workflow_grant(run, Some(8), Some(0));
        assert_eq!((grant.asked, grant.given), (1, 5));
        let admin = RunPriority::asked_by(1, Some(0));
        assert_eq!(workflow_grant(admin, Some(8), Some(5)).given, 1);
    }

    #[test]
    fn a_task_with_no_priority_takes_its_workflows() {
        assert_eq!(task_priority(None, None, 3), 3);
        assert_eq!(task_priority(Some(1), None, 3), 1);
        assert_eq!(task_priority(Some(1), Some(5), 3), 5);
        assert_eq!(task_priority(Some(9), Some(5), 3), 9);
    }

    #[test]
    fn the_order_is_workflow_priority_then_task_priority_then_time_waited() {
        let now = Utc::now();
        let waiting = vec![
            task("low_workflow", 8, 0, 60, now),
            task("default_new", 5, 5, 10, now),
            task("default_old", 5, 5, 50, now),
            task("default_important_task", 5, 1, 5, now),
            task("high_workflow", 2, 9, 1, now),
        ];
        let order = dispatch_order(waiting, now, TWO_MINUTES);
        assert_eq!(
            names(&order),
            vec![
                "high_workflow",
                "default_important_task",
                "default_old",
                "default_new",
                "low_workflow"
            ]
        );
    }

    #[test]
    fn the_default_priority_keeps_oldest_first() {
        let now = Utc::now();
        let waiting = vec![
            task("third", 5, 5, 1, now),
            task("first", 5, 5, 90, now),
            task("second", 5, 5, 30, now),
        ];
        let order = dispatch_order(waiting, now, TWO_MINUTES);
        assert_eq!(names(&order), vec!["first", "second", "third"]);
    }

    #[test]
    fn ageing_lifts_old_low_priority_work_past_newer_higher_priority_work() {
        let now = Utc::now();
        // Priority 10 against a fresh priority 5: five intervals close the
        // gap, and the older task then wins on time waited.
        let before = dispatch_order(
            vec![
                task("low", 10, 10, 9 * 60 + 59, now),
                task("fresh", 5, 5, 0, now),
            ],
            now,
            TWO_MINUTES,
        );
        assert_eq!(names(&before), vec!["fresh", "low"]);
        let after = dispatch_order(
            vec![
                task("low", 10, 10, 10 * 60, now),
                task("fresh", 5, 5, 0, now),
            ],
            now,
            TWO_MINUTES,
        );
        assert_eq!(names(&after), vec!["low", "fresh"]);
        // The stored numbers do not change.
        assert_eq!(after[0].workflow_priority, 10);
    }

    #[test]
    fn the_lowest_priority_reaches_the_top_after_ten_intervals() {
        let now = Utc::now();
        let low = task("low", 10, 10, 20 * 60, now);
        let order = WaitingOrder::of(&low, now, TWO_MINUTES);
        assert_eq!(order.class(), (0, 0));
        let top = task("top", 0, 0, 0, now);
        let order = dispatch_order(vec![top, low], now, TWO_MINUTES);
        assert_eq!(names(&order), vec!["low", "top"]);
    }

    #[test]
    fn with_ageing_off_low_priority_work_stays_behind() {
        let now = Utc::now();
        let order = dispatch_order(
            vec![task("low", 10, 10, 3600, now), task("fresh", 5, 5, 0, now)],
            now,
            Duration::ZERO,
        );
        assert_eq!(names(&order), vec!["fresh", "low"]);
    }

    #[test]
    fn a_due_task_waits_while_a_better_task_of_its_pool_is_put_off_for_capacity() {
        let now = Utc::now();
        let important = put_off(task("important", 1, 1, 30, now), now);
        let order = dispatch_order(
            vec![important.clone(), task("ordinary", 5, 5, 300, now)],
            now,
            Duration::ZERO,
        );
        assert!(order.is_empty(), "{:?}", names(&order));

        // When the better task is due again, it goes first.
        let mut due = important;
        due.retry_at = None;
        let order = dispatch_order(
            vec![task("ordinary", 5, 5, 300, now), due],
            now,
            Duration::ZERO,
        );
        assert_eq!(names(&order), vec!["important", "ordinary"]);
    }

    #[test]
    fn tasks_of_the_same_priorities_do_not_hold_each_other_back() {
        let now = Utc::now();
        // The big task has waited an hour for room. It is far ahead after
        // ageing, but it was given the same priorities as the small one.
        let big = put_off(task("big", 5, 5, 3600, now), now);
        let order = dispatch_order(vec![big, task("small", 5, 5, 10, now)], now, TWO_MINUTES);
        assert_eq!(names(&order), vec!["small"]);
    }

    #[test]
    fn a_worse_task_is_held_back_only_until_it_has_aged_level_with_the_better_one() {
        let now = Utc::now();
        // The important task is at (1, 1) and cannot be placed. An ordinary
        // task at (5, 5) is level with it after four intervals.
        let important = put_off(task("important", 1, 1, 0, now), now);
        let held = dispatch_order(
            vec![important.clone(), task("ordinary", 5, 5, 7 * 60, now)],
            now,
            TWO_MINUTES,
        );
        assert!(held.is_empty(), "{:?}", names(&held));
        let level = dispatch_order(
            vec![important, task("ordinary", 5, 5, 8 * 60, now)],
            now,
            TWO_MINUTES,
        );
        assert_eq!(names(&level), vec!["ordinary"]);
    }

    #[test]
    fn a_task_put_off_in_one_pool_does_not_hold_back_another_pool() {
        let now = Utc::now();
        let mut important = put_off(task("important", 1, 1, 30, now), now);
        important.pool = Some("large".to_string());
        let order = dispatch_order(
            vec![important, task("ordinary", 5, 5, 10, now)],
            now,
            TWO_MINUTES,
        );
        assert_eq!(names(&order), vec!["ordinary"]);
    }
}
