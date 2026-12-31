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

//! Fleet placement of task executions (CLOACINA-T-1027).
//!
//! A task row holds the agent pool of the task and its CPU and memory requests.
//! The planner writes them. While a fleet dispatch holds the claim of the row,
//! the row also holds the agent of the task (`fleet_agent_id`).
//!
//! No counter holds the requests in flight on an agent. They are the sum over
//! the task rows on that agent: `fleet_agent_id` set, a claim held, status
//! `Ready` or `Running`. A row leaves that set by itself in these cases:
//!
//! - its dispatch ends and releases the claim;
//! - the task reaches an end state;
//! - the stale claim sweep takes the claim of a dead server replica.
//!
//! So each replica reads the same figure from the database, and nothing can
//! leak.

use super::{TaskExecutionDAL, WaitingTasks};
use crate::database::schema::unified::task_executions;
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::error::ValidationError;
use diesel::prelude::*;

/// The pool that counts a task row with no pool.
const DEFAULT_POOL: &str = cloacina_api_types::DEFAULT_AGENT_POOL;

/// One task in flight on a fleet agent (CLOACINA-T-1027).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetPlacement {
    /// The task execution.
    pub task_id: UniversalUuid,
    /// The agent that runs it.
    pub agent_id: String,
    /// The task's CPU request in millicores. `None` = it declared none.
    pub cpu_request_millis: Option<u64>,
    /// The task's memory request in bytes. `None` = it declared none.
    pub memory_request_bytes: Option<u64>,
}

/// The waiting tasks of one pool (CLOACINA-T-1027).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(test, feature = "test-support"))]
pub struct PoolWaitingTasks {
    /// The pool. A task with no pool is in `default`.
    pub pool: String,
    /// Its waiting tasks.
    pub waiting: WaitingTasks,
}

/// The waiting tasks of one pool at one workflow priority (CLOACINA-T-1123).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolPriorityWaitingTasks {
    /// The pool. A task with no pool is in `default`.
    pub pool: String,
    /// The workflow priority stored on the task rows, 0 to 10.
    pub priority: u8,
    /// Its waiting tasks.
    pub waiting: WaitingTasks,
}

/// Waiting tasks of one pool with the same requests (CLOACINA-T-1029).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingDemand {
    /// The pool. A task with no pool is in `default`.
    pub pool: String,
    /// The CPU request of each of these tasks in millicores. `None`: none.
    pub cpu_request_millis: Option<u64>,
    /// The memory request of each of these tasks in bytes. `None`: none.
    pub memory_request_bytes: Option<u64>,
    /// How many tasks wait with these requests.
    pub count: u64,
}

