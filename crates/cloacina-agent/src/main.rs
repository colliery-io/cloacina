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
//! A binary with no database. It connects to a `cloacina-server` and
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

mod drain;
mod memory;
mod output;
mod tls;
mod worker;

mod poll;
mod reactor;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use clap::Parser;
use cloacina::fleet::{
    AGENT_PROTOCOL_VERSION, AGENT_RECIPIENT_PREFIX, AgentHeartbeatRequest, AgentHeartbeatResponse,
    AgentKeyReplenishRequest, AgentKeyReplenishResponse, AgentRegisterRequest,
    AgentRegisterResponse, AgentResultRequest, AgentUndecodableRequest, CANCEL_PACKET_KIND,
    CancelPacket, EphemeralKeyEntry, POLL_JOB_CAPABILITY, POLL_PACKET_KIND, PollWorkPacket,
    RefusalReason, WORK_PACKET_KIND, WorkPacket, host_target_triple,
};
use cloacina::security::{AgentKeyPool, InMemorySecretResolver};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, warn};

/// CLOACINA-T-0861 / D-5: how many one-time ephemeral keys the agent advertises
/// at registration, and the most keys it makes for one heartbeat answer. The
/// server uses one key for each dispatch with secrets. So this is the count
/// of such dispatches that the server can send before the pool needs more keys.
const KEY_POOL_TARGET: usize = 32;
/// CLOACINA-T-1172: the most private keys that the agent keeps. Past it, the
/// agent drops the oldest keys. The server never asks for a key that it no
/// longer holds. An example is the key of a roster row that the server
/// removed and registered again. Four times the target keeps each key that the server can
/// still hold (at most twice the target).
const KEY_POOL_MAX_HELD: usize = 4 * KEY_POOL_TARGET;

/// CLOACINA-T-1172: how many keys the agent makes for a heartbeat answer that
/// asks for `requested`. That is what the server's shared pool lacks, at most
/// the target. The agent does not top up by its own count: its count says
/// nothing of the pool that the server holds.
fn keys_to_mint(requested: usize) -> usize {
    requested.min(KEY_POOL_TARGET)
}

#[derive(Parser, Debug)]
#[command(
    name = "cloacina-agent",
    about = "DB-less execution agent for the Cloacina fleet.",
    version
)]
struct Args {
    /// Server base URL (e.g. `http://localhost:8080` or `https://api.example.com`).
    #[arg(long, env = "CLOACINA_SERVER")]
    server: String,
    /// A PEM file of CA certificates to trust for an `https://` server, in
    /// addition to the system roots: for a mesh or gateway whose certificate a
    /// private CA signs. A file that cannot be read or holds no certificate
    /// stops the agent at start.
    #[arg(long, env = "CLOACINA_AGENT_CA_FILE")]
    ca_file: Option<std::path::PathBuf>,
    /// Refused (CLOACINA-T-1256). A key on the command line is in
    /// `/proc/<pid>/cmdline`, which every process of the host can read, a
    /// task of the agent too. The flag stays only to name the replacement:
    /// `CLOACINA_API_KEY`, or `--api-key-file`.
    #[arg(long = "api-key", hide = true, value_name = "REFUSED")]
    api_key_flag: Option<String>,
    /// API key used for both REST and the WS ticket mint. It comes from
    /// `CLOACINA_API_KEY`, which the agent reads once and takes out of its
    /// environment at start (CLOACINA-T-1033), or from `--api-key-file`.
    #[arg(skip)]
    api_key: String,
    /// File that holds the API key (surrounding whitespace is ignored). Use it
    /// in place of `CLOACINA_API_KEY`, not with it.
    #[arg(long, env = "CLOACINA_API_KEY_FILE")]
    api_key_file: Option<std::path::PathBuf>,
    /// Optional caller-chosen agent id; server assigns one if omitted. The
    /// Kubernetes actuator sets it to the pod's name.
    #[arg(long, env = "CLOACINA_AGENT_ID")]
    agent_id: Option<String>,
    /// Max concurrent work packets this agent will accept.
    #[arg(long, env = "CLOACINA_AGENT_MAX_CONCURRENCY", default_value_t = 4)]
    max_concurrency: u32,
    /// On SIGTERM, how long the agent lets the work it runs finish before it
    /// hands the rest back to the server and exits. It takes no new work from
    /// the signal on. Keep it under the pod's termination grace period.
    #[arg(long, env = "CLOACINA_AGENT_DRAIN_SECONDS", default_value_t = drain::DEFAULT_DRAIN_SECONDS)]
    drain_seconds: u64,
    /// Free-form capability tags advertised at registration.
    #[arg(long, value_delimiter = ',')]
    capabilities: Vec<String>,
    /// The agent pool this agent is in. Registered as the capability
    /// `pool:<name>`. Not set: the server counts the agent in `default`.
    #[arg(long, env = "CLOACINA_AGENT_POOL")]
    pool: Option<String>,
    /// Total CPU this agent offers to tasks, a Kubernetes quantity (`4`,
    /// `500m`). Reported at registration; the server places tasks by their
    /// CPU requests against it. Not set: the agent reports none and the
    /// server packs it by `--max-concurrency` only. The agent does not cap
    /// a task's CPU by it.
    #[arg(long, env = "CLOACINA_AGENT_CPU")]
    cpu: Option<String>,
    /// Total memory of this agent, a Kubernetes quantity (`32Gi`, `512Mi`):
    /// the memory limit of its pod. The agent keeps `--reserved-memory` of
    /// it and reports the rest at registration as what it offers to tasks.
    /// A task's memory request is its limit; a task with no request gets
    /// the offered memory divided by `--max-concurrency`. Not set: the agent
    /// reports none, and uses the limit of its own cgroup, if it has one,
    /// for the task limits.
    #[arg(long, env = "CLOACINA_AGENT_MEMORY")]
    memory: Option<String>,
    /// The agent's own share of its memory, a Kubernetes quantity, or `0`.
    /// Taken off `--memory` before the rest is offered to tasks.
    #[arg(
        long,
        env = "CLOACINA_AGENT_RESERVED_MEMORY",
        default_value = cloacina::fleet::DEFAULT_AGENT_RESERVED_MEMORY
    )]
    reserved_memory: String,
    /// The address-space ceiling of a task's worker process, as a multiple
    /// of the task's memory limit (64 GiB is added). A backstop behind the
    /// memory watchdog, set with `setrlimit` on Linux. `0`: no ceiling.
    #[arg(
        long,
        env = "CLOACINA_AGENT_TASK_ADDRESS_SPACE_FACTOR",
        default_value_t = worker::DEFAULT_ADDRESS_SPACE_FACTOR
    )]
    task_address_space_factor: u64,
    /// The most idle warm workers the agent keeps: worker processes that keep a
    /// package version loaded for the next job of the same package version,
    /// tenant and memory limit. Default: the value of `--max-concurrency`. `0`:
    /// none; each job gets a new worker.
    #[arg(long, env = "CLOACINA_AGENT_WARM_WORKERS")]
    warm_workers: Option<usize>,
    /// Seconds a warm worker may stay idle before the agent ends it.
    #[arg(
        long,
        env = "CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS",
        default_value_t = worker::DEFAULT_WARM_IDLE_SECONDS
    )]
    warm_worker_idle_seconds: u64,
    /// The jobs after which a worker process is replaced. A new worker of
    /// its key loads the package in the background; the old one takes jobs
    /// until the new one has loaded, then ends.
    #[arg(
        long,
        env = "CLOACINA_AGENT_WARM_WORKER_MAX_JOBS",
        default_value_t = worker::DEFAULT_WARM_MAX_JOBS
    )]
    warm_worker_max_jobs: u32,
    /// A worker that holds more than this share of its jobs' memory limit
    /// after a job, in percent, is ended and not used again.
    #[arg(
        long,
        env = "CLOACINA_AGENT_WARM_WORKER_MAX_MEMORY_PERCENT",
        default_value_t = worker::DEFAULT_WARM_MAX_MEMORY_PERCENT
    )]
    warm_worker_max_memory_percent: u64,
    /// Replace the exact values of a task's own secrets by `***` in the output
    /// the agent logs and sends with the result. Only exact values: an encoded,
    /// cut or joined value, a secret the task fetched itself, and context
    /// values are not found. Default `true`.
    #[arg(
        long,
        env = "CLOACINA_AGENT_TASK_OUTPUT_MASKING",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    task_output_masking: bool,
    /// Override the host target triple the agent advertises (rarely needed —
    /// useful for testing the fail-closed target-triple check on a homogeneous
    /// host).
    #[arg(long)]
    target_triple_override: Option<String>,
    /// Directory used to cache fetched artifacts by digest. Defaults to
    /// `<TMPDIR>/cloacina-agent-cache`. Reuses cached cdylibs across work
    /// packets to skip the REST fetch on cache hit.
    #[arg(long, env = "CLOACINA_AGENT_CACHE_DIR")]
    cache_dir: Option<std::path::PathBuf>,
    /// The largest size, in bytes, that a package archive may unpack to. The
    /// agent refuses to load a package or a provider archive that unpacks to
    /// more. Default: 524288000 (500 MiB). The limits of 10,000 entries and of
    /// 10 times the archive size stay.
    #[arg(
        long,
        env = "CLOACINA_MAX_UNPACKED_BYTES",
        default_value_t = cloacina::cloacina_workflow_plugin::unpack_limit::DEFAULT_MAX_UNPACKED_BYTES
    )]
    max_unpacked_bytes: u64,
    /// Format of the agent's log lines on stdout: `text`, or `json` (one JSON
    /// object per line, for a log stack). In `json`, a line written while a
    /// task runs has the task's ids under `span`.
    #[arg(long, env = "CLOACINA_AGENT_LOG_FORMAT", default_value_t)]
    log_format: cloacina::task_logs::LogFormat,
    /// A PEM file of CA certificates that the outbound HTTPS calls
    /// (`wasi:http`) of WASM plugins trust in addition to the public roots:
    /// for an internal service whose certificate a private CA signs. The
    /// agent's workers get it too. The file is read once at start; a file
    /// that is missing, empty or holds a certificate that is not valid stops
    /// the start. It grants no egress. Not the CA of the server connection:
    /// that is `--ca-file`.
    #[arg(long, env = "CLOACINA_EXTRA_CA_BUNDLE", value_name = "PATH")]
    extra_ca_bundle: Option<std::path::PathBuf>,
}

/// The environment variable the agent's key may arrive in.
const API_KEY_ENV: &str = "CLOACINA_API_KEY";

/// Takes the agent's key out of the process environment (CLOACINA-T-1033).
///
/// The code of an inline task runs inside the agent process. So that task can
/// read anything left in the environment (`std::env`, Python's
/// `os.environ`). On Unix, the function first writes over the value where it
/// lies. `/proc/<pid>/environ` shows the environment block of the start, and
/// `remove_var` only drops the pointer to it.
///
/// # Safety
///
/// No other thread may read or write the environment while this runs. `main`
/// calls it before the tokio runtime, the logger and the Python interpreter
/// exist, so the process has one thread.
unsafe fn remove_api_key_from_env() {
    #[cfg(unix)]
    {
        let name = std::ffi::CString::new(API_KEY_ENV).expect("no NUL in the name");
        // SAFETY: single-threaded (see above). `getenv` returns a pointer to
        // the NUL-terminated value inside the environment block, which is
        // writable memory of this process; the write stays inside the value.
        unsafe {
            let value = libc::getenv(name.as_ptr());
            if !value.is_null() {
                std::ptr::write_bytes(value, 0, libc::strlen(value));
            }
        }
    }
    // SAFETY: single-threaded (see above).
    unsafe { std::env::remove_var(API_KEY_ENV) };
}

/// Reads the key from `CLOACINA_API_KEY` one time, then takes it out of the
/// environment (CLOACINA-T-1033). Empty when the variable is missing.
///
/// # Safety
///
/// As for [`remove_api_key_from_env`]: the process has one thread.
unsafe fn take_api_key_from_env() -> String {
    let key = std::env::var(API_KEY_ENV).unwrap_or_default();
    // SAFETY: the caller's guarantee.
    unsafe { remove_api_key_from_env() };
    key
}

/// Chooses where the key comes from: `CLOACINA_API_KEY`, or the file that
/// `--api-key-file` / `CLOACINA_API_KEY_FILE` names. The agent does not
/// delete the file: a restart of the agent reads it again. The agent refuses
/// `--api-key` (CLOACINA-T-1256).
fn resolve_api_key(args: &mut Args) -> Result<()> {
    if args.api_key_flag.is_some() {
        bail!(
            "--api-key is refused: a key on the command line can be read by any process of the \
             host, a task of this agent too. Set {API_KEY_ENV}, or name a file with \
             --api-key-file / CLOACINA_API_KEY_FILE"
        );
    }
    match (&args.api_key_file, args.api_key.is_empty()) {
        (Some(_), false) => bail!(
            "give the API key one way: --api-key-file / CLOACINA_API_KEY_FILE, or \
             CLOACINA_API_KEY"
        ),
        (Some(path), true) => {
            let key = std::fs::read_to_string(path)
                .with_context(|| format!("read the API key file {:?}", path))?;
            let key = key.trim();
            if key.is_empty() {
                bail!("the API key file {:?} is empty", path);
            }
            args.api_key = key.to_string();
        }
        (None, false) => {}
        (None, true) => bail!(
            "no API key: set CLOACINA_API_KEY, or name a file with --api-key-file / \
             CLOACINA_API_KEY_FILE"
        ),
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
fn guard_agent_process() -> Result<()> {
    worker::refuse_same_user_access().context("make the agent non-dumpable")?;
    worker::refuse_privilege_gain().context("set no_new_privs in the agent")?;
    Ok(())
}

fn main() -> Result<()> {
    // CLOACINA-T-1028: the agent starts itself as `cloacina-agent __worker`
    // to run one task. A worker takes no flags; its job comes on stdin.
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(worker::WORKER_ARG)) {
        worker::worker_main();
    }

    // `cloacina-agent emit-flags`: print the flag reference as JSON and exit.
    // Checked before the arguments are parsed: it needs no server URL. `angreal
    // docs flags` writes the reference pages of the docs from it.
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(cloacina::flag_reference::EMIT_FLAGS))
    {
        use clap::CommandFactory as _;
        cloacina::flag_reference::print_flag_reference(&Args::command());
        return Ok(());
    }

    // First, before the agent reads its key: the agent's own guards.
    #[cfg(target_os = "linux")]
    guard_agent_process()?;

    // Before anything else, while this is the only thread: read the key and
    // take it out of the environment (CLOACINA-T-1033).
    let mut args = Args::parse();
    // SAFETY: no thread has been started yet.
    args.api_key = unsafe { take_api_key_from_env() };
    resolve_api_key(&mut args)?;
    cloacina::cloacina_workflow_plugin::unpack_limit::set_max_unpacked_bytes(
        args.max_unpacked_bytes,
    )
    .map_err(|e| anyhow::anyhow!(e))?;

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build the tokio runtime")?
        .block_on(async_main(args))
}

async fn async_main(args: Args) -> Result<()> {
    // rustls has both ring and aws-lc-rs compiled in; without a process
    // default, a wss:// connect panics choosing one.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    match args.log_format {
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
    info!(
        "no_new_privs is not available on this system: a program the agent or a task starts \
         can gain privileges through a setuid or setgid bit"
    );

    if let Err(e) = run(args).await {
        error!(error = ?e, "agent exited with error");
        std::process::exit(1);
    }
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
mod log_format_tests {
    use super::*;
    use cloacina::task_logs::LogFormat;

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

    fn parse(extra: &[&str]) -> Result<Args, clap::Error> {
        let mut argv = vec!["cloacina-agent", "--server", "http://localhost:8080"];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv)
    }

    #[test]
    fn the_log_format_is_text_unless_json_is_asked_for() {
        assert_eq!(parse(&[]).unwrap().log_format, LogFormat::Text);
        assert_eq!(
            parse(&["--log-format", "json"]).unwrap().log_format,
            LogFormat::Json
        );
        assert!(parse(&["--log-format", "yaml"]).is_err());
    }

    /// CLOACINA-T-1291: the server sends a pool's warm worker idle time in
    /// this variable (both actuators); the agent must read it.
    #[test]
    fn the_warm_worker_idle_time_is_read_from_the_variable_the_server_sets() {
        use clap::CommandFactory;
        let command = Args::command();
        let arg = command
            .get_arguments()
            .find(|a| a.get_id() == "warm_worker_idle_seconds")
            .expect("the flag exists");
        assert_eq!(
            arg.get_env(),
            Some(std::ffi::OsStr::new(
                "CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS"
            ))
        );
    }

    #[test]
    fn warm_workers_default_to_the_slots_and_zero_turns_them_off() {
        let warm = warm_config(&parse(&["--max-concurrency", "6"]).unwrap());
        assert_eq!(warm.max_idle, 6);
        assert_eq!(warm.idle_timeout, Duration::from_secs(60));
        assert_eq!(warm.max_jobs, 100);
        assert_eq!(warm.max_memory_percent, 50);
        let off = warm_config(&parse(&["--warm-workers", "0"]).unwrap());
        assert_eq!(off.max_idle, 0);
        let set = warm_config(
            &parse(&[
                "--warm-workers",
                "2",
                "--warm-worker-idle-seconds",
                "5",
                "--warm-worker-max-jobs",
                "10",
                "--warm-worker-max-memory-percent",
                "75",
            ])
            .unwrap(),
        );
        assert_eq!(
            (
                set.max_idle,
                set.idle_timeout,
                set.max_jobs,
                set.max_memory_percent
            ),
            (2, Duration::from_secs(5), 10, 75)
        );
    }

    /// CLOACINA-T-1069: `--ca-file` is optional and names a path.
    #[test]
    fn the_ca_file_is_optional() {
        assert_eq!(parse(&[]).unwrap().ca_file, None);
        assert_eq!(
            parse(&["--ca-file", "/etc/cloacina/ca/ca.crt"])
                .unwrap()
                .ca_file,
            Some(std::path::PathBuf::from("/etc/cloacina/ca/ca.crt"))
        );
    }

    /// CLOACINA-T-1398: `--extra-ca-bundle` is optional and names a path.
    /// The agent reads it from the variable that the chart and the actuator
    /// set.
    #[test]
    fn the_extra_ca_bundle_is_optional_and_read_from_its_variable() {
        use clap::CommandFactory;
        assert_eq!(parse(&[]).unwrap().extra_ca_bundle, None);
        assert_eq!(
            parse(&["--extra-ca-bundle", "/etc/cloacina/extra-ca/ca-bundle.pem"])
                .unwrap()
                .extra_ca_bundle,
            Some(std::path::PathBuf::from(
                "/etc/cloacina/extra-ca/ca-bundle.pem"
            ))
        );
        let command = Args::command();
        let arg = command
            .get_arguments()
            .find(|a| a.get_id() == "extra_ca_bundle")
            .expect("the flag exists");
        assert_eq!(
            arg.get_env(),
            Some(std::ffi::OsStr::new(
                cloacina::registry::loader::extra_ca::EXTRA_CA_BUNDLE_ENV
            ))
        );
    }
}

/// Backoff bounds for the reconnect loop.
const RECONNECT_BACKOFF_MIN: Duration = Duration::from_secs(1);
const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How long the agent waits before it registers again after the server
/// refused its release (CLOACINA-T-1086). The agent does not exit: an
/// operator can upgrade the server while the agent waits.
const VERSION_REFUSED_RETRY: Duration = Duration::from_secs(60);

/// A register that the server answered with an error, with the server's
/// code and message (CLOACINA-T-1086). Before, the agent dropped the body,
/// and the log had only the status.
#[derive(Debug)]
struct RegisterRefused {
    status: reqwest::StatusCode,
    code: Option<String>,
    message: String,
}

impl std::fmt::Display for RegisterRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the server refused the register ({}, {}): {}",
            self.status.as_u16(),
            self.code.as_deref().unwrap_or("no code"),
            self.message
        )
    }
}

impl std::error::Error for RegisterRefused {}

impl RegisterRefused {
    /// Reads the error body of the server (`{"error": …, "code": …}`). The
    /// function keeps a body of another shape as text.
    fn from_body(status: reqwest::StatusCode, body: &str) -> Self {
        let json: Option<serde_json::Value> = serde_json::from_str(body).ok();
        let field = |name: &str| {
            json.as_ref()
                .and_then(|v| v.get(name))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        Self {
            status,
            code: field("code"),
            message: field("error").unwrap_or_else(|| body.trim().to_string()),
        }
    }

    fn is_version_refusal(&self) -> bool {
        self.code.as_deref() == Some(cloacina::fleet::version::AGENT_VERSION_UNSUPPORTED)
    }
}

/// Whether a session error is the server's refusal of this agent's release.
fn is_version_refusal(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<RegisterRefused>()
            .is_some_and(RegisterRefused::is_version_refusal)
    })
}

