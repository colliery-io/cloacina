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

//! The Cloacina agent (COLLIERY-I-0113 / task CLOACINA-T-0632).
//!
//! A program with no database. It connects to a `cloacina-server` and
//! registers as part of the fleet. It gets work packets that the server
//! pushes over the substrate WebSocket, and reports each outcome over REST.
//! For a Rust package, it refuses a packet whose build target is not its own
//! target triple (the OQ-6 fail-closed check).
//!
//! For a task, the agent fetches the package files by digest and caches them
//! (`GET /v1/agent/artifact/{digest}` for a Rust library). It loads the
//! package, finds the task, makes a `Context` from `WorkPacket.context` and
//! runs the task. Then it classifies the outcome as `Success`, `Failure` or
//! a refusal.
//!
//! **Worker processes** (CLOACINA-T-1028): the agent fetches the package, and
//! a child process of its own loads it and runs the one task (see
//! `worker`). The agent holds each worker to its memory limit and its time
//! limit (see `memory`). A task with the mark `inline` runs in the agent
//! process.
//!
//! The binary `cloacina-agent` reads the flags into a [`Config`] and calls
//! [`start`]. It starts itself as `cloacina-agent __worker` ([`WORKER_ARG`])
//! for a worker process, which calls [`worker_main`].
//!
//! # Modules
//!
//! - `session`: the reconnect loop, a session with the server, its heartbeat,
//!   the one-time keys, the frames of the delivery socket and the push ids.
//! - `jobs`: the work packets of tasks and the poll packets of poll triggers.
//! - `packages`: the fetch, the cache and the load of a package.
//! - `report`: the reports of the outcome of a packet to the server.
//! - `config`: the settings of the agent.
//! - `worker`, `memory`, `output`, `drain`: the worker processes, their
//!   limits, their output and the drain on SIGTERM.
//! - `reactor`: the reactors that the agent runs in worker processes.
//! - `tls`: the CA file of the connection to the server.
//!
//! # Fleet decisions
//!
//! The agent keeps the invariants of these decisions:
//!
//! - CLOACINA-A-0016: the agent acks a push when its work ends. The heartbeat
//!   renews the lease of each push in work. One push id starts one worker
//!   (`session::push`, `session::heartbeat`).
//! - CLOACINA-A-0017: a report names the dispatch of its packet (`report`).
//! - CLOACINA-A-0021: a task runs in a worker process that the agent kills at
//!   its time limit, or when the server cancels its dispatch (`jobs::work`,
//!   `session::receive`).
//! - CLOACINA-A-0023: the agent tries a report again until the wait of the
//!   server ends, whatever replica waits (`report`).
//! - CLOACINA-A-0024: a reactor runs in one long-lived worker process on the
//!   agent; its events stay unacked until a stored checkpoint covers them
//!   (`reactor`, `session::receive`).

mod config;
mod drain;
mod jobs;
mod memory;
mod output;
mod packages;
mod reactor;
mod report;
mod session;
#[cfg(test)]
mod test_support;
mod tls;
mod worker;

use anyhow::{Context as _, Result};
use tracing::error;

pub use config::Config;
pub use drain::DEFAULT_DRAIN_SECONDS;
pub use worker::{
    DEFAULT_ADDRESS_SPACE_FACTOR, DEFAULT_WARM_IDLE_SECONDS, DEFAULT_WARM_MAX_JOBS,
    DEFAULT_WARM_MAX_MEMORY_PERCENT, WORKER_ARG, worker_main,
};

/// Runs the agent with `config` until the process stops.
///
/// The function sets the unpack limit of the process, builds the tokio
/// runtime and the logger, and runs the reconnect loop. It returns an error
/// when the start fails before the runtime. An error of the start after it
/// goes to the log, and the process exits with status 1.
///
/// Call it while the process has one thread. Call it after the start guards
/// (`guard_agent_process`, on Linux), and after the binary took the API key
/// out of the environment.
pub fn start(config: Config) -> Result<()> {
    cloacina::cloacina_workflow_plugin::unpack_limit::set_max_unpacked_bytes(
        config.max_unpacked_bytes,
    )
    .map_err(|e| anyhow::anyhow!(e))?;

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build the tokio runtime")?
        .block_on(async_main(config))
}

