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
//! (CLOACINA-T-1729). The trigger does not wait: it is polled again, and its
//! own workflow and the other subscribers have their runs already.

use super::Scheduler;
use super::triggers::KEPT_FIRE_CHECK_INTERVAL;
use crate::context::Context;
use crate::dal::UnifiedRegistryStorage;
use crate::database::universal_types::UniversalUuid;
use crate::execution_planner::RunPriority;
use crate::executor::WorkflowExecutionError;
use crate::models::schedule::Schedule;
use crate::registry::error::RegistryError;
use crate::registry::workflow_registry::WorkflowRegistryImpl;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, error, warn};

/// The most fires that wait for one subscriber of one trigger. A subscriber
/// that never loads must not fill the memory.
const MAX_KEPT_FIRES: usize = 1000;

/// How often a wait reads the database while the subscriber stays loaded, or
/// stays unloaded. A change of that reads it at once.
const KEPT_FIRE_READ_INTERVAL: Duration = Duration::from_secs(5);

/// A subscriber that fires wait for: the schedule of the trigger, and the name
/// of the workflow.
type Subscriber = (UniversalUuid, String);

/// The contexts of the fires that wait, as JSON, oldest first. A subscriber is
/// in the map while a task waits for it.
pub(super) type KeptFires = Arc<parking_lot::Mutex<HashMap<Subscriber, VecDeque<String>>>>;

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
    /// fire, as JSON. A failure is only logged.
    pub(super) async fn fan_out(&self, schedule: &Schedule, trigger_name: &str, context: &str) {
        let subscribers = match self.trigger_subscribers(trigger_name).await {
            Ok(subscribers) => subscribers,
            Err(e) => {
                warn!(
                    "trigger '{}' fan-out: subscriber lookup failed: {}",
                    trigger_name, e
                );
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
            // Behind the fires that wait already, so the order stays.
            let waits = paused.as_ref().is_none_or(|names| names.contains(workflow))
                || self.kept_fires.lock().contains_key(&subscriber);
            if waits || !self.start_subscriber(trigger_name, workflow, context).await {
                self.keep_fire(subscriber, trigger_name, context);
            }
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

    /// Starts one run of a subscriber. Returns `false` when the runtime does
    /// not have the workflow. Each other failure is logged and ends the fire.
    async fn start_subscriber(&self, trigger_name: &str, workflow: &str, context: &str) -> bool {
        let context = match Context::from_json(context.to_string()) {
            Ok(context) => context,
            Err(e) => {
                warn!(
                    "trigger '{}' fan-out: context rebuild failed for '{}': {}",
                    trigger_name, workflow, e
                );
                return true;
            }
        };
        // `execute_async` gives no `WorkflowNotFound`. The default priority
        // starts the same run.
        let started = self
            .executor
            .execute_async_with_priority(workflow, context, RunPriority::default())
            .await;
        match started {
            Ok((run, _)) => debug!(
                "trigger '{}' fan-out: fired '{}' (execution_id: {})",
                trigger_name, workflow, run.execution_id
            ),
            Err(WorkflowExecutionError::WorkflowNotFound { .. }) => return false,
            Err(e) => warn!(
                "trigger '{}' fan-out: failed to fire '{}': {}",
                trigger_name, workflow, e
            ),
        }
        true
    }

    /// Keeps a fire for a subscriber. The first one starts the task that waits.
    fn keep_fire(&self, subscriber: Subscriber, trigger_name: &str, context: &str) {
        let workflow = subscriber.1.clone();
        let mut kept = self.kept_fires.lock();
        let first = !kept.contains_key(&subscriber);
        let fires = kept.entry(subscriber.clone()).or_default();
        if fires.len() >= MAX_KEPT_FIRES {
            error!(
                "Trigger '{}' fired, but {} fires wait for its workflow '{}' already; \
                 this fire is lost",
                trigger_name, MAX_KEPT_FIRES, workflow
            );
            return;
        }
        fires.push_back(context.to_string());
        drop(kept);
        if first {
            warn!(
                "Trigger '{}' fired, but its workflow '{}' is unloaded or paused; the fire waits",
                trigger_name, workflow
            );
            let this = self.clone();
            let trigger_name = trigger_name.to_string();
            tokio::spawn(async move {
                this.wait_for_subscriber(&subscriber, &trigger_name).await;
            });
        }
    }

    /// Waits for a subscriber, and starts one run for each fire that is kept
    /// for it, oldest first. It ends when no fire is left, when the
    /// subscription is gone, or when the scheduler stops.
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
                    let fires = self.kept_fires.lock().remove(subscriber);
                    warn!(
                        "Trigger '{}' does not start '{}' any more; {} fire(s) end with no run",
                        trigger_name,
                        workflow,
                        fires.map_or(0, |fires| fires.len())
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

    /// Starts the runs of the fires that are kept for a subscriber. Returns
    /// `false` when the workflow left the runtime before the last one.
    async fn start_kept_fires(&self, subscriber: &Subscriber, trigger_name: &str) -> bool {
        loop {
            let next = {
                let mut kept = self.kept_fires.lock();
                let next = kept
                    .get(subscriber)
                    .and_then(|fires| fires.front().cloned());
                if next.is_none() {
                    // In the same lock: a fire that comes now starts a new wait.
                    kept.remove(subscriber);
                }
                next
            };
            let Some(context) = next else {
                return true;
            };
            if !self
                .start_subscriber(trigger_name, &subscriber.1, &context)
                .await
            {
                return false;
            }
            if let Some(fires) = self.kept_fires.lock().get_mut(subscriber) {
                fires.pop_front();
            }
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