/// The totals the agent reports at registration (CLOACINA-T-1027): CPU in
/// millicores and memory in bytes, from `--cpu` and `--memory`. A flag that
/// is missing or empty (an env var with no value) reports none. A value that
/// is not a Kubernetes quantity above zero stops the agent at start.
fn agent_totals(cpu: Option<&str>, memory: Option<&str>) -> Result<(Option<u64>, Option<u64>)> {
    fn set(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|v| !v.is_empty())
    }
    let cpu_millis = set(cpu)
        .map(cloacina::fleet::parse_cpu_millis)
        .transpose()
        .map_err(|e| anyhow::anyhow!("--cpu / CLOACINA_AGENT_CPU: {e}"))?;
    let memory_bytes = set(memory)
        .map(cloacina::fleet::parse_memory_bytes)
        .transpose()
        .map_err(|e| anyhow::anyhow!("--memory / CLOACINA_AGENT_MEMORY: {e}"))?;
    Ok((cpu_millis, memory_bytes))
}

/// The agent's own share of its memory, from `--reserved-memory`
/// (CLOACINA-T-1028): a Kubernetes quantity, or `0` for none.
fn reserved_memory(raw: &str) -> Result<u64> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "0" {
        return Ok(0);
    }
    cloacina::fleet::parse_memory_bytes(raw)
        .map_err(|e| anyhow::anyhow!("--reserved-memory / CLOACINA_AGENT_RESERVED_MEMORY: {e}"))
}

/// What the agent offers to tasks: its memory less its own share. An agent
/// whose share is all of its memory cannot run a task and does not start.
fn offered_memory(total: Option<u64>, reserved: u64) -> Result<Option<u64>> {
    match total {
        None => Ok(None),
        Some(total) if total > reserved => Ok(Some(total - reserved)),
        Some(total) => bail!(
            "the agent's memory ({}) is not above its own share ({}): raise --memory / \
             CLOACINA_AGENT_MEMORY or lower --reserved-memory / CLOACINA_AGENT_RESERVED_MEMORY",
            memory::format_bytes(total),
            memory::format_bytes(reserved)
        ),
    }
}

/// Chooses how this agent holds its workers (CLOACINA-T-1028), and says it in
/// the log one time.
fn worker_settings_from(
    args: &Args,
    cache_dir: &std::path::Path,
) -> Result<worker::WorkerSettings> {
    let (_, memory_flag) = agent_totals(args.cpu.as_deref(), args.memory.as_deref())?;
    let reserved = reserved_memory(&args.reserved_memory)?;
    offered_memory(memory_flag, reserved)?;
    let agent_memory = memory::AgentMemory::detect(memory_flag);
    // The task limits come from `--memory`, or from the agent's own cgroup
    // when the flag is not given. A cgroup limit at or under the agent's own
    // share leaves nothing to divide: no default limit then.
    let offered = agent_memory
        .total()
        .and_then(|total| total.checked_sub(reserved))
        .filter(|offered| *offered > 0);
    let default_memory_limit = worker::default_memory_share(offered, args.max_concurrency);
    let child_cgroups = memory::probe_child_cgroup();
    let warm = warm_config(args);
    info!(
        warm_workers = warm.max_idle,
        warm_worker_idle_s = warm.idle_timeout.as_secs(),
        warm_worker_max_jobs = warm.max_jobs,
        warm_worker_max_memory_percent = warm.max_memory_percent,
        "warm workers"
    );
    info!(
        agent_memory = ?agent_memory.total().map(memory::format_bytes),
        reserved = %memory::format_bytes(reserved),
        default_task_memory_limit = ?default_memory_limit.map(memory::format_bytes),
        memory_check_interval_ms = memory::CHECK_INTERVAL.as_millis() as u64,
        address_space_factor = args.task_address_space_factor,
        child_cgroups = %match &child_cgroups {
            Ok(()) => "can be created (not used: the watchdog holds the limits)".to_string(),
            Err(why) => format!("cannot be created ({why}); the watchdog holds the limits"),
        },
        "tasks run in worker processes"
    );
    // CLOACINA-T-1398: a worker loads WASM plugins too. It keeps the agent's
    // environment, but the bundle may have come from the flag: its path goes
    // by name.
    let env = cloacina::registry::loader::extra_ca::child_env_value()
        .map(|path| {
            vec![(
                cloacina::registry::loader::extra_ca::EXTRA_CA_BUNDLE_ENV.to_string(),
                path.to_string_lossy().into_owned(),
            )]
        })
        .unwrap_or_default();
    Ok(worker::WorkerSettings {
        env,
        watchdog: memory::Watchdog::new(agent_memory),
        default_memory_limit,
        address_space_factor: args.task_address_space_factor,
        log_format: args.log_format,
        max_unpacked_bytes: args.max_unpacked_bytes,
        warm: worker::WarmPool::new(warm),
        mask_task_output: args.task_output_masking,
        // Agents on one host can share a cache directory: each has its own
        // worker directories.
        ..worker::WorkerSettings::unlimited(cache_dir.join(format!("work-{}", std::process::id())))
    })
}

/// How this agent keeps warm workers (CLOACINA-T-1126), from its flags.
fn warm_config(args: &Args) -> worker::WarmConfig {
    worker::WarmConfig {
        max_idle: args
            .warm_workers
            .unwrap_or(args.max_concurrency.max(1) as usize),
        idle_timeout: Duration::from_secs(args.warm_worker_idle_seconds),
        max_jobs: args.warm_worker_max_jobs,
        max_memory_percent: args.warm_worker_max_memory_percent,
    }
}

async fn run(args: Args) -> Result<()> {
    // CLOACINA-T-1027: a bad total stops the start, before any connection.
    agent_totals(args.cpu.as_deref(), args.memory.as_deref())?;
    let server_base = args.server.trim_end_matches('/').to_string();
    // CLOACINA-T-1069: a CA file that cannot be used stops the start.
    let extra_roots = tls::ExtraRoots::load(args.ca_file.as_deref())?;
    if !extra_roots.is_empty() {
        info!(
            ca_file = ?args.ca_file,
            certificates = extra_roots.len(),
            "trusting the CA file in addition to the system roots"
        );
    }
    let http = extra_roots.http_client()?;
    let ws_connector = extra_roots.ws_connector();

    // CLOACINA-T-1398: the extra CA bundle of WASM plugins, for tasks that
    // run in this process and, by its path, for the workers. A bundle that
    // cannot be used stops the start.
    if let Some(bundle) =
        cloacina::registry::loader::extra_ca::install_from_path(args.extra_ca_bundle.as_deref())
            .map_err(|e| anyhow::anyhow!("--extra-ca-bundle / CLOACINA_EXTRA_CA_BUNDLE: {e}"))?
    {
        info!(
            extra_ca_bundle = ?bundle.path(),
            certificates = bundle.len(),
            "WASM plugins trust the extra CA bundle for wasi:http"
        );
    }

    // Install the PyO3 Python runtime so the agent can load Python-packaged
    // workflows (not just Rust cdylibs). Idempotent. (CLOACINA-T-0716)
    cloacina_python::install();

    let target_triple = args
        .target_triple_override
        .clone()
        .unwrap_or_else(host_target_triple);

    let cache_dir = args
        .cache_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("cloacina-agent-cache"));
    std::fs::create_dir_all(&cache_dir)
        .with_context(|| format!("create cache dir {:?}", cache_dir))?;
    info!(cache_dir = ?cache_dir, "artifact cache directory");
    // CLOACINA-T-1028: how workers are started and held. A bad setting stops
    // the start. Worker directories that an agent with this process id left
    // behind (a container that started again) are removed.
    let settings = worker_settings_from(&args, &cache_dir)?;
    let _ = std::fs::remove_dir_all(&settings.work_root);
    worker::install_settings(settings);
    let cache_dir = Arc::new(cache_dir);

    // Process-wide in-flight counter — survives across reconnect sessions so a
    // task still running when the WS drops is still counted on reconnect.
    let in_flight = Arc::new(AtomicU32::new(0));

    // CLOACINA-T-1029: on SIGTERM the agent drains and exits. The reconnect
    // loop below keeps running meanwhile, so reports and acks still go out.
    drain::spawn_on_sigterm(in_flight.clone(), Duration::from_secs(args.drain_seconds));

    // CLOACINA-T-0861 / D-5 — process-wide one-time ephemeral key pool. Shared
    // across reconnect sessions and per-packet workers: a task still unwrapping
    // secrets when the WS drops must keep the private key it needs, and each
    // register/replenish mints fresh keys into this same pool.
    let key_pool = Arc::new(AsyncMutex::new(AgentKeyPool::new()));

    // ── Reconnect loop ─────────────────────────────────────────────
    // A WS drop (or a server restart, which also forgets our registration) must
    // NOT take the agent down — it re-registers and reconnects with capped
    // exponential backoff. A session that actually connected resets the backoff;
    // repeated failures (server still down) back off up to RECONNECT_BACKOFF_MAX.
    //
    // CLOACINA-T-1050: the agent keeps one id for the life of the process. The
    // first register gets it (the `--agent-id` given, or one the server
    // assigns); every later session registers with it again. The server takes
    // a result only from a registered agent, so a task that is still running
    // when the socket drops must report under an id that stays registered.
    let mut session_agent_id: Option<String> = args.agent_id.clone();
    let mut backoff = RECONNECT_BACKOFF_MIN;
    loop {
        match connect_and_serve(
            &args,
            &mut session_agent_id,
            &http,
            ws_connector.clone(),
            &server_base,
            &target_triple,
            in_flight.clone(),
            cache_dir.clone(),
            key_pool.clone(),
        )
        .await
        {
            Ok(()) => {
                // We had a live session that then ended — reconnect promptly.
                info!("substrate WS session ended — reconnecting");
                backoff = RECONNECT_BACKOFF_MIN;
                tokio::time::sleep(RECONNECT_BACKOFF_MIN).await;
            }
            // CLOACINA-T-1176: the server lost the session (the heartbeat
            // logged why). Register again with the backoff. It starts again
            // from the minimum when the server took a heartbeat of the lost
            // session; a 404 on every heartbeat (a proxy, a wrong URL) makes
            // it grow.
            Err(e) if session_lost(&e).is_some() => {
                if session_lost(&e).is_some_and(|lost| lost.taken_before) {
                    backoff = RECONNECT_BACKOFF_MIN;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
            }
            // CLOACINA-T-1086: the server does not accept this agent's
            // release. Its message names both releases. Try again slowly.
            Err(e) if is_version_refusal(&e) => {
                error!(
                    error = %format!("{e:#}"),
                    retry_seconds = VERSION_REFUSED_RETRY.as_secs(),
                    agent_version = cloacina::fleet::version::RELEASE,
                    "the server refused this agent's release; registering again later"
                );
                tokio::time::sleep(VERSION_REFUSED_RETRY).await;
            }
            Err(e) => {
                // `{:#}`: the whole chain, so the server's message is in the
                // log (CLOACINA-T-1086).
                warn!(
                    error = %format!("{e:#}"),
                    backoff_seconds = backoff.as_secs(),
                    "agent session failed to establish — backing off before retry"
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
            }
        }
    }
}

/// One session: register, connect, serve. Returns `Ok(())` when a live WS
/// session ends, and the caller connects again at once. Returns
/// [`SessionLost`] when a heartbeat finds that the server no longer knows the
/// session (CLOACINA-T-1176). Returns `Err` when the function cannot make the
/// session, and the caller backs off. The function aborts the heartbeat task
/// of the session on each exit path, so the task never outlives its
/// registration.
#[allow(clippy::too_many_arguments)]
async fn connect_and_serve(
    args: &Args,
    session_agent_id: &mut Option<String>,
    http: &reqwest::Client,
    ws_connector: Option<tokio_tungstenite::Connector>,
    server_base: &str,
    target_triple: &str,
    in_flight: Arc<AtomicU32>,
    cache_dir: Arc<std::path::PathBuf>,
    key_pool: Arc<AsyncMutex<AgentKeyPool>>,
) -> Result<()> {
    // ── 0. CLOACINA-T-0861 / D-5 — mint a fresh batch of one-time ephemeral keys
    //       for this registration and advertise their PUBLIC halves as a pool. The
    //       private halves stay in `key_pool` (shared across workers + reconnects);
    //       the server consumes one key per secret-bearing dispatch and stamps its
    //       `key_id` on the WorkPacket. A leaked key exposes at most ONE execution.
    //       CLOACINA-T-1172: a register replaces the server's pool, so the
    //       keys of an earlier session are dropped past the cap.
    let ephemeral_key_pool: Vec<EphemeralKeyEntry> = {
        let mut pool = key_pool.lock().await;
        let fresh = pool.mint(KEY_POOL_TARGET);
        pool.keep_newest(KEY_POOL_MAX_HELD);
        fresh
    };

    // ── 1. Register (each session — the server may have restarted and
    //       forgotten us). The id is the one of the earlier sessions of this
    //       process, if there was one: the server lets the key that holds an
    //       agent id register it again.
    // CLOACINA-T-1021: the agent's pool is registered as the capability
    // `pool:<name>`. With no pool the server counts the agent in `default`.
    let mut capabilities = args.capabilities.clone();
    if let Some(pool) = args.pool.as_deref().filter(|p| !p.is_empty()) {
        capabilities.push(format!("pool:{pool}"));
    }
    // CLOACINA-T-1077: this agent runs poll packets. The server sends a poll
    // only to an agent that says so.
    if !capabilities.iter().any(|c| c == POLL_JOB_CAPABILITY) {
        capabilities.push(POLL_JOB_CAPABILITY.to_string());
    }
    // CLOACINA-T-1318: and reactors, each in a worker process of its own.
    if cfg!(unix)
        && !capabilities
            .iter()
            .any(|c| c == cloacina::fleet::REACTOR_JOB_CAPABILITY)
    {
        capabilities.push(cloacina::fleet::REACTOR_JOB_CAPABILITY.to_string());
    }
    // CLOACINA-T-1027: the agent's total CPU and memory, when it was given
    // them. The server places tasks by their requests against these.
    // CLOACINA-T-1028: the memory it reports is what it offers to tasks, its
    // total less its own share.
    let (cpu_millis, memory_total) = agent_totals(args.cpu.as_deref(), args.memory.as_deref())?;
    let memory_bytes = offered_memory(memory_total, reserved_memory(&args.reserved_memory)?)?;
    let register_resp = match register(
        http,
        server_base,
        &args.api_key,
        session_agent_id,
        args.max_concurrency,
        target_triple,
        &capabilities,
        ephemeral_key_pool,
        cpu_millis,
        memory_bytes,
    )
    .await
    {
        Ok(resp) => resp,
        Err(e) => {
            // 409: another key holds the id now (the row of this agent was
            // removed while it was away, and the id was registered again).
            // An id the server assigned is dropped, and the next try gets a
            // new one. An id the operator chose is kept: the operator decides.
            if args.agent_id.is_none() && is_agent_id_taken(&e) {
                *session_agent_id = None;
            }
            return Err(e).context("agent register failed");
        }
    };
    let agent_id = register_resp.agent_id.clone();
    *session_agent_id = Some(agent_id.clone());
    info!(
        agent_id = %agent_id,
        target_triple = %target_triple,
        max_concurrency = args.max_concurrency,
        cpu_millis = ?cpu_millis,
        memory_bytes = ?memory_bytes,
        heartbeat_interval_seconds = register_resp.heartbeat_interval_seconds,
        "agent registered with server"
    );
    // CLOACINA-T-1083: when the key expires, and a warning before it.
    let expiry_warning = log_key_expiry(register_resp.key_expires_at.as_deref());

    // ── 2. Spawn the heartbeat task for THIS session. It also carries the D-5
    //       key-pool top-up: each heartbeat response may ask the agent to
    //       replenish, and the loop proactively tops up when the local pool runs
    //       low.
    let mut heartbeat = spawn_heartbeat_loop(
        http.clone(),
        server_base.to_string(),
        args.api_key.clone(),
        agent_id.clone(),
        args.max_concurrency,
        in_flight.clone(),
        Duration::from_secs(register_resp.heartbeat_interval_seconds.max(1) as u64),
        key_pool.clone(),
    );

    // ── 3+4. Mint a ticket, connect, and serve. Bundled so the heartbeat is
    //         aborted on any early exit (mint/connect failure or loop end).
    let session = async {
        let ticket = mint_ws_ticket(http, server_base, &args.api_key)
            .await
            .context("mint WS ticket")?;
        let ws_url = ws_url_for(server_base, &agent_id, &ticket)?;
        info!(ws_url = %without_query(&ws_url), "connecting to substrate delivery WS");
        // With `--ca-file` the connector trusts that CA too (CLOACINA-T-1069).
        let (stream, _resp) =
            tokio_tungstenite::connect_async_tls_with_config(&ws_url, None, false, ws_connector)
                .await
                .with_context(|| format!("WS connect to {}", without_query(&ws_url)))?;
        info!(agent_id = %agent_id, "substrate WS connected");
        receive_loop(
            stream,
            http.clone(),
            server_base.to_string(),
            args.api_key.clone(),
            agent_id.clone(),
            target_triple.to_string(),
            args.max_concurrency,
            in_flight.clone(),
            cache_dir.clone(),
            key_pool.clone(),
        )
        .await
    };

    // CLOACINA-T-1176: the session also ends when the heartbeat finds that
    // the server lost it. The socket can stay open then (its replica keeps
    // it), so the socket alone would never end the session.
    let session = tokio::select! {
        result = session => result,
        ended = &mut heartbeat => match ended {
            Ok(HeartbeatEnd::SessionLost { taken_before }) => {
                Err(anyhow::Error::new(SessionLost { taken_before }))
            }
            Err(e) => Err(anyhow!("heartbeat task ended: {e}")),
        },
    };

    heartbeat.abort();
    if let Some(task) = expiry_warning {
        task.abort();
    }
    session
}

/// Days before its key expires that an agent warns (CLOACINA-T-1083). The
/// Kubernetes actuator replaces its agents' keys at the same point by default.
const KEY_EXPIRY_WARNING_DAYS: i64 = 10;

/// What the agent logs about its key's expiry (CLOACINA-T-1083).
#[derive(Debug, PartialEq, Eq)]
enum KeyExpiryLog {
    /// The key does not expire, or the server did not say.
    None,
    /// The key expires at this time, after the end of the warning window.
    ExpiresAt(chrono::DateTime<chrono::Utc>),
    /// The key expires within the warning window.
    ExpiresSoon(chrono::DateTime<chrono::Utc>),
    /// The value from the server is not an RFC 3339 time.
    Unreadable(String),
}

fn key_expiry_log(raw: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> KeyExpiryLog {
    let Some(raw) = raw else {
        return KeyExpiryLog::None;
    };
    match chrono::DateTime::parse_from_rfc3339(raw) {
        Ok(at) => {
            let at = at.with_timezone(&chrono::Utc);
            if at - now < chrono::Duration::days(KEY_EXPIRY_WARNING_DAYS) {
                KeyExpiryLog::ExpiresSoon(at)
            } else {
                KeyExpiryLog::ExpiresAt(at)
            }
        }
        Err(_) => KeyExpiryLog::Unreadable(raw.to_string()),
    }
}

fn warn_key_expires_soon(at: chrono::DateTime<chrono::Utc>) {
    warn!(
        key_expires_at = %at.to_rfc3339(),
        "the agent's API key expires soon; after it the server refuses the agent \
         (401 key_expired). Give the agent a new key before then"
    );
}

/// Logs the key's expiry at register. When the expiry is after the warning
/// window, a task warns when the window starts. The caller aborts the task
/// when the session ends.
fn log_key_expiry(raw: Option<&str>) -> Option<tokio::task::JoinHandle<()>> {
    match key_expiry_log(raw, chrono::Utc::now()) {
        KeyExpiryLog::None => None,
        KeyExpiryLog::Unreadable(raw) => {
            warn!(key_expires_at = %raw, "the server gave a key expiry that is not an RFC 3339 time");
            None
        }
        KeyExpiryLog::ExpiresSoon(at) => {
            warn_key_expires_soon(at);
            None
        }
        KeyExpiryLog::ExpiresAt(at) => {
            info!(key_expires_at = %at.to_rfc3339(), "the agent's API key expires");
            let warn_at = at - chrono::Duration::days(KEY_EXPIRY_WARNING_DAYS);
            let wait = (warn_at - chrono::Utc::now()).to_std().unwrap_or_default();
            Some(tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                warn_key_expires_soon(at);
            }))
        }
    }
}

// ────────────────────────────────────────────────────────────────────
// HTTP helpers
// ────────────────────────────────────────────────────────────────────

/// Whether a register failed because another key holds the agent id (the
/// server answers 409, CLOACINA-T-1051).
fn is_agent_id_taken(err: &anyhow::Error) -> bool {
    err.downcast_ref::<RegisterRefused>()
        .is_some_and(|e| e.status == reqwest::StatusCode::CONFLICT)
}