impl<'a> TaskExecutionDAL<'a> {
    /// The waiting work of each pool, in groups by requests (CLOACINA-T-1029).
    /// It counts the tasks that are `Ready`, wait (the rows of
    /// `waiting_task_stats_by_pool`) and
    /// have no agent. A task in the middle of a dispatch (claimed, not placed)
    /// still waits. A placed task is in flight.
    ///
    /// One grouped read: task sizes are few distinct values, so the autoscaler
    /// packs groups, not rows. Sorted by pool, then by memory and CPU.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn waiting_demand_by_pool(&self) -> Result<Vec<WaitingDemand>, ValidationError> {
        let now = UniversalTimestamp::now();
        type Row = (Option<String>, Option<i64>, Option<i64>, i64);
        let rows: Vec<Row> = crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table
                .filter(task_executions::status.eq("Ready"))
                .filter(task_executions::fleet_agent_id.is_null())
                .filter(
                    task_executions::waiting_since
                        .le(now)
                        .or(task_executions::waiting_since.is_null().and(
                            task_executions::retry_at
                                .is_null()
                                .or(task_executions::retry_at.le(now)),
                        )),
                )
                .group_by((
                    task_executions::pool,
                    task_executions::cpu_request_millis,
                    task_executions::memory_request_bytes,
                ))
                .select((
                    task_executions::pool,
                    task_executions::cpu_request_millis,
                    task_executions::memory_request_bytes,
                    diesel::dsl::count_star(),
                ))
                .load::<Row>(conn)
        })?;
        // A row with no pool and a row that names `default` are one pool.
        let mut merged: std::collections::BTreeMap<(String, Option<u64>, Option<u64>), u64> =
            std::collections::BTreeMap::new();
        for (pool, cpu, memory, count) in rows {
            let key = (
                pool.unwrap_or_else(|| DEFAULT_POOL.to_string()),
                cpu.and_then(|v| u64::try_from(v).ok()),
                memory.and_then(|v| u64::try_from(v).ok()),
            );
            *merged.entry(key).or_insert(0) += u64::try_from(count).unwrap_or(0);
        }
        Ok(merged
            .into_iter()
            .map(|((pool, cpu, memory), count)| WaitingDemand {
                pool,
                cpu_request_millis: cpu,
                memory_request_bytes: memory,
                count,
            })
            .collect())
    }

    /// Write `reason` on the waiting tasks of `pool` (CLOACINA-T-1167). The
    /// autoscaler holds back the agents that they need, at the max of the pool
    /// or at the agent limit of the tenant. The waiting tasks are those of
    /// [`waiting_demand_by_pool`](Self::waiting_demand_by_pool).
    ///
    /// This writes only a row whose reason is none, `no_capacity`, `no_agent`
    /// or another held-back code. It writes the row only when the code or the
    /// message changes. A row that the dispatcher put off for a cause that
    /// the max does not explain keeps its reason. Returns the count of rows
    /// that it writes.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn hold_back_waiting_tasks(
        &self,
        pool: &str,
        reason: &cloacina_api_types::TaskWaitReason,
    ) -> Result<usize, ValidationError> {
        use cloacina_api_types::TaskWaitReason as Why;
        let now = UniversalTimestamp::now();
        let pool = pool.to_string();
        let code = reason.code.clone();
        let message = reason.message.clone();
        let over: Vec<&'static str> = Why::EXPLAINED_BY_A_MAX
            .iter()
            .chain(Why::HELD_BACK)
            .copied()
            .collect();
        let is_default = pool == DEFAULT_POOL;
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            // One update: a row placed meanwhile is no longer waiting, and is
            // not written.
            macro_rules! hold {
                ($in_pool:expr) => {
                    diesel::update(
                        task_executions::table
                            .filter($in_pool)
                            .filter(task_executions::status.eq("Ready"))
                            .filter(task_executions::fleet_agent_id.is_null())
                            .filter(
                                task_executions::waiting_since.le(now).or(
                                    task_executions::waiting_since.is_null().and(
                                        task_executions::retry_at
                                            .is_null()
                                            .or(task_executions::retry_at.le(now)),
                                    ),
                                ),
                            )
                            .filter(
                                task_executions::wait_reason
                                    .is_null()
                                    .or(task_executions::wait_reason.eq_any(over.clone())),
                            )
                            .filter(
                                task_executions::wait_reason
                                    .is_null()
                                    .or(task_executions::wait_message.is_null())
                                    .or(task_executions::wait_reason.ne(code.clone()))
                                    .or(task_executions::wait_message.ne(message.clone())),
                            ),
                    )
                    .set((
                        task_executions::wait_reason.eq(Some(code.clone())),
                        task_executions::wait_message.eq(Some(message.clone())),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)
                };
            }
            if is_default {
                hold!(
                    task_executions::pool
                        .is_null()
                        .or(task_executions::pool.eq(DEFAULT_POOL))
                )
            } else {
                hold!(task_executions::pool.eq(pool.clone()))
            }
        })?;
        Ok(rows)
    }

    /// Write the reason `task_not_loaded` with `message` on the tasks of an
    /// execution that wait for their dependencies (CLOACINA-T-1787).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    #[doc(hidden)] // Not API: the engine uses it.
    pub async fn wait_not_loaded(
        &self,
        workflow_execution_id: UniversalUuid,
        message: &str,
    ) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        let message = message.to_string();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .filter(task_executions::workflow_execution_id.eq(workflow_execution_id))
                    .filter(task_executions::status.eq_any(["NotStarted", "Pending"])),
            )
            .set((
                task_executions::wait_reason
                    .eq(Some(cloacina_api_types::TaskWaitReason::TASK_NOT_LOADED)),
                task_executions::wait_message.eq(Some(message)),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(())
    }

    /// Clear the reason `task_not_loaded` on the tasks of an execution
    /// (CLOACINA-T-1787): a process has their code.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    #[doc(hidden)] // Not API: the engine uses it.
    pub async fn clear_not_loaded(
        &self,
        workflow_execution_id: UniversalUuid,
    ) -> Result<(), ValidationError> {
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .filter(task_executions::workflow_execution_id.eq(workflow_execution_id))
                    .filter(
                        task_executions::wait_reason
                            .eq(cloacina_api_types::TaskWaitReason::TASK_NOT_LOADED),
                    ),
            )
            .set((
                task_executions::wait_reason.eq(None::<String>),
                task_executions::wait_message.eq(None::<String>),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(())
    }

    /// Clear the held-back codes (`pool_at_max`, `tenant_agent_limit`) on the
    /// tasks of `pool` (CLOACINA-T-1167), because the pool can grow again. The
    /// next put-off of each task writes its own reason. Writes only the rows
    /// that have one. Returns the count of rows that it writes.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn clear_held_back_reasons(&self, pool: &str) -> Result<usize, ValidationError> {
        let now = UniversalTimestamp::now();
        let pool = pool.to_string();
        let held: Vec<&'static str> = cloacina_api_types::TaskWaitReason::HELD_BACK.to_vec();
        let is_default = pool == DEFAULT_POOL;
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            macro_rules! clear {
                ($in_pool:expr) => {
                    diesel::update(
                        task_executions::table
                            .filter($in_pool)
                            .filter(task_executions::wait_reason.eq_any(held.clone())),
                    )
                    .set((
                        task_executions::wait_reason.eq(None::<String>),
                        task_executions::wait_message.eq(None::<String>),
                        task_executions::updated_at.eq(now),
                    ))
                    .execute(conn)
                };
            }
            if is_default {
                clear!(
                    task_executions::pool
                        .is_null()
                        .or(task_executions::pool.eq(DEFAULT_POOL))
                )
            } else {
                clear!(task_executions::pool.eq(pool.clone()))
            }
        })?;
        Ok(rows)
    }

    /// Record that the fleet placed a task on an agent. Only the runner that
    /// holds the claim can place the task. Returns `false` when it does not
    /// hold the claim. Then the row does not change.
    ///
    /// The caller then reads [`fleet_placements`](Self::fleet_placements)
    /// again. When the agent is over its totals, the caller takes the
    /// placement back with
    /// [`clear_fleet_placement`](Self::clear_fleet_placement). Thus two server
    /// replicas that pick the same agent at the same moment do not both keep
    /// it.
    ///
    /// `cpu_millis` and `memory_bytes` are the requests that the selection of
    /// the task used. This call writes them with the placement, so the row
    /// holds what the selection used. This is also true for a row made before
    /// the columns existed.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn place_on_fleet_agent(
        &self,
        task_id: UniversalUuid,
        runner_id: UniversalUuid,
        agent_id: &str,
        cpu_millis: Option<u64>,
        memory_bytes: Option<u64>,
    ) -> Result<bool, ValidationError> {
        let agent_id = agent_id.to_string();
        let cpu = cpu_millis.and_then(|v| i64::try_from(v).ok());
        let memory = memory_bytes.and_then(|v| i64::try_from(v).ok());
        let now = UniversalTimestamp::now();
        let rows: usize = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::claimed_by.eq(Some(runner_id))),
            )
            .set((
                task_executions::fleet_agent_id.eq(Some(agent_id)),
                task_executions::cpu_request_millis.eq(cpu),
                task_executions::memory_request_bytes.eq(memory),
                // CLOACINA-T-1148: a placed task no longer waits.
                task_executions::wait_reason.eq(None::<String>),
                task_executions::wait_message.eq(None::<String>),
                task_executions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(rows > 0)
    }

    /// Take a task off its agent: the placement lost a race. Idempotent.
    /// (The end of a dispatch needs no call: releasing the claim takes the
    /// task off its agent, see `release_runner_claim`.)
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn clear_fleet_placement(
        &self,
        task_id: UniversalUuid,
    ) -> Result<(), ValidationError> {
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                task_executions::table
                    .find(task_id)
                    .filter(task_executions::fleet_agent_id.is_not_null()),
            )
            .set(task_executions::fleet_agent_id.eq(None::<String>))
            .execute(conn)
        })?;
        Ok(())
    }

    /// The tasks in flight on fleet agents: placed on an agent, with a claim
    /// held, in status `Ready` (placed, packet not yet sent) or `Running`.
    ///
    /// A row with no claim, or whose task has ended, is not in flight,
    /// whatever its `fleet_agent_id` says.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn fleet_placements(&self) -> Result<Vec<FleetPlacement>, ValidationError> {
        type Row = (UniversalUuid, Option<String>, Option<i64>, Option<i64>);
        let rows: Vec<Row> = crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table
                .filter(task_executions::fleet_agent_id.is_not_null())
                .filter(task_executions::claimed_by.is_not_null())
                .filter(task_executions::status.eq_any(vec!["Ready", "Running"]))
                .select((
                    task_executions::id,
                    task_executions::fleet_agent_id,
                    task_executions::cpu_request_millis,
                    task_executions::memory_request_bytes,
                ))
                .load::<Row>(conn)
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|(task_id, agent_id, cpu, memory)| {
                Some(FleetPlacement {
                    task_id,
                    agent_id: agent_id?,
                    cpu_request_millis: cpu.and_then(|v| u64::try_from(v).ok()),
                    memory_request_bytes: memory.and_then(|v| u64::try_from(v).ok()),
                })
            })
            .collect())
    }

    /// The waiting tasks of each pool and workflow priority that has any
    /// (CLOACINA-T-1123). These are the figures of
    /// `waiting_task_stats_by_pool`, in
    /// groups also by the workflow priority on the task row. The priority is
    /// 0 to 10, so a pool has at most 11 groups. Sorted by pool, then
    /// priority.
    ///
    /// Reads no task rows: one grouped count, and for each group in it a
    /// one-column `ORDER BY … LIMIT 1` read for its earliest `waiting_since`.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when one of the queries fails.
    pub async fn waiting_task_stats_by_pool_and_priority(
        &self,
    ) -> Result<Vec<PoolPriorityWaitingTasks>, ValidationError> {
        let now = UniversalTimestamp::now();
        type Group = (Option<String>, i32, i64, Option<UniversalTimestamp>);
        let per_group: Vec<Group> = crate::interact_on_backend!(self.dal, |conn| {
            let counts: Vec<(Option<String>, i32, i64)> = task_executions::table
                .filter(task_executions::status.eq("Ready"))
                .filter(
                    task_executions::waiting_since
                        .le(now)
                        .or(task_executions::waiting_since.is_null().and(
                            task_executions::retry_at
                                .is_null()
                                .or(task_executions::retry_at.le(now)),
                        )),
                )
                .group_by((task_executions::pool, task_executions::workflow_priority))
                .select((
                    task_executions::pool,
                    task_executions::workflow_priority,
                    diesel::dsl::count_star(),
                ))
                .load(conn)?;
            let mut out = Vec::with_capacity(counts.len());
            for (pool, priority, count) in counts {
                let mut oldest = task_executions::table
                    .filter(task_executions::status.eq("Ready"))
                    .filter(task_executions::waiting_since.le(now))
                    .filter(task_executions::workflow_priority.eq(priority))
                    .order(task_executions::waiting_since.asc())
                    .select(task_executions::waiting_since)
                    .into_boxed();
                oldest = match &pool {
                    Some(name) => oldest.filter(task_executions::pool.eq(name.clone())),
                    None => oldest.filter(task_executions::pool.is_null()),
                };
                let oldest: Option<UniversalTimestamp> = oldest
                    .first::<Option<UniversalTimestamp>>(conn)
                    .optional()?
                    .flatten();
                out.push((pool, priority, count, oldest));
            }
            Ok::<_, diesel::result::Error>(out)
        })?;

        // A row with no pool and a row that names `default` are one pool; a
        // stored priority outside the scale counts at its nearest end.
        let mut groups: std::collections::BTreeMap<(String, u8), WaitingTasks> =
            std::collections::BTreeMap::new();
        for (pool, priority, count, oldest) in per_group {
            let key = (
                pool.unwrap_or_else(|| DEFAULT_POOL.to_string()),
                cloacina_api_types::clamp_priority(priority),
            );
            merge_waiting(
                groups.entry(key).or_insert(WaitingTasks {
                    count: 0,
                    oldest_waiting_since: None,
                }),
                &WaitingTasks {
                    count,
                    oldest_waiting_since: oldest.map(|t| t.0),
                },
            );
        }
        Ok(groups
            .into_iter()
            .map(|((pool, priority), waiting)| PoolPriorityWaitingTasks {
                pool,
                priority,
                waiting,
            })
            .collect())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<'a> TaskExecutionDAL<'a> {
    /// The waiting tasks of each pool that has any (CLOACINA-T-1027): the
    /// figures of [`waiting_task_stats`](Self::waiting_task_stats), grouped by
    /// the pool of the task. The `default` pool counts a task with no pool. A
    /// pool with no waiting task is not in the result. Sorted by pool name.
    ///
    /// Reads no task rows: one grouped count, and for each pool in it a
    /// one-column `ORDER BY … LIMIT 1` read for its earliest `waiting_since`.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when one of the queries fails.
    pub async fn waiting_task_stats_by_pool(
        &self,
    ) -> Result<Vec<PoolWaitingTasks>, ValidationError> {
        let mut by_pool: std::collections::BTreeMap<String, WaitingTasks> =
            std::collections::BTreeMap::new();
        for group in self.waiting_task_stats_by_pool_and_priority().await? {
            merge_waiting(
                by_pool.entry(group.pool).or_insert(WaitingTasks {
                    count: 0,
                    oldest_waiting_since: None,
                }),
                &group.waiting,
            );
        }
        Ok(by_pool
            .into_iter()
            .map(|(pool, waiting)| PoolWaitingTasks { pool, waiting })
            .collect())
    }
}

/// Add the figures of `more` to `into`: the counts add up, the earliest
/// `waiting_since` stays.
fn merge_waiting(into: &mut WaitingTasks, more: &WaitingTasks) {
    into.count += more.count;
    into.oldest_waiting_since = match (into.oldest_waiting_since, more.oldest_waiting_since) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::dal::DAL;
    use crate::database::Database;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;

    async fn unique_dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    async fn create_workflow(dal: &DAL) -> UniversalUuid {
        dal.workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "placement_workflow".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id
    }

    /// A `Ready` task with the pool and requests the planner would write.
    async fn create_task(
        dal: &DAL,
        workflow_id: UniversalUuid,
        name: &str,
        pool: Option<&str>,
        memory: Option<i64>,
    ) -> UniversalUuid {
        let id = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: workflow_id,
                task_name: name.into(),
                status: "Ready".into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id;
        let pool = pool.map(str::to_string);
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(task_executions::table.find(id))
                .set((
                    task_executions::pool.eq(pool),
                    task_executions::memory_request_bytes.eq(memory),
                    task_executions::cpu_request_millis.eq(memory.map(|_| 1000i64)),
                ))
                .execute(conn)
        })
        .unwrap();
        id
    }

    const GI: i64 = 1 << 30;

    #[tokio::test]
    async fn a_new_task_row_is_on_no_agent_and_has_the_columns() {
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        let id = create_task(&dal, wf, "t", Some("large"), Some(24 * GI)).await;
        let row = dal.task_execution().get_by_id(id).await.unwrap();
        assert_eq!(row.pool.as_deref(), Some("large"));
        assert_eq!(row.memory_request_bytes, Some(24 * GI));
        assert_eq!(row.cpu_request_millis, Some(1000));
        assert_eq!(row.fleet_agent_id, None);
        assert!(
            dal.task_execution()
                .fleet_placements()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn only_the_claim_holder_places_a_task() {
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        let id = create_task(&dal, wf, "t", None, Some(2 * GI)).await;
        let me = UniversalUuid::new_v4();
        let other = UniversalUuid::new_v4();

        // No claim: nobody places it.
        assert!(
            !dal.task_execution()
                .place_on_fleet_agent(id, me, "a1", Some(1000), Some(2 * GI as u64))
                .await
                .unwrap()
        );

        dal.task_execution().claim_for_runner(id, me).await.unwrap();
        assert!(
            !dal.task_execution()
                .place_on_fleet_agent(id, other, "a1", Some(1000), Some(2 * GI as u64))
                .await
                .unwrap()
        );
        assert!(
            dal.task_execution()
                .place_on_fleet_agent(id, me, "a1", Some(1000), Some(2 * GI as u64))
                .await
                .unwrap()
        );

        let placed = dal.task_execution().fleet_placements().await.unwrap();
        assert_eq!(
            placed,
            vec![FleetPlacement {
                task_id: id,
                agent_id: "a1".to_string(),
                cpu_request_millis: Some(1000),
                memory_request_bytes: Some(2 * GI as u64),
            }]
        );
    }

    /// A placement counts only while the dispatch holds its claim and the
    /// task has not ended. No clear is necessary to stop the count.
    #[tokio::test]
    async fn a_placement_stops_counting_when_the_claim_or_the_task_ends() {
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        let me = UniversalUuid::new_v4();
        let mut ids = Vec::new();
        for name in ["released", "completed", "running", "cleared"] {
            let id = create_task(&dal, wf, name, None, Some(GI)).await;
            dal.task_execution().claim_for_runner(id, me).await.unwrap();
            assert!(
                dal.task_execution()
                    .place_on_fleet_agent(id, me, "a1", Some(1000), Some(2 * GI as u64))
                    .await
                    .unwrap()
            );
            ids.push(id);
        }
        assert_eq!(
            dal.task_execution().fleet_placements().await.unwrap().len(),
            4
        );

        // The dispatch of the first ended without a result: claim released.
        dal.task_execution()
            .release_runner_claim(ids[0], me)
            .await
            .unwrap();
        // The second completed (its claim is still on the row).
        dal.task_execution()
            .mark_completed(ids[1], None)
            .await
            .unwrap();
        // The third is running on the agent.
        dal.task_execution().mark_started(ids[2]).await.unwrap();
        // The fourth lost a placement race and was taken back.
        dal.task_execution()
            .clear_fleet_placement(ids[3])
            .await
            .unwrap();
        dal.task_execution()
            .clear_fleet_placement(ids[3])
            .await
            .unwrap();

        let placed = dal.task_execution().fleet_placements().await.unwrap();
        assert_eq!(placed.len(), 1, "{placed:?}");
        assert_eq!(placed[0].task_id, ids[2]);
    }

    /// Two replicas (two DAL handles on one database) see the placements of
    /// each other. Each replica reads the same sum for an agent.
    #[tokio::test]
    async fn placements_are_visible_across_dal_handles() {
        let (_dir, url) = crate::database::test_database_file();
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.unwrap();
        let replica_a = DAL::new(db);
        let replica_b = DAL::new(Database::new(&url, "", 5));
        let wf = create_workflow(&replica_a).await;
        let (runner_a, runner_b) = (UniversalUuid::new_v4(), UniversalUuid::new_v4());

        let first = create_task(&replica_a, wf, "first", Some("large"), Some(24 * GI)).await;
        let second = create_task(&replica_a, wf, "second", Some("large"), Some(24 * GI)).await;
        replica_a
            .task_execution()
            .claim_for_runner(first, runner_a)
            .await
            .unwrap();
        replica_b
            .task_execution()
            .claim_for_runner(second, runner_b)
            .await
            .unwrap();
        assert!(
            replica_a
                .task_execution()
                .place_on_fleet_agent(first, runner_a, "big-1", Some(1000), Some(24 * GI as u64))
                .await
                .unwrap()
        );
        assert!(
            replica_b
                .task_execution()
                .place_on_fleet_agent(second, runner_b, "big-1", Some(1000), Some(24 * GI as u64))
                .await
                .unwrap()
        );

        for replica in [&replica_a, &replica_b] {
            let sum: u64 = replica
                .task_execution()
                .fleet_placements()
                .await
                .unwrap()
                .iter()
                .filter(|p| p.agent_id == "big-1")
                .filter_map(|p| p.memory_request_bytes)
                .sum();
            assert_eq!(sum, 48 * GI as u64);
        }
    }

    #[tokio::test]
    async fn waiting_tasks_are_grouped_by_pool() {
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        assert!(
            dal.task_execution()
                .waiting_task_stats_by_pool()
                .await
                .unwrap()
                .is_empty()
        );

        create_task(&dal, wf, "plain-1", None, None).await;
        create_task(&dal, wf, "plain-2", Some("default"), None).await;
        let big = create_task(&dal, wf, "big-1", Some("large"), Some(24 * GI)).await;
        create_task(&dal, wf, "big-2", Some("large"), Some(24 * GI)).await;
        create_task(&dal, wf, "big-3", Some("large"), Some(24 * GI)).await;

        // The oldest `large` task has waited ten minutes.
        let since = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(600));
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(task_executions::table.find(big))
                .set(task_executions::waiting_since.eq(Some(since)))
                .execute(conn)
        })
        .unwrap();

        let stats = dal
            .task_execution()
            .waiting_task_stats_by_pool()
            .await
            .unwrap();
        let pools: Vec<(&str, i64)> = stats
            .iter()
            .map(|p| (p.pool.as_str(), p.waiting.count))
            .collect();
        assert_eq!(pools, vec![("default", 2), ("large", 3)]);
        let now = chrono::Utc::now();
        let age = |pool: &str| {
            stats
                .iter()
                .find(|p| p.pool == pool)
                .unwrap()
                .waiting
                .oldest_age_seconds(now)
        };
        assert!((600.0..660.0).contains(&age("large")), "{}", age("large"));
        assert!((0.0..60.0).contains(&age("default")), "{}", age("default"));

        // The sum over the pools is the figure with no grouping.
        let total = dal.task_execution().waiting_task_stats().await.unwrap();
        assert_eq!(total.count, 5);
    }

    /// CLOACINA-T-1123: the result puts the waiting tasks of a pool in groups
    /// by the workflow priority on their rows. The sum over the priorities is
    /// the figure of the pool.
    #[tokio::test]
    async fn waiting_tasks_are_grouped_by_pool_and_workflow_priority() {
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        let urgent = create_task(&dal, wf, "urgent", None, None).await;
        create_task(&dal, wf, "plain-1", None, None).await;
        create_task(&dal, wf, "plain-2", Some("default"), None).await;
        let low = create_task(&dal, wf, "low", Some("large"), None).await;
        async fn set_priority(dal: &DAL, id: UniversalUuid, priority: i32) {
            crate::interact_on_backend!(dal, |conn| {
                diesel::update(task_executions::table.find(id))
                    .set(task_executions::workflow_priority.eq(priority))
                    .execute(conn)
            })
            .unwrap();
        }
        set_priority(&dal, urgent, 0).await;
        set_priority(&dal, low, 9).await;
        let since = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(600));
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(task_executions::table.find(urgent))
                .set(task_executions::waiting_since.eq(Some(since)))
                .execute(conn)
        })
        .unwrap();

        let stats = dal
            .task_execution()
            .waiting_task_stats_by_pool_and_priority()
            .await
            .unwrap();
        let groups: Vec<(&str, u8, i64)> = stats
            .iter()
            .map(|g| (g.pool.as_str(), g.priority, g.waiting.count))
            .collect();
        assert_eq!(
            groups,
            vec![("default", 0, 1), ("default", 5, 2), ("large", 9, 1)]
        );
        let now = chrono::Utc::now();
        assert!((600.0..660.0).contains(&stats[0].waiting.oldest_age_seconds(now)));
        assert!((0.0..60.0).contains(&stats[1].waiting.oldest_age_seconds(now)));

        let by_pool = dal
            .task_execution()
            .waiting_task_stats_by_pool()
            .await
            .unwrap();
        let pools: Vec<(&str, i64)> = by_pool
            .iter()
            .map(|p| (p.pool.as_str(), p.waiting.count))
            .collect();
        assert_eq!(pools, vec![("default", 3), ("large", 1)]);
        assert!((600.0..660.0).contains(&by_pool[0].waiting.oldest_age_seconds(now)));
    }

    /// CLOACINA-T-1029: the waiting work of each pool, in groups by requests.
    /// A placed task and a started task do not wait. A task with no pool is
    /// in `default`. A task put off for capacity still waits.
    #[tokio::test]
    async fn waiting_demand_is_grouped_by_pool_and_requests() {
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        assert!(
            dal.task_execution()
                .waiting_demand_by_pool()
                .await
                .unwrap()
                .is_empty()
        );
        create_task(&dal, wf, "plain-1", None, None).await;
        create_task(&dal, wf, "plain-2", Some("default"), None).await;
        for i in 0..3 {
            create_task(&dal, wf, &format!("small-{i}"), Some("large"), Some(2 * GI)).await;
        }
        let deferred = create_task(&dal, wf, "deferred", Some("large"), Some(2 * GI)).await;
        let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::seconds(2));
        assert!(
            dal.task_execution()
                .defer_dispatch(deferred, later)
                .await
                .unwrap()
        );
        create_task(&dal, wf, "big", Some("large"), Some(24 * GI)).await;
        let placed = create_task(&dal, wf, "placed", Some("large"), Some(24 * GI)).await;
        let me = UniversalUuid::new_v4();
        dal.task_execution()
            .claim_for_runner(placed, me)
            .await
            .unwrap();
        assert!(
            dal.task_execution()
                .place_on_fleet_agent(placed, me, "a1", Some(1000), Some(24 * GI as u64))
                .await
                .unwrap()
        );
        let started = create_task(&dal, wf, "started", Some("large"), Some(2 * GI)).await;
        dal.task_execution().mark_started(started).await.unwrap();

        let demand = dal.task_execution().waiting_demand_by_pool().await.unwrap();
        let got: Vec<(&str, Option<u64>, u64)> = demand
            .iter()
            .map(|d| (d.pool.as_str(), d.memory_request_bytes, d.count))
            .collect();
        assert_eq!(
            got,
            vec![
                ("default", None, 2),
                ("large", Some(2 * GI as u64), 4),
                ("large", Some(24 * GI as u64), 1),
            ]
        );
    }

    async fn reason_of(dal: &DAL, id: UniversalUuid) -> Option<String> {
        dal.task_execution()
            .get_by_id(id)
            .await
            .unwrap()
            .wait_reason
    }

    fn why(code: &str, message: &str) -> cloacina_api_types::TaskWaitReason {
        cloacina_api_types::TaskWaitReason::new(code, message)
    }

    /// CLOACINA-T-1167, the autoscaler first. The autoscaler writes a
    /// held-back code on the waiting tasks of the pool, only when the code
    /// changes. A put-off for `no_capacity` or `no_agent` keeps the code. A
    /// put-off for another cause replaces it, and the autoscaler does not
    /// write over that.
    #[tokio::test]
    async fn a_held_back_code_is_kept_by_a_capacity_put_off() {
        use cloacina_api_types::TaskWaitReason as W;
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        let first = create_task(&dal, wf, "first", Some("large"), Some(2 * GI)).await;
        let second = create_task(&dal, wf, "second", Some("large"), Some(2 * GI)).await;
        let other = create_task(&dal, wf, "other", Some("small"), None).await;
        let placed = create_task(&dal, wf, "placed", Some("large"), Some(2 * GI)).await;
        let me = UniversalUuid::new_v4();
        dal.task_execution()
            .claim_for_runner(placed, me)
            .await
            .unwrap();
        assert!(
            dal.task_execution()
                .place_on_fleet_agent(placed, me, "a1", None, None)
                .await
                .unwrap()
        );

        let at_max = why(
            W::POOL_AT_MAX,
            "pool large of tenant acme is at its max of 2",
        );
        let te = dal.task_execution();
        assert_eq!(
            te.hold_back_waiting_tasks("large", &at_max).await.unwrap(),
            2
        );
        assert_eq!(
            reason_of(&dal, first).await.as_deref(),
            Some(W::POOL_AT_MAX)
        );
        assert_eq!(reason_of(&dal, other).await, None);
        assert_eq!(reason_of(&dal, placed).await, None);
        // The same reason again writes nothing.
        assert_eq!(
            te.hold_back_waiting_tasks("large", &at_max).await.unwrap(),
            0
        );

        let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::seconds(2));
        let no_room = why(W::NO_CAPACITY, "the agents are full");
        assert!(
            te.defer_dispatch_because(first, later, Some(&no_room))
                .await
                .unwrap()
        );
        let row = te.get_by_id(first).await.unwrap();
        assert_eq!(row.wait_reason.as_deref(), Some(W::POOL_AT_MAX));
        assert_eq!(row.wait_message.as_deref(), Some(at_max.message.as_str()));
        assert!(row.retry_at.is_some(), "the put-off still moves the retry");
        assert!(
            te.defer_dispatch_because(first, later, Some(&why(W::NO_AGENT, "none")))
                .await
                .unwrap()
        );
        assert_eq!(
            reason_of(&dal, first).await.as_deref(),
            Some(W::POOL_AT_MAX)
        );

        // A cause the max does not explain replaces it, and stays.
        assert!(
            te.defer_dispatch_because(second, later, Some(&why(W::TOO_LARGE, "too big")))
                .await
                .unwrap()
        );
        assert_eq!(reason_of(&dal, second).await.as_deref(), Some(W::TOO_LARGE));
        assert_eq!(
            te.hold_back_waiting_tasks("large", &at_max).await.unwrap(),
            0
        );
        assert_eq!(reason_of(&dal, second).await.as_deref(), Some(W::TOO_LARGE));

        // A new max is a new message: written again.
        let at_three = why(
            W::POOL_AT_MAX,
            "pool large of tenant acme is at its max of 3",
        );
        assert_eq!(
            te.hold_back_waiting_tasks("large", &at_three)
                .await
                .unwrap(),
            1
        );

        // After the start the refusal of a full agent replaces it; a
        // capacity reason keeps it.
        dal.task_execution()
            .claim_for_runner(first, me)
            .await
            .unwrap();
        assert!(
            te.defer_dispatch_after_start_because(first, me, later, None, &no_room)
                .await
                .unwrap()
        );
        assert_eq!(
            reason_of(&dal, first).await.as_deref(),
            Some(W::POOL_AT_MAX)
        );
        assert!(
            te.defer_dispatch_after_start_because(
                first,
                me,
                later,
                None,
                &why(W::AGENT_REFUSED, "full")
            )
            .await
            .unwrap()
        );
        assert_eq!(
            reason_of(&dal, first).await.as_deref(),
            Some(W::AGENT_REFUSED)
        );
    }

    /// CLOACINA-T-1167, the dispatcher first. The autoscaler writes over
    /// `no_capacity` and `no_agent`. The code goes away when the pool can grow
    /// again, and at the placement. A task with no pool is in `default`.
    #[tokio::test]
    async fn a_held_back_code_is_written_over_a_capacity_reason_and_cleared() {
        use cloacina_api_types::TaskWaitReason as W;
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        let plain = create_task(&dal, wf, "plain", None, None).await;
        let named = create_task(&dal, wf, "named", Some("default"), None).await;
        let large = create_task(&dal, wf, "large", Some("large"), None).await;
        let te = dal.task_execution();
        let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::seconds(2));
        assert!(
            te.defer_dispatch_because(plain, later, Some(&why(W::NO_AGENT, "none")))
                .await
                .unwrap()
        );
        assert!(
            te.defer_dispatch_because(named, later, Some(&why(W::NO_CAPACITY, "full")))
                .await
                .unwrap()
        );
        assert!(
            te.defer_dispatch_because(large, later, Some(&why(W::NO_CAPACITY, "full")))
                .await
                .unwrap()
        );

        let limit = why(
            W::TENANT_AGENT_LIMIT,
            "tenant acme is at its agent limit of 2",
        );
        assert_eq!(
            te.hold_back_waiting_tasks("default", &limit).await.unwrap(),
            2
        );
        assert_eq!(
            reason_of(&dal, plain).await.as_deref(),
            Some(W::TENANT_AGENT_LIMIT)
        );
        assert_eq!(
            reason_of(&dal, named).await.as_deref(),
            Some(W::TENANT_AGENT_LIMIT)
        );
        assert_eq!(
            reason_of(&dal, large).await.as_deref(),
            Some(W::NO_CAPACITY)
        );

        // The pool can grow again: the held-back code goes, the others stay.
        assert_eq!(te.clear_held_back_reasons("default").await.unwrap(), 2);
        assert_eq!(reason_of(&dal, plain).await, None);
        assert_eq!(
            reason_of(&dal, large).await.as_deref(),
            Some(W::NO_CAPACITY)
        );
        assert_eq!(te.clear_held_back_reasons("default").await.unwrap(), 0);

        // Placement clears it too.
        assert_eq!(
            te.hold_back_waiting_tasks("default", &limit).await.unwrap(),
            2
        );
        let me = UniversalUuid::new_v4();
        te.claim_for_runner(named, me).await.unwrap();
        assert!(
            te.place_on_fleet_agent(named, me, "a1", None, None)
                .await
                .unwrap()
        );
        assert_eq!(reason_of(&dal, named).await, None);
        assert_eq!(
            reason_of(&dal, plain).await.as_deref(),
            Some(W::TENANT_AGENT_LIMIT)
        );
    }

    /// A task put off for capacity stays in the count of its pool. A started
    /// task leaves it.
    #[tokio::test]
    async fn a_deferred_task_stays_in_its_pool_count_and_a_started_one_leaves() {
        let dal = unique_dal().await;
        let wf = create_workflow(&dal).await;
        let waiting = create_task(&dal, wf, "waits", Some("large"), Some(24 * GI)).await;
        let runs = create_task(&dal, wf, "runs", Some("large"), Some(24 * GI)).await;

        let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::seconds(2));
        assert!(
            dal.task_execution()
                .defer_dispatch(waiting, later)
                .await
                .unwrap()
        );
        dal.task_execution().mark_started(runs).await.unwrap();

        let stats = dal
            .task_execution()
            .waiting_task_stats_by_pool()
            .await
            .unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].pool, "large");
        assert_eq!(stats[0].waiting.count, 1);
    }
}
