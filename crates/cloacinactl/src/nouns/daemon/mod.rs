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

//! `cloacinactl daemon <verb>`: the verbs of the local scheduler.

use anyhow::Result;
use clap::{Args, Subcommand};
use std::path::PathBuf;

use crate::GlobalOpts;

pub(crate) mod health;
pub(crate) mod health_socket;
pub(crate) mod runtime;
pub(crate) mod start;
pub(crate) mod status;
pub(crate) mod stop;
pub(crate) mod watcher;

#[derive(Args)]
pub(crate) struct DaemonCmd {
    #[command(subcommand)]
    verb: DaemonVerb,
}

#[derive(Subcommand)]
enum DaemonVerb {
    /// Run the daemon in the foreground.
    Start {
        /// Directories to watch for .cloacina packages (repeatable).
        #[arg(long = "watch-dir")]
        watch_dirs: Vec<PathBuf>,

        /// Poll interval in milliseconds: the periodic reconcile and the cron
        /// poll interval. Not given: `daemon.poll_interval_ms` of
        /// config.toml, 500 by default (CLOACINA-T-1204).
        #[arg(long)]
        poll_interval: Option<u64>,

        /// Number of daily-rotated log files to retain on disk. `0` disables
        /// pruning entirely (unbounded — explicit opt-out). Default 14 days.
        #[arg(long, default_value_t = 14)]
        log_retention_days: u64,
    },
    /// Stop a running daemon via PID file + SIGTERM.
    Stop {
        /// Send SIGKILL instead of SIGTERM.
        #[arg(long)]
        force: bool,
    },
    /// Rich status via the daemon's Unix socket.
    Status,
    /// Terse probe — exit 0 if up, 2 otherwise.
    Health,
}

impl DaemonCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<()> {
        match self.verb {
            DaemonVerb::Start {
                watch_dirs,
                poll_interval,
                log_retention_days,
            } => start::run(globals, watch_dirs, poll_interval, log_retention_days).await,
            DaemonVerb::Stop { force } => stop::run(globals, force).await,
            DaemonVerb::Status => status::run(globals).await,
            DaemonVerb::Health => health::run(globals).await,
        }
    }
}
