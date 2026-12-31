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

//! The runs of the other workflows of a trigger that fired
//! (CLOACINA-T-0778).
//!
//! A workflow subscribes to a trigger with `#[workflow(triggers = [...])]`. It
//! can be in another package than the trigger. A new version of its package
//! unloads it for a time, and a pause stops its runs. A fire that comes then
//! waits here, in memory, and starts its run after the load or the resume
//! (CLOACINA-T-1729). The trigger does not wait: its polls go on, and its own
//! workflow and the other subscribers have their runs already.
//!
//! A fire waits here too when the database refuses the read of the
//! subscribers or the start of a run (CLOACINA-T-1747). Each fire has the id
//! of its run from the start, so a second try starts no second run.

use super::Scheduler;
use super::triggers::KEPT_FIRE_CHECK_INTERVAL;
use crate::context::Context;
use crate::dal::UnifiedRegistryStorage;
use crate::database::universal_types::UniversalUuid;
use crate::error::{ContextError, ValidationError};
use crate::execution_planner::{RunPriority, is_held_by_pause};
use crate::executor::WorkflowExecutionError;
use crate::models::schedule::Schedule;
use crate::registry::error::RegistryError;
use crate::registry::workflow_registry::WorkflowRegistryImpl;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// The most fires that wait for one subscriber of one trigger, or for the read
/// of the subscribers of one trigger. A subscriber that never loads must not
/// fill the memory.
const MAX_KEPT_FIRES: usize = 1000;

/// How often a wait reads the database while the subscriber stays loaded, or
/// stays unloaded. A change of that reads it at once.
pub(super) const KEPT_FIRE_READ_INTERVAL: Duration = Duration::from_secs(5);

/// How long the database can refuse the start of a kept fire. A fire that it
/// still refuses then ends, so it does not hold the later fires.
pub(super) const FAILED_START_LIMIT: Duration = Duration::from_secs(600);

/// A subscriber that fires wait for: the schedule of the trigger, and the name
/// of the workflow.
type Subscriber = (UniversalUuid, String);

/// A fire that waits: the context as JSON, and the id of its run.
#[derive(Clone)]
struct SubscriberFire {
    context: String,
    run_id: Uuid,
}

/// The fires that wait for one subscriber, oldest first.
#[derive(Default)]
struct SubscriberQueue {
    fires: VecDeque<SubscriberFire>,
    /// Since when the database refuses the start of each fire.
    failed_since: Option<Instant>,
}

/// A fire whose subscribers the database did not give: the context as JSON,
/// and the workflow of the trigger, which has its run.
struct UnreadFire {
    context: String,
    own_workflow: String,
}

/// The fires that wait, in memory.
#[derive(Default)]
pub(super) struct Kept {
    /// A subscriber is in the map while a task waits for it.
    subscribers: HashMap<Subscriber, SubscriberQueue>,
    /// By the schedule of the trigger. A schedule is in the map while a task
    /// tries the read again.
    unread: HashMap<UniversalUuid, VecDeque<UnreadFire>>,
}

#[cfg(test)]
impl Kept {
    /// How many subscribers and triggers have a fire that waits.
    pub(super) fn len(&self) -> usize {
        self.subscribers.len() + self.unread.len()
    }
}

/// The scheduler and its clones share the fires that wait.
pub(super) type KeptFires = Arc<parking_lot::Mutex<Kept>>;

/// Why a fire did not start its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartFailure {
    /// The runtime does not have the workflow, or a pause holds the run
    /// (CLOACINA-T-1772). The fire waits for the load or the resume.
    Held,
    /// A database error. A new try can work.
    Database,
    /// A new try gives the same error.
    Final,
}

impl StartFailure {
    pub(crate) fn of(error: &WorkflowExecutionError) -> Self {
        match error {
            WorkflowExecutionError::WorkflowNotFound { .. } => Self::Held,
            WorkflowExecutionError::Validation(e) if is_held_by_pause(e) => Self::Held,
            WorkflowExecutionError::Validation(
                ValidationError::Database(_)
                | ValidationError::DatabaseQuery { .. }
                | ValidationError::ConnectionPool(_)
                | ValidationError::Context(
                    ContextError::Database(_) | ContextError::ConnectionPool(_),
                ),
            ) => Self::Database,
            _ => Self::Final,
        }
    }
}

