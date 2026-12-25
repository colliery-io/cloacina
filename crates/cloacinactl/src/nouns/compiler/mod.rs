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

//! `cloacinactl compiler <verb>`: start and stop cloacina-compiler, and
//! probe it.

use anyhow::Result;
use clap::{Args, Subcommand};
use std::net::SocketAddr;

use crate::GlobalOpts;

pub(crate) mod health;
pub(crate) mod start;
pub(crate) mod status;
pub(crate) mod stop;

#[derive(Args)]
pub(crate) struct CompilerCmd {
    #[command(subcommand)]
    verb: CompilerVerb,
}

#[derive(Subcommand)]
enum CompilerVerb {
    /// Start cloacina-compiler (execs the binary).
    Start {
        #[arg(long, default_value = "127.0.0.1:9000")]
        bind: SocketAddr,

        /// Address of a separate listener for `/metrics`. When set, `/metrics`
        /// is served only there and `--bind` answers 404 for it.
        #[arg(long, env = "CLOACINA_COMPILER_METRICS_BIND")]
        metrics_bind: Option<SocketAddr>,

        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,

        /// Poll interval for new pending rows (milliseconds).
        #[arg(long)]
        poll_interval_ms: Option<u64>,

        /// Heartbeat interval while building (seconds).
        #[arg(long)]
        heartbeat_interval_s: Option<u64>,

        /// Threshold past which a stuck `building` row is reset (seconds).
        #[arg(long)]
        stale_threshold_s: Option<u64>,

        /// Sweeper loop interval (seconds).
        #[arg(long)]
        sweep_interval_s: Option<u64>,

        #[command(flatten)]
        settings: Box<start::CompilerSettingArgs>,
    },
    /// Stop a locally-running compiler via PID file + SIGTERM.
    Stop {
        /// Send SIGKILL instead of SIGTERM.
        #[arg(long)]
        force: bool,
    },
    /// Rich status via HTTP /v1/status. The counts are of the packages of
    /// the tenant that the compiler builds.
    Status {
        #[command(flatten)]
        probe: ProbeArgs,
    },
    /// Terse HTTP /health probe — exit 0 if up, 2 otherwise.
    Health {
        #[command(flatten)]
        probe: ProbeArgs,
    },
}

/// Which compiler `status` and `health` ask.
#[derive(Args)]
struct ProbeArgs {
    /// The address of the compiler: the `--bind` of `compiler start`, or a
    /// URL. Default: `[compiler].local_addr` of `config.toml`
    /// (`127.0.0.1:9000`). A profile has no compiler address.
    #[arg(long, value_name = "ADDR")]
    addr: Option<String>,
}

impl CompilerCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<()> {
        match self.verb {
            CompilerVerb::Start {
                bind,
                metrics_bind,
                database_url,
                poll_interval_ms,
                heartbeat_interval_s,
                stale_threshold_s,
                sweep_interval_s,
                settings,
            } => {
                start::run(
                    globals,
                    bind,
                    metrics_bind,
                    database_url,
                    poll_interval_ms,
                    heartbeat_interval_s,
                    stale_threshold_s,
                    sweep_interval_s,
                    *settings,
                )
                .await
            }
            CompilerVerb::Stop { force } => stop::run(globals, force).await,
            CompilerVerb::Status { probe } => status::run(globals, probe.addr.as_deref()).await,
            CompilerVerb::Health { probe } => health::run(globals, probe.addr.as_deref()).await,
        }
    }
}
