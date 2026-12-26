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

//! # Trigger System
//!
//! This module starts workflows from events.
//! A trigger is a poll function that the user writes. It can fire a workflow
//! when a condition becomes true.
//!
//! ## Overview
//!
//! A trigger starts an execution from an event. The scheduler:
//! - polls the condition of the user at an interval that you configure
//! - fires the workflow, with an optional context, when the condition is true
//! - removes duplicate concurrent executions by the hash of their context
//!
//! ## Example
//!
//! ```rust,ignore
//! use cloacina::*;
//!
//! #[trigger(
//!     name = "file_watcher",
//!     poll_interval = "5s",
//!     allow_concurrent = false,
//! )]
//! async fn file_watcher() -> TriggerResult {
//!     if let Some(path) = check_for_new_file("/inbox/").await {
//!         let mut ctx = Context::new();
//!         ctx.insert("file_path", serde_json::json!(path))?;
//!         TriggerResult::Fire(Some(ctx))
//!     } else {
//!         TriggerResult::Skip
//!     }
//! }
//! ```

use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;

pub mod cursor;
pub mod dispatched;

pub use cursor::{CursorSave, TRIGGER_CURSOR_MAX_BYTES};
pub use dispatched::{
    DispatchedTrigger, PollDispatcher, PollDispatcherSlot, PollRequest, empty_poll_dispatcher_slot,
};

/// Errors that can occur during trigger operations.
#[derive(Debug, Error)]
pub enum TriggerError {
    /// An error during a poll of a trigger
    #[error("Trigger poll error: {message}")]
    PollError {
        /// The text of the error.
        message: String,
    },

    /// An error when the trigger makes the context of the workflow
    #[error("Context creation error: {0}")]
    ContextError(#[from] crate::error::ContextError),

    /// The registry does not have the trigger
    #[error("Trigger not found: {name}")]
    TriggerNotFound {
        /// The name of the trigger.
        name: String,
    },

    /// A database error during a trigger operation
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    /// A connection pool error
    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    /// The schedule of the workflow failed
    #[error("Failed to schedule workflow '{workflow}': {message}")]
    WorkflowSchedulingFailed {
        /// The name of the workflow.
        workflow: String,
        /// The text of the error.
        message: String,
    },

    /// The cursor a poll returned is larger than the limit (CLOACINA-T-1307).
    /// The poll fails: nothing fires and the old cursor stays.
    #[error("Trigger cursor is {size} bytes; the limit is {limit} bytes")]
    CursorTooLarge {
        /// The size of the cursor, in bytes.
        size: usize,
        /// The cursor limit, in bytes.
        limit: usize,
    },
}

impl From<deadpool::managed::PoolError<deadpool_diesel::Error>> for TriggerError {
    fn from(err: deadpool::managed::PoolError<deadpool_diesel::Error>) -> Self {
        TriggerError::ConnectionPool(err.to_string())
    }
}

impl From<cloacina_workflow::TriggerError> for TriggerError {
    fn from(err: cloacina_workflow::TriggerError) -> Self {
        match err {
            cloacina_workflow::TriggerError::PollError { message } => {
                TriggerError::PollError { message }
            }
            cloacina_workflow::TriggerError::ContextError(e) => TriggerError::PollError {
                message: format!("Context error: {}", e),
            },
        }
    }
}

// CLOACINA-T-0552 / COLLIERY-I-0101 follow-up: TriggerResult relocated to cloacina-workflow
// so the leaf-crate `Trigger` trait can use it directly. Re-exported here
// so existing engine paths (`cloacina::trigger::TriggerResult`) keep
// resolving.
pub use cloacina_workflow::TriggerResult;

/// Configuration for a trigger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerConfig {
    /// The unique name of this trigger
    pub name: String,

    /// The name of the workflow that the trigger fires
    pub workflow_name: String,

    /// How often to poll the trigger function
    pub poll_interval: Duration,

    /// Whether to allow concurrent executions with the same context
    pub allow_concurrent: bool,

    /// Whether this trigger is on
    pub enabled: bool,
}

impl TriggerConfig {
    /// Creates a new trigger configuration.
    pub fn new(name: &str, workflow_name: &str, poll_interval: Duration) -> Self {
        Self {
            name: name.to_string(),
            workflow_name: workflow_name.to_string(),
            poll_interval,
            allow_concurrent: false,
            enabled: true,
        }
    }

    /// Sets whether the trigger allows concurrent executions.
    pub fn with_allow_concurrent(mut self, allow: bool) -> Self {
        self.allow_concurrent = allow;
        self
    }