#[allow(clippy::too_many_arguments)]
async fn register(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    agent_id: &Option<String>,
    max_concurrency: u32,
    target_triple: &str,
    capabilities: &[String],
    ephemeral_key_pool: Vec<EphemeralKeyEntry>,
    cpu_millis: Option<u64>,
    memory_bytes: Option<u64>,
) -> Result<AgentRegisterResponse> {
    let body = AgentRegisterRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: agent_id.clone(),
        max_concurrency,
        target_triple: target_triple.to_string(),
        capabilities: capabilities.to_vec(),
        // CLOACINA-T-0861 / D-5 — advertise the one-time key POOL. The private
        // halves stay in the process `key_pool` and never leave. The single-key
        // field is retired in favor of the pool.
        ephemeral_public_key: None,
        ephemeral_key_pool,
        cpu_millis,
        memory_bytes,
        // CLOACINA-T-1086: the server checks the release and matches work on
        // the plugin interface version.
        agent_version: Some(cloacina::fleet::version::RELEASE.to_string()),
        plugin_interface_version: Some(cloacina::fleet::PLUGIN_INTERFACE_VERSION),
    };
    let resp = http
        .post(format!("{}/v1/agent/register", server))
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        // Keep the server's code and message (CLOACINA-T-1086).
        let text = resp.text().await.unwrap_or_default();
        return Err(RegisterRefused::from_body(status, &text).into());
    }
    Ok(resp.json().await?)
}

async fn mint_ws_ticket(http: &reqwest::Client, server: &str, api_key: &str) -> Result<String> {
    let resp: serde_json::Value = http
        .post(format!("{}/v1/auth/ws-ticket", server))
        .bearer_auth(api_key)
        .json(&serde_json::json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    resp.get("ticket")
        .and_then(|t| t.as_str())
        .map(String::from)
        .ok_or_else(|| anyhow!("ws-ticket response missing `ticket`: {}", resp))
}

/// Why one POST of a report failed (CLOACINA-T-1015).
#[derive(Debug)]
enum PostError {
    /// The server will never accept this report: do not send it again.
    Permanent(String),
    /// The agent could not reach the server, or the server could not take
    /// the report now.
    Transient(String),
}

/// Whether a response status means "the server can never accept this
/// report". A 4xx is the server's answer to the report itself: a protocol
/// mismatch (400), a key of another tenant (403), a bad key (401). 408 and
/// 429 are the two 4xx that ask the client to come back.
fn is_permanent_status(status: reqwest::StatusCode) -> bool {
    status.is_client_error()
        && status != reqwest::StatusCode::REQUEST_TIMEOUT
        && status != reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// What the agent sends to the server about one packet: the result of its
/// work, or the news that it could not decode the packet.
trait PacketReport: Serialize {
    /// The route that takes it.
    const PATH: &'static str;
    /// What it is about, for the log.
    fn subject(&self) -> String;
}

impl PacketReport for AgentResultRequest {
    const PATH: &'static str = "/v1/agent/result";
    fn subject(&self) -> String {
        format!(
            "task {} ({})",
            self.task_execution_id,
            summarize_outcome(&self.outcome)
        )
    }
}

impl PacketReport for AgentUndecodableRequest {
    const PATH: &'static str = "/v1/agent/undecodable";
    fn subject(&self) -> String {
        format!("undecodable push {}", self.push_id)
    }
}

/// POSTs one report, one time, with a time limit on the whole request.
async fn post_result<R: PacketReport>(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    req: &R,
    attempt_timeout: Duration,
) -> std::result::Result<(), PostError> {
    let resp = http
        .post(format!("{}{}", server, R::PATH))
        .bearer_auth(api_key)
        .timeout(attempt_timeout)
        .json(req)
        .send()
        .await
        .map_err(|e| PostError::Transient(e.to_string()))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    let message = format!("HTTP {}: {}", status.as_u16(), short(&body));
    if is_permanent_status(status) {
        Err(PostError::Permanent(message))
    } else {
        Err(PostError::Transient(message))
    }
}

/// Why the heartbeat task of a session ended (CLOACINA-T-1176).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeartbeatEnd {
    /// The server answered 404: it has no row for this agent.
    SessionLost {
        /// The server took a heartbeat of this session before.
        taken_before: bool,
    },
}

/// The error of a session that the server lost (CLOACINA-T-1176).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionLost {
    /// The server took a heartbeat of this session before.
    taken_before: bool,
}

impl std::fmt::Display for SessionLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server does not know this agent's session")
    }
}

impl std::error::Error for SessionLost {}

fn session_lost(err: &anyhow::Error) -> Option<SessionLost> {
    err.downcast_ref::<SessionLost>().copied()
}

#[allow(clippy::too_many_arguments)]
fn spawn_heartbeat_loop(
    http: reqwest::Client,
    server: String,
    api_key: String,
    agent_id: String,
    max_concurrency: u32,
    in_flight: Arc<AtomicU32>,
    interval: Duration,
    key_pool: Arc<AsyncMutex<AgentKeyPool>>,
) -> tokio::task::JoinHandle<HeartbeatEnd> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let url = format!("{}/v1/agent/heartbeat", server);
        let mut taken_before = false;
        loop {
            ticker.tick().await;
            let n = in_flight.load(Ordering::SeqCst);
            // CLOACINA-T-1126: the worker counts since the last heartbeat the
            // server took; put back when this one is not taken.
            let warm = worker::settings().warm.clone();
            let body = AgentHeartbeatRequest {
                protocol_version: AGENT_PROTOCOL_VERSION,
                agent_id: agent_id.clone(),
                in_flight: n,
                // CLOACINA-T-1029: a stopping agent offers no slot.
                available_capacity: if drain::draining() {
                    0
                } else {
                    max_concurrency.saturating_sub(n)
                },
                in_flight_push_ids: push_registry().in_work_ids(),
                worker_counts: warm.take_counts(),
            };
            let sent = http
                .post(&url)
                .bearer_auth(&api_key)
                .json(&body)
                .send()
                .await;
            if !matches!(&sent, Ok(resp) if resp.status().is_success())
                && let Some(counts) = &body.worker_counts
            {
                warm.restore_counts(counts);
            }
            match sent {
                Ok(resp) if resp.status().is_success() => {
                    debug!(in_flight = n, "heartbeat ok");
                    taken_before = true;
                    // CLOACINA-T-0861 / D-5 — honor the server's replenish signal:
                    // it is what the shared pool lacks (CLOACINA-T-1172).
                    let requested = resp
                        .json::<AgentHeartbeatResponse>()
                        .await
                        .map(|r| r.replenish_keys as usize)
                        .unwrap_or(0);
                    if requested > 0 {
                        maybe_replenish_keys(
                            &http, &server, &api_key, &agent_id, &key_pool, requested,
                        )
                        .await;
                    }
                }
                // CLOACINA-T-1176: 404 is the server's answer for an agent it
                // has no row for (evicted by the liveness sweep, for example
                // after a Postgres outage). The session is lost: end it, so
                // the reconnect loop registers again. Another status (a 500
                // while Postgres is away) keeps the session.
                Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                    let text = resp.text().await.unwrap_or_default();
                    let code = serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(String::from));
                    warn!(
                        url = %url,
                        agent_id = %agent_id,
                        code = code.as_deref().unwrap_or("none"),
                        "heartbeat 404: the server does not know this agent's session; \
                         closing the session and registering again"
                    );
                    break HeartbeatEnd::SessionLost { taken_before };
                }
                Ok(resp) => warn!(status = %resp.status(), "heartbeat non-success"),
                Err(e) => warn!(error = %e, "heartbeat request failed"),
            }
        }
    })
}

/// CLOACINA-T-0861 / D-5: makes the new one-time keys that the server asked for
/// ([`keys_to_mint`]), and POSTs them to the server's key-pool top-up
/// endpoint. Then keeps at most [`KEY_POOL_MAX_HELD`] private keys
/// (CLOACINA-T-1172). Best-effort: after a failed top-up, the server asks
/// again on the next heartbeat.
async fn maybe_replenish_keys(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    agent_id: &str,
    key_pool: &Arc<AsyncMutex<AgentKeyPool>>,
    requested: usize,
) {
    let fresh: Vec<EphemeralKeyEntry> = {
        let mut pool = key_pool.lock().await;
        let n = keys_to_mint(requested);
        if n == 0 {
            return;
        }
        let fresh = pool.mint(n);
        let dropped = pool.keep_newest(KEY_POOL_MAX_HELD);
        if dropped > 0 {
            debug!(dropped, "dropped the oldest one-time keys past the cap");
        }
        fresh
    };
    let n = fresh.len();
    let body = AgentKeyReplenishRequest {
        protocol_version: AGENT_PROTOCOL_VERSION,
        agent_id: agent_id.to_string(),
        keys: fresh,
    };
    match http
        .post(format!("{}/v1/agent/keys", server))
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let accepted = resp
                .json::<AgentKeyReplenishResponse>()
                .await
                .map(|r| r.accepted)
                .unwrap_or(0);
            debug!(minted = n, accepted, "key pool replenished");
        }
        Ok(resp) => warn!(status = %resp.status(), "key replenish non-success"),
        Err(e) => warn!(error = %e, "key replenish request failed"),
    }
}

// ────────────────────────────────────────────────────────────────────
// WS loop + per-packet processing
// ────────────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn receive_loop<S>(
    mut stream: tokio_tungstenite::WebSocketStream<S>,
    http: reqwest::Client,
    server: String,
    api_key: String,
    agent_id: String,
    target_triple: String,
    max_concurrency: u32,
    in_flight: Arc<AtomicU32>,
    cache_dir: Arc<std::path::PathBuf>,
    key_pool: Arc<AsyncMutex<AgentKeyPool>>,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    // mpsc so per-packet tasks send acks back to the single WS sender without
    // contending for a mutex on the stream sink.
    let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<Message>();
    // CLOACINA-T-1319: the reactors this agent runs send their checkpoints
    // on this socket while it is open.
    let _socket = reactor::SocketGuard::open(ack_tx.clone());

    loop {
        tokio::select! {
            // Outgoing acks from per-packet tasks.
            ack = ack_rx.recv() => match ack {
                Some(msg) => {
                    if let Err(e) = stream.send(msg).await {
                        warn!(error = %e, "WS send failed");
                        break;
                    }
                }
                None => break, // all senders dropped (shouldn't happen while we hold one)
            },

            // Incoming frames from the server.
            msg = stream.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    if let Err(e) = handle_text_frame(
                        text.to_string(),
                        &http,
                        &server,
                        &api_key,
                        &agent_id,
                        &target_triple,
                        &in_flight,
                        max_concurrency,
                        &ack_tx,
                        &cache_dir,
                        &key_pool,
                    ).await {
                        warn!(error = ?e, "frame handling error");
                    }
                }
                Some(Ok(Message::Close(_))) | None => {
                    info!("substrate WS closed by server");
                    break;
                }
                Some(Ok(_)) => {}, // ping/pong/binary — substrate uses text frames
                Some(Err(e)) => {
                    warn!(error = %e, "WS recv error");
                    break;
                }
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_text_frame(
    text: String,
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    agent_id: &str,
    target_triple: &str,
    in_flight: &Arc<AtomicU32>,
    max_concurrency: u32,
    ack_tx: &mpsc::UnboundedSender<Message>,
    cache_dir: &Arc<std::path::PathBuf>,
    key_pool: &Arc<AsyncMutex<AgentKeyPool>>,
) -> Result<()> {
    let env: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("envelope JSON parse: {}", truncate(&text, 256)))?;
    let envelope_type = env.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match envelope_type {
        "welcome" => {
            debug!("substrate welcome frame");
        }
        // CLOACINA-T-1319: the server's answer to a checkpoint of a reactor
        // this agent runs.
        "reactor_checkpoint_stored" | "reactor_checkpoint_refused" => {
            let reactor_name = env.get("reactor_name").and_then(|v| v.as_str());
            let epoch = env.get("epoch").and_then(|v| v.as_i64());
            if let (Some(reactor_name), Some(epoch)) = (reactor_name, epoch) {
                let answer = if envelope_type == "reactor_checkpoint_stored" {
                    reactor::CheckpointAnswer::Stored(
                        env.get("version").and_then(|v| v.as_u64()).unwrap_or(0),
                    )
                } else {
                    reactor::CheckpointAnswer::Refused
                };
                reactor::checkpoint_answer(reactor_name, epoch, answer);
            }
        }
        "push" => {
            let push_id = env
                .get("id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("push frame missing numeric `id`"))?;
            // CLOACINA-T-1011: one push id starts one worker. The server pushes
            // an unacked row again after a reconnect or a sweep.
            let state = push_registry().begin(push_id);
            match state {
                PushState::InWork => {
                    debug!(push_id, "push already in work; ignoring the re-push");
                    return Ok(());
                }
                PushState::Done => {
                    debug!(push_id, "push already done; acking again");
                    let _ = ack_tx.send(Message::Text(make_ack(push_id)?.into()));
                    return Ok(());
                }
                PushState::New => {}
            }
            let mut guard = PushGuard::new(push_id);
            let kind = env.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            // CLOACINA-T-1028: the server gave up on a dispatch. Stop its
            // worker, and ack the cancel. Nothing is reported: the server
            // waits for no result of that dispatch.
            if kind == CANCEL_PACKET_KIND {
                guard.hand_over();
                match decode_payload::<CancelPacket>(&env) {
                    Ok(cancel) => {
                        let stopped = worker::dispatch_registry().cancel(&cancel.dispatch_id);
                        info!(
                            push_id,
                            task_id = %cancel.task_execution_id,
                            dispatch_id = %cancel.dispatch_id,
                            reason = %cancel.reason,
                            stopped,
                            "the server cancelled a dispatch"
                        );
                    }
                    Err(e) => warn!(push_id, error = %format!("{e:#}"), "cannot decode a cancel"),
                }
                finish_and_ack(ack_tx, push_id);
                return Ok(());
            }
            // CLOACINA-T-1077: a poll of a poll trigger.
            if kind == POLL_PACKET_KIND {
                let packet = match poll::decode_poll_packet(&env).context("decode poll packet") {
                    Ok(packet) => packet,
                    Err(e) => {
                        guard.hand_over();
                        spawn_undecodable(
                            http.clone(),
                            server.to_string(),
                            api_key.to_string(),
                            agent_id.to_string(),
                            format!("{e:#}"),
                            ack_tx.clone(),
                            push_id,
                        );
                        return Ok(());
                    }
                };
                guard.hand_over();
                let cur = in_flight.load(Ordering::SeqCst);
                if cur >= max_concurrency || drain::draining() {
                    warn!(
                        in_flight = cur,
                        max_concurrency, "saturated or stopping; refusing poll"
                    );
                    spawn_poll_report(
                        http.clone(),
                        server.to_string(),
                        api_key.to_string(),
                        agent_id.to_string(),
                        packet,
                        None,
                        ack_tx.clone(),
                        push_id,
                    );
                    return Ok(());
                }
                spawn_poll_worker(
                    http.clone(),
                    server.to_string(),
                    api_key.to_string(),
                    agent_id.to_string(),
                    target_triple.to_string(),
                    packet,
                    in_flight.clone(),
                    ack_tx.clone(),
                    push_id,
                    cache_dir.clone(),
                    worker::settings(),
                );
                return Ok(());
            }
            // CLOACINA-T-1318: a reactor to run on this agent until the
            // server stops it. It holds one slot and its push stays in work.
            if kind == cloacina::fleet::REACTOR_PACKET_KIND {
                let packet = match decode_payload::<cloacina::fleet::ReactorStartPacket>(&env)
                    .context("decode reactor start packet")
                {
                    Ok(packet) => packet,
                    Err(e) => {
                        guard.hand_over();
                        spawn_undecodable(
                            http.clone(),
                            server.to_string(),
                            api_key.to_string(),
                            agent_id.to_string(),
                            format!("{e:#}"),
                            ack_tx.clone(),
                            push_id,
                        );
                        return Ok(());
                    }
                };
                let cur = in_flight.load(Ordering::SeqCst);
                if cur >= max_concurrency || drain::draining() {
                    // Not acked: the start stays open and is pushed again.
                    warn!(
                        in_flight = cur,
                        max_concurrency,
                        reactor = %packet.reactor_name,
                        "saturated or stopping; the reactor is not started now"
                    );
                    return Ok(());
                }
                guard.hand_over();
                reactor::spawn_reactor_runner(
                    http.clone(),
                    server.to_string(),
                    api_key.to_string(),
                    packet,
                    in_flight.clone(),
                    ack_tx.clone(),
                    push_id,
                    cache_dir.clone(),
                    worker::settings(),
                );
                return Ok(());
            }
            // CLOACINA-T-1321: a command (fire, pause, resume) for a reactor
            // this agent runs. Acked once the worker has it.
            if let Some(reactor_name) =
                kind.strip_prefix(cloacina::fleet::REACTOR_COMMAND_KIND_PREFIX)
            {
                let tenant = env.get("tenant_id").and_then(|v| v.as_str());
                match decode_payload::<cloacina::computation_graph::reactor::ReactorCommand>(&env) {
                    Ok(command) => {
                        if reactor::deliver_command(tenant, reactor_name, command) {
                            guard.hand_over();
                            finish_and_ack(ack_tx, push_id);
                        } else {
                            debug!(
                                reactor = %reactor_name,
                                push_id,
                                "a command for a reactor this agent does not run; not taken"
                            );
                        }
                    }
                    Err(e) => {
                        warn!(reactor = %reactor_name, push_id, "a command that does not decode is dropped: {e:#}");
                        guard.hand_over();
                        finish_and_ack(ack_tx, push_id);
                    }
                }
                return Ok(());
            }
            // CLOACINA-T-1320: an event for an accumulator of a reactor this
            // agent runs. Its push stays in work until the server has stored
            // a checkpoint that covers the event.
            if let Some(reactor_name) =
                kind.strip_prefix(cloacina::fleet::REACTOR_EVENT_KIND_PREFIX)
            {
                let tenant = env.get("tenant_id").and_then(|v| v.as_str());
                match decode_payload::<cloacina::fleet::ReactorEventPacket>(&env) {
                    Ok(event) => {
                        if reactor::deliver_event(
                            tenant,
                            reactor_name,
                            &event.accumulator,
                            &event.data,
                            push_id,
                        ) {
                            guard.hand_over();
                        } else {
                            // Not acked: the server sends it to the owner.
                            debug!(
                                reactor = %reactor_name,
                                push_id,
                                "an event for a reactor this agent does not run; not taken"
                            );
                        }
                    }
                    Err(e) => {
                        warn!(reactor = %reactor_name, push_id, "an event that does not decode is dropped: {e:#}");
                        guard.hand_over();
                        finish_and_ack(ack_tx, push_id);
                    }
                }
                return Ok(());
            }
            if kind != WORK_PACKET_KIND {
                warn!(kind = %kind, push_id, "non-work push received; acking + ignoring");
                guard.hand_over();
                finish_and_ack(ack_tx, push_id);
                return Ok(());
            }

            let packet = match decode_packet(&env).context("decode work packet") {
                Ok(packet) => packet,
                Err(e) => {
                    guard.hand_over();
                    spawn_undecodable(
                        http.clone(),
                        server.to_string(),
                        api_key.to_string(),
                        agent_id.to_string(),
                        format!("{e:#}"),
                        ack_tx.clone(),
                        push_id,
                    );
                    return Ok(());
                }
            };

            // Capacity check: if we're saturated, refuse with Shutdown-ish.
            // (v1: a real fleet would refuse via the substrate so the relay
            // re-pushes to a less-loaded peer; here we accept + refuse so
            // the contract is observable.)
            let cur = in_flight.load(Ordering::SeqCst);
            // CLOACINA-T-1029: a stopping agent refuses new work too.
            let stopping = drain::draining();
            if cur >= max_concurrency || stopping {
                warn!(
                    in_flight = cur,
                    max_concurrency, stopping, "saturated or stopping; refusing packet"
                );
                guard.hand_over();
                spawn_refusal(
                    http.clone(),
                    server.to_string(),
                    api_key.to_string(),
                    agent_id.to_string(),
                    packet,
                    RefusalReason::Shutdown,
                    if stopping {
                        drain::STOPPING.to_string()
                    } else {
                        "agent at max_concurrency".to_string()
                    },
                    ack_tx.clone(),
                    push_id,
                );
                return Ok(());
            }

            guard.hand_over();
            spawn_packet_worker(
                http.clone(),
                server.to_string(),
                api_key.to_string(),
                agent_id.to_string(),
                target_triple.to_string(),
                packet,
                in_flight.clone(),
                ack_tx.clone(),
                push_id,
                cache_dir.clone(),
                key_pool.clone(),
            );
        }
        other => {
            debug!(other, "ignoring unknown frame type");
        }
    }
    Ok(())
}

fn decode_packet(env: &serde_json::Value) -> Result<WorkPacket> {
    let b64 = env
        .get("payload_b64")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("push frame missing `payload_b64`"))?;
    let bytes = BASE64
        .decode(b64)
        .with_context(|| "decode base64 payload")?;
    serde_json::from_slice::<WorkPacket>(&bytes).with_context(|| "deserialize WorkPacket JSON")
}

