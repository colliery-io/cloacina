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

//! The `cloacina-agent` binary: the flags of the agent, the API key, and the
//! call into the library (`cloacina_agent::start`).
//!
//! The binary reads the API key from `CLOACINA_API_KEY`, or from the file of
//! `--api-key-file`. It takes the key out of the environment while the
//! process has one thread (CLOACINA-T-1033).

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use cloacina_agent::Config;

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
    #[arg(long, env = "CLOACINA_AGENT_DRAIN_SECONDS", default_value_t = cloacina_agent::DEFAULT_DRAIN_SECONDS)]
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
        default_value_t = cloacina_agent::DEFAULT_ADDRESS_SPACE_FACTOR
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
        default_value_t = cloacina_agent::DEFAULT_WARM_IDLE_SECONDS
    )]
    warm_worker_idle_seconds: u64,
    /// The jobs after which a worker process is replaced. A new worker of
    /// its key loads the package in the background; the old one takes jobs
    /// until the new one has loaded, then ends.
    #[arg(
        long,
        env = "CLOACINA_AGENT_WARM_WORKER_MAX_JOBS",
        default_value_t = cloacina_agent::DEFAULT_WARM_MAX_JOBS
    )]
    warm_worker_max_jobs: u32,
    /// A worker that holds more than this share of its jobs' memory limit
    /// after a job, in percent, is ended and not used again.
    #[arg(
        long,
        env = "CLOACINA_AGENT_WARM_WORKER_MAX_MEMORY_PERCENT",
        default_value_t = cloacina_agent::DEFAULT_WARM_MAX_MEMORY_PERCENT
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

fn main() -> Result<()> {
    // CLOACINA-T-1028: the agent starts itself as `cloacina-agent __worker`
    // to run one task. A worker takes no flags; its job comes on stdin.
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(cloacina_agent::WORKER_ARG))
    {
        cloacina_agent::worker_main();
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
    cloacina_agent::guard_agent_process()?;

    // Before anything else, while this is the only thread: read the key and
    // take it out of the environment (CLOACINA-T-1033).
    let mut args = Args::parse();
    // SAFETY: no thread has been started yet.
    args.api_key = unsafe { take_api_key_from_env() };
    resolve_api_key(&mut args)?;
    cloacina_agent::start(args.into_config())
}

impl Args {
    /// The settings of the agent, from the flags.
    fn into_config(self) -> Config {
        Config {
            server: self.server,
            ca_file: self.ca_file,
            api_key: self.api_key,
            agent_id: self.agent_id,
            max_concurrency: self.max_concurrency,
            drain_seconds: self.drain_seconds,
            capabilities: self.capabilities,
            pool: self.pool,
            cpu: self.cpu,
            memory: self.memory,
            reserved_memory: self.reserved_memory,
            task_address_space_factor: self.task_address_space_factor,
            warm_workers: self.warm_workers,
            warm_worker_idle_seconds: self.warm_worker_idle_seconds,
            warm_worker_max_jobs: self.warm_worker_max_jobs,
            warm_worker_max_memory_percent: self.warm_worker_max_memory_percent,
            task_output_masking: self.task_output_masking,
            target_triple_override: self.target_triple_override,
            cache_dir: self.cache_dir,
            max_unpacked_bytes: self.max_unpacked_bytes,
            log_format: self.log_format,
            extra_ca_bundle: self.extra_ca_bundle,
        }
    }
}

#[cfg(test)]
mod log_format_tests {
    use super::*;
    use cloacina::task_logs::LogFormat;
    use std::time::Duration;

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

    /// The warm worker flags give the settings of the warm workers; the
    /// library makes the pool from them (`config::warm_config`).
    #[test]
    fn warm_worker_flags_default_and_are_read() {
        let config = parse(&["--max-concurrency", "6"]).unwrap().into_config();
        assert_eq!(config.max_concurrency, 6);
        assert_eq!(config.warm_workers, None);
        assert_eq!(
            Duration::from_secs(config.warm_worker_idle_seconds),
            Duration::from_secs(60)
        );
        assert_eq!(config.warm_worker_max_jobs, 100);
        assert_eq!(config.warm_worker_max_memory_percent, 50);
        let off = parse(&["--warm-workers", "0"]).unwrap().into_config();
        assert_eq!(off.warm_workers, Some(0));
        let set = parse(&[
            "--warm-workers",
            "2",
            "--warm-worker-idle-seconds",
            "5",
            "--warm-worker-max-jobs",
            "10",
            "--warm-worker-max-memory-percent",
            "75",
        ])
        .unwrap()
        .into_config();
        assert_eq!(
            (
                set.warm_workers,
                set.warm_worker_idle_seconds,
                set.warm_worker_max_jobs,
                set.warm_worker_max_memory_percent
            ),
            (Some(2), 5, 10, 75)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(args.pool.as_deref(), Some("large"));
    }

    /// The default of `--reserved-memory` is the shared default.
    #[test]
    fn the_reserved_memory_flag_defaults_to_the_shared_default() {
        assert_eq!(
            parse_args(&[]).reserved_memory,
            cloacina::fleet::DEFAULT_AGENT_RESERVED_MEMORY
        );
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
}
