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
//! The lines of [`dal`](crate::dal), [`database`](crate::database),
//! [`models`](crate::models), [`error`](crate::error) and
//! [`context`](crate::context) have a target that starts with
//! `cloacina_storage::`, the crate of their code. A program that makes its own
//! subscriber gets its filter from [`env_filter`] or [`env_filter_from_env`].
//! Then `cloacina::dal=debug` sets the level of those lines too.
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
use tracing_subscriber::filter::ParseError;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

/// Makes a log filter from a text in the syntax of `RUST_LOG`.
///
/// The code of some modules of this crate is in the crate `cloacina-storage`,
/// so their log lines have the target `cloacina_storage::…`. For each directive
/// of a module `cloacina::…`, the filter also has the same directive for
/// `cloacina_storage::…`. A directive that the text itself has for
/// `cloacina_storage::…` wins.
///
/// # Errors
///
/// Returns an error when a directive of `text` does not parse.
///
/// # Examples
///
/// ```
/// let filter = cloacina::logging::env_filter("info,cloacina::dal=debug").unwrap();
/// assert!(filter.to_string().contains("cloacina_storage::dal=debug"));
/// ```
pub fn env_filter(text: &str) -> Result<EnvFilter, ParseError> {
    // A later directive for the same target replaces an earlier one.
    let directives: Vec<String> = text
        .split(',')
        .filter_map(|directive| directive.strip_prefix("cloacina::"))
        .map(|rest| format!("cloacina_storage::{rest}"))
        .chain([text.to_string()])
        .collect();
    EnvFilter::try_new(directives.join(","))
}

/// Makes the log filter from the `RUST_LOG` environment variable, as
/// [`env_filter`] does.
///
/// If the environment has no such variable, or its value does not parse, the
/// filter is "info".
pub fn env_filter_from_env() -> EnvFilter {
    std::env::var(EnvFilter::DEFAULT_ENV)
        .ok()
        .and_then(|text| env_filter(&text).ok())
        .unwrap_or_else(|| EnvFilter::new("info"))
}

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
        None => env_filter_from_env(),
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

    #[test]
    fn a_directive_of_a_module_is_also_for_the_storage_crate() {
        let has = |text: &str, directive: &str| {
            let filter = env_filter(text).unwrap().to_string();
            filter.split(',').any(|d| d == directive)
        };
        assert!(has("info,cloacina::dal=off", "cloacina_storage::dal=off"));
        assert!(has("info,cloacina::dal=off", "cloacina::dal=off"));
        assert!(has("cloacina::models", "cloacina_storage::models=trace"));
        // The text's own directive for the storage crate wins.
        let text = "cloacina_storage::dal=warn,cloacina::dal=debug";
        assert!(has(text, "cloacina_storage::dal=warn"));
        assert!(!has(text, "cloacina_storage::dal=debug"));
        // A directive for no module of this crate stays alone.
        for text in [
            "info",
            "cloacina=debug",
            "cloacina_server::routes=debug",
            "",
        ] {
            assert_eq!(
                env_filter(text).unwrap().to_string(),
                EnvFilter::try_new(text).unwrap().to_string()
            );
        }
        assert!(env_filter("cloacina::dal=loud").is_err());
        assert!(env_filter("info,=x=").is_err());
    }

    /// The log lines of real calls of the modules `database`, `context` and
    /// `dal::unified::context`, under `filter`.
    #[cfg(feature = "sqlite")]
    fn storage_lines(filter: &str) -> String {
        use crate::context::ContextDbExt;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Lines(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Lines {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(env_filter(filter).unwrap())
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tracing::subscriber::with_default(subscriber, || {
            runtime.block_on(async {
                let folder = tempfile::tempdir().unwrap();
                let url = format!("sqlite://{}/t.db", folder.path().display());
                let database = crate::Database::new(&url, "", 1);
                database.run_migrations().await.unwrap();
                let empty = crate::Context::<serde_json::Value>::new();
                empty.to_new_db_record().unwrap();
                let dal = crate::dal::DAL::new(database);
                assert_eq!(dal.context().create(&empty).await.unwrap(), None);
            });
        });
        let bytes = lines.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn a_filter_for_a_moved_module_keeps_its_effect() {
        const DATABASE: &str = " cloacina_storage::database::";
        const CONTEXT: &str = " cloacina_storage::context:";
        const DAL: &str = " cloacina_storage::dal::unified::context:";
        // The filter, then whether it shows the lines of the three modules.
        for (filter, database, context, dal) in [
            ("off", false, false, false),
            ("info", true, false, false),
            ("off,cloacina=debug", true, true, true),
            ("off,cloacina::database=info", true, false, false),
            ("off,cloacina::context=debug", false, true, false),
            ("off,cloacina::dal=debug", false, false, true),
            ("off,cloacina::dal::unified=debug", false, false, true),
            ("off,cloacina::dal=info", false, false, false),
            ("debug,cloacina::database=off", false, true, true),
            ("debug,cloacina::dal=off", true, true, false),
        ] {
            let lines = storage_lines(filter);
            assert_eq!(lines.contains(DATABASE), database, "{filter}: {lines}");
            assert_eq!(lines.contains(CONTEXT), context, "{filter}: {lines}");
            assert_eq!(lines.contains(DAL), dal, "{filter}: {lines}");
        }
    }
}