/// The JSON payload of a push frame, as `T`.
fn decode_payload<T: serde::de::DeserializeOwned>(env: &serde_json::Value) -> Result<T> {
    let b64 = env
        .get("payload_b64")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("push frame missing `payload_b64`"))?;
    let bytes = BASE64
        .decode(b64)
        .with_context(|| "decode base64 payload")?;
    serde_json::from_slice::<T>(&bytes).with_context(|| "deserialize the payload JSON")
}

/// How many finished push ids the agent remembers, to ack a late re-push
/// again without running it.
const DONE_PUSH_MEMORY: usize = 4096;

/// What the agent knows about one push id (CLOACINA-T-1011).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushState {
    /// Not seen before: now marked as in work.
    New,
    /// A worker has this push in work. Do not start it again.
    InWork,
    /// This push finished, and the agent acked it. Ack it again, and do not
    /// run it.
    Done,
}

/// The push ids this agent has in work and the ones it finished lately.
///
/// Delivery is at-least-once (CLOACINA-A-0006, CLOACINA-A-0016): the server
/// pushes an outbox row again after a reconnect or a sweep. The agent acks a
/// row only when the work ends, so a long task sees its own packet again.
/// This registry makes the agent an idempotent recipient: one push id starts
/// one worker.
#[derive(Default)]
struct PushRegistry {
    in_work: std::collections::HashSet<i64>,
    done: std::collections::HashSet<i64>,
    done_order: std::collections::VecDeque<i64>,
}

impl PushRegistry {
    /// Record the arrival of a push. `New` marks the id as in work.
    fn begin(&mut self, id: i64) -> PushState {
        if self.in_work.contains(&id) {
            return PushState::InWork;
        }
        if self.done.contains(&id) {
            return PushState::Done;
        }
        self.in_work.insert(id);
        PushState::New
    }

    /// The work of this push ended and its ack is on the way.
    fn finish(&mut self, id: i64) {
        self.in_work.remove(&id);
        if self.done.insert(id) {
            self.done_order.push_back(id);
            while self.done_order.len() > DONE_PUSH_MEMORY {
                if let Some(old) = self.done_order.pop_front() {
                    self.done.remove(&old);
                }
            }
        }
    }

    /// The agent could not handle the push (a bad frame): forget it, so the
    /// agent handles a later push of the same id again.
    fn abandon(&mut self, id: i64) {
        self.in_work.remove(&id);
    }

    fn in_work_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.in_work.iter().copied().collect();
        ids.sort_unstable();
        ids
    }
}

/// Process-wide, so it outlives a WebSocket reconnect: the server pushes the
/// open rows again on each new connection.
fn push_registry() -> std::sync::MutexGuard<'static, PushRegistry> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<PushRegistry>> =
        std::sync::OnceLock::new();
    REGISTRY
        .get_or_init(|| std::sync::Mutex::new(PushRegistry::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Removes a push id from the registry when the frame handler fails before a
/// worker takes the push over.
struct PushGuard {
    id: i64,
    armed: bool,
}

impl PushGuard {
    fn new(id: i64) -> Self {
        Self { id, armed: true }
    }
    /// A worker (or an ack path) owns the push id now.
    fn hand_over(&mut self) {
        self.armed = false;
    }
}

impl Drop for PushGuard {
    fn drop(&mut self) {
        if self.armed {
            push_registry().abandon(self.id);
        }
    }
}

/// Mark the push as finished and queue its ack.
fn finish_and_ack(ack_tx: &mpsc::UnboundedSender<Message>, push_id: i64) {
    push_registry().finish(push_id);
    if let Ok(ack) = make_ack(push_id) {
        let _ = ack_tx.send(Message::Text(ack.into()));
    }
}

fn make_ack(id: i64) -> Result<String> {
    let v = serde_json::json!({
        "type": "ack",
        "protocol_version": cloacina::delivery::DELIVERY_PROTOCOL_VERSION,
        "id": id,
    });
    Ok(serde_json::to_string(&v)?)
}

/// Starts a tokio task that runs the packet ([`process_work_packet`]), POSTs
/// the result, and acks the push. The packet counts as in flight until then.
#[allow(clippy::too_many_arguments)]
fn spawn_packet_worker(
    http: reqwest::Client,
    server: String,
    api_key: String,
    agent_id: String,
    target_triple: String,
    packet: WorkPacket,
    in_flight: Arc<AtomicU32>,
    ack_tx: mpsc::UnboundedSender<Message>,
    push_id: i64,
    cache_dir: Arc<std::path::PathBuf>,
    key_pool: Arc<AsyncMutex<AgentKeyPool>>,
) {
    in_flight.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        let start = Instant::now();
        // CLOACINA-T-1028: this returns when the task's worker process has
        // exited (or, for an inline task, when its future ended). The slot
        // is counted free after that, below.
        let end = process_work_packet(
            &packet,
            &target_triple,
            &http,
            &server,
            &api_key,
            cache_dir.as_path(),
            &key_pool,
            &worker::settings(),
        )
        .await;
        let duration_ms = start.elapsed().as_millis() as u64;
        // CLOACINA-T-1091: the end of the attempt's output, when it ran in a
        // worker. Taken here whether a report goes or not.
        let output = output::take_output(&output::output_key(
            &packet.task_execution_id,
            packet.attempt,
            packet.dispatch_id.as_deref(),
        ));
        // CLOACINA-T-1029: a worker the agent stopped at the end of its drain
        // is reported as handed back.
        match drain::report_of(end, packet.dispatch_id.as_deref()) {
            Some(outcome) => {
                let req = AgentResultRequest {
                    protocol_version: AGENT_PROTOCOL_VERSION,
                    agent_id: agent_id.clone(),
                    task_execution_id: packet.task_execution_id.clone(),
                    attempt: packet.attempt,
                    dispatch_id: packet.dispatch_id.clone(),
                    duration_ms,
                    outcome,
                    output,
                };
                // CLOACINA-T-1015: the ack waits for the report (see
                // `report_outcome`).
                let server_gives_up_at = server_wait_end(start, packet.timeout_seconds);
                report_outcome(&http, &server, &api_key, &req, server_gives_up_at).await;
            }
            // The server gave up on this dispatch and waits for no report.
            None => debug!(
                task_id = %packet.task_execution_id,
                dispatch_id = ?packet.dispatch_id,
                "dispatch cancelled by the server; no report"
            ),
        }
        finish_and_ack(&ack_tx, push_id);
        in_flight.fetch_sub(1, Ordering::SeqCst);
    });
}

/// CLOACINA-T-1077: report a poll's outcome under its poll id and ack the
/// push. `None`: a refusal of a full agent; the poll did not run.
#[allow(clippy::too_many_arguments)]
fn spawn_poll_report(
    http: reqwest::Client,
    server: String,
    api_key: String,
    agent_id: String,
    packet: PollWorkPacket,
    outcome: Option<(cloacina::fleet::AgentOutcome, u64)>,
    ack_tx: mpsc::UnboundedSender<Message>,
    push_id: i64,
) {
    tokio::spawn(async move {
        let (outcome, duration_ms) = outcome.unwrap_or_else(|| {
            (
                cloacina::fleet::AgentOutcome::Refused {
                    reason: RefusalReason::Shutdown,
                    message: "agent at max_concurrency".to_string(),
                },
                0,
            )
        });
        let req = AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id,
            task_execution_id: packet.poll_id.clone(),
            attempt: 1,
            dispatch_id: None,
            duration_ms,
            outcome,
            output: None,
        };
        let server_gives_up_at = server_wait_end(Instant::now(), packet.timeout_seconds);
        report_outcome(&http, &server, &api_key, &req, server_gives_up_at).await;
        finish_and_ack(&ack_tx, push_id);
    });
}

/// CLOACINA-T-1077: runs one poll of a poll trigger and reports fire or skip.
/// A poll counts as one packet in flight while it runs. CLOACINA-T-1143: the
/// poll runs in a worker process. The slot is free again after the worker
/// exits or goes back to the warm pool.
#[allow(clippy::too_many_arguments)]
fn spawn_poll_worker(
    http: reqwest::Client,
    server: String,
    api_key: String,
    agent_id: String,
    target_triple: String,
    packet: PollWorkPacket,
    in_flight: Arc<AtomicU32>,
    ack_tx: mpsc::UnboundedSender<Message>,
    push_id: i64,
    cache_dir: Arc<std::path::PathBuf>,
    settings: Arc<worker::WorkerSettings>,
) {
    in_flight.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        let start = Instant::now();
        let end = process_poll_packet(
            &packet,
            &target_triple,
            &http,
            &server,
            &api_key,
            cache_dir.as_path(),
            &settings,
        )
        .await;
        let outcome = match end {
            Some(worker::PacketEnd::Report(outcome)) => Some(outcome),
            // The server sends no cancel for a poll; an id it named anyway
            // ends the poll with no report, as for a task.
            Some(worker::PacketEnd::Cancelled) => {
                debug!(poll_id = %packet.poll_id, "poll cancelled; no report");
                finish_and_ack(&ack_tx, push_id);
                in_flight.fetch_sub(1, Ordering::SeqCst);
                return;
            }
            None => None,
        };
        match outcome {
            Some(outcome) => {
                let duration_ms = start.elapsed().as_millis() as u64;
                debug!(
                    trigger = %packet.trigger_name,
                    poll_id = %packet.poll_id,
                    outcome = %summarize_outcome(&outcome),
                    duration_ms,
                    "poll ran"
                );
                spawn_poll_report(
                    http,
                    server,
                    api_key,
                    agent_id,
                    packet,
                    Some((outcome, duration_ms)),
                    ack_tx,
                    push_id,
                );
            }
            None => {
                info!(
                    trigger = %packet.trigger_name,
                    poll_id = %packet.poll_id,
                    "poll packet arrived after the server stopped waiting; not run"
                );
                finish_and_ack(&ack_tx, push_id);
            }
        }
        in_flight.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Process-wide cache of the Rust poll triggers that this process opened, by
/// build digest and trigger name (CLOACINA-T-1077). A process opens the
/// library one time for each build. CLOACINA-T-1143: the process is the
/// poll's worker, so a trigger keeps its state between the polls of one warm
/// worker.
type PollTriggerCache = tokio::sync::Mutex<
    std::collections::HashMap<(String, String), Arc<dyn cloacina::cloacina_workflow::Trigger>>,
>;

fn loaded_poll_triggers() -> &'static PollTriggerCache {
    static CACHE: std::sync::OnceLock<PollTriggerCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

/// CLOACINA-T-1077, CLOACINA-T-1143: one poll on the agent. The agent checks
/// the packet and fetches the package files, one time for each digest. A
/// worker process loads the package and runs the poll ([`run_poll_job`]).
/// `None`: the packet came after the server stopped waiting, so the agent
/// does not run it.
async fn process_poll_packet(
    packet: &PollWorkPacket,
    agent_triple: &str,
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    cache_dir: &std::path::Path,
    settings: &worker::WorkerSettings,
) -> Option<worker::PacketEnd> {
    use worker::PacketEnd::Report;
    if !poll::still_wanted(packet) {
        return None;
    }
    if let Some(refusal) = poll::wrong_arch(packet, agent_triple) {
        return Some(Report(refusal));
    }
    let package = match prepare_package(
        &packet.artifact,
        packet.language.as_deref(),
        http,
        server,
        api_key,
        cache_dir,
    )
    .await
    {
        Ok(package) => package,
        Err(outcome) => return Some(Report(outcome)),
    };
    let job = worker::PollJob {
        packet: packet.clone(),
        // A worker gets a directory of its own (set at its start).
        work_dir: cache_dir.join(format!("pysrc-{}", package.digest)),
        package,
        log_format: settings.log_format.to_string(),
        max_unpacked_bytes: settings.max_unpacked_bytes,
        #[cfg(test)]
        test_action: None,
    };
    Some(worker::run_poll_in_worker(job, settings).await)
}

/// Loads the package of a poll and runs the poll (CLOACINA-T-1143), in the
/// poll's worker process.
///
/// The function calls `started` when it has loaded the trigger. The caller
/// gives `time_limit` when the poll runs in the agent process, and the
/// function drops its future at the limit. A worker gets no limit: the agent
/// holds the clock and kills it.
pub(crate) async fn run_poll_job(
    job: worker::PollJob,
    time_limit: Option<Duration>,
    started: impl FnOnce(),
) -> cloacina::fleet::AgentOutcome {
    let worker::PollJob {
        packet,
        package,
        work_dir,
        #[cfg(test)]
        test_action,
        ..
    } = job;

    #[cfg(test)]
    if let Some(action) = test_action {
        started();
        return worker::tests::run_test_action(action, None).await;
    }

    // CLOACINA-T-1144: the trigger's log lines carry the poll's ids, in the
    // worker process or in the agent process, wherever the poll runs.
    let span = tracing::info_span!(
        "poll",
        tenant = %packet.tenant_id.as_deref().unwrap_or("public"),
        package = %packet.package_name,
        trigger = %packet.trigger_name,
        poll_id = %packet.poll_id,
    );
    tracing::Instrument::instrument(
        async move {
            let trigger = match load_poll_trigger(&packet, &package, &work_dir).await {
                Ok(trigger) => trigger,
                Err(outcome) => return outcome,
            };
            started();
            poll::run_poll(
                trigger,
                packet.cursor.clone(),
                time_limit,
                packet.timeout_seconds,
            )
            .await
        },
        span,
    )
    .await
}

/// The runtime of the Python package of a poll, one for each build. The
/// import runs one time for each build in this process. A poll and a task of
/// one build share it.
async fn load_poll_runtime(
    packet: &PollWorkPacket,
    package: &worker::PreparedPackage,
    work_dir: &std::path::Path,
) -> std::result::Result<Arc<cloacina::Runtime>, cloacina::fleet::AgentOutcome> {
    let digest = package.digest.clone();
    let load = poll::load_packet_for(packet);
    let mut cache = loaded_runtimes().lock().await;
    if let Some(rt) = cache.get(&digest) {
        return Ok(rt.clone());
    }
    let rt = Arc::new(cloacina::Runtime::new());
    load_python_package(&load, package, work_dir, &rt).await?;
    cache.insert(digest, rt.clone());
    Ok(rt)
}

/// The trigger of a poll. The function imports a Python package into the
/// runtime of its build in this process. A poll and a task of one build share
/// that runtime when they run in one process. The function opens the library
/// of a Rust build one time for each build and trigger in this process.
async fn load_poll_trigger(
    packet: &PollWorkPacket,
    package: &worker::PreparedPackage,
    work_dir: &std::path::Path,
) -> std::result::Result<Arc<dyn cloacina::cloacina_workflow::Trigger>, cloacina::fleet::AgentOutcome>
{
    let digest = package.digest.clone();
    if packet.language.as_deref() == Some("python") {
        let runtime = load_poll_runtime(packet, package, work_dir).await?;
        return runtime
            .get_trigger(&packet.trigger_name)
            .ok_or_else(|| poll::no_such_trigger(packet));
    }

    let key = (digest, packet.trigger_name.clone());
    let mut cache = loaded_poll_triggers().lock().await;
    if let Some(trigger) = cache.get(&key) {
        return Ok(trigger.clone());
    }
    let path = package
        .library
        .clone()
        .ok_or_else(|| cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::ArtifactFetchFailed,
            message: "the poll's package has no fetched library".to_string(),
        })?;
    let name = packet.trigger_name.clone();
    // CLOACINA-T-1292: a trigger that a provider member runs loads from the
    // package's bundled providers.
    let provider_root = match &package.providers {
        worker::Providers::Staged(root) => Some(root.clone()),
        _ => None,
    };
    let opened = tokio::task::spawn_blocking(move || {
        cloacina::registry::loader::ffi_trigger::FfiTriggerImpl::open_poll_trigger(
            &path,
            &name,
            provider_root.as_deref(),
        )
    })
    .await;
    let trigger: Arc<dyn cloacina::cloacina_workflow::Trigger> = match opened {
        Ok(Ok(trigger)) => trigger,
        Ok(Err(e)) => {
            return Err(cloacina::fleet::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            });
        }
        Err(e) => {
            return Err(cloacina::fleet::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: format!("open the library: {e}"),
            });
        }
    };
    cache.insert(key, trigger.clone());
    Ok(trigger)
}

/// Starts a tokio task that POSTs a refusal and acks the push. It has the
/// same shape as `spawn_packet_worker`, but it does not count the packet in
/// flight: the agent refuses before it runs anything.
#[allow(clippy::too_many_arguments)]
fn spawn_refusal(
    http: reqwest::Client,
    server: String,
    api_key: String,
    agent_id: String,
    packet: WorkPacket,
    reason: RefusalReason,
    message: String,
    ack_tx: mpsc::UnboundedSender<Message>,
    push_id: i64,
) {
    tokio::spawn(async move {
        let req = AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id,
            task_execution_id: packet.task_execution_id.clone(),
            attempt: packet.attempt,
            dispatch_id: packet.dispatch_id.clone(),
            duration_ms: 0,
            outcome: cloacina::fleet::AgentOutcome::Refused { reason, message },
            output: None,
        };
        let server_gives_up_at = server_wait_end(Instant::now(), packet.timeout_seconds);
        report_outcome(&http, &server, &api_key, &req, server_gives_up_at).await;
        finish_and_ack(&ack_tx, push_id);
    });
}

/// Tell the server that this agent cannot decode a push, then ack it
/// (CLOACINA-T-1058).
///
/// The agent could not read the packet, so it has no task id for a report.
/// It names the push id, and the server finds the task in its own outbox row
/// and fails the dispatch. Before, a full agent acked such a push with no
/// report. An agent with a free slot did not ack and did not report. In both
/// cases the task waited until its time limit.
///
/// The agent tries the message again as it does a report. The agent does not
/// know the packet's time limit, so the tries continue for at least
/// [`ReportPolicy::min_window`]. Then the agent acks the push, whatever the
/// result, for the reasons that [`report_outcome`] gives. A server from
/// before the route answers 404. Then the agent acks the push and the task
/// waits until its time limit, as before.
fn spawn_undecodable(
    http: reqwest::Client,
    server: String,
    api_key: String,
    agent_id: String,
    error: String,
    ack_tx: mpsc::UnboundedSender<Message>,
    push_id: i64,
) {
    error!(
        push_id,
        error = %error,
        "cannot decode a pushed packet (a server of another version?); telling the server"
    );
    tokio::spawn(async move {
        let req = AgentUndecodableRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id,
            push_id,
            error,
            agent_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        };
        report_outcome(&http, &server, &api_key, &req, Instant::now()).await;
        finish_and_ack(&ack_tx, push_id);
    });
}

/// How the agent retries the POST of a report (CLOACINA-T-1015).
#[derive(Debug, Clone, Copy)]
struct ReportPolicy {
    /// Time limit of one POST.
    attempt_timeout: Duration,
    /// Wait before the second try; doubled after each failure.
    backoff_min: Duration,
    /// The longest wait between two tries.
    backoff_max: Duration,
    /// The agent keeps trying at least this long after the first failure,
    /// also when the server's wait should be over by then. A late report
    /// costs nothing (the server drops it), and the server may wait longer
    /// than the packet says.
    min_window: Duration,
}

impl Default for ReportPolicy {
    fn default() -> Self {
        Self {
            attempt_timeout: Duration::from_secs(15),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(15),
            min_window: Duration::from_secs(30),
        }
    }
}

/// What became of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportDelivery {
    /// The server took it.
    Delivered,
    /// The server refused it for good (a 4xx). Not sent again.
    Rejected,
    /// Every try failed until the server's wait for the report was over.
    GaveUp,
}

/// When the server stops waiting for the report of a packet. That is the
/// packet's own time limit after the agent got it, plus the server's grace.
/// Add the late window, in which the server waits on for a packet that the
/// agent still holds (CLOACINA-T-1251). The server counts from the dispatch,
/// a moment before the agent got the packet. So this time is at or a little
/// past the server's end. The server drops a later report, and that costs
/// nothing. [`ReportPolicy::min_window`] is the floor under it.
fn server_wait_end(received_at: Instant, timeout_seconds: u32) -> Instant {
    received_at
        + Duration::from_secs(u64::from(timeout_seconds))
        + Duration::from_secs(cloacina::fleet::RESULT_WAIT_GRACE_SECONDS)
        + Duration::from_secs(cloacina::fleet::LATE_REPORT_WINDOW_SECONDS)
}