/// What the database says about the fires that wait for a subscriber.
#[derive(Debug, PartialEq, Eq)]
enum SubscriberState {
    /// No pause: a run can start when the runtime has the workflow.
    Start,
    /// A pause holds the trigger or the workflow.
    Paused,
    /// The trigger does not exist any more, or the workflow does not subscribe
    /// to it.
    Gone,
}

impl Scheduler {
    /// Starts a run of each workflow that subscribes to the trigger, but not
    /// of its own workflow, which has its run. `context` is the context of the
    /// fire, as JSON. It logs a failure and returns no error.
    pub(super) async fn fan_out(&self, schedule: &Schedule, trigger_name: &str, context: &str) {
        let unread = UnreadFire {
            context: context.to_string(),
            own_workflow: schedule.workflow_name.clone(),
        };
        // Behind the fires that wait already, so the order stays.
        if self.kept_fires.lock().unread.contains_key(&schedule.id) {
            self.keep_unread_fire(schedule.id, trigger_name, unread);
            return;
        }
        let subscribers = match self.trigger_subscribers(trigger_name).await {
            Ok(subscribers) => subscribers,
            Err(e) => {
                warn!(
                    "Trigger '{}' fired, but the read of its subscribers failed; the fire waits: {}",
                    trigger_name, e
                );
                self.keep_unread_fire(schedule.id, trigger_name, unread);
                return;
            }
        };
        if subscribers.iter().all(|wf| *wf == schedule.workflow_name) {
            return;
        }
        // With no answer, each fire waits: the wait reads the pauses again.
        let paused = match self.dal.workflow_packages().paused_workflow_names().await {
            Ok(names) => Some(names),
            Err(e) => {
                warn!("Failed to read the paused workflows: {}", e);
                None
            }
        };
        for workflow in subscribers {
            if workflow == schedule.workflow_name {
                continue;
            }
            let subscriber = (schedule.id, workflow);
            let workflow = &subscriber.1;
            let fire = SubscriberFire {
                context: context.to_string(),
                run_id: Uuid::new_v4(),
            };
            // Behind the fires that wait already, so the order stays.
            let waits = paused.as_ref().is_none_or(|names| names.contains(workflow))
                || self.kept_fires.lock().subscribers.contains_key(&subscriber);
            if waits
                || self
                    .start_subscriber(trigger_name, workflow, &fire)
                    .await
                    .is_err()
            {
                self.keep_fire(&mut self.kept_fires.lock(), subscriber, trigger_name, fire);
            }
        }
    }

    /// Keeps a fire whose subscribers the database did not give. The first one
    /// starts the task that reads them again.
    fn keep_unread_fire(&self, schedule: UniversalUuid, trigger_name: &str, fire: UnreadFire) {
        let mut kept = self.kept_fires.lock();
        let first = !kept.unread.contains_key(&schedule);
        let fires = kept.unread.entry(schedule).or_default();
        if fires.len() >= MAX_KEPT_FIRES {
            error!(
                "Trigger '{}' fired, but {} fires wait for the read of its subscribers already; \
                 this fire is lost for them",
                trigger_name, MAX_KEPT_FIRES
            );
            return;
        }
        fires.push_back(fire);
        drop(kept);
        if first {
            let this = self.clone();
            let trigger_name = trigger_name.to_string();
            tokio::spawn(async move {
                this.wait_for_subscriber_read(schedule, &trigger_name).await;
            });
        }
    }

