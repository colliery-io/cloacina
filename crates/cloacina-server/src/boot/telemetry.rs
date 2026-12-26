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
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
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