/// POST a report until the server takes it (CLOACINA-T-1015).
///
/// Before, the agent logged a failed POST and acked the packet. A server
/// restart, a database outage or a network error lost the result of work
/// that had ended. Then the task ran again after the server's result wait.
///
/// Now the agent tries again after a failure that can pass (network error,
/// time limit, 5xx, 408, 429). The wait between two tries doubles, up to
/// [`ReportPolicy::backoff_max`]. There is no fixed count of tries. In
/// CLOACINA-T-1251, 12 tries (about 2 min 20 s) lost each result of a
/// database outage of 11 minutes. The tries stop when the next one would
/// start after `server_gives_up_at`, and after the minimum window. After that
/// time the server has ended its wait, and a report changes nothing.
///
/// The agent does not try again a 4xx that refuses the report itself. The
/// task's slot holds the result during the tries, so an agent holds at most
/// its `max_concurrency` results.
///
/// The caller acks the packet after this returns, whatever the result. When
/// the tries end, the ack is still correct. The server's result wait has
/// ended, and its retry policy decides the next execution of the task. The
/// server would push an unacked row to this agent again. The agent would run
/// it again for a dispatch that the server gave up on, in addition to the
/// server's own retry.
///
/// While the tries continue, the push id stays in work. So the heartbeat
/// keeps its lease, and the agent ignores a re-push. The lease also tells
/// the server that the agent still holds a result, and the server waits on
/// for it.
async fn report_outcome<R: PacketReport>(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    req: &R,
    server_gives_up_at: Instant,
) -> ReportDelivery {
    report_with_policy(
        http,
        server,
        api_key,
        req,
        server_gives_up_at,
        &ReportPolicy::default(),
    )
    .await
}

async fn report_with_policy<R: PacketReport>(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    req: &R,
    server_gives_up_at: Instant,
    policy: &ReportPolicy,
) -> ReportDelivery {
    let subject = req.subject();
    let mut delay = policy.backoff_min;
    let mut stop_at: Option<Instant> = None;
    let mut attempt = 1u32;
    loop {
        let error = match post_result(http, server, api_key, req, policy.attempt_timeout).await {
            Ok(()) => {
                debug!(report = %subject, attempt, "result reported");
                return ReportDelivery::Delivered;
            }
            Err(PostError::Permanent(e)) => {
                error!(
                    report = %subject,
                    error = %e,
                    "the server rejected the result; not sent again"
                );
                return ReportDelivery::Rejected;
            }
            Err(PostError::Transient(e)) => e,
        };
        let now = Instant::now();
        let stop_at = *stop_at.get_or_insert(server_gives_up_at.max(now + policy.min_window));
        if now + delay > stop_at {
            error!(
                report = %subject,
                attempts = attempt,
                error = %error,
                "result not delivered; the server's wait for it is over"
            );
            return ReportDelivery::GaveUp;
        }
        warn!(
            report = %subject,
            attempt,
            retry_in_ms = delay.as_millis() as u64,
            error = %error,
            "result POST failed; trying again"
        );
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(policy.backoff_max);
        attempt += 1;
    }
}

/// The start of a response body, short enough for one log line.
fn short(s: &str) -> String {
    s.chars().take(300).collect()
}

fn summarize_outcome(o: &cloacina::fleet::AgentOutcome) -> String {
    match o {
        cloacina::fleet::AgentOutcome::Success { .. } => "success".into(),
        cloacina::fleet::AgentOutcome::Failure { classification, .. } => {
            format!("failure({:?})", classification)
        }
        cloacina::fleet::AgentOutcome::Refused { reason, .. } => format!("refused({:?})", reason),
    }
}

// ────────────────────────────────────────────────────────────────────
// Work-packet processing — OQ-6 + Tier-A stub.
// ────────────────────────────────────────────────────────────────────

/// Process-wide cache of the loaded runtimes of the packages, by artifact
/// digest (CLOACINA-T-0716). The process loads a package one time: `dlopen`
/// for Rust, a PyO3 import for Python. Each later packet of that package uses
/// the same `Runtime`. Python needs this: a second import of a module in a
/// live interpreter does nothing, so the `@task` decorators would not run
/// again. For Rust, the cache saves time.
static LOADED_RUNTIMES: std::sync::OnceLock<
    tokio::sync::Mutex<std::collections::HashMap<String, Arc<cloacina::Runtime>>>,
> = std::sync::OnceLock::new();

fn loaded_runtimes()
-> &'static tokio::sync::Mutex<std::collections::HashMap<String, Arc<cloacina::Runtime>>> {
    LOADED_RUNTIMES.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Fetches the package SOURCE archive (the uploaded `.cloacina`) by digest
/// from `GET /v1/agent/source/{digest}`. The agent uses it for Python
/// packages, which have no cdylib (CLOACINA-T-0716).
async fn fetch_source_archive(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    digest: &str,
) -> Result<Vec<u8>> {
    let url = format!("{}/v1/agent/source/{}", server, digest);
    let resp = http
        .get(&url)
        .bearer_auth(api_key)
        .send()
        .await?
        .error_for_status()?;
    Ok(resp.bytes().await?.to_vec())
}

/// Fetches the dependencies that the compiler vendored for a Python package
/// and this agent's platform, from `GET /v1/agent/python-vendor/{digest}`
/// (CLOACINA-T-1073). `Ok(None)`: the server holds no set for this platform
/// (204), or the server is from before the route (404). Then the loader
/// refuses a package that pins dependencies and ships none.
async fn fetch_vendored_set(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    digest: &str,
) -> Result<Option<Vec<u8>>> {
    let platform = cloacina::cloacina_workflow_plugin::python_env::host_platform();
    // A platform is `<arch>-<os>`: letters, digits, `_` and `-`.
    let url = format!(
        "{}/v1/agent/python-vendor/{}?platform={}",
        server, digest, platform
    );
    let resp = http.get(&url).bearer_auth(api_key).send().await?;
    match resp.status() {
        reqwest::StatusCode::NO_CONTENT | reqwest::StatusCode::NOT_FOUND => Ok(None),
        _ => Ok(Some(resp.error_for_status()?.bytes().await?.to_vec())),
    }
}

/// What the agent fetched for each digest (CLOACINA-T-1028). The agent does
/// the requests to the server; a worker process reads the files.
fn prepared_packages()
-> &'static tokio::sync::Mutex<std::collections::HashMap<String, worker::PreparedPackage>> {
    static CACHE: std::sync::OnceLock<
        tokio::sync::Mutex<std::collections::HashMap<String, worker::PreparedPackage>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Writes `bytes` to `path` through a temporary file and a rename, so a
/// reader never sees half a file.
fn write_cache_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Fetches what a job of this package needs into the cache directory, one
/// time for each digest. That is the library (Rust), or the source archive
/// and the vendored dependencies (Python), and the providers of the package.
async fn prepare_package(
    artifact: &cloacina::fleet::ArtifactRef,
    language: Option<&str>,
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    cache_dir: &std::path::Path,
) -> std::result::Result<worker::PreparedPackage, cloacina::fleet::AgentOutcome> {
    use cloacina::fleet::AgentOutcome::Refused;
    let digest = artifact.digest.clone();
    let is_python = language == Some("python");
    // The lock is held across the one-time fetch, so two packets of one
    // package do not fetch it twice.
    let mut prepared = prepared_packages().lock().await;
    if let Some(package) = prepared.get(&digest) {
        return Ok(package.clone());
    }
    let fetch_failed = |message: String| Refused {
        reason: RefusalReason::ArtifactFetchFailed,
        message,
    };
    let mut package = worker::PreparedPackage {
        digest: digest.clone(),
        library: None,
        source_archive: None,
        vendored_set: None,
        providers: worker::Providers::None,
    };
    if is_python {
        let archive_path = cache_dir.join(format!("pysrc-{digest}.cloacina"));
        if !archive_path.exists() {
            let archive = fetch_source_archive(http, server, api_key, &digest)
                .await
                .map_err(|e| fetch_failed(format!("python source fetch failed: {e}")))?;
            write_cache_file(&archive_path, &archive)
                .map_err(|e| fetch_failed(format!("write {archive_path:?}: {e}")))?;
        }
        package.source_archive = Some(archive_path);
        // CLOACINA-T-1073: the dependencies the compiler vendored for this
        // platform, when the server holds a set.
        let vendored = fetch_vendored_set(http, server, api_key, &digest)
            .await
            .map_err(|e| fetch_failed(format!("python vendored dependencies fetch failed: {e}")))?;
        if let Some(set) = vendored {
            let set_path = cache_dir.join(format!("pyvendor-{digest}.bin"));
            write_cache_file(&set_path, &set)
                .map_err(|e| fetch_failed(format!("write {set_path:?}: {e}")))?;
            package.vendored_set = Some(set_path);
        }
    } else {
        let library = fetch_and_cache_artifact(http, server, api_key, artifact, cache_dir)
            .await
            .map_err(|e| fetch_failed(format!("artifact fetch failed: {e}")))?;
        package.library = Some(library);
    }
    // CLOACINA-T-0838: the bundled constructor providers. A Python package
    // needs the answer before its import; a Rust package only when it
    // declares constructor nodes, which the load finds out.
    package.providers = match fetch_agent_providers(http, server, api_key, &digest, cache_dir).await
    {
        Ok(Some(root)) => worker::Providers::Staged(root),
        Ok(None) => worker::Providers::None,
        Err(e) if is_python => {
            return Err(Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            });
        }
        Err(e) => worker::Providers::Failed(e),
    };
    prepared.insert(digest, package.clone());
    Ok(package)
}

/// Sets the provider search path of this process to the providers of the
/// package. With no providers, the function clears the path. Thus a package
/// does not resolve against the providers of a package loaded before.
fn use_providers(providers: &worker::Providers) -> std::result::Result<usize, String> {
    match providers {
        worker::Providers::Staged(root) => {
            cloacina::registry::loader::set_provider_search_path(root);
            Ok(1)
        }
        worker::Providers::None => {
            cloacina::registry::loader::clear_provider_search_path();
            Ok(0)
        }
        worker::Providers::Failed(e) => Err(e.clone()),
    }
}

/// Loads a Rust cdylib package into `runtime` from the library file that the
/// agent fetched. Registers its tasks with the fidius-backed `TaskRegistrar`.
/// The load reads the library from its file, with no copy of its bytes in
/// memory: it runs under the task's memory limit (CLOACINA-T-1505).
async fn load_rust_cdylib(
    packet: &WorkPacket,
    package: &worker::PreparedPackage,
    runtime: &Arc<cloacina::Runtime>,
) -> std::result::Result<(), cloacina::fleet::AgentOutcome> {
    let artifact_path =
        package
            .library
            .as_ref()
            .ok_or_else(|| cloacina::fleet::AgentOutcome::Refused {
                reason: RefusalReason::ArtifactFetchFailed,
                message: "the package has no fetched library".to_string(),
            })?;
    if let Err(e) = std::fs::metadata(artifact_path) {
        return Err(cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::ArtifactFetchFailed,
            message: format!("read cached artifact {:?}: {}", artifact_path, e),
        });
    }
    let registrar = cloacina::registry::loader::TaskRegistrar::new().map_err(|e| {
        cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("task registrar init: {}", e),
        }
    })?;
    let package_id = format!("agent_pkg_{}", packet.artifact.digest);
    let registered = registrar
        .register_package_tasks_from_file(
            &package_id,
            artifact_path,
            packet.tenant_id.as_deref(),
            runtime,
        )
        .await
        .map_err(|e| cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("register_package_tasks: {}", e),
        })?;
    debug!(
        package_id = %package_id,
        registered = ?registered.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
        "cdylib registered"
    );

    // CLOACINA-T-0838: resolve the package's `constructor!` node declarations —
    // the agent twin of the reconciler's Step 5b. Fail closed both ways: decls
    // with no bundled providers refuse the load (hermetic guarantee), and a
    // node that can't resolve refuses rather than surfacing later as a mystery
    // "task not registered".
    let loader = cloacina::registry::loader::package_loader::PackageLoader::new().map_err(|e| {
        cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("package loader init: {}", e),
        }
    })?;
    let decls = loader
        .extract_constructor_metadata_from_file(artifact_path)
        .await
        .map_err(|e| cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("extract constructor metadata: {}", e),
        })?;
    if !decls.is_empty() {
        let staged = use_providers(&package.providers).map_err(|e| {
            cloacina::fleet::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            }
        })?;
        if staged == 0 {
            return Err(cloacina::fleet::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: format!(
                    "package declares {} constructor node(s) but the server has NO bundled \
                     providers for it — rebuild the package so the compiler bundles each \
                     `from` provider (CLOACI-T-0836)",
                    decls.len()
                ),
            });
        }
        // Namespace components come from the dispatched task's namespace so the
        // registered nodes match what the scheduler will look up.
        let ns = cloacina::parse_namespace(&packet.task_name).map_err(|e| {
            cloacina::fleet::AgentOutcome::Failure {
                message: format!("parse_namespace({}): {}", packet.task_name, e),
                classification: cloacina::fleet::FailureClassification::Validation,
                retry_hint: None,
            }
        })?;
        resolve_agent_constructor_nodes(decls, &ns.tenant_id, &ns.package_name, runtime)
            .await
            .map_err(|e| cloacina::fleet::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            })?;
    }
    Ok(())
}

/// CLOACINA-T-0838: fetches the CONSTRUCTOR PROVIDERS of the package from the
/// server, and unpacks them under `cache_dir`. The route is
/// `GET /v1/agent/providers/{digest}`: the fleet twin of the reconciler that
/// reads `package_providers`. The function leaves the staged tree in place:
/// loaded constructor nodes read their wasm components from it again for the
/// life of the process. The function does not change the search path of the
/// process: the process that loads the package sets it ([`use_providers`]).
/// `None`: the server has no providers for the package.
async fn fetch_agent_providers(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    digest: &str,
    cache_dir: &std::path::Path,
) -> std::result::Result<Option<std::path::PathBuf>, String> {
    use base64::Engine as _;

    #[derive(serde::Deserialize)]
    struct ProviderEntry {
        name: String,
        data: String,
    }
    #[derive(serde::Deserialize)]
    struct ProvidersResponse {
        providers: Vec<ProviderEntry>,
    }

    // CLOACINA-T-0908: name our arch so the server hands us OUR per-arch build of
    // any native provider (falling back to the primary when none exists).
    let url = format!(
        "{}/v1/agent/providers/{}?target_triple={}",
        server,
        digest,
        cloacina::fleet::protocol::host_target_triple()
    );
    let resp = http
        .get(&url)
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|e| format!("providers fetch: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("providers fetch: HTTP {}", resp.status()));
    }
    let body: ProvidersResponse = resp
        .json()
        .await
        .map_err(|e| format!("providers decode: {}", e))?;

    if body.providers.is_empty() {
        return Ok(None);
    }

    let providers_root = cache_dir.join(format!("providers-{}", digest));
    std::fs::create_dir_all(&providers_root)
        .map_err(|e| format!("create providers dir {:?}: {}", providers_root, e))?;
    for entry in &body.providers {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&entry.data)
            .map_err(|e| format!("provider '{}' base64: {}", entry.name, e))?;
        let archive_path = providers_root.join(format!("{}.cloacina", entry.name));
        std::fs::write(&archive_path, bytes)
            .map_err(|e| format!("stage provider '{}': {}", entry.name, e))?;
        cloacina::registry::loader::unpack_provider_archive(&archive_path, &providers_root, &[])
            .map_err(|e| format!("unpack provider '{}': {}", entry.name, e))?;
    }
    Ok(Some(providers_root))
}

/// CLOACINA-T-0838: resolves each declared `constructor!` node against the
/// staged providers, and registers it into the runtime of the package. This
/// is the agent twin of the reconciler's `step_load_constructor_nodes`. The
/// namespace parts (tenant/package/workflow) come from the declaration and
/// the namespace of the dispatched task, as the scheduler dispatches them.
async fn resolve_agent_constructor_nodes(
    decls: Vec<cloacina::cloacina_workflow_plugin::ConstructorPackageMetadata>,
    tenant: &str,
    package_name: &str,
    runtime: &Arc<cloacina::Runtime>,
) -> std::result::Result<(), String> {
    use cloacina::TaskNamespace;
    use cloacina::registry::loader::grants::GrantSpec;
    use cloacina::registry::loader::load_constructor_node;

    for decl in decls {
        let namespace = TaskNamespace::new(tenant, package_name, &decl.workflow, &decl.id);
        let dependencies: Vec<TaskNamespace> = decl
            .dependencies
            .iter()
            .map(|dep| TaskNamespace::new(tenant, package_name, &decl.workflow, dep))
            .collect();
        let grants = GrantSpec::from_pairs(decl.grants.clone());
        // Config values crossed the FFI wire JSON-encoded (bincode can't carry
        // `serde_json::Value`); parse each back before binding.
        let config: Vec<(String, serde_json::Value)> = decl
            .config
            .iter()
            .map(|(k, raw)| {
                serde_json::from_str(raw)
                    .map(|v| (k.clone(), v))
                    .map_err(|e| {
                        format!(
                            "constructor node '{}': config value for '{}' is not valid JSON \
                         ({raw}): {e}",
                            decl.id, k
                        )
                    })
            })
            .collect::<Result<_, _>>()?;

        let (node_id, from, constructor) = (decl.id.clone(), decl.from.clone(), decl.constructor);
        // wasmtime compilation is blocking work; hop off the async executor.
        let node = tokio::task::spawn_blocking(move || {
            load_constructor_node(&node_id, &from, &constructor, config, dependencies, grants)
        })
        .await
        .map_err(|e| format!("constructor node '{}' load join: {}", decl.id, e))?
        .map_err(|e| {
            format!(
                "resolve constructor node '{}' (from = '{}'): {}",
                decl.id, decl.from, e
            )
        })?;

        runtime.register_task(namespace.clone(), move || node.clone());
        debug!(namespace = %namespace, "registered packaged constructor node (agent)");
    }
    Ok(())
}

/// Loads a Python package into `runtime`. Unpacks the source archive, and
/// imports the `workflow/` and `vendor/` tree with the installed
/// `PythonRuntime` (PyO3). The staging directory is under `cache_dir`, and
/// the function leaves it in place. The `sys.path` entries of the imported
/// module point into it for the life of the process (CLOACINA-T-0716).
async fn load_python_package(
    packet: &WorkPacket,
    package: &worker::PreparedPackage,
    staging: &std::path::Path,
    runtime: &Arc<cloacina::Runtime>,
) -> std::result::Result<(), cloacina::fleet::AgentOutcome> {
    let digest = package.digest.as_str();
    let read_failed = |what: &str, path: &std::path::Path, e: std::io::Error| {
        cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::ArtifactFetchFailed,
            message: format!("read the cached {what} {path:?}: {e}"),
        }
    };
    let archive_path =
        package
            .source_archive
            .as_ref()
            .ok_or_else(|| cloacina::fleet::AgentOutcome::Refused {
                reason: RefusalReason::ArtifactFetchFailed,
                message: "the package has no fetched source archive".to_string(),
            })?;
    let archive = std::fs::read(archive_path)
        .map_err(|e| read_failed("python source archive", archive_path, e))?;

    // CLOACINA-T-0838: stage the package's bundled constructor providers BEFORE
    // the module import, so `cloaca.constructor(...)` calls resolve against
    // them during load (the agent twin of the reconciler's Python branch).
    // Zero providers clears the search path — an undeclared ref then fails the
    // import with a clear "no such provider" instead of leaking to a
    // previously-loaded package's bundle.
    use_providers(&package.providers).map_err(|e| cloacina::fleet::AgentOutcome::Refused {
        reason: RefusalReason::RuntimeLoadFailed,
        message: e,
    })?;

    // CLOACINA-T-1073: the dependencies the compiler vendored for this
    // platform, when the server holds a set.
    let vendored_set = match &package.vendored_set {
        Some(path) => Some(
            std::fs::read(path)
                .map_err(|e| read_failed("python vendored dependencies", path, e))?,
        ),
        None => None,
    };

    let staging = staging.to_path_buf();
    std::fs::create_dir_all(&staging).map_err(|e| cloacina::fleet::AgentOutcome::Refused {
        reason: RefusalReason::RuntimeLoadFailed,
        message: format!("create python staging dir {:?}: {}", staging, e),
    })?;

    let py = cloacina::python_runtime::python_runtime().ok_or_else(|| {
        cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: "no Python runtime installed in agent".to_string(),
        }
    })?;

    // The tenant must match what the task lookup uses, which is the tenant
    // component of the packet's namespaced task_name (e.g. `public::pkg::wf::t`).
    // The public tenant rides as `tenant_id = None` in the packet, so deriving
    // from task_name (rather than `tenant_id.unwrap_or_default()` → "") is what
    // makes the Python tasks register under `public::…` instead of `::…`.
    let tenant = cloacina::parse_namespace(&packet.task_name)
        .map(|ns| ns.tenant_id)
        .unwrap_or_else(|_| packet.tenant_id.clone().unwrap_or_default());
    let runtime_for_load = runtime.clone();
    // load_workflow_package is synchronous + holds the GIL → run off the async
    // worker. We discard the LoadedPythonWorkflow (it may hold non-Send PyObjects)
    // and only care that the tasks registered into `runtime`.
    let result = tokio::task::spawn_blocking(move || {
        py.load_workflow_package(
            &archive,
            vendored_set.as_deref(),
            &staging,
            &tenant,
            &runtime_for_load,
        )
        .map(|_| ())
    })
    .await;

    match result {
        Ok(Ok(())) => {
            debug!(digest = %digest, "python package imported");
            Ok(())
        }
        Ok(Err(e)) => Err(cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("python load: {}", e),
        }),
        Err(e) => Err(cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("python load task panicked: {}", e),
        }),
    }
}

