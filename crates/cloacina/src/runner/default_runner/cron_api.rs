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

//! Cron scheduling API for the DefaultRunner.
//!
//! This module gives the methods that manage cron-scheduled workflow executions.

use std::sync::Arc;

use crate::UniversalUuid;
use crate::dal::DAL;
use crate::executor::workflow_executor::WorkflowExecutionError;
use crate::registry::traits::WorkflowRegistry;

use super::DefaultRunner;

impl DefaultRunner {
    /// Registers a NAMED, PARAMETERIZED cron instance (COLLIERY-I-0115).
    /// It is like [`register_cron_workflow`](Self::register_cron_workflow),
    /// but the schedule row also stores the resolved bound params of the
    /// instance. The scheduler merges them into the context at each fire.
    /// The row has a human instance name, unique per workflow.
    /// The schema boundary keeps tenants apart.
    ///
    /// # Errors
    /// Returns an error when
    /// [`register_cron_workflow_instance_with_options`](Self::register_cron_workflow_instance_with_options)
    /// fails.
    pub async fn register_cron_workflow_instance(
        &self,
        instance: &crate::workflow_instance::WorkflowInstance,
        instance_name: &str,
        cron_expression: &str,
        timezone: &str,
    ) -> Result<UniversalUuid, WorkflowExecutionError> {
        self.register_cron_workflow_instance_with_options(
            instance,
            instance_name,
            cron_expression,
            timezone,
            &crate::models::schedule::CronScheduleOptions::default(),
        )
        .await
    }

