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

//! The logs of the server: the stderr and file layers, the optional
//! OpenTelemetry layer, and the first lines of a start.

use super::LOG_TARGET;
use anyhow::{Context, Result};
use tracing::{info, warn};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

use crate::ServerRunConfig;

/// Makes the log filter from the value of `RUST_LOG`. With no value, or with a
/// value that does not parse, the filter is "info".
///
/// The code of some modules of this crate is in the crate
/// `cloacina-server-fleet`, so their log lines have the target
/// `cloacina_server_fleet::…`. For each directive of a module
/// `cloacina_server::…`, the filter also has the same directive for
/// `cloacina_server_fleet::…`. A directive that the text itself has for
/// `cloacina_server_fleet::…` wins. [`cloacina::logging::env_filter`] does the
/// same for the storage layer.
fn log_filter(rust_log: Option<&str>) -> EnvFilter {
    rust_log
        .and_then(|text| {
            // A later directive for the same target replaces an earlier one.
            let directives: Vec<String> = text
                .split(',')
                .filter_map(|directive| directive.strip_prefix("cloacina_server::"))
                .map(|rest| format!("cloacina_server_fleet::{rest}"))
                .chain([text.to_string()])
                .collect();
            cloacina::logging::env_filter(&directives.join(",")).ok()
        })
        .unwrap_or_else(|| EnvFilter::new("info"))
}

/// Makes the home and its `logs` folder, and installs the global tracing
/// subscriber: stderr, a daily log file, and OpenTelemetry when
/// `OTEL_EXPORTER_OTLP_ENDPOINT` has a value.
///
/// Keep the guard that it gives until the server stops. When the guard
/// drops, the file writer stops.
///
/// # Errors
///
/// It gives an error when it cannot make a folder, the log file or the OTLP
/// exporter.
pub(crate) fn init_logging(
    config: &ServerRunConfig,
) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let home = &config.home;
    let verbose = config.verbose;
    let log_retention_days = config.log_retention_days;
    // Set up logging (file + stderr, same as daemon)
    std::fs::create_dir_all(home)
        .with_context(|| format!("Failed to create home: {}", home.display()))?;

    let logs_dir = home.join("logs");
    std::fs::create_dir_all(&logs_dir)
        .with_context(|| format!("Failed to create logs dir: {}", logs_dir.display()))?;

    let filter = if verbose {
        EnvFilter::new("debug")
    } else {
        log_filter(std::env::var(EnvFilter::DEFAULT_ENV).ok().as_deref())
    };

    // Daily-rotated file appender with optional retention via
    // `max_log_files`. `log_retention_days == 0` disables pruning per
    // operator opt-out; otherwise the appender keeps the most recent N
    // files. CLOACINA-T-0592.
    let mut log_builder = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("cloacina-server")
        .filename_suffix("log");
    if log_retention_days > 0 {
        log_builder = log_builder.max_log_files(log_retention_days as usize);
    }
    let file_appender = log_builder.build(&logs_dir).with_context(|| {
        format!(
            "Failed to build rolling log appender in {}",
            logs_dir.display()
        )
    })?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    // Build the base subscriber with stderr + file layers
    // CLOACINA-T-1024: stderr is text, or JSON when `--log-format json`.
    let stderr_layer = match crate::task_logs::log_format() {
        cloacina::task_logs::LogFormat::Text => fmt::layer().with_writer(std::io::stderr).boxed(),
        cloacina::task_logs::LogFormat::Json => {
            fmt::layer().json().with_writer(std::io::stderr).boxed()
        }
    };
    let subscriber = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(fmt::layer().json().with_writer(non_blocking));

    // Conditionally add OpenTelemetry tracing layer
    #[cfg(feature = "telemetry")]
    {
        if std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").is_ok() {
            use opentelemetry::trace::TracerProvider;

            let service_name =
                std::env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "cloacina".to_string());

            let otlp_exporter = opentelemetry_otlp::SpanExporter::builder()
                .with_tonic()
                .build()
                .context("Failed to create OTLP exporter")?;

            let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
                .with_batch_exporter(otlp_exporter)
                .with_resource(
                    opentelemetry_sdk::Resource::builder()
                        .with_service_name(service_name)
                        .build(),
                )
                .build();

            let tracer = provider.tracer("cloacina");
            let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);

            subscriber.with(otel_layer).init();
            // Provider is kept alive by the global registry
            opentelemetry::global::set_tracer_provider(provider);
        } else {
            subscriber.init();
        }
    }

    #[cfg(not(feature = "telemetry"))]
    {
        subscriber.init();
    }

    Ok(guard)
}

