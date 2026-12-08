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

//! # Retry Policy System
//!
//! This module gives the retry policies for Cloacina tasks:
//! backoff strategies, jitter and retry conditions.
//!
//! ## Overview
//!
//! With the retry system, a task can set its retry behavior:
//! - **Retry limits**: each task can have its own policy.
//! - **Backoff strategies**: fixed, linear, exponential and custom.
//! - **Jitter**: random delay, so that many retries do not start at the same time.
//! - **Retry conditions**: from the error type or the error message.
//!
//! ## Usage
//!
//! ```rust
//! use cloacina::retry::{RetryPolicy, BackoffStrategy, RetryCondition};
//! use std::time::Duration;
//!
//! let policy = RetryPolicy::builder()
//!     .max_attempts(5)
//!     .backoff_strategy(BackoffStrategy::Exponential {
//!         base: 2.0,
//!         multiplier: 1.0
//!     })
//!     .initial_delay(Duration::from_millis(100))
//!     .max_delay(Duration::from_secs(30))
//!     .with_jitter(true)
//!     .retry_condition(RetryCondition::AllErrors)
//!     .build();
//! ```
//!
//! ## Key Components
//!
//! ### RetryPolicy
//! The main configuration struct. It sets what a task does when it fails:
//! the number of attempts, the backoff strategy, the delays and the retry conditions.
//!
//! ### BackoffStrategy
//! Sets how the delay between retry attempts grows. The strategies:
//! - **Fixed**: the same delay for each retry
//! - **Linear**: the delay grows linearly with each attempt
//! - **Exponential**: the delay grows exponentially with each attempt
//! - **Custom**: the policy does not call the custom function; it uses exponential backoff with base 2.0
//!
//! ### RetryCondition
//! Decides from these conditions whether the runner retries a failed task:
//! - **AllErrors**: retry on each error (default)
//! - **Never**: never retry
//! - **TransientOnly**: retry only on transient errors
//! - **ErrorPattern**: retry when the error message contains a given pattern
//!
//! ## Best Practices
//!
//! 1. **Jitter**: Enable jitter in production, so that many retries do not start at the same time.
//! 2. **Max Delay**: Set a reasonable `max_delay` to keep each wait short.
//! 3. **Error Conditions**: Use specific retry conditions, so that a permanent failure does not retry.
//! 4. **Backoff Strategy**: Use exponential backoff for most cases, and linear for failures you can predict.

// Re-export all retry types from cloacina_workflow
// This ensures type compatibility between macro-generated code and runtime
pub use cloacina_workflow::retry::{
    BackoffStrategy, RetryCondition, RetryPolicy, RetryPolicyBuilder,
};

/// The retry hint of a failed task (CLOACINA-T-1354).
pub use cloacina_workflow::RetryHint;