    /// [`register_cron_workflow_instance`](Self::register_cron_workflow_instance)
    /// with the options of the schedule (CLOACINA-T-1020): the catch-up
    /// policy and the limit on active executions.
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `Configuration` when the cron expression or the timezone is not valid, or the
    /// params do not serialize.
    /// Returns `ExecutionFailed` when the database write of the schedule fails.
    pub async fn register_cron_workflow_instance_with_options(
        &self,
        instance: &crate::workflow_instance::WorkflowInstance,
        instance_name: &str,
        cron_expression: &str,
        timezone: &str,
        options: &crate::models::schedule::CronScheduleOptions,
    ) -> Result<UniversalUuid, WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled. Use enable_cron_scheduling(true) in config."
                    .to_string(),
            });
        }
        let dal = DAL::new(self.database.clone());

        use crate::CronEvaluator;
        CronEvaluator::validate(cron_expression, timezone).map_err(|e| {
            WorkflowExecutionError::Configuration {
                message: format!("Invalid cron expression or timezone: {}", e),
            }
        })?;
        let evaluator = CronEvaluator::new(cron_expression, timezone).map_err(|e| {
            WorkflowExecutionError::Configuration {
                message: format!("Failed to create cron evaluator: {}", e),
            }
        })?;
        let next_run = evaluator.next_execution(chrono::Utc::now()).map_err(|e| {
            WorkflowExecutionError::Configuration {
                message: format!("Failed to calculate next execution: {}", e),
            }
        })?;

        use crate::database::universal_types::UniversalTimestamp;
        use crate::models::schedule::NewSchedule;
        let mut new_schedule = NewSchedule::cron(
            &instance.workflow_name,
            cron_expression,
            UniversalTimestamp(next_run),
        );
        new_schedule.timezone = Some(timezone.to_string());
        new_schedule.params =
            Some(
                instance
                    .params_json()
                    .map_err(|e| WorkflowExecutionError::Configuration {
                        message: format!("instance params: {}", e),
                    })?,
            );
        new_schedule.instance_name = Some(instance_name.to_string());
        options.apply_to(&mut new_schedule);

        let schedule = dal.schedule().create(new_schedule).await.map_err(|e| {
            WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to create instance schedule: {}", e),
            }
        })?;
        tracing::info!(
            "Registered workflow instance '{}' of '{}' on cron '{}'",
            instance_name,
            instance.workflow_name,
            cron_expression
        );
        // Wake the scheduler so the first fire is on time, not at its next
        // timer (CLOACINA-T-1479).
        self.cron_change.notify_one();
        Ok(schedule.id)
    }

    /// Resolves a named instance to its schedule row (COLLIERY-I-0115 OQ-7).
    /// Operations by name resolve to the schedule UUID. They then use the
    /// current cron primitives: enable/disable/delete by the returned `id`.
    ///
    /// # Errors
    /// Returns `ExecutionFailed` when the database lookup fails.
    pub async fn get_workflow_instance(
        &self,
        workflow_name: &str,
        instance_name: &str,
    ) -> Result<Option<crate::models::schedule::Schedule>, WorkflowExecutionError> {
        let dal = DAL::new(self.database.clone());
        dal.schedule()
            .find_by_instance_name(workflow_name, instance_name)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("instance lookup: {}", e),
            })
    }

    /// Unregisters (deletes) the schedule of a named instance. Returns true
    /// if the instance existed and this call removed it.
    ///
    /// # Errors
    /// Returns `ExecutionFailed` when the database lookup or the delete fails.
    pub async fn unregister_workflow_instance(
        &self,
        workflow_name: &str,
        instance_name: &str,
    ) -> Result<bool, WorkflowExecutionError> {
        let Some(schedule) = self
            .get_workflow_instance(workflow_name, instance_name)
            .await?
        else {
            return Ok(false);
        };
        let dal = DAL::new(self.database.clone());
        dal.schedule().delete(schedule.id).await.map_err(|e| {
            WorkflowExecutionError::ExecutionFailed {
                message: format!("instance delete: {}", e),
            }
        })?;
        // Re-arm the scheduler's sleep against the remaining schedules
        // (CLOACINA-T-1479).
        self.cron_change.notify_one();
        Ok(true)
    }

    /// Register a workflow to run on a cron schedule
    ///
    /// # Arguments
    /// * `workflow_name` - Name of the workflow to schedule
    /// * `cron_expression` - Cron expression (e.g., "0 9 * * *" for daily at 9 AM)
    /// * `timezone` - Timezone for interpreting the cron expression (e.g., "UTC", "America/New_York")
    ///
    /// # Returns
    /// * `Result<UniversalUuid, WorkflowExecutionError>` - The ID of the created schedule or an error
    ///
    /// # Errors
    /// Returns an error when
    /// [`register_cron_workflow_with_options`](Self::register_cron_workflow_with_options)
    /// fails.
    pub async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
    ) -> Result<UniversalUuid, WorkflowExecutionError> {
        self.register_cron_workflow_with_options(
            workflow_name,
            cron_expression,
            timezone,
            &crate::models::schedule::CronScheduleOptions::default(),
        )
        .await
    }

    /// Register a workflow to run on a cron schedule, with the options of the
    /// schedule (CLOACINA-T-1020).
    ///
    /// # Arguments
    /// * `workflow_name` - Name of the workflow to schedule
    /// * `cron_expression` - Cron expression (e.g., "0 9 * * *" for daily at 9 AM)
    /// * `timezone` - Timezone for interpreting the cron expression
    /// * `options` - The catch-up policy and `max_active_runs`.
    ///   `Skip` (the default) fires once for the fire times that passed
    ///   while no scheduler ran. `RunAll` fires each of them, oldest first.
    ///   `max_active_runs` is the most executions of the schedule that can
    ///   be active at one time. At the limit, the scheduler takes no fire
    ///   and leaves the schedule due.
    ///
    /// # Returns
    /// * `Result<UniversalUuid, WorkflowExecutionError>` - The ID of the created schedule or an error
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `Configuration` when the cron expression or the timezone is not valid.
    /// Returns `ExecutionFailed` when the database write of the schedule fails.
    pub async fn register_cron_workflow_with_options(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
        options: &crate::models::schedule::CronScheduleOptions,
    ) -> Result<UniversalUuid, WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled. Use enable_cron_scheduling(true) in config."
                    .to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());

        // Validate cron expression and timezone
        use crate::CronEvaluator;
        CronEvaluator::validate(cron_expression, timezone).map_err(|e| {
            WorkflowExecutionError::Configuration {
                message: format!("Invalid cron expression or timezone: {}", e),
            }
        })?;

        // Calculate initial next run time
        let evaluator = CronEvaluator::new(cron_expression, timezone).map_err(|e| {
            WorkflowExecutionError::Configuration {
                message: format!("Failed to create cron evaluator: {}", e),
            }
        })?;

        let now = chrono::Utc::now();
        let next_run =
            evaluator
                .next_execution(now)
                .map_err(|e| WorkflowExecutionError::Configuration {
                    message: format!("Failed to calculate next execution: {}", e),
                })?;

        // Create the schedule using unified NewSchedule
        use crate::database::universal_types::UniversalTimestamp;
        use crate::models::schedule::NewSchedule;

        let mut new_schedule =
            NewSchedule::cron(workflow_name, cron_expression, UniversalTimestamp(next_run));
        new_schedule.timezone = Some(timezone.to_string());

        // One schedule per workflow, expression and timezone
        // (CLOACINA-T-1042): a second registration of the same three gets
        // the schedule that exists, with its times, and updates what the
        // options declare.
        let schedule = dal
            .schedule()
            .upsert_cron_declared(new_schedule, options)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to create cron schedule: {}", e),
            })?;

        // Wake the timer-driven scheduler so the first fire is on time (CLOACINA-T-0743).
        self.cron_change.notify_one();

        Ok(schedule.id)
    }

    /// List all registered cron schedules
    ///
    /// # Arguments
    /// * `enabled_only` - If true, only return enabled schedules
    /// * `limit` - Maximum number of schedules to return
    /// * `offset` - Number of schedules to skip for pagination
    ///
    /// # Returns
    /// * `Result<Vec<Schedule>, WorkflowExecutionError>` - List of cron schedules
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `ExecutionFailed` when the database query fails.
    pub async fn list_cron_schedules(
        &self,
        enabled_only: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<crate::models::schedule::Schedule>, WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled.".to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());
        dal.schedule()
            .list(Some("cron"), enabled_only, limit, offset)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to list cron schedules: {}", e),
            })
    }

    /// Enable or disable a cron schedule
    ///
    /// # Arguments
    /// * `schedule_id` - UUID of the schedule to modify
    /// * `enabled` - Whether to enable (true) or disable (false) the schedule
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success or error
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `ExecutionFailed` when the database update fails.
    pub async fn set_cron_schedule_enabled(
        &self,
        schedule_id: UniversalUuid,
        enabled: bool,
    ) -> Result<(), WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled.".to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());

        let result = if enabled {
            dal.schedule().enable(schedule_id).await
        } else {
            dal.schedule().disable(schedule_id).await
        }
        .map_err(|e| WorkflowExecutionError::ExecutionFailed {
            message: format!("Failed to update cron schedule: {}", e),
        });
        // Enabling/disabling changes the due set — re-arm the scheduler (CLOACINA-T-0743).
        self.cron_change.notify_one();
        result
    }

    /// Delete a cron schedule
    ///
    /// # Arguments
    /// * `schedule_id` - UUID of the schedule to delete
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success or error
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `ExecutionFailed` when the database delete fails.
    pub async fn delete_cron_schedule(
        &self,
        schedule_id: UniversalUuid,
    ) -> Result<(), WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled.".to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());
        dal.schedule().delete(schedule_id).await.map_err(|e| {
            WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to delete cron schedule: {}", e),
            }
        })?;
        // Re-arm the scheduler's sleep against the remaining schedules (CLOACINA-T-0743).
        self.cron_change.notify_one();
        Ok(())
    }

    /// Get a specific cron schedule by ID
    ///
    /// # Arguments
    /// * `schedule_id` - UUID of the schedule to retrieve
    ///
    /// # Returns
    /// * `Result<Schedule, WorkflowExecutionError>` - The cron schedule or an error
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `ExecutionFailed` when the database read fails.
    pub async fn get_cron_schedule(
        &self,
        schedule_id: UniversalUuid,
    ) -> Result<crate::models::schedule::Schedule, WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled.".to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());
        dal.schedule().get_by_id(schedule_id).await.map_err(|e| {
            WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get cron schedule: {}", e),
            }
        })
    }

    /// Update a cron schedule's expression and/or timezone
    ///
    /// # Arguments
    /// * `schedule_id` - UUID of the schedule to update
    /// * `cron_expression` - New cron expression (optional)
    /// * `timezone` - New timezone (optional)
    ///
    /// # Returns
    /// * `Result<(), WorkflowExecutionError>` - Success or error
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `Configuration` when the new cron expression or timezone is not valid.
    /// Returns `ExecutionFailed` when the database read or update fails.
    pub async fn update_cron_schedule(
        &self,
        schedule_id: UniversalUuid,
        cron_expression: Option<&str>,
        timezone: Option<&str>,
    ) -> Result<(), WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled.".to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());

        // Get current schedule to fill in missing values
        let schedule = dal.schedule().get_by_id(schedule_id).await.map_err(|e| {
            WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get cron schedule: {}", e),
            }
        })?;

        let effective_expr = cron_expression
            .or(schedule.cron_expression.as_deref())
            .unwrap_or("* * * * *");
        let effective_tz = timezone.or(schedule.timezone.as_deref()).unwrap_or("UTC");

        // Validate inputs if provided
        if cron_expression.is_some() || timezone.is_some() {
            use crate::CronEvaluator;
            CronEvaluator::validate(effective_expr, effective_tz).map_err(|e| {
                WorkflowExecutionError::Configuration {
                    message: format!("Invalid cron expression or timezone: {}", e),
                }
            })?;
        }

        // Calculate new next run time
        use crate::CronEvaluator;
        let evaluator = CronEvaluator::new(effective_expr, effective_tz).map_err(|e| {
            WorkflowExecutionError::Configuration {
                message: format!("Failed to create cron evaluator: {}", e),
            }
        })?;

        let now = chrono::Utc::now();
        let next_run =
            evaluator
                .next_execution(now)
                .map_err(|e| WorkflowExecutionError::Configuration {
                    message: format!("Failed to calculate next execution: {}", e),
                })?;

        dal.schedule()
            .update_cron_expression_and_timezone(schedule_id, cron_expression, timezone, next_run)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to update cron schedule: {}", e),
            })?;

        // Wake the scheduler so the new next run is honoured at once
        // (CLOACINA-T-1479).
        self.cron_change.notify_one();
        Ok(())
    }

    /// Get execution history for a cron schedule
    ///
    /// # Arguments
    /// * `schedule_id` - UUID of the schedule
    /// * `limit` - Maximum number of executions to return
    /// * `offset` - Number of executions to skip for pagination
    ///
    /// # Returns
    /// * `Result<Vec<ScheduleExecution>, WorkflowExecutionError>` - List of schedule executions
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `ExecutionFailed` when the database query fails.
    pub async fn get_cron_execution_history(
        &self,
        schedule_id: UniversalUuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<crate::models::schedule::ScheduleExecution>, WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled.".to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());
        dal.schedule_execution()
            .list_by_schedule(schedule_id, limit, offset)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get cron execution history: {}", e),
            })
    }

    /// Get cron execution statistics
    ///
    /// # Arguments
    /// * `since` - Only include executions since this timestamp
    ///
    /// # Returns
    /// * `Result<CronExecutionStats, WorkflowExecutionError>` - Execution statistics
    ///
    /// # Errors
    /// Returns `Configuration` when cron scheduling is off.
    /// Returns `ExecutionFailed` when the database query fails.
    pub async fn get_cron_execution_stats(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::dal::ScheduleExecutionStats, WorkflowExecutionError> {
        if !self.config.enable_cron_scheduling() {
            return Err(WorkflowExecutionError::Configuration {
                message: "Cron scheduling not enabled.".to_string(),
            });
        }

        let dal = DAL::new(self.database.clone());
        dal.schedule_execution()
            .get_execution_stats(since)
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!("Failed to get cron execution stats: {}", e),
            })
    }

    /// Get access to the workflow registry (if it is on)
    ///
    /// # Returns
    /// * `Some(Arc<WorkflowRegistry>)` - If the registry is on and has started
    /// * `None` - If the registry is off or has not started yet
    pub async fn get_workflow_registry(&self) -> Option<Arc<dyn WorkflowRegistry>> {
        self.service_manager.read().await.workflow_registry.clone()
    }

    /// Checks if the configuration turns on the registry reconciler
    pub fn is_registry_reconciler_enabled(&self) -> bool {
        self.config.enable_registry_reconciler()
    }
}

