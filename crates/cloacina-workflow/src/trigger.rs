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

//! Trigger types for workflow authoring.
//!
//! CLOACINA-T-0552 (COLLIERY-I-0101 follow-up) moved the `Trigger` trait from `cloacina`
//! (engine only) into this leaf crate. Thus packaged cdylibs can collect
//! `TriggerEntry` inventory entries at link time. These entries hold
//! `Arc<dyn Trigger>`. The unified `cloacina_workflow_plugin::package!()` shell
//! macro walks them at FFI call time. Engine paths re-export
//! `cloacina_workflow::Trigger`.

use crate::Context;
use async_trait::async_trait;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::time::Duration;

/// Result of a trigger poll operation.
#[derive(Debug)]
pub enum TriggerResult {
    /// Do not fire the workflow, continue polling on the next interval.
    Skip,
    /// Fire the workflow with an optional context.
    Fire(Option<Context<serde_json::Value>>),
}

impl TriggerResult {
    /// Returns true if this result indicates the workflow should fire.
    pub fn should_fire(&self) -> bool {
        matches!(self, TriggerResult::Fire(_))
    }

    /// Extracts the context if this is a Fire result.
    pub fn into_context(self) -> Option<Context<serde_json::Value>> {
        match self {
            TriggerResult::Fire(ctx) => ctx,
            TriggerResult::Skip => None,
        }
    }

    /// Computes a hash of the context for deduplication purposes.
    ///
    /// If the result has no context, returns a constant hash. Thus deduplication
    /// uses the specific trigger conditions.
    pub fn context_hash(&self) -> String {
        match self {
            TriggerResult::Skip => "skip".to_string(),
            TriggerResult::Fire(None) => "fire_no_context".to_string(),
            TriggerResult::Fire(Some(ctx)) => {
                let mut hasher = DefaultHasher::new();
                if let Ok(serialized) = serde_json::to_string(ctx.data()) {
                    serialized.hash(&mut hasher);
                }
                format!("{:016x}", hasher.finish())
            }
        }
    }
}

/// Errors that can occur during trigger polling.
///
/// A `#[trigger]` function and [`Trigger::poll`] return this type. The crate
/// `cloacina` has a second type with the same name, `cloacina::TriggerError`,
/// for the errors of the scheduler. It converts to this one with `?`. Import
/// `TriggerError` from `cloacina_workflow` for a `#[trigger]` function.
#[derive(Debug, thiserror::Error)]
pub enum TriggerError {
    /// Error during trigger polling
    #[error("Trigger poll error: {message}")]
    PollError {
        /// What went wrong in the poll.
        message: String,
    },
    /// Context creation error
    #[error("Context error: {0}")]
    ContextError(#[from] crate::error::ContextError),
}

/// Core trait for user-defined triggers.
///
/// A trigger is a polling function that decides when a workflow starts an
/// execution. Each trigger has a name, a poll interval, and a `poll()` method.
/// The method tells whether the trigger fires the workflow.
#[async_trait]
pub trait Trigger: Send + Sync + fmt::Debug {
    /// Returns the unique name of this trigger.
    fn name(&self) -> &str;

    /// Returns how often the scheduler polls this trigger.
    fn poll_interval(&self) -> Duration;

    /// Returns whether this trigger allows concurrent executions with the same
    /// context. When `false`, and an execution with the same context hash
    /// runs, the trigger does not fire again until that execution completes.
    fn allow_concurrent(&self) -> bool;

    /// Polls the trigger condition and returns whether to fire the workflow.
    ///
    /// The scheduler calls it at the configured `poll_interval`. Return
    /// `TriggerResult::Skip` to continue polling, or `TriggerResult::Fire(ctx)` to
    /// fire the workflow. The scheduler logs an error and polls again on the
    /// next interval.
    async fn poll(&self) -> Result<TriggerResult, TriggerError>;

    /// Polls the trigger with its cursor (COLLIERY-I-0700 D2, CLOACINA-T-1308).
    ///
    /// `cursor` is the cursor this trigger returned from its last poll, or
    /// `None` when it has none. The answer gives the cursor for the next poll;
    /// `None` means no cursor. The scheduler saves the cursor with a fire or a
    /// skip, and keeps the old one when the poll fails.
    ///
    /// The default calls [`Trigger::poll`] and gives back the cursor it got,
    /// so a trigger that does not use a cursor keeps the stored one.
    async fn poll_with_cursor(
        &self,
        cursor: Option<serde_json::Value>,
    ) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
        Ok((self.poll().await?, cursor))
    }

