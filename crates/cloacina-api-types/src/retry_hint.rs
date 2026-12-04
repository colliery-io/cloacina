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

//! The retry hint of a failed task (CLOACINA-T-1354).
//!
//! A task that fails can say how the engine retries it: not at all, or not
//! before a wait. The engine reads the hint with the task's retry policy:
//!
//! - [`RetryHint::Never`]: no retry, whatever the policy says.
//! - [`RetryHint::After`]: the policy decides whether to retry; a retry waits
//!   the longer of the policy delay and `secs`.
//!
//! No hint: the policy alone decides, as before.
//!
//! The same type crosses the provider contract (`TaskOutcome`) and the fleet
//! agent's report. In JSON it is `{"kind":"never"}` or
//! `{"kind":"after","secs":30}`.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How the engine retries a failed task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RetryHint {
    /// Do not retry.
    Never,
    /// A retry waits at least `secs` seconds.
    After {
        /// The least wait before the retry, in seconds.
        secs: u64,
    },
}

impl RetryHint {
    /// The delay of a retry: the longer of `policy_delay` and the wait of
    /// [`RetryHint::After`]. `policy_delay` for [`RetryHint::Never`].
    pub fn delay(self, policy_delay: Duration) -> Duration {
        match self {
            RetryHint::Never => policy_delay,
            RetryHint::After { secs } => policy_delay.max(Duration::from_secs(secs)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_json_names_the_kind() {
        assert_eq!(
            serde_json::to_string(&RetryHint::Never).unwrap(),
            r#"{"kind":"never"}"#
        );
        assert_eq!(
            serde_json::to_string(&RetryHint::After { secs: 30 }).unwrap(),
            r#"{"kind":"after","secs":30}"#
        );
        let back: RetryHint = serde_json::from_str(r#"{"kind":"after","secs":5}"#).unwrap();
        assert_eq!(back, RetryHint::After { secs: 5 });
    }

    #[test]
    fn the_delay_is_the_longer_wait() {
        let policy = Duration::from_secs(2);
        assert_eq!(
            RetryHint::After { secs: 30 }.delay(policy),
            Duration::from_secs(30)
        );
        assert_eq!(RetryHint::After { secs: 1 }.delay(policy), policy);
        assert_eq!(RetryHint::Never.delay(policy), policy);
    }
}
