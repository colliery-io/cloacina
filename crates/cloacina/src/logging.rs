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

//! # Logging Configuration
//!
//! This module sets up structured logging for Cloacina with the `tracing` crates.
//! It has one setup for production and one for tests, each with a log level.
//!
//! ## Dependencies
//!
//! - `tracing`: the core logging framework
//! - `tracing-subscriber`: the subscriber and the output format
//!
//! ## Features
//!
//! - **Structured logs**: `tracing` gives structured logs with context.
//! - **Environment configuration**: `init_logging` reads the `RUST_LOG` environment variable.
//! - **Test support**: test logs go through the test writer, so they do not mix with test output.
//! - **All levels**: error, warn, info, debug and trace.
//! - **Thread safety**: all log operations are safe across threads.
//! - **Low cost**: the filter drops a log call below the level at run time, with one cheap check.
//!
//! ## Usage
//!
//! ### Production
//!
//! ```rust,ignore
//! use cloacina::init_logging;
//! use tracing::Level;
//!
//! // Initialize with default level (respects RUST_LOG env var)
//! init_logging(None);
//!
//! // Or specify a level explicitly
//! init_logging(Some(Level::DEBUG));
//!
//! // Log messages with context
//! tracing::info!(target: "my_module", "Processing request", request_id = "123");
//! ```
//!
//! ### Testing
//!
//! In a test function, call `init_test_logging()` first:
//!
//! ```rust,ignore
//! use cloacina::init_test_logging;
//!
//! #[test]
//! fn my_test() {
//!     init_test_logging();
//!     // Your test code with logging
//!     tracing::debug!("Test debug message");
//! }
//! ```
//!
//! ## Log Levels
//!
//! - `ERROR`: critical errors that can stop the system
//! - `WARN`: warnings that do not stop the execution
//! - `INFO`: general information about the operation of the system
//! - `DEBUG`: detailed diagnostic information
//! - `TRACE`: very detailed diagnostic information
//!
//! ## Environment Variables
//!
//! The `RUST_LOG` environment variable accepts these forms:
//!
//! - `RUST_LOG=debug` - debug logs for all modules
//! - `RUST_LOG=myapp=trace,other_crate=warn` - one level for each module
//! - `RUST_LOG=info,myapp::module=debug` - a global level and levels for some modules
//!
//! ## Performance Considerations
//!
//! - The filter drops log calls below the configured level at run time.
//! - `tracing` evaluates structured fields only when the level of the call passes the filter.
//! - The test writer keeps the cost to the tests low.
//!
//! ## Integration
//!
//! This logging system works with:
//!
//! - the `tracing` macros (`tracing::info!`, `tracing::error!`, etc.)
//! - structured fields
//! - spans, which carry context
//! - the test writer of `cargo test`
//!
//! ## Error Handling
//!
//! - If the environment has no `RUST_LOG`, or its value does not parse, `init_logging(None)` uses the level "info".
//! - `init_logging` panics if the process already has a global subscriber.
//! - `init_test_logging` ignores a second call, so tests can call it many times.

use tracing::Level;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

/// Initializes the logging system with the given log level.
///
/// With no level, it reads the `RUST_LOG` environment variable.
/// If the environment has no such variable, or its value does not parse, it uses "info".
///
/// # Arguments
///
/// * `level` - Optional log level. With `None`, the function reads the environment.
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::init_logging;
/// use tracing::Level;
///
/// // Use environment variable or default to INFO
/// init_logging(None);
///
/// // Set specific level
/// init_logging(Some(Level::DEBUG));
/// ```
///
/// # Environment Variables
///
/// The `RUST_LOG` environment variable controls the logs:
/// - `RUST_LOG=debug` - debug logs
/// - `RUST_LOG=myapp=trace,other_crate=warn` - one level for each module
pub fn init_logging(level: Option<Level>) {
    let filter = match level {
        Some(level) => EnvFilter::new(level.as_str()),
        None => EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
    };

    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .init();
}

/// Initializes the logging system for tests.
///
/// This sets up a subscriber for tests that:
/// - writes through the test writer, so `cargo test` captures the logs
/// - uses the debug level
/// - does not mix its output with the test results
/// - ignores a second call, so tests can call it many times
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::init_test_logging;
///
/// #[test]
/// fn test_with_logging() {
///     init_test_logging();
///
///     // Your test code here
///     // Logs will be captured and can be verified if needed
/// }
/// ```
#[cfg(test)]
pub fn init_test_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("debug")
        .with_test_writer()
        .try_init();
}

/// Masks the password in a database URL, so the URL is safe to log.
///
/// It replaces the password (from the last `:` before `@` to the `@`)
/// with `****`. A URL with no credentials comes back unchanged.
///
/// # Examples
///
/// ```
/// use cloacina::logging::mask_db_url;
/// assert_eq!(
///     mask_db_url("postgres://user:secret@localhost/db"),
///     "postgres://user:****@localhost/db"
/// );
/// assert_eq!(
///     mask_db_url("sqlite:///path/to/db"),
///     "sqlite:///path/to/db"
/// );
/// ```
pub fn mask_db_url(url: &str) -> String {
    if let Some(at_pos) = url.find('@')
        && let Some(colon_pos) = url[..at_pos].rfind(':')
    {
        let prefix = &url[..colon_pos + 1];
        let suffix = &url[at_pos..];
        return format!("{}****{}", prefix, suffix);
    }
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::{debug, error, info, warn};

    #[test]
    // Cognitive complexity 29 (limit 25), 1 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    fn test_logging_levels() {
        init_test_logging();

        error!("This is an error message");
        warn!("This is a warning message");
        info!("This is an info message");
        debug!("This is a debug message");
    }
}
