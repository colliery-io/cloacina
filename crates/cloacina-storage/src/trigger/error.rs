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

//! The error type of the trigger operations.

use thiserror::Error;

/// Errors that can occur during trigger operations.
///
/// The scheduler and the runner give this type. The crate `cloacina` exports
/// it as `cloacina::TriggerError`. A poll gives the smaller
/// [`cloacina_workflow::TriggerError`]. A `#[trigger]` function returns that
/// type, not this one: import it from `cloacina_workflow`. Each type converts
/// to the other one with `?`.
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

/// The way back, for a `#[trigger]` function that calls code with the error
/// type of `cloacina` (CLOACINA-T-1619).
impl From<TriggerError> for cloacina_workflow::TriggerError {
    fn from(err: TriggerError) -> Self {
        let message = match err {
            TriggerError::PollError { message } => message,
            other => other.to_string(),
        };
        cloacina_workflow::TriggerError::PollError { message }
    }
}