/// The agent's full path for one packet (CLOACINA-T-0632).
///
/// 1. **OQ-6 fail-closed** check of the target triple, for a Rust package.
///    The agent refuses a library built for a different target, before any
///    `dlopen`.
/// 2. **Fetch and cache** the package files by digest, on disk under
///    `cache_dir`, one time for each digest ([`prepare_package`]). A failure
///    gives `Refused { ArtifactFetchFailed }`.
/// 3. **Register the package's tasks** into the `cloacina::Runtime` of the
///    package. A failure gives `Refused { RuntimeLoadFailed }`.
/// 4. **Find the task** in the registered namespaces. A missing task gives
///    `Failure { Validation }`.
/// 5. **Make a `Context<serde_json::Value>`** from the inlined
///    `WorkPacket.context`.
/// 6. **Run the task** under the packet's timeout. Map the outcome to
///    `AgentOutcome::Success { context }`, `Failure {..}` or a timeout.
///
/// CLOACINA-T-1028: steps 1, 2 and the secret unwrap run here, in the agent.
/// Steps 3 to 6 are [`run_job`]. It runs in a worker process of the task, or
/// in the agent process for a task with the mark `inline`.
#[allow(clippy::too_many_arguments)]
async fn process_work_packet(
    packet: &WorkPacket,
    agent_triple: &str,
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    cache_dir: &std::path::Path,
    key_pool: &Arc<AsyncMutex<AgentKeyPool>>,
    settings: &worker::WorkerSettings,
) -> worker::PacketEnd {
    use worker::PacketEnd::Report;
    let digest = packet.artifact.digest.clone();
    let is_python = packet.language.as_deref() == Some("python");

    // A packet that arrives after the server cancelled its dispatch is not
    // started.
    if let Some(id) = packet.dispatch_id.as_deref()
        && worker::dispatch_registry().is_cancelled(id)
    {
        return worker::PacketEnd::Cancelled;
    }

    // OQ-6 fail-closed for Rust cdylibs (built for a specific target). Python is
    // interpreted, so the artifact triple is irrelevant — skip the gate.
    if !is_python && packet.artifact.build_target_triple != agent_triple {
        return Report(cloacina::fleet::AgentOutcome::Refused {
            reason: RefusalReason::TargetTripleMismatch,
            message: format!(
                "agent target triple `{}` does not match artifact build target `{}`",
                agent_triple, packet.artifact.build_target_triple
            ),
        });
    }

    // 2. Fetch the package files, one time per digest.
    let package = match prepare_package(
        &packet.artifact,
        packet.language.as_deref(),
        http,
        server,
        api_key,
        cache_dir,
    )
    .await
    {
        Ok(package) => package,
        Err(outcome) => return Report(outcome),
    };

    // 5b. CLOACINA-T-0861 / D-5 — unwrap the HPKE-wrapped secrets with the ONE-TIME
    //     pooled private key the server named in `secret_key_id`. We `take` that
    //     key out of the pool (one-time use → discarded after this) and unwrap
    //     here, in the agent: the key pool never leaves this process. The plain
    //     values go to the task's worker over its stdin pipe (CLOACINA-T-1028),
    //     where an in-memory resolver serves `ctx.secret(name)`. They are never
    //     persisted or logged (NFR-001/NFR-003). The AAD is keyed by
    //     `task_execution_id`, matching the wrap.
    let mut secrets = std::collections::HashMap::new();
    if !packet.wrapped_secrets.is_empty() {
        let Some(key_id) = packet.secret_key_id.as_deref() else {
            // Secrets present but no key id — a malformed dispatch. Fail closed
            // rather than run with missing secrets.
            return Report(cloacina::fleet::AgentOutcome::Failure {
                message: "work packet carries wrapped_secrets but no secret_key_id".to_string(),
                classification: cloacina::fleet::FailureClassification::Validation,
                retry_hint: None,
            });
        };
        // One-time discard: remove the key from the pool. An unknown key_id (e.g.
        // the agent restarted after the server consumed the key) is a clean
        // failure — never an execution with missing secrets.
        let private_key = { key_pool.lock().await.take(key_id) };
        let Some(private_key) = private_key else {
            return Report(cloacina::fleet::AgentOutcome::Failure {
                message: format!(
                    "unknown or already-used one-time secret key '{}' — cannot unwrap secrets \
                     (agent may have restarted since the key was advertised)",
                    key_id
                ),
                classification: cloacina::fleet::FailureClassification::Validation,
                retry_hint: None,
            });
        };
        match InMemorySecretResolver::from_wrapped(
            &private_key,
            &packet.wrapped_secrets,
            &packet.task_execution_id,
        ) {
            Ok(resolver) => secrets = resolver.into_secrets(),
            Err(e) => {
                // Names only — `FleetSecretError` never renders a secret value.
                return Report(cloacina::fleet::AgentOutcome::Failure {
                    message: format!("unwrap secrets: {}", e),
                    classification: cloacina::fleet::FailureClassification::Validation,
                    retry_hint: None,
                });
            }
        }
    }

    // 5c. CLOACINA-T-1518 — the workflow secrets of the task, by name: read
    //     from the mounted Secret files, with no key and no KEK. The values
    //     go to the worker with the unwrapped ones, over its stdin. A secret
    //     that is not mounted fails the task with its name and path.
    if let Err(message) = add_workflow_secrets(
        &packet.workflow_secret_refs,
        &cloacina::security::workflow_secrets_root(),
        &packet.task_name,
        &mut secrets,
    ) {
        return Report(cloacina::fleet::AgentOutcome::Failure {
            message,
            classification: cloacina::fleet::FailureClassification::Validation,
            retry_hint: None,
        });
    }

    // The job: the packet without its wrapped secrets, and the plain values.
    let mut job_packet = packet.clone();
    job_packet.wrapped_secrets = Vec::new();
    job_packet.secret_key_id = None;
    job_packet.workflow_secret_refs = Vec::new();
    let job = worker::WorkerJob {
        packet: job_packet,
        secrets,
        package,
        // An inline task keeps its package unpacked for the life of the
        // agent. A worker gets a directory of its own (set at its start).
        work_dir: cache_dir.join(format!("pysrc-{digest}")),
        log_format: settings.log_format.to_string(),
        max_unpacked_bytes: settings.max_unpacked_bytes,
        // Set by the agent when the job goes to a worker (CLOACINA-T-1091).
        output_end: None,
        warm_up: false,
        #[cfg(test)]
        test_action: None,
    };
    worker::run_here_or_in_worker(job, settings).await
}

/// Read each workflow secret of `refs` from `<root>/<name>/` into `secrets`
/// (CLOACINA-T-1518). The server sent a name only after it checked the
/// task's package against the tenants file. A log line names the secret, the
/// task and the outcome; never a value. When the agent cannot read a secret,
/// the failure message names the secret and the path.
pub(crate) fn add_workflow_secrets(
    refs: &[String],
    root: &std::path::Path,
    task: &str,
    secrets: &mut std::collections::HashMap<String, std::collections::BTreeMap<String, String>>,
) -> Result<(), String> {
    for name in refs {
        match cloacina::security::read_workflow_secret(root, name) {
            Ok(fields) => {
                info!(secret.name = %name, task = %task, outcome = "read", "workflow secret read for the task");
                secrets.insert(name.clone(), fields);
            }
            Err(e) => {
                warn!(secret.name = %name, task = %task, outcome = "failed", error = %e, "workflow secret not read; the task fails");
                return Err(e.to_string());
            }
        }
    }
    Ok(())
}

/// The outcome of a load-only job (CLOACINA-T-1159): the worker loaded the
/// package and ran nothing. The agent does not report it.
fn warmed_up() -> cloacina::fleet::AgentOutcome {
    cloacina::fleet::AgentOutcome::Success {
        context: serde_json::Value::Null,
    }
}

/// Loads the job's package and runs its one task (CLOACINA-T-1028). It runs
/// in a worker process, or in the agent process for a task with the mark
/// `inline`.
///
/// The function calls `started` when it has loaded the package and the task
/// is about to run. The caller gives `time_limit` for an inline task, and
/// the function drops its future at the limit (a blocking body continues). A
/// worker gets no limit: the agent holds the clock and kills the process.
pub(crate) async fn run_job(
    job: worker::WorkerJob,
    time_limit: Option<Duration>,
    started: impl FnOnce(),
) -> cloacina::fleet::AgentOutcome {
    let worker::WorkerJob {
        packet,
        secrets,
        package,
        work_dir,
        warm_up,
        #[cfg(test)]
        test_action,
        ..
    } = job;
    #[cfg(test)]
    if warm_up && test_action.is_some() {
        return warmed_up();
    }
    let packet = &packet;
    // CLOACINA-T-1081: the packet carries only the secrets the task's package
    // declares; any other name the task asks for is refused.
    let secrets = InMemorySecretResolver::new(secrets)
        .refusing_unsent()
        .into_arc();

    #[cfg(test)]
    if let Some(action) = test_action {
        // `Load` stands in for a package load: it runs before `Started`.
        if !matches!(action, worker::tests::TestAction::Load { .. }) {
            started();
        }
        return worker::tests::run_test_action(action, Some(secrets)).await;
    }

    // 3. Resolve (or build) the per-package runtime, cached by digest.
    //
    // In the agent process (inline tasks) the load is done once per package
    // and the populated Runtime is reused: re-importing a Python module in a
    // live interpreter is a no-op (so the `@task` decorators wouldn't re-run
    // and the new Runtime would be empty), and for Rust it avoids a redundant
    // dlopen per task. A worker process loads its one package one time.
    let digest = package.digest.clone();
    let is_python = packet.language.as_deref() == Some("python");
    let runtime = {
        // The lock is held across a (one-time, per-digest) load so concurrent
        // packets for the same package don't double-load; cache hits are a quick
        // map lookup + Arc clone.
        let mut cache = loaded_runtimes().lock().await;
        if let Some(rt) = cache.get(&digest) {
            rt.clone()
        } else {
            let rt = Arc::new(cloacina::Runtime::new());
            let loaded = if is_python {
                load_python_package(packet, &package, &work_dir, &rt).await
            } else {
                load_rust_cdylib(packet, &package, &rt).await
            };
            if let Err(out) = loaded {
                return out;
            }
            cache.insert(digest.clone(), rt.clone());
            rt
        }
    };
    if warm_up {
        return warmed_up();
    }

    // 4. Resolve the task by namespace string.
    let namespace = match cloacina::parse_namespace(&packet.task_name) {
        Ok(ns) => ns,
        Err(e) => {
            return cloacina::fleet::AgentOutcome::Failure {
                message: format!("parse_namespace({}): {}", packet.task_name, e),
                classification: cloacina::fleet::FailureClassification::Validation,
                retry_hint: None,
            };
        }
    };
    let Some(task) = runtime.get_task(&namespace) else {
        return cloacina::fleet::AgentOutcome::Failure {
            message: format!(
                "task `{}` not registered after loading package (registered: {:?})",
                packet.task_name,
                runtime
                    .task_namespaces()
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
            ),
            classification: cloacina::fleet::FailureClassification::Validation,
            retry_hint: None,
        };
    };

    // 5. Build context from the work packet.
    let mut context = match build_context(&packet.context) {
        Ok(c) => c,
        Err(e) => {
            return cloacina::fleet::AgentOutcome::Failure {
                message: format!("build context: {}", e),
                classification: cloacina::fleet::FailureClassification::Validation,
                retry_hint: None,
            };
        }
    };

    // 5b. The task's secrets, which the agent unwrapped: an in-memory resolver
    //     attached to the Context, so the task body reads them via
    //     `ctx.secret(name)`. The plain values live only in this resolver,
    //     only for the run. CLOACINA-T-1081: a name the packet does not carry
    //     is refused.
    context.set_secret_resolver(secrets);

    // 6. Execute inside the task's span (CLOACINA-T-1024): a log line written
    //    while the task runs carries the tenant, workflow, run, task, attempt
    //    and dispatch. An inline task runs under the packet's time limit; a
    //    worker is held to it by the agent.
    use tracing::Instrument as _;
    let task_span = cloacina::task_logs::task_span(
        packet.tenant_id.as_deref().unwrap_or("public"),
        &packet.task_name,
        &packet.workflow_execution_id,
        packet.attempt,
        packet.dispatch_id.as_deref(),
    );
    started();
    let run = async {
        match time_limit {
            Some(limit) => tokio::time::timeout(limit, task.execute(context)).await,
            None => Ok(task.execute(context).await),
        }
    };
    match run.instrument(task_span).await {
        Ok(Ok(output)) => {
            let output_value = context_to_value(&output);
            cloacina::fleet::AgentOutcome::Success {
                context: output_value,
            }
        }
        // CLOACINA-T-1261: a context error from `?` names the task.
        // CLOACINA-T-1354: the task's retry hint goes to the server.
        Ok(Err(e)) => cloacina::fleet::AgentOutcome::Failure {
            retry_hint: e.retry_hint(),
            message: e.with_task_id(task.id()).to_string(),
            classification: cloacina::fleet::FailureClassification::TaskError,
        },
        Err(_) => cloacina::fleet::AgentOutcome::Failure {
            message: format!("task exceeded timeout of {}s", packet.timeout_seconds),
            classification: cloacina::fleet::FailureClassification::Timeout,
            retry_hint: None,
        },
    }
}

/// GETs the artifact from `/v1/agent/artifact/{digest}`, and caches it under
/// `cache_dir/<digest>.<ext>` by the content-addressed digest. Returns the
/// path. On a cache hit, the function makes no REST call.
async fn fetch_and_cache_artifact(
    http: &reqwest::Client,
    server: &str,
    api_key: &str,
    artifact: &cloacina::fleet::ArtifactRef,
    cache_dir: &std::path::Path,
) -> Result<std::path::PathBuf> {
    let ext = library_extension();
    let cached = cache_dir.join(format!("{}.{}", artifact.digest, ext));
    if cached.exists() {
        debug!(path = ?cached, digest = %artifact.digest, "artifact cache hit");
        return Ok(cached);
    }

    let url = if artifact.fetch_url.starts_with("http") {
        artifact.fetch_url.clone()
    } else {
        format!(
            "{}{}",
            server.trim_end_matches('/'),
            if artifact.fetch_url.starts_with('/') {
                artifact.fetch_url.clone()
            } else {
                format!("/{}", artifact.fetch_url)
            }
        )
    };
    debug!(url = %url, digest = %artifact.digest, "fetching artifact");

    let bytes = http
        .get(&url)
        .bearer_auth(api_key)
        .send()
        .await
        .with_context(|| format!("GET {}", url))?
        .error_for_status()
        .with_context(|| format!("HTTP error from {}", url))?
        .bytes()
        .await
        .with_context(|| format!("read body from {}", url))?;

    std::fs::create_dir_all(cache_dir)
        .with_context(|| format!("create cache dir {:?}", cache_dir))?;
    // Atomic write via tmp + rename so a concurrent reader never sees a
    // half-written file under the digest path.
    let tmp = cache_dir.join(format!("{}.{}.tmp", artifact.digest, ext));
    std::fs::write(&tmp, &bytes).with_context(|| format!("write tmp {:?}", tmp))?;
    std::fs::rename(&tmp, &cached).with_context(|| format!("rename {:?} -> {:?}", tmp, cached))?;
    debug!(path = ?cached, bytes = bytes.len(), "artifact cached");
    Ok(cached)
}

fn library_extension() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    }
}

/// Converts the work packet's `serde_json::Value` (an Object or Null) into a
/// `Context<serde_json::Value>`.
fn build_context(
    value: &serde_json::Value,
) -> Result<cloacina::Context<serde_json::Value>, anyhow::Error> {
    let mut ctx = cloacina::Context::<serde_json::Value>::new();
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                ctx.insert(k.as_str(), v.clone())
                    .map_err(|e| anyhow!("insert {}: {}", k, e))?;
            }
            Ok(ctx)
        }
        serde_json::Value::Null => Ok(ctx),
        other => bail!(
            "WorkPacket.context must be a JSON object or null, got {}",
            kind_of(other)
        ),
    }
}

fn kind_of(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Converts a `Context<serde_json::Value>` back into a JSON object. Then the
/// reconciliation of the server's `FleetExecutor` can pass it to the
/// Success branch of the shared `TaskResultHandler::handle_outcome`.
fn context_to_value(ctx: &cloacina::Context<serde_json::Value>) -> serde_json::Value {
    let map: serde_json::Map<String, serde_json::Value> = ctx
        .data()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    serde_json::Value::Object(map)
}

// ────────────────────────────────────────────────────────────────────
// URL construction.
// ────────────────────────────────────────────────────────────────────

fn ws_url_for(server: &str, agent_id: &str, ticket: &str) -> Result<String> {
    let trimmed = server.trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else {
        bail!("server must start with http:// or https://: {}", server);
    };
    let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, agent_id);
    // `:` is unreserved in RFC 3986 path segments but encode for resilience.
    let recipient_enc = recipient.replace(':', "%3A");
    Ok(format!(
        "{}/v1/ws/delivery/{}?token={}",
        ws_base, recipient_enc, ticket
    ))
}

/// The URL with no query, for logs and error text. The query of the delivery
/// WebSocket URL is `?token=<ticket>`, a credential (CLOACINA-T-1040).
fn without_query(url: &str) -> &str {
    url.split_once('?').map_or(url, |(base, _)| base)
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max { s } else { &s[..max] }
}

// Silence the unused `Serialize` import if `serde_json` no-ops above ever change.
const _: fn() = || {
    fn _assert_serialize<T: Serialize>() {}
    _assert_serialize::<AgentResultRequest>();
};

#[cfg(test)]
mod tests {
    use super::*;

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

    /// CLOACINA-T-1083: an agent logs its key's expiry at start, and warns
    /// when the key expires in less than 10 days.
    #[test]
    fn the_agent_logs_its_key_expiry_and_warns_10_days_before() {
        let now = chrono::Utc::now();
        assert_eq!(key_expiry_log(None, now), KeyExpiryLog::None);
        let in_days = |d: i64| (now + chrono::Duration::days(d)).to_rfc3339();
        assert!(matches!(
            key_expiry_log(Some(&in_days(30)), now),
            KeyExpiryLog::ExpiresAt(_)
        ));
        assert!(matches!(
            key_expiry_log(Some(&in_days(9)), now),
            KeyExpiryLog::ExpiresSoon(_)
        ));
        assert!(matches!(
            key_expiry_log(Some(&in_days(-1)), now),
            KeyExpiryLog::ExpiresSoon(_)
        ));
        assert_eq!(
            key_expiry_log(Some("next week"), now),
            KeyExpiryLog::Unreadable("next week".to_string())
        );
    }
    use cloacina::fleet::{AgentOutcome, ArtifactRef};

    // ── CLOACINA-T-1015: the result POST is retried ──────────────────────

