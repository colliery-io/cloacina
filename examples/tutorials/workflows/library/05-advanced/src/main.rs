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

//! # Cron Scheduling Example
//!
//! This example demonstrates how to use Cloacina's cron scheduling feature to
//! automatically execute workflows on a time-based schedule. It showcases:
//!
//! - Creating workflows with the macro system
//! - Setting up cron schedules programmatically
//! - Automatic workflow execution via cron triggers
//! - Monitoring and management of scheduled executions
//! - Recovery from failures and missed executions
//!
//! ## Workflows Demonstrated
//!
//! 1. **data_backup_workflow** - Runs every 30 seconds to backup data
//! 2. **health_check_workflow** - Runs every 15 seconds for system monitoring
//! 3. **daily_report_workflow** - Runs every 10 seconds to generate reports
//!
//! The schedules fire every few seconds so that each workflow runs in the
//! 60 seconds of the demo.
//!
//! ## Cron Features Shown
//!
//! - Multiple concurrent schedules
//! - Different cron expressions and timezones
//! - Execution history and statistics
//! - Graceful shutdown and cleanup
//! - Recovery service for missed executions

use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use std::time::Duration;
use tracing::info;

mod tasks;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize logging
    tracing_subscriber::fmt()
        .with_env_filter("tutorial_05=info,cloacina=info")
        .init();

    info!("Starting Cron Scheduling Example");

    // Create DefaultRunner with cron scheduling enabled
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(true)
        .cron_enable_recovery(true)
        .cron_poll_interval(Duration::from_secs(10)) // Check every 10 seconds for demo
        .cron_recovery_interval(Duration::from_secs(30)) // Recovery check every 30 seconds
        .build()
        .unwrap();

    // Clean up stale database from previous runs
    let _ = std::fs::remove_file("cronscheduling.db");

    let runner = DefaultRunner::with_config("sqlite://cronscheduling.db", config).await?;

    info!("DefaultRunner initialized with cron scheduling enabled");

    // Workflows are auto-registered by the #[workflow] macro in tasks.rs
    info!("Workflows registered successfully");

    // Create cron schedules
    create_cron_schedules(&runner).await?;

    info!("Cron schedules created, workflows will execute automatically");
    info!("You can monitor execution in the logs below...");
    info!("Press Ctrl+C to shutdown gracefully");

    // Run for a demo period (or until interrupted)
    let runtime_duration = Duration::from_secs(60);
    info!(
        "Running cron scheduler for {} seconds...",
        runtime_duration.as_secs()
    );

    // Sleep for demo duration or until interrupted
    tokio::select! {
        _ = tokio::time::sleep(runtime_duration) => {
            info!("Demo time completed");
        }
        _ = tokio::signal::ctrl_c() => {
            info!("Received shutdown signal");
        }
    }

    // Show execution statistics before shutdown
    show_execution_stats(&runner).await?;

    // Graceful shutdown
    info!("Shutting down gracefully...");
    runner.shutdown().await?;

    info!("Cron Scheduling Example completed successfully");
    Ok(())
}

/// One cron schedule of the demo: the workflow, its cron expression (six
/// fields, the first is seconds), the label of the log line and how often it
/// runs, in words.
struct Schedule {
    workflow: &'static str,
    expression: &'static str,
    label: &'static str,
    interval: &'static str,
}

/// The schedules of the demo. They fire every few seconds, so that each
/// workflow runs in the 60 seconds of the demo. A real backup would run every
/// 30 minutes (`0 */30 * * * *`), a real report once a day (`0 0 6 * * *`).
const SCHEDULES: [Schedule; 3] = [
    Schedule {
        workflow: "data_backup_workflow",
        expression: "*/30 * * * * *",
        label: "backup",
        interval: "every 30 seconds",
    },
    Schedule {
        workflow: "health_check_workflow",
        expression: "*/15 * * * * *",
        label: "health check",
        interval: "every 15 seconds",
    },
    Schedule {
        workflow: "daily_report_workflow",
        expression: "*/10 * * * * *",
        label: "report",
        interval: "every 10 seconds",
    },
];

/// Create cron schedules for our workflows
async fn create_cron_schedules(runner: &DefaultRunner) -> Result<(), Box<dyn std::error::Error>> {
    for schedule in &SCHEDULES {
        let schedule_id = runner
            .register_cron_workflow(schedule.workflow, schedule.expression, "UTC")
            .await?;
        info!(
            "Created {} schedule (ID: {}) - runs {}",
            schedule.label, schedule_id, schedule.interval
        );
    }
    Ok(())
}

/// Display execution statistics
async fn show_execution_stats(runner: &DefaultRunner) -> Result<(), Box<dyn std::error::Error>> {
    let stats = runner
        .get_cron_execution_stats(chrono::Utc::now() - chrono::Duration::try_hours(1).unwrap())
        .await?;

    info!("Execution Statistics (last hour):");
    info!("   Total executions: {}", stats.total_executions);
    info!("   Successful executions: {}", stats.successful_executions);
    info!("   Lost executions: {}", stats.lost_executions);
    info!("   Success rate: {:.1}%", stats.success_rate);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SCHEDULES;
    use chrono::{TimeZone, Utc};
    use cloacina::CronEvaluator;

    /// The seconds between two runs that the words of a log line state.
    fn stated_seconds(interval: &str) -> i64 {
        if interval.starts_with("daily") {
            return 24 * 60 * 60;
        }
        let words: Vec<&str> = interval.split_whitespace().collect();
        let count: i64 = words[1].parse().expect("a number after 'every'");
        match words[2] {
            "seconds" => count,
            "minutes" => count * 60,
            other => panic!("unknown unit {other}"),
        }
    }

    // CLOACINA-T-1238: each log line states the interval of its expression.
    #[test]
    fn each_log_line_states_the_interval_of_its_cron_expression() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 1).unwrap();
        for schedule in &SCHEDULES {
            let cron = CronEvaluator::new(schedule.expression, "UTC").unwrap();
            let first = cron.next_execution(start).unwrap();
            let second = cron.next_execution(first).unwrap();
            assert_eq!(
                (second - first).num_seconds(),
                stated_seconds(schedule.interval),
                "{} ({}) says it runs {}",
                schedule.workflow,
                schedule.expression,
                schedule.interval
            );
        }
    }
}