    /// Sets whether the trigger is on.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

// CLOACINA-T-0552 / COLLIERY-I-0101 follow-up: Trigger trait relocated to cloacina-workflow
// so packaged cdylibs can collect TriggerEntry inventory entries. Engine
// paths re-export.
pub use cloacina_workflow::Trigger;

/// The time limit of one poll of a trigger that a provider member runs, when
/// the trigger sets no `poll_timeout` (CLOACINA-T-1306).
pub const DEFAULT_MEMBER_POLL_TIMEOUT: Duration = Duration::from_secs(60);

/// The time limit of one poll of a packaged trigger that a provider member
/// runs (CLOACINA-T-1306). It is the `poll_timeout` of the trigger
/// (`"<n>ms"`, `"<n>s"`, `"<n>m"` or `"<n>h"`). When the trigger sets none, or
/// the value does not parse, it is [`DEFAULT_MEMBER_POLL_TIMEOUT`].
pub fn member_poll_timeout(trigger: &cloacina_workflow_plugin::TriggerPackageMetadata) -> Duration {
    trigger
        .poll_timeout
        .as_deref()
        .and_then(parse_duration)
        .filter(|d| !d.is_zero())
        .unwrap_or(DEFAULT_MEMBER_POLL_TIMEOUT)
}

/// `"<n>ms"`, `"<n>s"`, `"<n>m"` or `"<n>h"` as a [`Duration`].
fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let n = |v: &str| v.trim().parse::<u64>().ok();
    if let Some(v) = s.strip_suffix("ms") {
        n(v).map(Duration::from_millis)
    } else if let Some(v) = s.strip_suffix('s') {
        n(v).map(Duration::from_secs)
    } else if let Some(v) = s.strip_suffix('m') {
        n(v).map(|m| Duration::from_secs(m * 60))
    } else if let Some(v) = s.strip_suffix('h') {
        n(v).map(|h| Duration::from_secs(h * 3600))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Context;
    use async_trait::async_trait;

    #[derive(Debug)]
    struct TestTrigger {
        name: String,
        should_fire: bool,
    }

    #[async_trait]
    impl Trigger for TestTrigger {
        fn name(&self) -> &str {
            &self.name
        }

        fn poll_interval(&self) -> Duration {
            Duration::from_secs(1)
        }

        fn allow_concurrent(&self) -> bool {
            false
        }

        async fn poll(&self) -> Result<TriggerResult, cloacina_workflow::TriggerError> {
            if self.should_fire {
                Ok(TriggerResult::Fire(None))
            } else {
                Ok(TriggerResult::Skip)
            }
        }
    }

    /// CLOACINA-T-1306: a member trigger's poll limit is its `poll_timeout`,
    /// or 60 s.
    #[test]
    fn a_member_poll_limit_is_its_poll_timeout_or_60_seconds() {
        let meta = |poll_timeout: Option<&str>| cloacina_workflow_plugin::TriggerPackageMetadata {
            name: "t".into(),
            workflow_name: "wf".into(),
            package_name: "p".into(),
            poll_interval: "5s".into(),
            cron_expression: None,
            allow_concurrent: false,
            timezone: None,
            catchup_policy: None,
            max_active_runs: None,
            member: None,
            poll_timeout: poll_timeout.map(str::to_string),
        };
        assert_eq!(DEFAULT_MEMBER_POLL_TIMEOUT, Duration::from_secs(60));
        assert_eq!(member_poll_timeout(&meta(None)), Duration::from_secs(60));
        assert_eq!(
            member_poll_timeout(&meta(Some("90000ms"))),
            Duration::from_secs(90)
        );
        assert_eq!(
            member_poll_timeout(&meta(Some("2m"))),
            Duration::from_secs(120)
        );
        assert_eq!(
            member_poll_timeout(&meta(Some("0s"))),
            Duration::from_secs(60)
        );
        assert_eq!(
            member_poll_timeout(&meta(Some("soon"))),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn test_trigger_result_should_fire() {
        assert!(!TriggerResult::Skip.should_fire());
        assert!(TriggerResult::Fire(None).should_fire());
        assert!(TriggerResult::Fire(Some(Context::new())).should_fire());
    }

    #[test]
    fn test_trigger_result_into_context() {
        assert!(TriggerResult::Skip.into_context().is_none());
        assert!(TriggerResult::Fire(None).into_context().is_none());

        let ctx = Context::new();
        let result = TriggerResult::Fire(Some(ctx));
        assert!(result.into_context().is_some());
    }

    #[test]
    fn test_trigger_result_context_hash() {
        // Skip always returns same hash
        assert_eq!(TriggerResult::Skip.context_hash(), "skip");

        // Fire with no context returns same hash
        assert_eq!(TriggerResult::Fire(None).context_hash(), "fire_no_context");

        // Fire with context returns hash based on context data
        let mut ctx1 = Context::new();
        ctx1.insert("key", serde_json::json!("value1")).unwrap();
        let hash1 = TriggerResult::Fire(Some(ctx1)).context_hash();

        let mut ctx2 = Context::new();
        ctx2.insert("key", serde_json::json!("value2")).unwrap();
        let hash2 = TriggerResult::Fire(Some(ctx2)).context_hash();

        // Different contexts should have different hashes
        assert_ne!(hash1, hash2);

        // Same context data should have same hash
        let mut ctx3 = Context::new();
        ctx3.insert("key", serde_json::json!("value1")).unwrap();
        let hash3 = TriggerResult::Fire(Some(ctx3)).context_hash();
        assert_eq!(hash1, hash3);
    }

    #[test]
    fn test_trigger_config() {
        let config = TriggerConfig::new("test", "my_workflow", Duration::from_secs(5));
        assert_eq!(config.name, "test");
        assert_eq!(config.workflow_name, "my_workflow");
        assert_eq!(config.poll_interval, Duration::from_secs(5));
        assert!(!config.allow_concurrent);
        assert!(config.enabled);

        let config = config.with_allow_concurrent(true).with_enabled(false);
        assert!(config.allow_concurrent);
        assert!(!config.enabled);
    }

    #[tokio::test]
    async fn test_trigger_trait() {
        let trigger = TestTrigger {
            name: "test_trigger".to_string(),
            should_fire: false,
        };

        assert_eq!(trigger.name(), "test_trigger");
        assert_eq!(trigger.poll_interval(), Duration::from_secs(1));
        assert!(!trigger.allow_concurrent());

        let result = trigger.poll().await.unwrap();
        assert!(!result.should_fire());
    }

    #[tokio::test]
    async fn test_trigger_fires() {
        let trigger = TestTrigger {
            name: "firing_trigger".to_string(),
            should_fire: true,
        };

        let result = trigger.poll().await.unwrap();
        assert!(result.should_fire());
    }
}