/// Writes the first lines of a start: the bind address, the database with
/// no password, the home, and the TLS warning.
// Cognitive complexity 36 (limit 25), 1 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) fn log_start(config: &ServerRunConfig) {
    info!(target: LOG_TARGET, "Starting API server");
    info!(target: LOG_TARGET, "  Bind:     {}", config.bind);
    info!(target: LOG_TARGET, "  Database: {}", crate::mask_db_url(&config.database_url));
    info!(target: LOG_TARGET, "  Home:     {}", config.home.display());
    warn!(target: LOG_TARGET,
        "Server running without TLS -- use a TLS-terminating reverse proxy (nginx, Caddy, Envoy) in production"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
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

    /// The log lines, under `filter`, of real calls of two modules of the
    /// fleet crate, and of one line of this module. No database listens at the
    /// address, so each call logs a warning.
    fn lines(filter: &str) -> String {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(log_filter(Some(filter)))
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tracing::subscriber::with_default(subscriber, || {
            runtime.block_on(async {
                let url = "postgres://cloacina:cloacina@127.0.0.1:1/cloacina";
                let database = cloacina::Database::new(url, "", 1);
                let done = crate::autoscaler::leader::with_fleet_leadership(&database, || async {});
                assert_eq!(done.await, None);
                let tenants = crate::TenantDatabaseCache::new(url.to_string());
                crate::fleet_poll_dispatcher::read_poll_floor(
                    &database,
                    &tenants,
                    &crate::agent_registry::AgentRegistry::new(
                        database.clone(),
                        std::time::Duration::from_secs(60),
                    ),
                    None,
                    &crate::autoscaler::limit::StepLimit::default(),
                )
                .await
                .unwrap_err();
            });
            warn!("a line of the server crate");
        });
        let bytes = lines.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn a_filter_for_a_moved_module_keeps_its_effect() {
        const LEADER: &str = " cloacina_server_fleet::autoscaler::leader:";
        const POLLS: &str = " cloacina_server_fleet::fleet_poll_dispatcher:";
        const SERVER: &str = " cloacina_server::boot::telemetry::tests:";
        // The filter, then whether it shows the lines of the three modules.
        for (filter, leader, polls, server) in [
            ("off", false, false, false),
            ("info", true, true, true),
            ("info,cloacina_server=off", false, false, false),
            ("off,cloacina_server=debug", true, true, true),
            ("off,cloacina_server::autoscaler=debug", true, false, false),
            (
                "off,cloacina_server::autoscaler::leader=warn",
                true,
                false,
                false,
            ),
            ("off,cloacina_server::autoscaler=error", false, false, false),
            ("info,cloacina_server::autoscaler=off", false, true, true),
            (
                "info,cloacina_server::fleet_poll_dispatcher=off",
                true,
                false,
                true,
            ),
            ("off,cloacina_server::boot=info", false, false, true),
            // The text's own directive for the fleet crate wins.
            (
                "info,cloacina_server_fleet::autoscaler=warn,cloacina_server::autoscaler=off",
                true,
                true,
                true,
            ),
        ] {
            let lines = lines(filter);
            assert_eq!(lines.contains(LEADER), leader, "{filter}: {lines}");
            assert_eq!(lines.contains(POLLS), polls, "{filter}: {lines}");
            assert_eq!(lines.contains(SERVER), server, "{filter}: {lines}");
        }
    }

    #[test]
    fn the_filter_is_info_with_no_valid_text_and_maps_the_storage_layer() {
        assert_eq!(log_filter(None).to_string(), "info");
        assert_eq!(log_filter(Some("cloacina::dal=loud")).to_string(), "info");
        assert_eq!(
            log_filter(Some("warn,cloacina::dal=debug")).to_string(),
            cloacina::logging::env_filter("warn,cloacina::dal=debug")
                .unwrap()
                .to_string()
        );
    }
}