/// Adapter that lets the registry reconciler register and unregister cron
/// workflow schedules. It holds no `DefaultRunner` reference, because the
/// runner OWNS the reconciler and the reference would form a cycle.
/// It holds a `Database` and copies the schedule-CRUD logic of the
/// `register_cron_workflow` / `delete_cron_schedule` methods of the runner.
/// `services.rs` constructs one only when the runner config turns on cron
/// scheduling. Without it, the reconciler has no registrar.
/// Cron triggers then warn loudly at load. [`DefaultRunner::cron_registrar`] also
/// constructs one, for a reconciler that the host makes itself.
pub(crate) struct DalCronRegistrar {
    database: crate::database::Database,
    /// Wakes the timer-driven cron scheduler after this registrar registers
    /// or removes a schedule. The schedule then fires on time, and the
    /// scheduler does not wait for the backstop (CLOACINA-T-0743). The
    /// `Scheduler` shares it through the `cron_change` Notify of the runner.
    cron_change: Arc<tokio::sync::Notify>,
}

/// The row id of a schedule id that the registrar gave out.
fn parse_schedule_id(schedule_id: &str) -> Result<UniversalUuid, String> {
    schedule_id
        .parse::<uuid::Uuid>()
        .map(UniversalUuid::from)
        .map_err(|e| format!("invalid schedule id '{}': {}", schedule_id, e))
}