    /// Returns the cron expression of this trigger, if it has one. A cron trigger
    /// overrides this to return `Some(expr)`. Cloacina ignores its `poll_interval`.
    /// The reconciler sends it to the cron scheduler, not to the runtime trigger
    /// registry. The default `None` covers all triggers with a custom poll.
    fn cron_expression(&self) -> Option<String> {
        None
    }

    /// Returns the IANA timezone of the cron expression of this trigger, if it
    /// has one (`#[trigger(cron = "...", timezone = "...")]`). The
    /// reconciler registers the packaged cron schedule with it. Default `None`
    /// means UTC (CLOACINA-T-1019).
    fn cron_timezone(&self) -> Option<String> {
        None
    }

    /// Returns the catch-up policy of this trigger's cron schedule, if it
    /// declares one (`#[trigger(cron = "...", catchup = "run_all")]`): `"skip"`
    /// or `"run_all"`. The reconciler registers the packaged cron schedule
    /// with it. Default `None` means the schedule keeps the policy it has
    /// (`skip` for a new schedule). (CLOACINA-T-1020)
    fn cron_catchup_policy(&self) -> Option<String> {
        None
    }

    /// Returns the limit on active executions of the cron schedule of this
    /// trigger, if it declares one (`#[trigger(cron = "...", max_active_runs = 4)]`).
    /// The limit is the maximum number of executions of the schedule that can be
    /// active at one time. At the limit, the scheduler takes no fire and leaves the
    /// schedule due. The default `None` means the schedule keeps the limit it has.
    /// Then a new `run_all` schedule runs one fire at a time, and a new `skip`
    /// schedule has no limit. (CLOACINA-T-1020)
    fn cron_max_active_runs(&self) -> Option<u32> {
        None
    }

    /// The target workflow this trigger fires — the `#[trigger(on = "...")]`
    /// binding. For cron triggers the reconciler registers the schedule against
    /// this workflow (not the trigger's own `name`). Default empty for manual
    /// impls that do not bind a workflow. Triggers that the macro generates always
    /// override it (CLOACINA-T-0669).
    fn workflow_name(&self) -> &str {
        ""
    }

    /// How long the scheduler waits for one `poll()` of this trigger. Default
    /// `None`: the scheduler's own poll time limit. `poll_timeout` of a
    /// `#[trigger]` sets it (CLOACINA-T-1495). A trigger whose poll runs
    /// on an agent of the fleet sets the time the server waits for the
    /// agent's answer (CLOACINA-T-1077).
    fn poll_wait(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A trigger in the form from before the cursor: it implements `poll`
    /// only (CLOACINA-T-1308).
    #[derive(Debug)]
    struct OldForm;

    #[async_trait]
    impl Trigger for OldForm {
        fn name(&self) -> &str {
            "old_form"
        }
        fn poll_interval(&self) -> Duration {
            Duration::from_secs(1)
        }
        fn allow_concurrent(&self) -> bool {
            false
        }
        async fn poll(&self) -> Result<TriggerResult, TriggerError> {
            Ok(TriggerResult::Fire(None))
        }
    }

    /// A trigger that counts its polls in the cursor.
    #[derive(Debug)]
    struct Counter;

    #[async_trait]
    impl Trigger for Counter {
        fn name(&self) -> &str {
            "counter"
        }
        fn poll_interval(&self) -> Duration {
            Duration::from_secs(1)
        }
        fn allow_concurrent(&self) -> bool {
            false
        }
        async fn poll(&self) -> Result<TriggerResult, TriggerError> {
            Ok(self.poll_with_cursor(None).await?.0)
        }
        async fn poll_with_cursor(
            &self,
            cursor: Option<serde_json::Value>,
        ) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
            let n = cursor.and_then(|c| c["polls"].as_u64()).unwrap_or(0) + 1;
            Ok((TriggerResult::Skip, Some(json!({ "polls": n }))))
        }
    }

    #[tokio::test]
    async fn an_old_form_trigger_polls_and_keeps_the_cursor_it_got() {
        let t = OldForm;
        assert!(t.poll().await.unwrap().should_fire());
        let (result, cursor) = t.poll_with_cursor(Some(json!({"a": 1}))).await.unwrap();
        assert!(result.should_fire());
        assert_eq!(cursor, Some(json!({"a": 1})));
        let (_, cursor) = t.poll_with_cursor(None).await.unwrap();
        assert_eq!(cursor, None);
    }

    #[tokio::test]
    async fn a_trigger_gets_its_last_cursor_and_returns_a_new_one() {
        let t = Counter;
        let mut cursor = None;
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (_, next) = t.poll_with_cursor(cursor).await.unwrap();
            seen.push(next.as_ref().unwrap()["polls"].as_u64().unwrap());
            cursor = next;
        }
        assert_eq!(seen, vec![1, 2, 3]);
    }
}