    /// A local HTTP server that answers each request with the next status of
    /// `statuses` (the last one repeats) and counts the requests.
    async fn result_server(statuses: Vec<u16>) -> (String, Arc<AtomicU32>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU32::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let n = counter.fetch_add(1, Ordering::SeqCst) as usize;
                let status = statuses[n.min(statuses.len() - 1)];
                tokio::spawn(async move {
                    // Read the head and the body the head announces.
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let Ok(read) = sock.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..read]);
                        let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                        if let Some(head_end) = text.find("\r\n\r\n") {
                            let want = text
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if buf.len() >= head_end + 4 + want {
                                break;
                            }
                        }
                    }
                    let body = r#"{"protocol_version":1}"#;
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn a_report() -> AgentResultRequest {
        AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id: "agent-a".into(),
            task_execution_id: "00000000-0000-0000-0000-000000000001".into(),
            attempt: 1,
            dispatch_id: Some("d1".into()),
            duration_ms: 1,
            outcome: cloacina::fleet::AgentOutcome::Success {
                context: serde_json::json!({}),
            },
            output: None,
        }
    }

    /// CLOACINA-T-1051: the server answers 409 to a register for an agent id
    /// that another key holds. The agent tells that from any other failure,
    /// so it can drop an id the server assigned and get a new one.
    #[tokio::test]
    async fn a_refused_agent_id_is_told_from_other_register_failures() {
        async fn try_register(status: u16) -> anyhow::Error {
            let (server, _hits) = result_server(vec![status]).await;
            register(
                &reqwest::Client::new(),
                &server,
                "key",
                &Some("agent-a".to_string()),
                1,
                "aarch64-apple-darwin",
                &[],
                Vec::new(),
                None,
                None,
            )
            .await
            .expect_err("the register fails")
        }
        assert!(is_agent_id_taken(&try_register(409).await));
        assert!(!is_agent_id_taken(&try_register(403).await));
        assert!(!is_agent_id_taken(&try_register(500).await));
    }

    /// CLOACINA-T-1086: when the server refuses a register for the agent's
    /// release, the error keeps the server's code and message. They pass
    /// through the context that the session adds. The log line of the error
    /// shows the message with both releases.
    #[test]
    fn a_version_refusal_keeps_the_servers_message() {
        let body = r#"{"error":"agent 0.12.3 is older than this server accepts (0.13 or 0.14; server 0.14.1): upgrade the agent","code":"agent_version_unsupported"}"#;
        let refused = RegisterRefused::from_body(reqwest::StatusCode::BAD_REQUEST, body);
        assert!(refused.is_version_refusal());
        let err = anyhow::Error::from(refused).context("agent register failed");
        assert!(is_version_refusal(&err));
        assert!(!is_agent_id_taken(&err));
        let logged = format!("{err:#}");
        assert!(
            logged.contains("0.12.3") && logged.contains("0.14.1"),
            "{logged}"
        );
        assert!(logged.contains("agent_version_unsupported"), "{logged}");

        // Another 400, and a body that is not JSON, are not a version refusal.
        let other = RegisterRefused::from_body(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"bad","code":"protocol_version_mismatch"}"#,
        );
        assert!(!other.is_version_refusal());
        let text = RegisterRefused::from_body(reqwest::StatusCode::BAD_GATEWAY, "upstream down");
        assert_eq!(text.message, "upstream down");
        assert!(!is_version_refusal(&anyhow::Error::from(text)));
    }

    /// The real policy with the waits cut to milliseconds.
    fn fast_policy() -> ReportPolicy {
        ReportPolicy {
            attempt_timeout: Duration::from_secs(5),
            backoff_min: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
            min_window: Duration::from_secs(5),
        }
    }

    #[tokio::test]
    async fn result_post_is_retried_until_the_server_takes_it() {
        let (server, hits) = result_server(vec![503, 500, 200]).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            "key",
            &a_report(),
            Instant::now() + Duration::from_secs(60),
            &fast_policy(),
        )
        .await;
        assert_eq!(got, ReportDelivery::Delivered);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn result_post_is_retried_when_the_server_is_not_reachable_yet() {
        // Nothing listens on the port at first: a connection error.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &format!("http://{addr}"),
            "key",
            &a_report(),
            Instant::now(),
            &ReportPolicy {
                min_window: Duration::from_millis(100),
                ..fast_policy()
            },
        )
        .await;
        assert_eq!(
            got,
            ReportDelivery::GaveUp,
            "tried for the window, then it gives up"
        );
    }

    #[tokio::test]
    async fn result_post_rejected_for_good_is_sent_one_time() {
        for status in [400u16, 401, 403] {
            let (server, hits) = result_server(vec![status]).await;
            let http = reqwest::Client::new();
            let got = report_with_policy(
                &http,
                &server,
                "key",
                &a_report(),
                Instant::now() + Duration::from_secs(60),
                &fast_policy(),
            )
            .await;
            assert_eq!(got, ReportDelivery::Rejected, "status {status}");
            assert_eq!(hits.load(Ordering::SeqCst), 1, "status {status}");
        }
    }

    #[tokio::test]
    async fn result_post_stops_at_the_end_of_the_servers_wait() {
        let (server, hits) = result_server(vec![503]).await;
        let http = reqwest::Client::new();
        let started = Instant::now();
        let got = report_with_policy(
            &http,
            &server,
            "key",
            &a_report(),
            Instant::now() + Duration::from_millis(300),
            &ReportPolicy {
                min_window: Duration::from_millis(10),
                ..fast_policy()
            },
        )
        .await;
        assert_eq!(got, ReportDelivery::GaveUp);
        assert!(hits.load(Ordering::SeqCst) > 5, "tried all along the wait");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn result_post_stops_when_the_server_has_given_up() {
        // The server's wait is over and the minimum window is shorter than
        // the next backoff: one try, no more.
        let (server, hits) = result_server(vec![503]).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            "key",
            &a_report(),
            Instant::now(),
            &ReportPolicy {
                backoff_min: Duration::from_millis(50),
                min_window: Duration::from_millis(10),
                ..fast_policy()
            },
        )
        .await;
        assert_eq!(got, ReportDelivery::GaveUp);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn result_post_keeps_trying_for_the_minimum_window_after_the_wait_ended() {
        let (server, hits) = result_server(vec![503, 503, 200]).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            "key",
            &a_report(),
            Instant::now(),
            &fast_policy(),
        )
        .await;
        assert_eq!(got, ReportDelivery::Delivered);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    /// CLOACINA-T-1251: a server can refuse results for longer than any fixed
    /// count of tries (a database outage of minutes). It gets the result when
    /// it takes results again, while its wait for the packet continues.
    #[tokio::test]
    async fn result_is_kept_until_the_servers_wait_is_over_not_for_a_count_of_tries() {
        let mut answers = vec![503u16; 30];
        answers.push(200);
        let (server, hits) = result_server(answers).await;
        let http = reqwest::Client::new();
        let got = report_with_policy(
            &http,
            &server,
            "key",
            &a_report(),
            Instant::now() + Duration::from_secs(60),
            &ReportPolicy {
                attempt_timeout: Duration::from_secs(5),
                backoff_min: Duration::from_millis(2),
                backoff_max: Duration::from_millis(5),
                min_window: Duration::from_secs(5),
            },
        )
        .await;
        assert_eq!(got, ReportDelivery::Delivered);
        assert_eq!(hits.load(Ordering::SeqCst), 31);
    }

    #[tokio::test]
    async fn the_ack_of_a_packet_waits_for_its_report() {
        // The first POST fails; the real policy waits 1 s before the second.
        let (server, hits) = result_server(vec![503, 200]).await;
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        spawn_refusal(
            reqwest::Client::new(),
            server,
            "key".into(),
            "agent-a".into(),
            pkt("any-triple"),
            RefusalReason::Shutdown,
            "agent at max_concurrency".into(),
            ack_tx,
            991_015,
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(
            ack_rx.try_recv().is_err(),
            "no ack while the report is not delivered"
        );
        let ack = tokio::time::timeout(Duration::from_secs(10), ack_rx.recv())
            .await
            .expect("the ack comes after the report")
            .expect("ack channel open");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        match ack {
            Message::Text(t) => assert!(t.contains("991015"), "ack names the push id: {t}"),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    // ── CLOACINA-T-1058: a packet the agent cannot decode ────────────────

    /// A payload that is a work packet of another shape. It has the task's
    /// ids, and lacks fields that this agent needs (`artifact`,
    /// `timeout_seconds`). A packet from a newer or older server can do this.
    fn other_shape_payload() -> String {
        let payload = serde_json::json!({
            "protocol_version": AGENT_PROTOCOL_VERSION,
            "task_execution_id": "00000000-0000-0000-0000-000000001058",
            "firing_id": "00000000-0000-0000-0000-000000001058",
            "attempt": 1,
            "dispatch_id": "d1",
        });
        BASE64.encode(serde_json::to_vec(&payload).unwrap())
    }

    /// A local HTTP server that takes one request, answers 200, and hands
    /// the request (head and body) to the test.
    async fn capture_server() -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let Ok(read) = sock.read(&mut chunk).await else {
                    return;
                };
                if read == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let want = text
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= head_end + 4 + want {
                        break;
                    }
                }
            }
            let body = r#"{"protocol_version":1}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
            let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
        });
        (format!("http://{addr}"), rx)
    }

    /// Give the agent one push frame it cannot decode. Returns the request
    /// the server got (if one came) and whether the agent acked the push.
    async fn deliver_undecodable(
        push_id: i64,
        kind: &str,
        payload_b64: Option<&str>,
        in_flight: u32,
        max_concurrency: u32,
    ) -> (Option<String>, bool) {
        let (server, request) = capture_server().await;
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        let mut frame = serde_json::json!({"type": "push", "id": push_id, "kind": kind});
        if let Some(payload) = payload_b64 {
            frame["payload_b64"] = serde_json::json!(payload);
        }
        let _ = handle_text_frame(
            frame.to_string(),
            &reqwest::Client::new(),
            &server,
            "key",
            "agent-a",
            "any-triple",
            &Arc::new(AtomicU32::new(in_flight)),
            max_concurrency,
            &ack_tx,
            &Arc::new(tempdir()),
            &empty_key_pool(),
        )
        .await;
        // The message and the ack come from a spawned task.
        let request = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .ok()
            .and_then(|r| r.ok());
        let acked = match tokio::time::timeout(Duration::from_secs(2), ack_rx.recv()).await {
            Ok(Some(Message::Text(t))) => t.contains(&push_id.to_string()),
            _ => false,
        };
        (request, acked)
    }

    /// The agent tells the server of the push by its id, on the undecodable
    /// route, and acks the push after that.
    fn assert_told_and_acked(push_id: i64, got: (Option<String>, bool)) {
        let (request, acked) = got;
        let request = request.unwrap_or_else(|| {
            panic!("the server must learn of the packet: acked={acked}, reports=0")
        });
        assert!(
            request.starts_with("POST /v1/agent/undecodable "),
            "the route: {request}"
        );
        assert!(
            request.contains(&format!("\"push_id\":{push_id}")),
            "the message names the push id: {request}"
        );
        assert!(request.contains("\"agent_id\":\"agent-a\""), "{request}");
        assert!(acked, "the push is acked after the message");
        assert!(
            !push_registry().in_work_ids().contains(&push_id),
            "the push is not in work any more"
        );
    }

    #[tokio::test]
    async fn a_full_agent_reports_a_packet_it_cannot_decode() {
        let id = 1_058_001;
        let payload = other_shape_payload();
        let got = deliver_undecodable(id, WORK_PACKET_KIND, Some(&payload), 1, 1).await;
        assert_told_and_acked(id, got);
    }

    #[tokio::test]
    async fn an_agent_with_a_free_slot_reports_a_packet_it_cannot_decode() {
        let id = 1_058_002;
        let payload = other_shape_payload();
        let got = deliver_undecodable(id, WORK_PACKET_KIND, Some(&payload), 0, 1).await;
        assert_told_and_acked(id, got);
    }

    /// The payload carries no task id at all: not base64, not JSON, missing.
    #[tokio::test]
    async fn an_agent_reports_a_packet_with_no_readable_payload() {
        let not_json = BASE64.encode(b"\x00\xffnot json");
        let payloads = [Some("%%% not base64 %%%"), Some(not_json.as_str()), None];
        for (n, payload) in payloads.into_iter().enumerate() {
            let id = 1_058_010 + n as i64;
            let got = deliver_undecodable(id, WORK_PACKET_KIND, payload, 0, 1).await;
            assert_told_and_acked(id, got);
        }
    }

    /// A server from before the route answers 404: the agent sends the
    /// message one time and acks the push.
    #[tokio::test]
    async fn an_agent_acks_an_undecodable_packet_when_the_server_has_no_route() {
        let (server, hits) = result_server(vec![404]).await;
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        spawn_undecodable(
            reqwest::Client::new(),
            server,
            "key".into(),
            "agent-a".into(),
            "deserialize WorkPacket JSON".into(),
            ack_tx,
            1_058_020,
        );
        let ack = tokio::time::timeout(Duration::from_secs(5), ack_rx.recv())
            .await
            .expect("the ack comes")
            .expect("ack channel open");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        match ack {
            Message::Text(t) => assert!(t.contains("1058020"), "ack names the push id: {t}"),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn only_a_4xx_that_rejects_the_report_is_permanent() {
        use reqwest::StatusCode;
        for code in [400u16, 401, 403, 404, 409, 422] {
            assert!(
                is_permanent_status(StatusCode::from_u16(code).unwrap()),
                "{code}"
            );
        }
        for code in [408u16, 429, 500, 502, 503, 504] {
            assert!(
                !is_permanent_status(StatusCode::from_u16(code).unwrap()),
                "{code}"
            );
        }
    }

    #[test]
    fn default_report_policy_is_bounded_by_the_servers_wait() {
        let p = ReportPolicy::default();
        // The waits between the tries: 1, 2, 4, 8, then 15 s each.
        assert_eq!(p.backoff_min, Duration::from_secs(1));
        assert_eq!(p.backoff_max, Duration::from_secs(15));
        // CLOACINA-T-1251: the tries go on for the server's whole wait: the
        // limit, the grace and the late window (900 + 30 + 900 s here).
        let now = Instant::now();
        assert_eq!(
            server_wait_end(now, 900),
            now + Duration::from_secs(900 + 30 + 900)
        );
    }

    #[test]
    fn push_registry_starts_one_worker_per_push_id() {
        // CLOACINA-T-1011: a re-push of a packet in work is not a new start.
        let mut r = PushRegistry::default();
        assert_eq!(r.begin(7), PushState::New);
        assert_eq!(r.begin(7), PushState::InWork);
        assert_eq!(r.in_work_ids(), vec![7]);
        r.finish(7);
        assert!(r.in_work_ids().is_empty());
        assert_eq!(r.begin(7), PushState::Done);
    }

    #[test]
    fn push_registry_abandon_lets_the_push_start_again() {
        let mut r = PushRegistry::default();
        assert_eq!(r.begin(3), PushState::New);
        r.abandon(3);
        assert_eq!(r.begin(3), PushState::New);
    }

    #[test]
    fn push_registry_forgets_the_oldest_finished_ids() {
        let mut r = PushRegistry::default();
        for id in 0..(DONE_PUSH_MEMORY as i64 + 1) {
            assert_eq!(r.begin(id), PushState::New);
            r.finish(id);
        }
        assert_eq!(r.done.len(), DONE_PUSH_MEMORY);
        assert_eq!(r.begin(1), PushState::Done);
        // Id 0 was the oldest and is forgotten.
        assert_eq!(r.begin(0), PushState::New);
    }

    fn pkt(triple: &str) -> WorkPacket {
        WorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: "t1".into(),
            workflow_execution_id: "w1".into(),
            task_name: "ns::task".into(),
            attempt: 1,
            context: serde_json::json!({}),
            artifact: ArtifactRef {
                digest: "deadbeef".into(),
                fetch_url: "/v1/agent/artifact/deadbeef".into(),
                build_target_triple: triple.into(),
            },
            timeout_seconds: 60,
            tenant_id: None,
            language: Some("rust".into()),
            wrapped_secrets: Vec::new(),
            secret_key_id: None,
            workflow_secret_refs: Vec::new(),
            dispatch_id: None,
            pool: None,
            cpu_millis: None,
            memory_bytes: None,
            inline: false,
            output_max_bytes: None,
        }
    }

    // CLOACINA-T-1027: the totals an agent reports come from `--cpu` and
    // `--memory` (or their env vars), in the Kubernetes forms.
    #[test]
    fn agent_totals_are_read_from_the_flags() {
        assert_eq!(
            agent_totals(Some("4"), Some("32Gi")).unwrap(),
            (Some(4000), Some(32 << 30))
        );
        assert_eq!(
            agent_totals(Some("500m"), Some("512Mi")).unwrap(),
            (Some(500), Some(512 << 20))
        );
        // The managed Deployment and a hand start can give one and not the other.
        assert_eq!(
            agent_totals(None, Some("1Gi")).unwrap(),
            (None, Some(1 << 30))
        );
    }

    #[test]
    fn an_agent_with_no_totals_reports_none() {
        assert_eq!(agent_totals(None, None).unwrap(), (None, None));
        // An env var set to nothing is "not set".
        assert_eq!(agent_totals(Some(""), Some("  ")).unwrap(), (None, None));
    }

    #[test]
    fn a_bad_total_stops_the_agent_and_names_the_flag() {
        let err = agent_totals(Some("lots"), None).unwrap_err().to_string();
        assert!(err.contains("--cpu"), "{err}");
        let err = agent_totals(None, Some("32GB")).unwrap_err().to_string();
        assert!(err.contains("--memory"), "{err}");
        let err = agent_totals(Some("0"), None).unwrap_err().to_string();
        assert!(err.contains("zero"), "{err}");
    }

    #[test]
    fn the_total_flags_parse_from_the_command_line() {
        let args = Args::try_parse_from([
            "cloacina-agent",
            "--server",
            "http://localhost:8080",
            "--pool",
            "large",
            "--cpu",
            "8",
            "--memory",
            "64Gi",
        ])
        .expect("the flags parse");
        assert_eq!(args.cpu.as_deref(), Some("8"));
        assert_eq!(args.memory.as_deref(), Some("64Gi"));
        assert_eq!(
            agent_totals(args.cpu.as_deref(), args.memory.as_deref()).unwrap(),
            (Some(8000), Some(64u64 << 30))
        );
    }

    fn empty_key_pool() -> Arc<AsyncMutex<AgentKeyPool>> {
        Arc::new(AsyncMutex::new(AgentKeyPool::new()))
    }

    /// CLOACINA-T-1172: the agent makes the keys that the server's shared pool
    /// lacks, at most the target for one answer. It does this also while it
    /// holds a full pool of its own. Before, it made only
    /// `target - its own count`, so a replica that asked got nothing while the
    /// agent held 32 keys.
    #[test]
    fn the_agent_mints_what_the_server_asks_for() {
        assert_eq!(keys_to_mint(0), 0);
        assert_eq!(keys_to_mint(5), 5);
        assert_eq!(keys_to_mint(KEY_POOL_TARGET), KEY_POOL_TARGET);
        assert_eq!(keys_to_mint(1000), KEY_POOL_TARGET);
    }

    // The target_triple mismatch path is tested at the helper level — the
    // OQ-6 short-circuit is the very first thing `process_work_packet` does,
    // so we exercise the same branch by calling it with a never-reachable
    // server URL (the mismatch must short-circuit before any fetch attempt).
    #[tokio::test]
    async fn target_triple_mismatch_refuses_pre_fetch() {
        let agent_triple = "aarch64-apple-darwin";
        let packet = pkt("x86_64-unknown-linux-gnu");
        let http = reqwest::Client::new();
        let tmp = tempdir();
        // Server URL is deliberately bogus — if the triple check didn't
        // short-circuit, the fetch would error out and we'd see
        // `ArtifactFetchFailed`, not `TargetTripleMismatch`.
        let outcome = process_work_packet(
            &packet,
            agent_triple,
            &http,
            "http://nowhere.invalid:1",
            "ignored-key",
            tmp.as_path(),
            &empty_key_pool(),
            &worker::settings(),
        )
        .await;
        assert!(matches!(
            outcome,
            worker::PacketEnd::Report(AgentOutcome::Refused {
                reason: RefusalReason::TargetTripleMismatch,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn artifact_fetch_failure_refuses() {
        // Triple matches (so we get past OQ-6) but server URL is unreachable.
        let agent_triple = host_target_triple();
        let packet = pkt(&agent_triple);
        let http = reqwest::Client::new();
        let tmp = tempdir();
        let outcome = process_work_packet(
            &packet,
            &agent_triple,
            &http,
            "http://127.0.0.1:1",
            "ignored",
            tmp.as_path(),
            &empty_key_pool(),
            &worker::settings(),
        )
        .await;
        assert!(matches!(
            outcome,
            worker::PacketEnd::Report(AgentOutcome::Refused {
                reason: RefusalReason::ArtifactFetchFailed,
                ..
            })
        ));
    }

    // ── CLOACINA-T-1028: worker processes, limits, cancel ────────────────

    /// What the agent offers to tasks is its memory less its own share.
    #[test]
    fn the_agent_offers_its_memory_less_its_own_share() {
        let reserved = reserved_memory("128Mi").unwrap();
        assert_eq!(reserved, 128 << 20);
        assert_eq!(
            offered_memory(Some(32 << 30), reserved).unwrap(),
            Some((32u64 << 30) - (128 << 20))
        );
        assert_eq!(offered_memory(None, reserved).unwrap(), None);
        // `0` keeps nothing back.
        assert_eq!(reserved_memory("0").unwrap(), 0);
        assert_eq!(offered_memory(Some(1 << 30), 0).unwrap(), Some(1 << 30));
        // The default of the flag is the shared default.
        assert_eq!(
            reserved_memory(&parse_args(&[]).reserved_memory).unwrap(),
            cloacina::fleet::DEFAULT_AGENT_RESERVED_MEMORY_BYTES
        );
    }

    #[test]
    fn an_agent_with_no_memory_left_for_tasks_does_not_start() {
        let err = offered_memory(Some(100 << 20), 128 << 20)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--reserved-memory"), "{err}");
        assert!(err.contains("100Mi") && err.contains("128Mi"), "{err}");
        let err = reserved_memory("lots").unwrap_err().to_string();
        assert!(err.contains("--reserved-memory"), "{err}");
    }

    /// The agent's settings give a task with no request its share: the
    /// offered memory over the slots.
    #[test]
    fn worker_settings_give_a_task_with_no_request_its_share() {
        let args = parse_args(&[
            "--memory",
            "1Gi",
            "--reserved-memory",
            "224Mi",
            "--max-concurrency",
            "4",
            "--task-address-space-factor",
            "0",
        ]);
        let settings = worker_settings_from(&args, &tempdir()).unwrap();
        // 1Gi less 224Mi is 800Mi; over 4 slots, 200Mi. On a host whose own
        // cgroup has a lower limit than 1Gi the share is smaller.
        let share = settings.default_memory_limit.expect("a share");
        assert!(share <= 200 << 20, "{share}");
        assert_eq!(settings.address_space_factor, 0);
        assert_eq!(settings.args, vec![worker::WORKER_ARG.to_string()]);

        let bad = parse_args(&["--memory", "64Mi"]);
        assert!(worker_settings_from(&bad, &tempdir()).is_err());
    }

    /// CLOACINA-T-1398: with `--extra-ca-bundle`, the workers get its path in
    /// `CLOACINA_EXTRA_CA_BUNDLE`, and a worker reads it at its first job. The
    /// agent refuses a file that it cannot use, and names its path.
    #[test]
    fn the_workers_get_the_path_of_the_extra_ca_bundle() {
        use cloacina::registry::loader::extra_ca;
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let dir = tempdir();
        let bad = dir.join("bad.pem");
        std::fs::write(&bad, "not a certificate\n").unwrap();
        let err = extra_ca::install_from_path(Some(&bad))
            .unwrap_err()
            .to_string();
        assert!(err.contains(&bad.display().to_string()), "{err}");

        // The test CA of `tls.rs`.
        let pem = "-----BEGIN CERTIFICATE-----
MIIBnjCCAUOgAwIBAgIUfkN4aMUrFO/E3cPa88tW88sGLOowCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTAgFw0yNjExMjcyMjE0NTJaGA8y
MTI2MTEwMzIyMTQ1MlowGzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABHHbKpLz77G7Cjfz7F1sBYKpuCOPB/5fNK7C
bVQqSW6+g1Ouo2wGounO4qQEq/rqOgNZrag/e0nwHgjeBO7nOSWjYzBhMB0GA1Ud
DgQWBBQPVObDqyll4COcSgfZmwPmdwW1CTAfBgNVHSMEGDAWgBQPVObDqyll4COc
SgfZmwPmdwW1CTAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggq
hkjOPQQDAgNJADBGAiEA4lKn+iviOItlhJz8LxsxoJQIbtikQP40kSpjCiaUu28C
IQC0jrq7JYgeR4eO19kvpDf+Yo4jlOqxrdgy91fR5Z/v1w==
-----END CERTIFICATE-----
";
        let good = dir.join("ca-bundle.pem");
        std::fs::write(&good, pem).unwrap();
        extra_ca::install_from_path(Some(&good)).unwrap();
        let settings = worker_settings_from(&parse_args(&[]), &dir).unwrap();
        assert_eq!(
            settings.env,
            vec![(
                extra_ca::EXTRA_CA_BUNDLE_ENV.to_string(),
                good.to_string_lossy().into_owned()
            )]
        );
    }

    /// A cancel push stops nothing that does not run. The agent remembers it
    /// and acks it. No report goes to the server for it.
    #[tokio::test]
    async fn a_cancel_push_is_acked_and_remembered() {
        let payload = serde_json::to_vec(&CancelPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: "00000000-0000-0000-0000-000000001028".into(),
            dispatch_id: "dispatch-of-the-cancel-push-test".into(),
            reason: "the result wait ended".into(),
        })
        .unwrap();
        let frame = serde_json::json!({
            "type": "push",
            "id": 1_028_001,
            "kind": CANCEL_PACKET_KIND,
            "payload_b64": BASE64.encode(payload),
        });
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        handle_text_frame(
            frame.to_string(),
            &reqwest::Client::new(),
            "http://127.0.0.1:1",
            "key",
            "agent-a",
            "any-triple",
            &Arc::new(AtomicU32::new(0)),
            1,
            &ack_tx,
            &Arc::new(tempdir()),
            &empty_key_pool(),
        )
        .await
        .unwrap();
        match ack_rx.try_recv() {
            Ok(Message::Text(t)) => assert!(t.contains("1028001"), "{t}"),
            other => panic!("the cancel is acked at once: {other:?}"),
        }
        assert!(worker::dispatch_registry().is_cancelled("dispatch-of-the-cancel-push-test"));

        // The packet of that dispatch arrives after: it is not started.
        let mut late = pkt(&host_target_triple());
        late.dispatch_id = Some("dispatch-of-the-cancel-push-test".into());
        let end = process_work_packet(
            &late,
            &host_target_triple(),
            &reqwest::Client::new(),
            "http://127.0.0.1:1",
            "key",
            tempdir().as_path(),
            &empty_key_pool(),
            &worker::settings(),
        )
        .await;
        assert!(matches!(end, worker::PacketEnd::Cancelled), "{end:?}");
    }

    fn tempdir() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("cloacina-agent-test-{}", rand_suffix()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn rand_suffix() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            .to_string()
    }

    #[test]
    fn build_context_accepts_object_or_null() {
        let v = serde_json::json!({"k1": 1, "k2": "x"});
        let ctx = build_context(&v).unwrap();
        assert_eq!(ctx.get("k1"), Some(&serde_json::json!(1)));
        let null_ctx = build_context(&serde_json::Value::Null).unwrap();
        assert!(null_ctx.data().is_empty());
    }

    #[test]
    fn build_context_rejects_non_object_non_null() {
        let v = serde_json::json!([1, 2, 3]);
        assert!(build_context(&v).is_err());
    }

    #[test]
    fn context_to_value_round_trips_through_build_context() {
        let v = serde_json::json!({"a": 1, "b": "two"});
        let ctx = build_context(&v).unwrap();
        let back = context_to_value(&ctx);
        assert_eq!(back, v);
    }

    #[test]
    fn ws_url_for_handles_https_and_http() {
        let url = ws_url_for("https://api.example.com:8443", "abc-123", "tk").unwrap();
        assert_eq!(
            url,
            "wss://api.example.com:8443/v1/ws/delivery/agent%3Aabc-123?token=tk"
        );
        let url = ws_url_for("http://localhost:8080/", "abc", "tk").unwrap();
        assert_eq!(
            url,
            "ws://localhost:8080/v1/ws/delivery/agent%3Aabc?token=tk"
        );
    }

    #[test]
    fn without_query_removes_the_ticket_from_the_ws_url() {
        let url = ws_url_for("https://api.example.com:8443", "abc-123", "tk-secret").unwrap();
        let logged = without_query(&url);
        assert_eq!(
            logged,
            "wss://api.example.com:8443/v1/ws/delivery/agent%3Aabc-123"
        );
        assert!(!logged.contains("token"));
        assert!(!logged.contains("tk-secret"));
        // A URL with no query is unchanged.
        assert_eq!(
            without_query("ws://localhost:8080/v1/x"),
            "ws://localhost:8080/v1/x"
        );
    }

    #[test]
    fn ws_url_for_rejects_unsupported_scheme() {
        assert!(ws_url_for("ftp://x", "y", "z").is_err());
    }

    // ── CLOACINA-T-1033: the agent's key leaves the environment ──────────

    /// The tests below change the process environment; they take this lock so
    /// that only one of them does at a time.
    static KEY_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn parse_args(extra: &[&str]) -> Args {
        let mut argv = vec!["cloacina-agent", "--server", "http://server.invalid"];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv).expect("arguments parse")
    }

    #[test]
    fn api_key_is_gone_from_the_environment_after_startup_handling() {
        let _guard = KEY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the lock keeps the other tests of this group away, and no
        // other test of this crate reads or writes this variable.
        unsafe { std::env::set_var(API_KEY_ENV, "clk_test_environment_form") };

        // The same three steps as `main`.
        let mut args = parse_args(&[]);
        args.api_key = unsafe { take_api_key_from_env() };
        resolve_api_key(&mut args).expect("the key came from the environment");

        assert_eq!(args.api_key, "clk_test_environment_form");
        assert!(std::env::var_os(API_KEY_ENV).is_none());
        assert!(
            std::env::vars_os().all(|(_, v)| v != "clk_test_environment_form"),
            "no variable holds the key"
        );
    }

    #[test]
    fn api_key_is_read_from_a_file_and_the_file_stays() {
        let _guard = KEY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::remove_var(API_KEY_ENV) };
        let dir = tempdir();
        let path = dir.join("api-key");
        std::fs::write(&path, "clk_test_file_form\n").unwrap();

        let mut args = parse_args(&["--api-key-file", path.to_str().unwrap()]);
        args.api_key = unsafe { take_api_key_from_env() };
        resolve_api_key(&mut args).expect("the key came from the file");

        assert_eq!(args.api_key, "clk_test_file_form");
        assert!(path.exists(), "a restart reads the file again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_key_must_come_from_exactly_one_place() {
        let _guard = KEY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::remove_var(API_KEY_ENV) };
        let dir = tempdir();
        let path = dir.join("api-key");

        // Neither.
        let mut args = parse_args(&[]);
        let err = resolve_api_key(&mut args).unwrap_err().to_string();
        assert!(err.contains("no API key"), "{err}");

        // Both: the variable, as `main` takes it, and a file.
        std::fs::write(&path, "clk_test_file_form").unwrap();
        let mut args = parse_args(&["--api-key-file", path.to_str().unwrap()]);
        args.api_key = "clk_test_environment_form".to_string();
        let err = resolve_api_key(&mut args).unwrap_err().to_string();
        assert!(err.contains("one way"), "{err}");

        // An empty file.
        std::fs::write(&path, "\n").unwrap();
        let mut args = parse_args(&["--api-key-file", path.to_str().unwrap()]);
        let err = resolve_api_key(&mut args).unwrap_err().to_string();
        assert!(err.contains("is empty"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// CLOACINA-T-1256: `/proc/<pid>/cmdline` is world-readable, also by a
    /// task in a worker, so a key on the command line is a key the task can
    /// read. The agent refuses the flag, names the two ways that stay, and
    /// does not repeat the key.
    #[test]
    fn the_api_key_flag_is_refused_and_the_message_names_the_replacement() {
        let _guard = KEY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::remove_var(API_KEY_ENV) };
        let mut args = parse_args(&["--api-key", "clk_test_flag_form"]);
        let err = resolve_api_key(&mut args)
            .expect_err("a key on the command line is refused")
            .to_string();
        assert!(err.contains("--api-key"), "{err}");
        assert!(err.contains(API_KEY_ENV), "{err}");
        assert!(err.contains("--api-key-file"), "{err}");
        assert!(!err.contains("clk_test_flag_form"), "{err}");
        assert!(args.api_key.is_empty(), "the flag's value is not taken");
    }

    /// `/proc/self/environ` shows the environment that the process started
    /// with. So the check needs a process that started with the key. This
    /// test runs itself again as a child with the key set. The child does the
    /// start-up handling and reads its own `/proc/self/environ`.
    #[cfg(target_os = "linux")]
    #[test]
    fn start_time_environment_no_longer_shows_the_key() {
        const CHILD: &str = "CLOACINA_AGENT_TEST_ENVIRON_CHILD";
        const VALUE: &str = "clk_test_start_time_environment";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::start_time_environment_no_longer_shows_the_key",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(API_KEY_ENV, VALUE)
                .output()
                .expect("run the child");
            assert!(
                out.status.success(),
                "child failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let holds_key = |bytes: &[u8]| bytes.windows(VALUE.len()).any(|w| w == VALUE.as_bytes());
        let before = std::fs::read("/proc/self/environ").unwrap();
        assert!(
            holds_key(&before),
            "control: the child started with the key"
        );
        // SAFETY: the child runs this one test; nothing else touches the
        // environment.
        unsafe { remove_api_key_from_env() };
        let after = std::fs::read("/proc/self/environ").unwrap();
        assert!(!holds_key(&after), "the key is still in /proc/self/environ");
    }

    // ── CLOACINA-T-1048: the unpack limit is a setting ───────────────────

    #[test]
    fn max_unpacked_bytes_flag_defaults_to_500_mib_and_is_read() {
        assert_eq!(parse_args(&[]).max_unpacked_bytes, 524_288_000);
        assert_eq!(
            parse_args(&["--max-unpacked-bytes", "1073741824"]).max_unpacked_bytes,
            1_073_741_824
        );
    }

    // ── CLOACINA-T-1176: a heartbeat answered 404 starts a new session ───

    /// Read one HTTP request: the head and the body the head announces.
    async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(read) = sock.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
            if let Some(head_end) = text.find("\r\n\r\n") {
                let want = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= head_end + 4 + want {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    /// A stand-in server for whole sessions. It takes a register and records
    /// its body. It gives a socket ticket, and holds the delivery socket open
    /// until the agent closes it. It answers the first `lost_beats`
    /// heartbeats with the server's 404 for an unknown agent, then 200. It
    /// sends a 404 only while a delivery socket is open.
    struct SessionServer {
        url: String,
        registers: Arc<std::sync::Mutex<Vec<String>>>,
        heartbeats: Arc<AtomicU32>,
        /// Delivery socket requests (a GET) the server read.
        socket_requests: Arc<AtomicU32>,
        /// Delivery sockets whose handshake finished.
        sockets_opened: Arc<AtomicU32>,
        sockets_closed: Arc<AtomicU32>,
    }

    async fn session_server(lost_beats: u32) -> SessionServer {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let registers = Arc::new(std::sync::Mutex::new(Vec::new()));
        let heartbeats = Arc::new(AtomicU32::new(0));
        let sockets_closed = Arc::new(AtomicU32::new(0));
        let (regs, beats, closed) = (
            registers.clone(),
            heartbeats.clone(),
            sockets_closed.clone(),
        );
        let socket_requests = Arc::new(AtomicU32::new(0));
        let sockets_opened = Arc::new(AtomicU32::new(0));
        let (gets, opened) = (socket_requests.clone(), sockets_opened.clone());
        // CLOACINA-T-1264: the count of open sockets, for the heartbeats
        // that wait for one.
        let open_now = Arc::new(tokio::sync::watch::Sender::new(0u32));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (regs, beats, closed) = (regs.clone(), beats.clone(), closed.clone());
                let (gets, opened, open_now) = (gets.clone(), opened.clone(), open_now.clone());
                tokio::spawn(async move {
                    // The delivery socket is the one GET.
                    let mut first = [0u8; 4];
                    loop {
                        match sock.peek(&mut first).await {
                            Ok(n) if n >= 4 => break,
                            Ok(0) | Err(_) => return,
                            Ok(_) => tokio::task::yield_now().await,
                        }
                    }
                    if &first == b"GET " {
                        gets.fetch_add(1, Ordering::SeqCst);
                        let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
                            return;
                        };
                        opened.fetch_add(1, Ordering::SeqCst);
                        open_now.send_modify(|n| *n += 1);
                        while let Some(Ok(_)) = ws.next().await {}
                        closed.fetch_add(1, Ordering::SeqCst);
                        open_now.send_modify(|n| *n -= 1);
                        return;
                    }
                    let request = read_request(&mut sock).await;
                    let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                    let (status, body) = match path.as_str() {
                        "/v1/agent/register" => {
                            regs.lock().unwrap().push(request.clone());
                            (
                                200,
                                serde_json::json!({
                                    "protocol_version": AGENT_PROTOCOL_VERSION,
                                    "agent_id": "agent-1176",
                                    "heartbeat_interval_seconds": 1,
                                })
                                .to_string(),
                            )
                        }
                        "/v1/auth/ws-ticket" => (200, r#"{"ticket":"t"}"#.to_string()),
                        "/v1/agent/heartbeat" => {
                            if beats.fetch_add(1, Ordering::SeqCst) < lost_beats {
                                // The case under test: the server loses a
                                // session whose delivery socket is open. The
                                // agent's first heartbeat goes out before it
                                // opens its socket, so the answer waits for
                                // the socket (CLOACINA-T-1264).
                                let _ = open_now.subscribe().wait_for(|n| *n > 0).await;
                                (
                                    404,
                                    r#"{"error":"agent not registered: agent-1176 (re-register)","code":"agent_not_registered"}"#
                                        .to_string(),
                                )
                            } else {
                                (
                                    200,
                                    serde_json::json!({
                                        "protocol_version": AGENT_PROTOCOL_VERSION,
                                        "replenish_keys": 0,
                                    })
                                    .to_string(),
                                )
                            }
                        }
                        _ => (
                            200,
                            serde_json::json!({
                                "protocol_version": AGENT_PROTOCOL_VERSION,
                                "accepted": 0,
                            })
                            .to_string(),
                        ),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        SessionServer {
            url,
            registers,
            heartbeats,
            socket_requests,
            sockets_opened,
            sockets_closed,
        }
    }

    fn heartbeat_task(server: String) -> tokio::task::JoinHandle<HeartbeatEnd> {
        spawn_heartbeat_loop(
            reqwest::Client::new(),
            server,
            "key".into(),
            "agent-a".into(),
            1,
            Arc::new(AtomicU32::new(0)),
            Duration::from_millis(20),
            empty_key_pool(),
        )
    }

    /// The server answers 404 when it has no row for the agent. The
    /// heartbeat task stops and says that the server lost the session.
    #[tokio::test]
    async fn a_heartbeat_answered_404_ends_the_heartbeat_task() {
        let (server, hits) = result_server(vec![404]).await;
        let ended = tokio::time::timeout(Duration::from_secs(3), heartbeat_task(server)).await;
        assert!(
            ended.is_ok(),
            "the task still sends heartbeats after {} answers of 404",
            hits.load(Ordering::SeqCst)
        );
        assert_eq!(
            ended.unwrap().expect("the task does not panic"),
            HeartbeatEnd::SessionLost {
                taken_before: false
            }
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "one heartbeat, then it stops"
        );
    }

    /// The task reports a heartbeat that the server took before the 404. So
    /// the reconnect loop starts its backoff from the minimum.
    #[tokio::test]
    async fn a_404_after_taken_heartbeats_says_so() {
        let (server, _hits) = result_server(vec![200, 200, 404]).await;
        let ended = tokio::time::timeout(Duration::from_secs(3), heartbeat_task(server))
            .await
            .expect("the task ends")
            .expect("the task does not panic");
        assert_eq!(ended, HeartbeatEnd::SessionLost { taken_before: true });
    }

    /// A 500 (Postgres away) is not a lost session: the task goes on.
    #[tokio::test]
    async fn a_heartbeat_answered_500_does_not_end_the_session() {
        let (server, hits) = result_server(vec![500]).await;
        let task = heartbeat_task(server);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!task.is_finished(), "a 500 must not end the session");
        assert!(hits.load(Ordering::SeqCst) >= 2);
        task.abort();
    }

    /// The case of the standing run: the delivery socket stays open and the
    /// heartbeat gets 404. The session ends, the agent closes the socket,
    /// and the next session registers again under the same agent id and
    /// stays up.
    #[tokio::test]
    async fn a_session_lost_by_the_server_ends_and_the_agent_registers_again() {
        let server = session_server(1).await;
        let mut args = Args::try_parse_from(["cloacina-agent", "--server", server.url.as_str()])
            .expect("arguments parse");
        args.api_key = "key".to_string();
        let http = reqwest::Client::new();
        let in_flight = Arc::new(AtomicU32::new(0));
        let cache = Arc::new(tempdir());
        let pool = empty_key_pool();
        let mut agent_id = None;

        let first = tokio::time::timeout(
            Duration::from_secs(5),
            connect_and_serve(
                &args,
                &mut agent_id,
                &http,
                None,
                &server.url,
                "any-triple",
                in_flight.clone(),
                cache.clone(),
                pool.clone(),
            ),
        )
        .await
        .expect("the session ends when the server has lost it");
        let err = first.expect_err("a lost session is an error");
        assert_eq!(
            session_lost(&err),
            Some(SessionLost {
                taken_before: false
            }),
            "{err:#}"
        );
        assert_eq!(agent_id.as_deref(), Some("agent-1176"));
        // The server sees the close a moment after the agent sends it; a slow
        // CI runner can take longer than a fixed sleep, so wait for it.
        let closed_by = tokio::time::Instant::now() + Duration::from_secs(5);
        while server.sockets_closed.load(Ordering::SeqCst) == 0
            && tokio::time::Instant::now() < closed_by
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            server.sockets_closed.load(Ordering::SeqCst),
            1,
            "the socket of the lost session is closed (socket requests {}, opened {})",
            server.socket_requests.load(Ordering::SeqCst),
            server.sockets_opened.load(Ordering::SeqCst),
        );

        // The next session: a new register under the same id; its heartbeat
        // is taken, and the session stays up.
        let second = tokio::time::timeout(
            Duration::from_millis(1500),
            connect_and_serve(
                &args,
                &mut agent_id,
                &http,
                None,
                &server.url,
                "any-triple",
                in_flight,
                cache,
                pool,
            ),
        )
        .await;
        assert!(second.is_err(), "the new session stays up: {second:?}");
        let registers = server.registers.lock().unwrap().clone();
        assert_eq!(registers.len(), 2, "the agent registers again");
        assert!(
            registers[1].contains("\"agent_id\":\"agent-1176\""),
            "the same id: {}",
            registers[1]
        );
        assert!(server.heartbeats.load(Ordering::SeqCst) >= 2);
    }
}