impl DalCronRegistrar {
    pub(crate) fn new(
        database: crate::database::Database,
        cron_change: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            database,
            cron_change,
        }
    }
}

#[async_trait::async_trait]
impl crate::registry::reconciler::CronWorkflowRegistrar for DalCronRegistrar {
    async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
    ) -> Result<String, String> {
        self.register_cron_workflow_with_options(
            workflow_name,
            cron_expression,
            timezone,
            &crate::models::schedule::CronScheduleOptions::default(),
        )
        .await
    }

    async fn register_cron_workflow_with_options(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
        options: &crate::models::schedule::CronScheduleOptions,
    ) -> Result<String, String> {
        use crate::CronEvaluator;
        use crate::database::universal_types::UniversalTimestamp;
        use crate::models::schedule::NewSchedule;

        CronEvaluator::validate(cron_expression, timezone)
            .map_err(|e| format!("Invalid cron expression or timezone: {}", e))?;
        let evaluator = CronEvaluator::new(cron_expression, timezone)
            .map_err(|e| format!("Failed to create cron evaluator: {}", e))?;
        let now = chrono::Utc::now();
        let next_run = evaluator
            .next_execution(now)
            .map_err(|e| format!("Failed to calculate next execution: {}", e))?;

        let mut new_schedule =
            NewSchedule::cron(workflow_name, cron_expression, UniversalTimestamp(next_run));
        new_schedule.timezone = Some(timezone.to_string());

        let dal = DAL::new(self.database.clone());
        // Idempotent on (workflow_name, cron_expression, timezone): the
        // reconciler re-runs this on every package re-load, and a partially-
        // failed load is retried each tick — `create` accumulated a duplicate
        // schedule every time (CLOACINA-T-0669). Upsert collapses those to one.
        let schedule = dal
            .schedule()
            .upsert_cron_declared(new_schedule, options)
            .await
            .map_err(|e| format!("Failed to register cron schedule: {}", e))?;

        // Wake the scheduler so the new schedule's first fire is on time
        // (CLOACINA-T-0743), not delayed up to the backstop interval.
        self.cron_change.notify_one();

        Ok(schedule.id.to_string())
    }

    async fn name_cron_schedule(
        &self,
        schedule_id: &str,
        trigger_name: &str,
    ) -> Result<(), String> {
        let parsed = parse_schedule_id(schedule_id)?;
        let named = DAL::new(self.database.clone())
            .schedule()
            .name_cron_schedule(parsed, trigger_name)
            .await
            .map_err(|e| format!("Failed to name cron schedule: {}", e))?;
        if !named {
            return Err(format!(
                "another schedule has the trigger name '{}'",
                trigger_name
            ));
        }
        Ok(())
    }

    async fn unregister_cron_workflow(&self, schedule_id: &str) -> Result<(), String> {
        let parsed = parse_schedule_id(schedule_id)?;
        let dal = DAL::new(self.database.clone());
        dal.schedule()
            .delete(parsed)
            .await
            .map_err(|e| format!("Failed to delete cron schedule: {}", e))?;
        // Re-arm the scheduler's sleep against the remaining schedules.
        self.cron_change.notify_one();
        Ok(())
    }

    async fn unregister_replaced_schedule(
        &self,
        schedule_id: &str,
        package_name: &str,
        loaded: &[uuid::Uuid],
    ) -> Result<bool, String> {
        let deleted = DAL::new(self.database.clone())
            .schedule()
            .delete_of_package(
                parse_schedule_id(schedule_id)?,
                package_name,
                loaded.iter().copied().map(UniversalUuid::from).collect(),
            )
            .await
            .map_err(|e| format!("Failed to delete the schedule: {}", e))?;
        if deleted {
            self.cron_change.notify_one();
        }
        Ok(deleted)
    }

    async fn schedules_of_triggers(
        &self,
        trigger_names: &[String],
    ) -> Result<Vec<crate::registry::reconciler::TriggerSchedule>, String> {
        let schedules = DAL::new(self.database.clone())
            .schedule()
            .list(None, false, i64::MAX, 0)
            .await
            .map_err(|e| format!("Failed to list schedules: {}", e))?;
        // An instance of a workflow is of a person, not of a package.
        Ok(schedules
            .into_iter()
            .filter(|s| s.instance_name.is_none())
            .filter_map(|s| {
                let cron = s.cron_expression.is_some();
                let trigger_name = s.trigger_name.filter(|name| trigger_names.contains(name))?;
                Some(crate::registry::reconciler::TriggerSchedule {
                    id: s.id.to_string(),
                    trigger_name,
                    workflow_name: s.workflow_name,
                    cron,
                })
            })
            .collect())
    }

    async fn release_trigger_names(
        &self,
        replaced: &[String],
        trigger_names: &[String],
        cron: bool,
    ) -> Result<(), String> {
        let replaced = replaced
            .iter()
            .map(|id| parse_schedule_id(id))
            .collect::<Result<Vec<_>, _>>()?;
        DAL::new(self.database.clone())
            .schedule()
            .release_trigger_names(replaced, trigger_names.to_vec(), cron)
            .await
            .map_err(|e| format!("Failed to release the trigger names: {}", e))
    }

    async fn replace_cron_options(
        &self,
        schedule_id: &str,
        options: &crate::models::schedule::CronScheduleOptions,
    ) -> Result<(), String> {
        DAL::new(self.database.clone())
            .schedule()
            .replace_cron_options(parse_schedule_id(schedule_id)?, options)
            .await
            .map_err(|e| format!("Failed to write the options: {}", e))
    }

    async fn register_poll_trigger(
        &self,
        trigger_name: &str,
        workflow_name: &str,
        poll_interval_ms: i32,
        allow_concurrent: bool,
    ) -> Result<String, String> {
        use crate::database::universal_types::UniversalBool;
        use crate::models::schedule::NewSchedule;
        use std::time::Duration;

        let mut new_schedule = NewSchedule::trigger(
            trigger_name,
            workflow_name,
            Duration::from_millis(poll_interval_ms.max(0) as u64),
        );
        new_schedule.allow_concurrent = Some(UniversalBool::new(allow_concurrent));

        let dal = DAL::new(self.database.clone());
        // Upsert so re-loading a package (same trigger name) refreshes the
        // row instead of erroring on a duplicate.
        let schedule = dal
            .schedule()
            .upsert_trigger(new_schedule)
            .await
            .map_err(|e| format!("Failed to create poll-trigger schedule: {}", e))?;
        Ok(schedule.id.to_string())
    }
}