    /// Reads the subscribers of the trigger again until the database gives
    /// them. Then each fire that waits for the read waits for each subscriber,
    /// oldest first. It ends after the last fire, or when the scheduler stops.
    async fn wait_for_subscriber_read(&self, schedule: UniversalUuid, trigger_name: &str) {
        let mut shutdown = self.shutdown.clone();
        let mut pause = KEPT_FIRE_CHECK_INTERVAL;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                _ = shutdown.wait_for(|stop| *stop) => return,
            }
            pause = KEPT_FIRE_READ_INTERVAL;
            let subscribers = match self.trigger_subscribers(trigger_name).await {
                Ok(subscribers) => subscribers,
                Err(e) => {
                    warn!(
                        "Trigger '{}': the read of its subscribers failed again: {}",
                        trigger_name, e
                    );
                    continue;
                }
            };
            // One lock for all: a fire that comes now goes behind these.
            let mut kept = self.kept_fires.lock();
            for unread in kept.unread.remove(&schedule).unwrap_or_default() {
                for workflow in &subscribers {
                    if *workflow != unread.own_workflow {
                        let fire = SubscriberFire {
                            context: unread.context.clone(),
                            run_id: Uuid::new_v4(),
                        };
                        let subscriber = (schedule, workflow.clone());
                        self.keep_fire(&mut kept, subscriber, trigger_name, fire);
                    }
                }
            }
            return;
        }
    }

    /// The workflows that subscribe to the trigger, in each package in service.
    async fn trigger_subscribers(&self, trigger_name: &str) -> Result<Vec<String>, RegistryError> {
        let database = self.dal.database();
        let storage = UnifiedRegistryStorage::new(database.clone());
        WorkflowRegistryImpl::new(storage, database.clone())?
            .find_trigger_subscribers(trigger_name)
            .await
    }

    /// Starts the run of a fire for a subscriber. An error says why the fire
    /// must wait: the runtime does not have the workflow, a pause holds the run,
    /// or the database gave an error. A failure that a new try can not change ends the fire with an
    /// error in the log.
    async fn start_subscriber(
        &self,
        trigger_name: &str,
        workflow: &str,
        fire: &SubscriberFire,
    ) -> Result<(), StartFailure> {
        let started = match Context::from_json(fire.context.clone()) {
            // The default priority starts the same run as `execute_async`.
            Ok(context) => {
                self.executor
                    .execute_async_as(fire.run_id, workflow, context, RunPriority::default(), None)
                    .await
            }
            Err(e) => Err(WorkflowExecutionError::ExecutionFailed {
                message: format!("context rebuild failed: {e}"),
            }),
        };
        let error = match started {
            Ok(run) => {
                debug!(
                    "trigger '{}' fan-out: fired '{}' (execution_id: {})",
                    trigger_name, workflow, run.execution_id
                );
                return Ok(());
            }
            Err(e) => e,
        };
        match StartFailure::of(&error) {
            StartFailure::Final => {
                error!(
                    "Trigger '{}' fired, but a run of its workflow '{}' can not start; \
                     the fire ends: {}",
                    trigger_name, workflow, error
                );
                Ok(())
            }
            failure => {
                warn!(
                    "Trigger '{}' fired, but the run of its workflow '{}' did not start; \
                     the fire waits: {}",
                    trigger_name, workflow, error
                );
                Err(failure)
            }
        }
    }

    /// Keeps a fire for a subscriber. The first one starts the task that waits.
    fn keep_fire(
        &self,
        kept: &mut Kept,
        subscriber: Subscriber,
        trigger_name: &str,
        fire: SubscriberFire,
    ) {
        let first = !kept.subscribers.contains_key(&subscriber);
        let queue = kept.subscribers.entry(subscriber.clone()).or_default();
        if queue.fires.len() >= MAX_KEPT_FIRES {
            error!(
                "Trigger '{}' fired, but {} fires wait for its workflow '{}' already; \
                 this fire is lost",
                trigger_name, MAX_KEPT_FIRES, subscriber.1
            );
            return;
        }
        queue.fires.push_back(fire);
        if first {
            info!(
                "Trigger '{}': its fires for the workflow '{}' wait until a run can start",
                trigger_name, subscriber.1
            );
            let this = self.clone();
            let trigger_name = trigger_name.to_string();
            tokio::spawn(async move {
                this.wait_for_subscriber(&subscriber, &trigger_name).await;
            });
        }
    }

    /// Waits for a subscriber, and starts one run for each of its kept fires,
    /// oldest first. It ends after the last fire, after the end of the
    /// subscription, or when the scheduler stops.
    async fn wait_for_subscriber(&self, subscriber: &Subscriber, trigger_name: &str) {
        let workflow = &subscriber.1;
        let mut shutdown = self.shutdown.clone();
        let mut was_loaded = false;
        let mut last_read = Instant::now();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(KEPT_FIRE_CHECK_INTERVAL) => {}
                _ = shutdown.wait_for(|stop| *stop) => return,
            }
            let loaded = self.runtime.get_workflow(workflow).is_some();
            if loaded == was_loaded && last_read.elapsed() < KEPT_FIRE_READ_INTERVAL {
                continue;
            }
            was_loaded = loaded;
            last_read = Instant::now();
            match self.subscriber_state(subscriber, trigger_name).await {
                Ok(SubscriberState::Start) if loaded => {
                    if self.start_kept_fires(subscriber, trigger_name).await {
                        return;
                    }
                }
                Ok(SubscriberState::Start | SubscriberState::Paused) => {}
                Ok(SubscriberState::Gone) => {
                    let queue = self.kept_fires.lock().subscribers.remove(subscriber);
                    warn!(
                        "Trigger '{}' does not start '{}' any more; {} fire(s) end with no run",
                        trigger_name,
                        workflow,
                        queue.map_or(0, |queue| queue.fires.len())
                    );
                    return;
                }
                Err(e) => warn!(
                    "Trigger '{}': the read for the fires that wait for '{}' failed: {}",
                    trigger_name, workflow, e
                ),
            }
        }
    }

    /// Starts the runs of the kept fires of a subscriber. Returns `false` when
    /// a fire must wait on. When the database refuses the starts for longer
    /// than the limit, each fire gets one more try and then ends.
    async fn start_kept_fires(&self, subscriber: &Subscriber, trigger_name: &str) -> bool {
        loop {
            let next = {
                let mut kept = self.kept_fires.lock();
                let next = kept
                    .subscribers
                    .get(subscriber)
                    .and_then(|queue| queue.fires.front().cloned());
                if next.is_none() {
                    // In the same lock: a fire that comes now starts a new wait.
                    kept.subscribers.remove(subscriber);
                }
                next
            };
            let Some(fire) = next else {
                return true;
            };
            let started = self
                .start_subscriber(trigger_name, &subscriber.1, &fire)
                .await;
            let mut kept = self.kept_fires.lock();
            let Some(queue) = kept.subscribers.get_mut(subscriber) else {
                return true;
            };
            match started {
                Ok(()) => queue.failed_since = None,
                Err(StartFailure::Database) => {
                    let since = *queue.failed_since.get_or_insert_with(Instant::now);
                    if since.elapsed() < self.failed_start_limit {
                        return false;
                    }
                    error!(
                        "The database refused a run of the workflow '{}' for the trigger '{}' \
                         for {:?}; the fire ends with no run",
                        subscriber.1, trigger_name, self.failed_start_limit
                    );
                }
                Err(_) => return false,
            }
            queue.fires.pop_front();
        }
    }

    /// Reads whether the fires that wait for a subscriber can start their runs.
    async fn subscriber_state(
        &self,
        (schedule_id, workflow): &Subscriber,
        trigger_name: &str,
    ) -> Result<SubscriberState, String> {
        let row = self
            .dal
            .schedule()
            .get_by_trigger_name(trigger_name)
            .await
            .map_err(|e| e.to_string())?;
        let Some(row) = row.filter(|row| row.id == *schedule_id) else {
            return Ok(SubscriberState::Gone);
        };
        let subscribers = self
            .trigger_subscribers(trigger_name)
            .await
            .map_err(|e| e.to_string())?;
        if !subscribers.contains(workflow) {
            return Ok(SubscriberState::Gone);
        }
        let paused = self
            .dal
            .workflow_packages()
            .paused_workflow_names()
            .await
            .map_err(|e| e.to_string())?;
        if !row.enabled.is_true() || row.paused.is_true() || paused.contains(workflow) {
            return Ok(SubscriberState::Paused);
        }
        Ok(SubscriberState::Start)
    }
}