/// The logger, then the agent.
async fn async_main(config: Config) -> Result<()> {
    // rustls has both ring and aws-lc-rs compiled in; without a process
    // default, a wss:// connect panics choosing one.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    match config.log_format {
        cloacina::task_logs::LogFormat::Text => tracing_subscriber::fmt()
            .with_ansi(text_log_ansi())
            .with_env_filter(filter)
            .init(),
        cloacina::task_logs::LogFormat::Json => tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init(),
    }
    #[cfg(not(target_os = "linux"))]
    tracing::info!(
        "no_new_privs is not available on this system: a program the agent or a task starts \
         can gain privileges through a setuid or setgid bit"
    );

    if let Err(e) = session::connect::run(config).await {
        error!(error = ?e, "agent exited with error");
        std::process::exit(1);
    }
    Ok(())
}

/// The agent's own guards. They run first at start, while the agent has one
/// thread and before it reads its key. The agent's workers run as the
/// agent's user, so the agent makes itself non-dumpable. Then a worker cannot
/// open the agent's memory, environment or descriptors (CLOACINA-T-1252).
///
/// Then the agent sets `no_new_privs`. A program that the agent or an inline
/// task starts gets no privileges through a setuid or setgid bit or file
/// capabilities. Its workers inherit the flag and set it again themselves
/// (CLOACINA-T-1255, CLOACINA-T-1265).
#[cfg(target_os = "linux")]
pub fn guard_agent_process() -> Result<()> {
    worker::refuse_same_user_access().context("make the agent non-dumpable")?;
    worker::refuse_privilege_gain().context("set no_new_privs in the agent")?;
    Ok(())
}

/// Whether a text logger of this process writes ANSI colour codes. It does
/// only when its stdout is a terminal and `NO_COLOR` is missing or empty
/// (CLOACINA-T-1168). The agent and each worker call it for their own stdout.
/// A worker's stdout is the pipe that the agent reads.
pub(crate) fn text_log_ansi() -> bool {
    use std::io::IsTerminal as _;
    ansi_for(
        std::io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").as_deref(),
    )
}

/// The rule of [`text_log_ansi`], for a given stdout and `NO_COLOR`.
fn ansi_for(stdout_is_terminal: bool, no_color: Option<&std::ffi::OsStr>) -> bool {
    stdout_is_terminal && no_color.is_none_or(|v| v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1168: colour only on a terminal, and `NO_COLOR` turns it
    /// off there.
    #[test]
    fn text_logs_have_colour_only_on_a_terminal() {
        use std::ffi::OsStr;
        assert!(ansi_for(true, None));
        assert!(ansi_for(true, Some(OsStr::new(""))));
        assert!(!ansi_for(true, Some(OsStr::new("1"))));
        assert!(!ansi_for(false, None));
        assert!(!ansi_for(false, Some(OsStr::new(""))));
    }

    /// The `NoNewPrivs:` value of the calling thread. `no_new_privs` is a
    /// flag of each thread, and `/proc/self/status` shows the main thread;
    /// the test harness runs each test on a thread of its own.
    #[cfg(target_os = "linux")]
    fn no_new_privs_of_self() -> Option<String> {
        std::fs::read_to_string("/proc/thread-self/status")
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("NoNewPrivs:"))
            .map(|value| value.trim().to_string())
    }

    /// CLOACINA-T-1265: the agent sets `no_new_privs` on itself at start.
    /// Nothing can clear the flag. So the test runs itself again as a child
    /// that plays the agent. The child runs the agent's start guards and
    /// prints the flag from its process status. The control: this test
    /// process does not have it. Where it does (a container that sets it),
    /// the test cannot tell and says so.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_agent_sets_no_new_privs_at_start() {
        const AGENT: &str = "CLOACINA_AGENT_TEST_NO_NEW_PRIVS_AGENT";
        const SAID: &str = "agent child: NoNewPrivs ";
        if std::env::var_os(AGENT).is_some() {
            guard_agent_process().expect("the agent's start guards");
            println!("{SAID}{}", no_new_privs_of_self().unwrap_or_default());
            return;
        }
        if no_new_privs_of_self().as_deref() != Some("0") {
            println!(
                "skipped: the test process already has NoNewPrivs {:?}",
                no_new_privs_of_self()
            );
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::the_agent_sets_no_new_privs_at_start",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(AGENT, "1")
            .output()
            .expect("run the agent child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains(&format!("{SAID}1")),
            "agent child: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(no_new_privs_of_self().as_deref(), Some("0"));
    }
}
